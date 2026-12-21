# EngiPay Architecture Guide

This document describes how the codebase is structured today and how money moves through it.
It is written for contributors who need to trace a deposit, withdrawal, transfer, conversion
or Naira ramp order from the UI through to the database without reading every file first.

---

## 1. Services and crates

```
engipay/
  app/, components/, lib/      Next.js web app (TypeScript)
  backend/
    crates/core/               Shared types: Asset, Chain, Money, UserId
    crates/ledger/             Double-entry ledger rules and the Postgres store
    crates/api/                Axum HTTP API — accounts, balances, orders (binary: engipay-api)
    crates/chain/              Chain service — key custody, deposit watching, broadcast (binary: engipay-chain)
    migrations/                Postgres schema (numbered, applied at API startup)
```

### crates/core — `backend/crates/core/src/`

Shared types imported by every other crate. No I/O, no SQL.

| File | What it defines |
|------|-----------------|
| `asset.rs` | `Asset` (ETH, USDC, BTC, XLM), `Chain` (Base, Bitcoin, Stellar), network presence, decimal precision |
| `money.rs` | `Money` — integer minor units in `i128`, no floating point; `parse`, `to_network_units`, `from_network_units` |
| `ids.rs` | `UserId` — newtype over UUID |
| `stellar.rs` | Muxed address helpers, `parse_address`, `muxed_deposit_address` |

**Precision rule.** The ledger stores every asset at the finest precision of any network it lives
on (USDC: 7 decimals, because Stellar uses 7 and Base uses only 6). `Money::to_network_units`
rejects amounts that are not representable on the target network rather than rounding them.

### crates/ledger — `backend/crates/ledger/src/`

Double-entry bookkeeping rules, isolated from all network code.

| File | What it defines |
|------|-----------------|
| `lib.rs` | In-memory `Ledger`, `Bucket` (Available / Held), `SystemAccount`, `Transaction`, `Posting`, all ledger operations |
| `postgres.rs` | `PostgresLedgerStore` — the same operations against Postgres, every write in a SERIALIZABLE transaction with retry |

**Three invariants** are enforced by both the in-memory ledger and the database triggers
(`migrations/0001_ledger.sql`):

1. Every transaction balances to zero per asset — money is moved, not created.
2. No user balance can go below zero.
3. Any reference used before returns the original receipt and moves nothing (idempotency).

### crates/api — `backend/crates/api/src/`

The HTTP API. No signing keys live here.

| Path | What it handles |
|------|-----------------|
| `routes/auth/` | Wallet sign-in (EVM SIWE, Stellar), nonce, JWT |
| `routes/balances.rs` | `GET /v1/balances` — ledger balances for the caller |
| `routes/transfers.rs` | `POST /v1/transfers` — internal EngiPay-to-EngiPay transfer |
| `routes/withdrawals.rs` | `POST /v1/withdrawals` — create a withdrawal record and lock funds |
| `routes/convert.rs` | `POST /v1/convert/quote`, `POST /v1/convert/execute` |
| `routes/buy.rs` | `POST /v1/buy/quotes`, `POST /v1/buy/orders` (Naira on-ramp, partner not yet wired) |
| `routes/deposits.rs` | `GET /v1/deposit-address` — provision or return the user's deposit address per chain |
| `routes/payment_requests.rs` | `POST /v1/payment-requests` — QR invoice |
| `services/limits.rs` | Velocity-limit checks before transfers |
| `services/cooling_off.rs` | 24-hour cooling-off on new withdrawal destinations |
| `services/price_source.rs` | Quote pricing (rate, fee) |

### crates/chain — `backend/crates/chain/src/`

The only process that holds signing keys. Keeps its HTTP surface minimal on purpose.

