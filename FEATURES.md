# EngiPay Feature Mapping & Implementation Status

> **Branch**: `main`
> **Source Plans**: [`PLAN.md`](PLAN.md), [`README.md`](README.md), [`backend/`](backend/)
> **Target Ecosystems**: Stellar (Horizon / SEP-7 / SEP-23), Base (EVM / EIP-681), Bitcoin (BIP-21 / UTXO)

---

## 1. Executive Summary & Architecture Status

EngiPay is a non-speculative, payment-first crypto platform tailored for Nigeria. It provides:
1. **Naira on-ramp and off-ramp** (NGN to/from USDC, ETH, BTC, XLM).
2. **Scan to pay and receive** (SEP-7, EIP-681, BIP-21, and EngiPay envelopes).
3. **Wallet-to-wallet transfers** on Base, Stellar, and Bitcoin.
4. **Internal account funding, instant zero-fee transfers, and token conversions**.

### Current Working Baseline
- **Frontend**: Next.js App Router, Tailwind CSS, wagmi/RainbowKit for Base, Freighter & WalletConnect for Stellar, QR scanner via `html5-qrcode`, payment URI encoder/decoder (`lib/payment-uri.ts`).
- **Backend Core & Ledger**: Rust workspace, exact `Money` i128 representation, double-entry ledger engine (`engipay-ledger`), append-only PostgreSQL ledger triggers (`0001_ledger.sql`).
- **Chain Service**: Stellar Horizon client and deposit watcher, Base EVM deposit watcher, Bitcoin UTXO watcher, deposit creditor bridging all three to the ledger, Stellar withdrawal broadcaster and settlement worker.

---

## 2. Feature Mapping & Breakdown

```
Legend:
[x] Completed / Working
[~] In Progress / Partially Implemented
[ ] Planned / To Be Developed
```

---

### Epic 1: Database Schema & Core Ledger Extensions
**Location**: [`backend/migrations/`](backend/migrations/), [`backend/crates/core/`](backend/crates/core/), [`backend/crates/ledger/`](backend/crates/ledger/)

| Status | ID | Feature / Component | Description & Acceptance Criteria | Implementing file |
| :---: | :---: | :--- | :--- | :--- |
| [x] | `DB-01` | Append-Only Ledger Schema | Table `ledger_transactions`, `ledger_postings`, `ledger_holds`, append-only triggers, zero-sum invariant check, and view `account_balances`. | [`backend/migrations/0001_ledger.sql`](backend/migrations/0001_ledger.sql) |
| [x] | `DB-02` | XLM Asset Support in Database | `ledger_postings` and `ledger_holds` constraints updated to include `'XLM'` alongside `'ETH'`, `'USDC'`, `'BTC'`. | [`backend/migrations/0002_add_xlm.sql`](backend/migrations/0002_add_xlm.sql) |
| [x] | `DB-03` | Extended Entities Schema | Schema for `user_profiles`, `deposit_addresses`, `bank_accounts`, `conversions`, `ramp_orders`, and `webhook_events`. Auth tables and nonces in separate migrations. | [`backend/migrations/0006_entities.sql`](backend/migrations/0006_entities.sql), [`0003_chain_support.sql`](backend/migrations/0003_chain_support.sql), [`0004_auth.sql`](backend/migrations/0004_auth.sql), [`0014_auth_nonces.sql`](backend/migrations/0014_auth_nonces.sql) |
| [x] | `DB-04` | SQLx Ledger Store Implementation | Production database repository in `engipay-ledger`: deposits, credits, debits, holds, releases, settlements, all in SERIALIZABLE transactions with retry logic. | [`backend/crates/ledger/src/postgres.rs`](backend/crates/ledger/src/postgres.rs) |
| [x] | `DB-05` | Balance Query & Reservation Service | `get_user_balances` queries available and held amounts per asset; `create_hold`, `release_hold`, and `settle_hold` manage in-flight fund reservations. | [`backend/crates/ledger/src/postgres.rs`](backend/crates/ledger/src/postgres.rs) |

---

### Epic 2: API Service & Authentication (`engipay-api`)
**Location**: [`backend/crates/api/`](backend/crates/api/)