| File / folder | What it handles |
|---------------|-----------------|
| `stellar/watcher.rs` | Polling loop against Horizon, deduplication ring-buffer, overlap-by-one cursor |
| `stellar/horizon.rs` | Parsing Horizon payment records, `deposit_from_record`, `parse_stroops`, counterfeit-USDC detection |
| `stellar/broadcast.rs` | Building, signing and submitting Stellar transactions; finality polling |
| `stellar/settlement.rs` | `apply_finality` — closes withdrawal holds on confirmation or releases them on failure |
| `deposit_creditor.rs` | Bridges watcher → ledger; resolves muxed addresses to user IDs, routes DLQ on failure |
| `withdrawals.rs` | `WithdrawalStore`, `WithdrawalStatus` state machine, `PgWithdrawalStore` |
| `workers/withdrawal.rs` | Broadcast worker — claims `pending_broadcast` rows with `SELECT … FOR UPDATE SKIP LOCKED` |
| `workers/reconcile.rs` | Daily reconciliation: Horizon custody balance vs. ledger liabilities |
| `dlq.rs` | Dead-letter queue for unattributable or failed-to-credit deposits |
| `evm/` | Base/EVM deposit watching, ERC-20 and ETH |
| `bitcoin/` | Bitcoin UTXO watcher, confirmations, sender |
| `services/account_resolver.rs` | LRU cache: Stellar muxed ID → `UserId` |

---

## 2. Main database tables

All amounts are `NUMERIC(78, 0)` — whole integer units, never a float.

| Table | Purpose |
|-------|---------|
| `users` | One row per account; `id` is the UUID used everywhere |
| `ledger_transactions` | Append-only log of every ledger operation; `reference` is unique (idempotency key) |
| `ledger_postings` | The double-entry lines; balance is derived by summing postings, never stored separately |
| `ledger_holds` | Open / released / settled holds; references a `ledger_transactions` row |
| `deposit_addresses` | One address per user per chain; Stellar uses `muxed_id = lower 64 bits of user UUID` |
| `withdrawals` | One row per outbound payment; drives the broadcast worker |
| `conversions` | Crypto-to-crypto conversion quotes and their execution state |
| `buy_quotes` / `buy_orders` | Naira on-ramp quotes and orders |
| `payment_requests` | QR invoices |
| `uncredited_deposits` | Dead-letter queue for deposits that could not be attributed |
| `reconciliation_runs` | Record of each daily reconciliation pass |

Database triggers in `migrations/0001_ledger.sql` enforce all three ledger invariants at the
Postgres level, so a bug in application code cannot corrupt the ledger.

---

## 3. Money-flow diagrams

### 3.1 Deposit crediting (Stellar)

A user sends XLM or USDC to their personal `M...` muxed address on Stellar. The chain service
watches Horizon, attributes the payment, and credits the ledger.

```mermaid
sequenceDiagram
    participant U as User wallet
    participant H as Stellar Horizon
    participant W as StellarWatcher<br/>(chain/src/stellar/watcher.rs)
    participant D as DepositCreditor<br/>(chain/src/deposit_creditor.rs)
    participant R as AccountResolver<br/>(chain/src/services/account_resolver.rs)
    participant L as PostgresLedgerStore<br/>(ledger/src/postgres.rs)
    participant DB as Postgres

    U->>H: payment to M...<muxed address>
    W->>H: poll deposits_since(cursor) every 3 s
    H-->>W: PaymentRecord (transaction_hash, paging_token, amount, to_muxed)
    W->>W: deposit_from_record — verify asset, issuer, success<br/>(chain/src/stellar/horizon.rs)
    W->>W: deduplicate via in-memory seen set
    W->>D: process(ObservedDeposit { money, address, reference })
    D->>R: resolve muxed_id → UserId (LRU cache, then DB)
    R-->>D: UserId
    D->>L: deposit(user_id, money, reference="stellar:<hash>:<paging_token>")
    L->>DB: SERIALIZABLE tx: insert ledger_transaction + postings<br/>ExternalInflow −amount, user Available +amount
    DB-->>L: Receipt { replayed: false }
    L-->>D: Receipt
    D-->>W: CreditOutcome::Credited
    W->>W: advance cursor to tip
```

**Key files:**
- Poll loop: `backend/crates/chain/src/stellar/watcher.rs`
- Record parsing: `backend/crates/chain/src/stellar/horizon.rs` — `deposit_from_record`
- Crediting bridge: `backend/crates/chain/src/deposit_creditor.rs`
- Ledger write: `backend/crates/ledger/src/postgres.rs` — `deposit`

If the muxed address is not in `deposit_addresses` the deposit is routed to
`uncredited_deposits` with reason `unknown_recipient` (`backend/crates/chain/src/dlq.rs`).
Replaying the same `reference` returns `replayed: true` and moves no money.

**Confirmation threshold:** 1 closed Stellar ledger (Stellar ledgers are final; there are no
reorganisations).

---

### 3.2 Internal transfer (EngiPay to EngiPay)

No network is involved. Both balances change in one database transaction.

```mermaid
sequenceDiagram
    participant C as Client (browser)
    participant A as API (routes/transfers.rs)
    participant LM as Limits check<br/>(services/limits.rs)
    participant L as PostgresLedgerStore
    participant DB as Postgres

    C->>A: POST /v1/transfers { recipient, asset, amount, reference }
    A->>A: validate — parse amount, resolve recipient
    A->>LM: check_velocity_limits(sender, tier, money)
    LM-->>A: OK
    A->>L: transfer(from, to, money, reference)
    L->>DB: SERIALIZABLE tx:<br/>user(from) Available −amount<br/>user(to)   Available +amount
    DB-->>L: Receipt
    L-->>A: Receipt { transaction_id, replayed }
    A-->>C: 201 TransferReceipt
```

**Key file:** `backend/crates/api/src/routes/transfers.rs`

Replaying the same `reference` returns the original receipt without moving money again.

---

### 3.3 Withdrawal (on-chain send)

Funds are locked immediately so they cannot be spent twice while the broadcast is in flight.
The chain service advances the withdrawal through its state machine.

```mermaid
sequenceDiagram
    participant C as Client
    participant A as API (routes/withdrawals.rs)
    participant L as PostgresLedgerStore
    participant BW as Broadcast worker<br/>(chain/src/workers/withdrawal.rs)
    participant B as Stellar broadcast<br/>(chain/src/stellar/broadcast.rs)
    participant H as Horizon
    participant S as Settlement<br/>(chain/src/stellar/settlement.rs)
    participant DB as Postgres

    C->>A: POST /v1/withdrawals { user_id, amount, fee, destination }
    A->>A: validate amount, check cooling-off, check review threshold<br/>(services/cooling_off.rs, services/withdrawal_review.rs)
    A->>DB: INSERT withdrawals (status='pending_broadcast', hold_reference)
    A-->>C: 201 { id, status }

    Note over BW,DB: Broadcast worker (separate process)
    BW->>DB: SELECT … FOR UPDATE SKIP LOCKED WHERE status='pending_broadcast'
    BW->>L: create_hold(user, principal+fee, hold_reference)
    L->>DB: SERIALIZABLE tx: user Available −(principal+fee), user Held +(principal+fee)
    BW->>B: build_and_sign(destination, amount, fee)
    BW->>H: POST /transactions (signed XDR)
    H-->>BW: { hash, ledger }
    BW->>DB: UPDATE withdrawals SET status='broadcast_accepted', tx_hash=hash

    Note over B,S: Finality polling
    B->>H: GET /transactions/{hash}
    H-->>B: { successful, ledger }
    B->>S: apply_finality(withdrawal_id, Confirmed { hash, ledger })
    S->>DB: UPDATE withdrawals SET status='confirmed'
    S->>L: settle_hold(hold_reference, fee)
    L->>DB: SERIALIZABLE tx:<br/>user Held −(principal+fee)<br/>ExternalOutflow +(principal)<br/>Fees +(fee)
    S->>DB: UPDATE withdrawals SET status='completed'
```

**Withdrawal status machine** (`backend/crates/chain/src/withdrawals.rs`):

```
pending_broadcast → broadcasting → broadcast_accepted → confirmed → completed
        │                │                  │
        │                ▼                  ▼
        ├──────► pending_manual_review ◄────┘
        ▼                │
      failed ◄───────────┘
cooling_off ⇄ pending_broadcast
```