| Status | ID | Feature / Component | Description & Acceptance Criteria | Implementing file |
| :---: | :---: | :--- | :--- | :--- |
| [x] | `API-01` | Server Skeleton & Health | Axum server on Tokio, graceful shutdown, `/healthz` and `/v1/assets` endpoints. | [`backend/crates/api/src/routes/health.rs`](backend/crates/api/src/routes/health.rs) |
| [x] | `API-02` | SIWE (Sign-In with Ethereum) | Nonce issue (`POST /v1/auth/nonce`), EIP-191 signature recovery, nonce consumption, session JWT issue. Nonces stored in `auth_nonces` with 5-minute TTL. | [`backend/crates/api/src/routes/auth/siwe.rs`](backend/crates/api/src/routes/auth/siwe.rs), [`backend/crates/api/src/routes/auth/nonce.rs`](backend/crates/api/src/routes/auth/nonce.rs) |
| [x] | `API-03` | SIWS (Sign-In with Stellar) | SEP-10 challenge transaction generation and signature verification for Stellar accounts (`POST /v1/auth/stellar/challenge` and `/v1/auth/stellar/verify`). | [`backend/crates/api/src/routes/auth/stellar.rs`](backend/crates/api/src/routes/auth/stellar.rs) |
| [x] | `API-04` | User Profile & Limits (`/me`) | `GET /v1/me` returns profile and tier; `PATCH /v1/me` sets the user's tag. Tier-based daily transfer limits enforced by `services/limits.rs`. | [`backend/crates/api/src/routes/me.rs`](backend/crates/api/src/routes/me.rs), [`backend/crates/api/src/services/limits.rs`](backend/crates/api/src/services/limits.rs) |
| [x] | `API-05` | Balances Endpoint | `GET /v1/balances` returns available and held balances across all 4 assets, with an optional per-hold breakdown via `?include_holds=true`. | [`backend/crates/api/src/routes/balances.rs`](backend/crates/api/src/routes/balances.rs) |
| [x] | `API-06` | Unified Activity / History | `GET /v1/transactions` returns a paginated, cursor-based unified ledger feed (deposits, transfers, withdrawals, conversions, ramp orders). | [`backend/crates/api/src/routes/transactions.rs`](backend/crates/api/src/routes/transactions.rs) |
| [x] | `API-07` | Deposit Address Provisioning | `GET /v1/deposit-address?chain=stellar\|base\|bitcoin` returns existing address or generates one. Stellar gets a unique muxed (`M...`) address; Base and Bitcoin share the custody address until per-user derivation is wired to the chain service. | [`backend/crates/api/src/routes/deposits.rs`](backend/crates/api/src/routes/deposits.rs) |
| [x] | `API-08` | Internal Transfers Endpoint | `POST /v1/transfers` performs an instant, zero-fee, atomic P2P transfer between two EngiPay users via the ledger store. Returns a typed `TransferReceipt`. | [`backend/crates/api/src/routes/transfers.rs`](backend/crates/api/src/routes/transfers.rs) |
| [x] | `API-09` | Payment Requests Endpoint | `POST /v1/payment-requests` creates a time-limited invoice with a standard URI; `GET /v1/payment-requests/:id` retrieves it. Settlement and expiry management handled by `services/payment_requests.rs`. | [`backend/crates/api/src/routes/requests.rs`](backend/crates/api/src/routes/requests.rs), [`backend/crates/api/src/routes/payment_requests.rs`](backend/crates/api/src/routes/payment_requests.rs) |

---

### Epic 3: Multi-Chain Custody & Deposits (`engipay-chain`)
**Location**: [`backend/crates/chain/`](backend/crates/chain/)

| Status | ID | Feature / Component | Description & Acceptance Criteria | Implementing file |
| :---: | :---: | :--- | :--- | :--- |
| [x] | `CHN-01` | Chain Client Abstraction | `ChainClient` trait with `latest_height`, `deposits_since`, and `required_confirmations`. | [`backend/crates/chain/src/lib.rs`](backend/crates/chain/src/lib.rs) |
| [x] | `CHN-02` | Stellar Deposit Ingestion (Horizon) | Watches payments to the custody account, filters by valid muxed ID, verifies Circle USDC issuer, 1 ledger finality. Unauthorised assets are quarantined, not silently dropped. | [`backend/crates/chain/src/stellar/`](backend/crates/chain/src/stellar/) |
| [x] | `CHN-03` | Stellar Payment Builder & Signer | Builds payments using `stellar-xdr`, signs with a testnet local signer or a KMS/HSM abstraction. Refuses mainnet on the local signer. | [`backend/crates/chain/src/stellar/payment.rs`](backend/crates/chain/src/stellar/payment.rs) |
| [x] | `CHN-04` | Stellar Deposit-to-Ledger Bridge | `DepositCreditor` resolves muxed addresses to user IDs, calls `PostgresLedgerStore::deposit` with the on-chain reference as an idempotency key, and routes uncreditable deposits to the dead-letter queue. | [`backend/crates/chain/src/deposit_creditor.rs`](backend/crates/chain/src/deposit_creditor.rs) |
| [x] | `CHN-05` | Base / EVM Deposit Ingestion | `BaseClient` watches finalized Base blocks via JSON-RPC, detects native ETH deposits and ERC-20 USDC `Transfer` logs, waits 12 blocks for finality, and implements `ChainClient`. | [`backend/crates/chain/src/evm/`](backend/crates/chain/src/evm/) |
| [x] | `CHN-06` | Bitcoin Deposit Ingestion | `UtxoWatcher` scans Bitcoin UTXOs by script pubkey, detects deposits to registered addresses, waits 2 confirmations, and implements `ChainClient`. | [`backend/crates/chain/src/bitcoin/utxo.rs`](backend/crates/chain/src/bitcoin/utxo.rs) |
| [~] | `CHN-07` | Chain Service Internal IPC / RPC | Internal HTTP surface at `/internal/*`: `POST /internal/create-wallet` and `POST /internal/estimate-fee` are live and authenticated by a shared secret. `send` and `get_transaction` routes are not yet exposed. | [`backend/crates/chain/src/routes/`](backend/crates/chain/src/routes/) |
| [ ] | `CHN-08` | Secure Key Management (KMS / HSM) | Cloud KMS abstraction so private keys never exist in plaintext. The `StellarSigner` trait is designed for it, but only `LocalTestnetSigner` is implemented; no production KMS adapter exists yet. | [`backend/crates/chain/src/stellar/payment.rs`](backend/crates/chain/src/stellar/payment.rs) |

---

### Epic 4: On-Chain Outflow & Withdrawals
**Location**: [`backend/crates/api/`](backend/crates/api/), [`backend/crates/chain/`](backend/crates/chain/)

| Status | ID | Feature / Component | Description & Acceptance Criteria | Implementing file |
| :---: | :---: | :--- | :--- | :--- |
| [x] | `OUT-01` | Withdrawal Request API | `POST /v1/withdrawals` validates balance, holds principal plus network fee, and queues the row for the broadcast worker. `GET /v1/withdrawals/:id` returns status. | [`backend/crates/api/src/routes/withdrawals.rs`](backend/crates/api/src/routes/withdrawals.rs) |
| [x] | `OUT-02` | Stellar Withdrawal Execution | `WithdrawalWorker` claims `pending_broadcast` rows, calls `StellarWithdrawalSender` to build, sign and broadcast; polls `stellar/broadcast.rs` to finality; `stellar/settlement.rs` settles or releases the ledger hold. | [`backend/crates/chain/src/workers/withdrawal.rs`](backend/crates/chain/src/workers/withdrawal.rs), [`backend/crates/chain/src/stellar/broadcast.rs`](backend/crates/chain/src/stellar/broadcast.rs), [`backend/crates/chain/src/stellar/settlement.rs`](backend/crates/chain/src/stellar/settlement.rs) |
| [ ] | `OUT-03` | Base / EVM Withdrawal Execution | No EVM withdrawal sender exists in the chain service. The withdrawal worker supports multiple chains via the `WithdrawalSender` trait, but no `BaseWithdrawalSender` has been implemented. | — |
| [~] | `OUT-04` | Bitcoin Withdrawal Execution | `BitcoinWithdrawalSender` builds and signs UTXO transactions with coin selection, change handling and dust threshold. It is not yet wired to the `WithdrawalSender` trait in the withdrawal worker, so no Bitcoin withdrawals are dispatched. | [`backend/crates/chain/src/bitcoin/sender.rs`](backend/crates/chain/src/bitcoin/sender.rs) |
| [x] | `OUT-05` | Withdrawal Safeguards | 24-hour cooling-off period for new destination addresses (`services/cooling_off.rs`) and a configurable secondary-approval threshold for high-value withdrawals (`services/withdrawal_review.rs`). | [`backend/crates/api/src/services/cooling_off.rs`](backend/crates/api/src/services/cooling_off.rs), [`backend/crates/api/src/services/withdrawal_review.rs`](backend/crates/api/src/services/withdrawal_review.rs) |