**Key files:**
- API entry: `backend/crates/api/src/routes/withdrawals.rs`
- State machine: `backend/crates/chain/src/withdrawals.rs`
- Settlement: `backend/crates/chain/src/stellar/settlement.rs`
- Ledger: `backend/crates/ledger/src/postgres.rs` — `create_hold`, `settle_hold`, `release_hold`

If the transaction fails on-chain, `release_hold` returns the funds to the user's available
balance. If the outcome is unknown (Horizon unreachable, timeout), the hold stays in place and
the row moves to `pending_manual_review` — the funds are neither released nor settled until a
person or a later poll resolves the status.

---

### 3.4 Crypto-to-crypto conversion

A user converts USDC to XLM (or any supported pair). The source is held, then atomically
settled and the target deposited in a single Postgres transaction.

```mermaid
sequenceDiagram
    participant C as Client
    participant A as API (routes/convert.rs)
    participant P as PriceSource<br/>(services/price_source.rs)
    participant L as PostgresLedgerStore
    participant DB as Postgres

    C->>A: POST /v1/convert/quote { from_asset, to_asset, amount }
    A->>P: quote(from, to)
    P-->>A: Price { rate_numerator, rate_denominator, fee_bps }
    A->>A: apply_price — compute amount_out (floor) and fee (ceil)
    A->>DB: INSERT conversions (status='quoted', expires_at=now()+30s)
    A-->>C: 201 QuoteResponse { id, amount_in, amount_out, fee, expires_at }

    C->>A: POST /v1/convert/execute { quote_id }
    A->>DB: SELECT … FOR UPDATE WHERE id=quote_id AND user_id=caller
    A->>A: verify status='quoted' and not expired
    A->>DB: UPDATE conversions SET status='processing'
    A->>L: create_hold(user, amount_in, hold_ref="convert:<quote_id>")
    L->>DB: user Available −amount_in, user Held +amount_in
    A->>L: settle_hold(hold_ref, fee)
    L->>DB: user Held −amount_in, ExternalOutflow +(amount_in−fee), Fees +fee
    A->>L: deposit(user, amount_out_money, ref="convert:<quote_id>:credit-out")
    L->>DB: ExternalInflow −amount_out, user Available +amount_out
    A->>DB: UPDATE conversions SET status='completed'
    A-->>C: 201 ExecuteResponse { conversion_id, status, amount_out }
```

**Key file:** `backend/crates/api/src/routes/convert.rs`

Quotes expire after 30 seconds (`QUOTE_LIFETIME_SQL`). If the hold succeeds but the settle
fails, the hold is released before returning an error. Replaying a completed `quote_id`
returns `200` without touching the ledger.

---

### 3.5 Naira on-ramp (buy with Naira)

A user pays Naira to receive crypto. The Naira partner integration is not yet wired — orders
are accepted and stored but wait in `awaiting_partner`.

```mermaid
sequenceDiagram
    participant C as Client
    participant A as API (routes/buy.rs)
    participant P as buy service<br/>(services/buy.rs)
    participant DB as Postgres

    C->>A: POST /v1/buy/quotes { naira_amount, asset }
    A->>A: parse_naira_to_kobo (rejects separators, enforces max decimals)
    A->>P: price(kobo, Terms { kobo_per_unit, fee_bps }, asset.decimals())
    P-->>A: Priced { naira_kobo, fee_kobo, receive_minor }
    A->>DB: INSERT buy_quotes (status implied, expires_at=now()+lifetime)
    A-->>C: 201 QuoteResponse { id, naira_kobo, fee_kobo, receive, expires_at }

    C->>A: POST /v1/buy/orders { quote_id }
    A->>DB: BEGIN; SELECT … FOR UPDATE (verify live and unused)
    A->>DB: INSERT buy_orders (quote_id) ON CONFLICT DO NOTHING
    A->>DB: COMMIT
    A-->>C: 201 { id, status="awaiting_partner", message }

    Note over A,DB: Ledger is not touched until the partner confirms payment
```

**Key files:**
- Route: `backend/crates/api/src/routes/buy.rs`
- Pricing arithmetic: `backend/crates/api/src/services/buy.rs`