---

### Epic 5: In-App Token Conversion (Swaps)
**Location**: [`backend/crates/api/`](backend/crates/api/), [`app/(app)/convert/`](app/(app)/convert/)

| Status | ID | Feature / Component | Description & Acceptance Criteria | Implementing file |
| :---: | :---: | :--- | :--- | :--- |
| [x] | `CNV-01` | Conversion UI Layout | Frontend screen at `/convert` with asset pickers, amount inputs, and disabled state message. | [`app/(app)/convert/page.tsx`](app/(app)/convert/page.tsx) |
| [~] | `CNV-02` | Price Feed & Quote Engine | `POST /v1/convert/quote` exists with a 30-second expiry and correct rounding. Rate source is `FakePriceSource`; no live DEX or CEX feed is wired. | [`backend/crates/api/src/routes/convert.rs`](backend/crates/api/src/routes/convert.rs), [`backend/crates/api/src/services/price_source.rs`](backend/crates/api/src/services/price_source.rs) |
| [ ] | `CNV-03` | Same-Chain Swap Execution | No DEX aggregator integration exists. `POST /v1/convert/execute` executes the ledger settlement but uses fake prices. | — |
| [ ] | `CNV-04` | Cross-Chain Liquidity Routing | No liquidity partner for BTC ↔ USDC or XLM ↔ USDC cross-chain paths. | — |
| [~] | `CNV-05` | Atomic Conversion Ledger Settlement | The order state machine (quoted → processing → completed / failed), ledger hold and atomic debit/credit are implemented in `convert.rs`. Blocked on a live price source (CNV-02) to be fully usable. | [`backend/crates/api/src/routes/convert.rs`](backend/crates/api/src/routes/convert.rs) |
| [ ] | `CNV-06` | Live Frontend Conversion Flow | The `/convert` screen is still disabled. Blocked on a live quote endpoint (see [issue #439](docs/issue-notes/439-convert-screen.md)). | [`app/(app)/convert/page.tsx`](app/(app)/convert/page.tsx) |

---

### Epic 6: Nigerian Naira (NGN) On-Ramp & Off-Ramp
**Location**: [`backend/crates/api/`](backend/crates/api/), [`app/(app)/buy/`](app/(app)/buy/), [`app/(app)/sell/`](app/(app)/sell/)

| Status | ID | Feature / Component | Description & Acceptance Criteria | Implementing file |
| :---: | :---: | :--- | :--- | :--- |
| [x] | `RMP-01` | Buy & Sell UI Layouts | Screens at `/buy` and `/sell` with asset selection, NGN conversion display, and disabled stub messages while backend is pending. | [`app/(app)/buy/`](app/(app)/buy/), [`app/(app)/sell/`](app/(app)/sell/) |
| [ ] | `RMP-02` | Ramp Partner Adapter Interface | No common Rust trait for partner integrations exists yet. | — |
| [~] | `RMP-03` | NGN Buy Quoting | `POST /v1/buy/quotes` returns a time-limited quote (Naira in, asset out) with a configured rate. No live FX feed is wired; quote uses hardcoded terms. | [`backend/crates/api/src/routes/buy.rs`](backend/crates/api/src/routes/buy.rs), [`backend/crates/api/src/services/buy.rs`](backend/crates/api/src/services/buy.rs) |
| [~] | `RMP-04` | On-Ramp Order Flow (Buy Crypto) | `POST /v1/buy/orders` creates an order from a live quote and records it in `buy_orders`. Orders are left in `awaiting_partner` status; no payment instructions are issued and no Naira is taken until a partner is connected. | [`backend/crates/api/src/routes/buy.rs`](backend/crates/api/src/routes/buy.rs) |
| [ ] | `RMP-05` | Off-Ramp Order Flow (Sell Crypto) | No sell/off-ramp quote or order endpoints exist. Blocked on partner selection (see [issue #438](docs/issue-notes/438-sell-screen.md)). | — |
| [ ] | `RMP-06` | Webhook Receiver & Verification | No partner webhook endpoint exists. The `webhook_events` table schema is in place (migration `0006`). | — |
| [x] | `RMP-07` | Nigerian Bank Account Management | `GET/POST /v1/bank-accounts` and `DELETE /v1/bank-accounts/:id` are implemented. Account numbers are verified by name enquiry via a `BankNameCheck` provider trait (fake in development). | [`backend/crates/api/src/routes/bank_accounts.rs`](backend/crates/api/src/routes/bank_accounts.rs), [`backend/crates/api/src/services/bank_name_check.rs`](backend/crates/api/src/services/bank_name_check.rs) |
| [ ] | `RMP-08` | Frontend Ramp Experience | `/buy` and `/sell` screens are still disabled. Blocked on live quote and partner endpoints (see [issue #438](docs/issue-notes/438-sell-screen.md), [#439](docs/issue-notes/439-convert-screen.md)). | [`app/(app)/buy/`](app/(app)/buy/), [`app/(app)/sell/`](app/(app)/sell/) |

---

### Epic 7: KYC, Identity & Compliance
**Location**: [`backend/crates/api/`](backend/crates/api/), [`app/(app)/settings/`](app/(app)/settings/)

| Status | ID | Feature / Component | Description & Acceptance Criteria | Implementing file |
| :---: | :---: | :--- | :--- | :--- |
| [x] | `KYC-01` | Tiered Verification Model | Tier 0 (no verification, 500 USDC/day), Tier 1 (ID verified, 1 000 USDC/day), Tier 2 (ID + address, 1 500 USDC/day). Tier can only increase; daily limits enforced by `services/limits.rs`. | [`backend/crates/api/src/services/kyc_provider.rs`](backend/crates/api/src/services/kyc_provider.rs), [`backend/crates/api/src/services/limits.rs`](backend/crates/api/src/services/limits.rs) |
| [~] | `KYC-02` | Identity Provider Integration | `KycProvider` trait and `FakeKycProvider` are implemented. No real provider (Dojah or Smile ID) is wired; sessions use the fake in all environments. | [`backend/crates/api/src/services/kyc_provider.rs`](backend/crates/api/src/services/kyc_provider.rs) |
| [x] | `KYC-03` | KYC Session API | `POST /v1/kyc/session` starts a verification session, raises the user's tier on a `verified` outcome, and writes an audit row to `kyc_sessions`. No PII is stored. | [`backend/crates/api/src/routes/kyc.rs`](backend/crates/api/src/routes/kyc.rs), [`backend/migrations/0017_kyc_sessions.sql`](backend/migrations/0017_kyc_sessions.sql) |
| [ ] | `KYC-04` | Sanction & AML Screening | No address screening against sanctions or threat-intelligence lists exists. | — |
| [ ] | `KYC-05` | User Settings KYC Interface | The settings page shows wallet connection only; no KYC tier, verification status, or upgrade flow is exposed in the UI. | [`app/(app)/settings/page.tsx`](app/(app)/settings/page.tsx) |

---

### Epic 8: Scan, Pay & Mobile Payment Experience
**Location**: [`app/(app)/scan/`](app/(app)/scan/), [`app/(app)/receive/`](app/(app)/receive/), [`lib/payment-uri.ts`](lib/payment-uri.ts)

| Status | ID | Feature / Component | Description & Acceptance Criteria | Implementing file |
| :---: | :---: | :--- | :--- | :--- |
| [x] | `SCN-01` | Camera QR Scanner | Real camera scanner using `html5-qrcode` in `/scan`. | [`app/(app)/scan/`](app/(app)/scan/) |
| [x] | `SCN-02` | Multi-Format URI Parser | Full parser and serializer for EIP-681, BIP-21, SEP-7, and JSON `engipay.request`. Covered by unit tests. | [`lib/payment-uri.ts`](lib/payment-uri.ts) |
| [x] | `SCN-03` | Standard Receive Codes | Generates QR codes on Base and Stellar with selectable asset and amount. | [`app/(app)/receive/page.tsx`](app/(app)/receive/page.tsx) |
| [ ] | `SCN-04` | Intelligent Payment Routing | No detection of EngiPay-to-EngiPay addresses to route to the internal transfer endpoint; all scanned addresses go to on-chain send. | — |
| [ ] | `SCN-05` | Dual Payment Source Selector | No UI on `/send` to choose between "Connected Wallet" and "EngiPay Balance" as the payment source. | — |

---

### Epic 9: Frontend App Integration & Backend API Client
**Location**: [`app/`](app/), [`lib/`](lib/), [`hooks/`](hooks/)

| Status | ID | Feature / Component | Description & Acceptance Criteria | Implementing file |
| :---: | :---: | :--- | :--- | :--- |
| [x] | `FED-01` | App Shell & Wallet Navigation | App navigation, responsive layout, connect-wallet sheet (EVM & Stellar), network indicator. | [`app/(app)/layout.tsx`](app/(app)/layout.tsx) |
| [x] | `FED-02` | EngiPay Backend API Client | Strongly typed API client with `apiRequest` / `apiPublicRequest`, JWT token management, and `ApiRequestError`. Named `lib/api.ts` (the target `lib/api-client.ts` does not exist and is not needed as a separate file). | [`lib/api.ts`](lib/api.ts) |
| [x] | `FED-03` | Live Dashboard Balances | Dashboard calls `GET /v1/balances` via the `useEngiPayBalances` hook to show custodial balances alongside connected-wallet balances. | [`hooks/use-engipay-balances.ts`](hooks/use-engipay-balances.ts), [`app/(app)/dashboard/page.tsx`](app/(app)/dashboard/page.tsx) |
| [x] | `FED-04` | Unified Activity Feed Component | Activity screen calls `GET /v1/transactions` via the `useEngiPayTransactions` hook with cursor-based pagination and a "load more" action. | [`hooks/use-engipay-transactions.ts`](hooks/use-engipay-transactions.ts), [`app/(app)/activity/page.tsx`](app/(app)/activity/page.tsx) |
| [ ] | `FED-05` | Bank Account Management UI | No bank account add/remove UI exists in settings. The backend endpoints (`RMP-07`) are live but no frontend page exposes them. | — |

---

### Epic 10: Operational Hardening, Treasury & Drips Wave Readiness
**Location**: Workspace-wide

| Status | ID | Feature / Component | Description & Acceptance Criteria | Implementing file |
| :---: | :---: | :--- | :--- | :--- |
| [x] | `OPS-01` | Security Guardrails & CI | Pre-commit hooks, CI checks for clippy, cargo test, database guarantees, and TypeScript compilation. | [`.github/workflows/`](.github/workflows/) |
| [~] | `OPS-02` | Daily Ledger-to-Chain Reconciliation | `ReconcileWorker` compares Stellar custody balances against ledger liabilities and writes results to `reconciliation_runs`. Base and Bitcoin reconciliation are not yet implemented. | [`backend/crates/chain/src/workers/reconcile.rs`](backend/crates/chain/src/workers/reconcile.rs), [`backend/migrations/0016_reconciliation_runs.sql`](backend/migrations/0016_reconciliation_runs.sql) |
| [ ] | `OPS-03` | Cold Storage Threshold Sweeper | No automated alert or sweep when hot wallet balances exceed operational thresholds. | — |
| [ ] | `OPS-04` | Drips Stellar Wave Submission | Issue tracking and application to the Drips Stellar Wave program are not yet complete. | — |

---

### Epic 11: Deposit Safety & Transfer Receipts
*Features present in the code but not covered by Epics 1–10.*

| Status | ID | Feature / Component | Description & Acceptance Criteria | Implementing file |
| :---: | :---: | :--- | :--- | :--- |
| [x] | `SAF-01` | Deposit Quarantine | Incoming Stellar transfers that fail validation (unauthorised asset issuer, unsupported asset, malformed payload) are written to `quarantined_transfers` for manual review rather than credited or silently dropped. | [`backend/migrations/0005_quarantined_transfers.sql`](backend/migrations/0005_quarantined_transfers.sql), [`backend/crates/chain/src/stellar/mod.rs`](backend/crates/chain/src/stellar/mod.rs) |
| [x] | `SAF-02` | Uncredited Deposit DLQ | Deposits that the `DepositCreditor` cannot apply to the ledger (unknown recipient, database constraint) are routed to a dead-letter queue in `uncredited_deposits` for investigation and reprocessing. | [`backend/crates/chain/src/dlq.rs`](backend/crates/chain/src/dlq.rs), [`backend/migrations/0010_uncredited_deposits.sql`](backend/migrations/0010_uncredited_deposits.sql) |
| [x] | `SAF-03` | Transfer Receipts | A successful `POST /v1/transfers` returns a typed `TransferReceipt` with transaction ID, amount, asset, counterparty tag and timestamp. The receipt is also used to settle any linked payment request. | [`backend/crates/api/src/routes/transfers.rs`](backend/crates/api/src/routes/transfers.rs) |

---

## 3. Implementation Phases & Recommended Execution Order

```mermaid
flowchart TD
    P1["Phase 1: Foundation & Ledger Storage ✅<br/>(DB-01..05, API-01..09, CHN-01..06)"]
    P2["Phase 2: Outflow Completion<br/>(OUT-03, OUT-04 wire-up, CHN-07 send route, CHN-08 KMS)"]
    P3["Phase 3: Token Conversion & Activity Feed<br/>(CNV-02 live prices, CNV-03, CNV-05, CNV-06)"]
    P4["Phase 4: Naira Ramps & KYC<br/>(RMP-02..06, RMP-08, KYC-02 real provider, KYC-04, KYC-05, FED-05)"]
    P5["Phase 5: Scan & Payment UX<br/>(SCN-04, SCN-05)"]
    P6["Phase 6: Hardening & Reconciliation<br/>(OPS-02 Base+Bitcoin, OPS-03, OPS-04)"]

    P1 --> P2
    P2 --> P3
    P3 --> P4
    P4 --> P5
    P5 --> P6
```

### Phase 1: Foundation & Ledger Storage ✅ (Complete)
All database migrations through `0017` are applied. The ledger store, authentication, balances, transfers, payment requests, deposit addresses, and transaction history endpoints are live. Stellar deposit ingestion, the deposit creditor, the Base EVM watcher, and the Bitcoin UTXO watcher are implemented. Stellar withdrawals broadcast and settle end to end.

### Phase 2: Outflow Completion (Current Focus)
1. Implement `BaseWithdrawalSender` and wire `BitcoinWithdrawalSender` to the `WithdrawalSender` trait in the withdrawal worker (`OUT-03`, `OUT-04`).
2. Add a `POST /internal/send` route to the chain service so the API can request on-chain sends without holding keys (`CHN-07`).
3. Implement a production KMS/HSM adapter to replace `LocalTestnetSigner` before mainnet launch (`CHN-08`).

### Phase 3: Token Conversion & Activity Feed
1. Replace `FakePriceSource` with a live rate feed (DEX API or CEX aggregator) for the convert quote endpoint (`CNV-02`).
2. Implement same-chain swap execution via a DEX aggregator (`CNV-03`).
3. Wire the `/convert` frontend to the live quote and execution endpoints (`CNV-06`).

### Phase 4: Naira Ramps & KYC Integration
1. Choose a Naira partner (cNGN on Base or NGNC on Stellar; see `PLAN.md` section 4) and implement the partner adapter trait (`RMP-02`).
2. Add live FX quoting and sell/off-ramp order endpoints (`RMP-03`–`RMP-06`).
3. Wire `/buy` and `/sell` screens and add bank account management UI (`RMP-08`, `FED-05`).
4. Connect a real KYC provider and implement sanctions screening (`KYC-02`, `KYC-04`, `KYC-05`).

### Phase 5: Scan & Payment UX
1. Add EngiPay-to-EngiPay address detection in the scanner to route to internal transfers (`SCN-04`).
2. Add the payment source selector on `/send` (`SCN-05`).

### Phase 6: Hardening & Reconciliation
1. Extend `ReconcileWorker` to cover Base and Bitcoin custody accounts (`OPS-02`).
2. Build cold storage sweep alerting (`OPS-03`).
3. Apply EngiPay to the Drips Stellar Wave (`OPS-04`).