When a Naira partner is connected, their webhook will confirm payment and the API will credit
the user's ledger balance (`ledger.deposit`). Until then no money is moved.

---

### 3.6 Naira anchor (Stellar SEP)

EngiPay uses a single Stellar custody account with one personal `M...` muxed address per user
(SEP-23). The muxed ID is the lower 64 bits of the user's UUID.

```mermaid
flowchart LR
    subgraph Stellar network
        A[Anchor / NGNC issuer]
        C[EngiPay custody account\nG...]
    end
    subgraph EngiPay
        W[StellarWatcher\nwatcher.rs]
        MA[Muxed address\nM... per user]
        DC[DepositCreditor\ndeposit_creditor.rs]
        AR[AccountResolver\naccount_resolver.rs]
        LD[Postgres ledger]
    end
    A -->|payment to M...| MA
    MA --> C
    W -->|poll Horizon| C
    W -->|ObservedDeposit| DC
    DC --> AR
    AR -->|muxed_id → UserId| LD
    LD -->|credit user Available| LD
```

**Deposit address provisioning.**
`GET /v1/deposit-address?chain=stellar` calls `provision_custody` in
`backend/crates/api/src/routes/deposits.rs`. On first call it derives a muxed address from
the custody account public key and the lower 64 bits of the user's UUID (using
`engipay_core::stellar::muxed_deposit_address`), stores the row in `deposit_addresses`, and
returns the `M...` address. Subsequent calls return the stored address unchanged.

**Muxed address parsing.**
`deposit_creditor.rs` calls `engipay_core::stellar::parse_address`. A bare `G...` address
(the custody account itself) has no embedded user ID and is routed to the DLQ with
`DlqReason::UnknownRecipient`. An `S...` secret key passed by mistake is recognised as a
secret key and refused with a named error rather than treated as an address.

**Daily reconciliation** (`backend/crates/chain/src/workers/reconcile.rs`).
The `ReconcileWorker` runs every 24 hours. It fetches the custody account's current XLM and
USDC balance from Horizon, sums all user postings for those assets from `ledger_postings`, and
computes the discrepancy. A shortfall logs at `error!`; a surplus above the configured
tolerance logs at `warn!`. Each run is recorded in `reconciliation_runs`.

---

## 4. Reading a deposit end-to-end

Here is the shortest path a contributor can follow to trace a Stellar USDC deposit from chain
to balance:

1. **Observation.** `StellarWatcher::run` polls Horizon every 3 seconds
   (`backend/crates/chain/src/stellar/watcher.rs`). `deposit_from_record` in
   `backend/crates/chain/src/stellar/horizon.rs` validates the payment record: type must be
   `payment` or path payment, `transaction_successful` must be `true`, the asset must be XLM
   or USDC from Circle's issuer, and the destination must be the custody account.

2. **Deduplication.** The watcher keeps an in-memory `seen` `HashSet` of references (up to
   10 000 entries). The cursor advances to the Horizon tip after every tick, overlapping by one
   ledger to avoid missing a payment that arrived exactly at the boundary.

3. **Attribution.** `DepositCreditor::process` in
   `backend/crates/chain/src/deposit_creditor.rs` calls `parse_address` on the destination.
   For a muxed `M...` address it extracts the 64-bit ID and asks the `AccountResolver` for the
   matching `UserId` (LRU cache, then `SELECT` from `deposit_addresses`).

4. **Ledger credit.** `PostgresLedgerStore::deposit` in
   `backend/crates/ledger/src/postgres.rs` runs inside a `SERIALIZABLE` transaction:
   - checks idempotency by looking up `reference` in `ledger_transactions`
   - inserts one `ledger_transaction` row (kind `deposit`, the reference as idempotency key)
   - inserts two postings: `external_inflow` −amount, user `available` +amount
   - the deferred constraint trigger verifies the transaction balances and no user goes negative

5. **Balance visible.** `GET /v1/balances` reads `ledger_postings` directly
   (`PostgresLedgerStore::get_user_balances`). The balance is the sum of postings — no
   separate balance column that could drift.
