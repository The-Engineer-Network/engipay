# Threat model: custody, deposits, and withdrawals

Status: draft (living document). Covers the money-moving and key-bearing paths in this repository as of 2026-12-21 (commit `6c3bd1b4`).

Method: STRIDE-style analysis per trust boundary. For each threat we name the control in code (or mark it **MISSING** / **PARTIAL**) and record a follow-up where work remains. This is not a claim that risks are fully mitigated.

## Scope and trust boundaries

**In scope (custody / money-moving):**

| Path | Entry point (code) | Notes |
|---|---|---|
| Wallet sign-in (EVM + Stellar) | [`backend/crates/api/src/routes/auth.rs`](../../backend/crates/api/src/routes/auth.rs), [`auth/nonce.rs`](../../backend/crates/api/src/routes/auth/nonce.rs), [`auth/siwe.rs`](../../backend/crates/api/src/routes/auth/siwe.rs), [`auth/stellar.rs`](../../backend/crates/api/src/routes/auth/stellar.rs), [`auth/jwt.rs`](../../backend/crates/api/src/auth/jwt.rs) | Issues bearer JWT used by all protected money routes. |
| Deposit address provisioning | `POST/GET /v1/deposit-address` ([`routes/deposits.rs`](../../backend/crates/api/src/routes/deposits.rs)) | Returns a custodial deposit address per user/chain; persists in `deposit_addresses`. |
| On-chain deposit detection & crediting | [`chain/src/watch.rs`](../../backend/crates/chain/src/watch.rs), [`chain/src/deposit_creditor.rs`](../../backend/crates/chain/src/deposit_creditor.rs), chain-specific watchers and deposit services | Chain service observes chain events and credits the ledger. |
| Withdrawal request & execution | `POST/GET /v1/withdrawals` ([`routes/withdrawals.rs`](../../backend/crates/api/src/routes/withdrawals.rs)), withdrawal services, [`chain/src/workers/withdrawal.rs`](../../backend/crates/chain/src/workers/withdrawal.rs), internal [`routes/create_wallet.rs`](../../backend/crates/chain/src/routes/create_wallet.rs) | Places a hold, screens destination, then the chain worker signs/broadcasts. |
| Quote/settle (fee hold) | `POST /v1/quotes` ([`routes/quotes.rs`](../../backend/crates/api/src/routes/quotes.rs)), `POST /v1/settles` ([`routes/settles.rs`](../../backend/crates/api/src/routes/settles.rs)) | Locks a fee schedule version; settles a hold idempotently. |
| Naira on/off-ramp (anchor) | [`routes/naira.rs`](../../backend/crates/api/src/routes/naira.rs), SEP-10/SEP-24 calls to anchor | Starts interactive SEP-24 deposit/withdrawal; tracks and credits/debits. |
| Operator / internal commands | [`chain/src/routes/mod.rs`](../../backend/crates/chain/src/routes/mod.rs), internal chain routes, [`chain/src/dlq_commands.rs`](../../backend/crates/chain/src/dlq_commands.rs) | Internal HTTP (`/internal/*`) and DLQ operator actions. |
| Webhooks / external callbacks | [`routes/naira.rs`](../../backend/crates/api/src/routes/naira.rs) (SEP-24 polling model today) | No generic inbound webhook receiver in the API today (see gaps). |
| Keys & secrets | [`backend/crates/api/src/config.rs`](../../backend/crates/api/src/config.rs), [`backend/crates/chain/src/lib.rs`](../../backend/crates/chain/src/lib.rs), [`auth/jwt.rs`](../../backend/crates/api/src/auth/jwt.rs) | JWT secret, Stellar server secret, custody/signer keys, DB credentials. |

**Out of scope:** UI-only bugs, pure availability DoS below app layer, third-party wallet/anchor compromises except how we bound their impact, and issues already tracked elsewhere (see follow-ups).

**Assets:** customer balances (ledger), custodial on-chain funds, signing keys, JWT secrets, KYC/PII, idempotency/nonce state, audit/receipt integrity.

**Trust boundaries:** (1) browser/wallet <-> public API (`/v1`); (2) public API <-> Postgres; (3) public API <-> chain service internal API (`/internal/*`, private network); (4) chain service <-> blockchains / Horizon / RPC; (5) API <-> external anchor (SEP-24/NGN) & bank-name/KYC providers; (6) operators <-> DLQ/commands.

## System facts that drive the model

- **Auth:** EVM sign-in verifies an EIP-191 personal-sign signature over a server-issued, single-use nonce (`routes/auth/nonce.rs`: 5-minute TTL, `auth_nonces` row consumed atomically in a DB tx; `routes/auth/siwe.rs`: recovers address via k256/secp256k1, constant address normalisation, nonce consumed before user upsert). Stellar sign-in uses SEP-10 challenge/verify (`routes/auth/stellar.rs` + `auth/stellar.rs`): validates `seq==0`, time bounds, server signature and client signature over the tx hash, then issues JWT. Sessions are HS256 JWTs (`auth/jwt.rs`: fixed algorithm, `exp` required, `leeway=0`, per-token `jti`); logout records `jti` in a revocation list (`routes/auth.rs`).
- **AuthZ:** Protected handlers extract `AuthUser` (bearer) and derive `user_id` from verified claims (`routes/auth/user.rs`); money routes bind operations to the authenticated user (e.g. withdrawals read the caller's id, not a body-supplied user; settles verify the quote belongs to the caller).
- **Deposit addressing:** Stellar gets a per-user muxed (`M...`) address derived from the shared custody account (muxed id derived from user UUID, stored); Base/Bitcoin currently return a shared custody address per chain with a stored `derivation_index` (`routes/deposits.rs`, notes the per-user-derivation limitation — see `docs/issue-notes/372-deposit-attribution.md`). Provisioning is idempotent (`ON CONFLICT DO NOTHING` / re-read).
- **Deposit crediting:** chain watcher resolves address -> user, credits via the ledger store with the on-chain reference as the idempotency key, and routes unknown/uncreditable items to a DLQ instead of crashing (`chain/deposit_creditor.rs`, `chain/dlq.rs`, `uncredited_deposits` table). Watcher overlap/replay is expected; the ledger idempotency key is the defense.
- **Withdrawals:** request body is `deny_unknown_fields` and binds to the authenticated user (no client-supplied user id). The service places a hold, screens the destination against a block list before locking funds, applies cooling-off / review rules, and issues a signed receipt; the chain worker performs the on-chain send and the ledger settles/releases based on outcome (`routes/withdrawals.rs`, `services/{destination_screen,cooling_off,withdrawal_review,receipts}.rs`, `chain/workers/withdrawal.rs`).
- **Quotes/settles:** quote stores `fee_minor` and `schedule_version`; settle verifies ownership, expiry, and schedule-version consistency, and is idempotent on `hold_reference` (`routes/settles.rs`).
- **Naira / SEP-24:** server builds the interactive URL and tracks by internal + anchor transaction id; completion credit/debit is driven by anchor transaction status (`routes/naira.rs`). (No inbound webhook handler; relies on status polling/flow the code defines.)
- **Keys/custody:** signing keys are held by the chain service process, not the API (`docs/issue-notes/372-deposit-attribution.md` states "The chain service is the only process that ever holds signing keys. The API service holds none."). JWT and Stellar server secrets come from config/env. Internal `/internal/*` routes are mounted separately for the API->chain private hop (`chain/routes/mod.rs`).
- **Transport/abuse controls:** rate limiting and idempotency middleware exist (`middleware/{rate_limit,idempotency}.rs`), CORS is configured in `lib.rs`, request logging/redaction middleware exists.

## Threats by path (STRIDE)

Legend: **Control** = present in code. **PARTIAL** = exists but incomplete / relies on deployment. **MISSING** = no control found.

### 1) Sign-in & session issuance (EVM / Stellar) — boundary 1

| Threat | STRIDE | Control in code | Status / follow-up |
|---|---|---|---|
| Replay a signed login message/tx to mint a session | S/R | EVM: server-issued nonce stored in DB with 5-min expiry, single-use atomic consume (`routes/auth/nonce.rs`, `routes/auth/siwe.rs` `UPDATE ... WHERE consumed_at IS NULL AND expires_at > now()` in a tx). Stellar: SEP-10 challenge requires `seq==0` and enforced time bounds; server + client signatures both verified over tx hash (`auth/stellar.rs`, `routes/auth/stellar.rs`). | Control. Residual: nonce entropy/uniqueness relies on UUIDv4 + DB uniqueness (confirm constraint). |
| Signature forgery / wrong-account login | S | EVM: EIP-191 digest + secp256k1 recover, address compared to claimed address (`siwe.rs::recover_address/eip191_digest`). Stellar: ed25519 signature verification for server and client keys; source account must match claim (`stellar.rs`). | Control. |
| JWT forgery or algorithm confusion | S/E | HS256 fixed (`Algorithm::HS256`), required `exp/sub`, `leeway=0` (`auth/jwt.rs`). Secret from config. | Control, but secret strength/rotation is operational (**PARTIAL**). Follow-up: document/rotate JWT secret; add rotation/kid if needed. |
| Stolen bearer token reuse after logout | S/R | Per-token `jti` stored; logout inserts jti into revocation list; authenticated paths must reject revoked jti (`routes/auth.rs`, `auth/jwt.rs` adds `jti`). | **PARTIAL** — verify revocation is checked on every authenticated request path (audit `AuthUser`/middleware); ensure revocation store is durable and bounded. Follow-up: confirm revocation enforcement coverage + TTL/cleanup. |
| Account takeover via wallet-address rebinding / collision | S/T | User looked up/created by `wallet_address` (SIWE) / wallet address (Stellar); profile created on first login. | **PARTIAL** — review uniqueness constraints and case/format canonicalisation across chains. Follow-up: enforce canonical unique index on wallet_address per chain. |
| Nonce exhaustion / DB abuse | D | Nonces expire (5 min) and are single-use. | **PARTIAL** — no explicit nonce garbage-collection/quotas noted here. Follow-up: add nonce cleanup job / rate-limit issuance. |

### 2) Deposit address provisioning — boundaries 1,2,3

| Threat | STRIDE | Control in code | Status / follow-up |
|---|---|---|---|
| Attacker reads another user's deposit address / enumerates | I | Handler takes `AuthUser` and provisions/returns address for that user only (`routes/deposits.rs`). | Control. |
| Deposit mis-attribution (funds credited to wrong user) | T | Stellar: per-user muxed M-address (muxed id from user UUID) stored in `deposit_addresses` (`deposits.rs`, `chain/stellar/account_resolver.rs`). Base/Bitcoin: **shared custody address** for all users today (`deposits.rs`, `docs/issue-notes/372-deposit-attribution.md`). | **GAP (known, high):** shared Base/Bitcoin address means on-chain deposits cannot be attributed to a user by destination alone. Follow-up: per-user address derivation / attribution scheme for Base & Bitcoin (tracked context in `docs/issue-notes/372-deposit-attribution.md`; open/confirm product issue). |
| Address provisioning race creates duplicates | T | Idempotent insert (`ON CONFLICT DO NOTHING`) then re-read (`deposits.rs::upsert_deposit_address`). | Control. |
| Custody address / secret leakage via config/logs | I | API does not hold signing keys; custody addresses come from config. | **PARTIAL** — depends on secret handling/log redaction. Follow-up: secrets scanning/log-redaction audit. |

### 3) Deposit detection & crediting — boundaries 3,4,2

| Threat | STRIDE | Control in code | Status / follow-up |
|---|---|---|---|
| Double-credit from watcher overlap / retry / restart | T/E | On-chain reference used as ledger idempotency key; creditor treats replay as success (`chain/deposit_creditor.rs`). Watcher replays/overlaps by design. | Control (core invariant). Needs integration tests across restart (present in codebase tests patterns). |
| Crediting to unknown recipient (custody addr / unknown muxed) | T | Routed to DLQ as `UnknownRecipient`, not credited, watcher continues (`deposit_creditor.rs`, `dlq.rs`). | Control; operational follow-up: DLQ runbook/alerting. |
| Spoofed deposit event (not on-chain) | S | Chain service derives observations from chain/Horizon/RPC sources, not from public API input (`chain/watch.rs`, `stellar/*`). | Control provided the chain data source is authentic (TLS/RPC integrity) — **PARTIAL** (deployment). |
| DLQ payload tamper / loss | T/R | DLQ stored in DB (`uncredited_deposits`) with reason + raw JSON payload (`dlq.rs`). | **PARTIAL** — access control around DLQ ops is an operator concern. Follow-up: operator auth/audit for DLQ commands. |
| Ledger/DB failure causes silent drop or double-apply | D/T | Failures pushed to DLQ / errors surfaced; idempotency key prevents double-apply on retry. | **PARTIAL** — confirm all credit paths go through idempotent store. |

### 4) Withdrawals — boundaries 1,2,3,4

| Threat | STRIDE | Control in code | Status / follow-up |
|---|---|---|---|
| Withdraw someone else's funds / IDOR | E | Handler uses `AuthUser` -> `user_id`; body is `deny_unknown_fields` and carries no user id (`routes/withdrawals.rs`). | Control. (Note: older code shows an in-progress auth refactor — confirm single canonical `AuthUser` import.) |
| Withdraw to sanctioned/blocked destination | T | `DestinationScreen` checked before hold; static block list denies (`services/destination_screen.rs`, wired in state). | **PARTIAL** — static placeholder list, not a live sanctions/oracle feed. Follow-up: integrate real screening provider + update process. |
| Double-spend / double-withdraw on retry | T | Idempotency middleware exists (`middleware/idempotency.rs`); withdrawal/hold uses DB constraints and worker state machine (`workers/withdrawal.rs`). | **PARTIAL** — verify idempotency key is required/enforced for POST /v1/withdrawals end-to-end and worker is exactly-once for broadcast+settle. Follow-up: confirm idempotency coverage on withdrawal create. |
| Fee/amount tampering (client lies about fee/amount) | T | Amount/fee are validated (`amount > 0`, fee >= 0, fee < amount, overflow-checked total); asset/chain parsed strictly (`withdrawals.rs`). | **PARTIAL** — server must authoritatively price/limit fees; confirm `estimated_network_fee` cannot underpay real network fee causing stuck tx or loss. Follow-up: server-side fee bound/quote for withdrawals. |
| Race: concurrent withdrawals overdraw balance | T | Hold/ledger reservation in DB (ledger service) before broadcast. | **PARTIAL** — relies on ledger transaction isolation/row locks; confirm with tests. |
| Cooling-off / review bypass | E/T | `services/cooling_off.rs`, `services/withdrawal_review.rs` invoked in flow. | **PARTIAL** — policy completeness depends on config; review coverage. |
| Receipt forgery / non-repudiation gap | R | Signed receipts (`services/receipts.rs`, `ReceiptSigner`). | **PARTIAL** — key management/verification documented? Follow-up: document receipt verification/key rotation. |
| Unauthorized on-chain send (key misuse) | S/E | Chain service is the only signer; API cannot sign (`chain` holds keys; API calls internal routes). | **PARTIAL** — depends on `/internal/*` not being public and on signer key isolation (see Keys). |

### 5) Quotes & settles (fee holds) — boundaries 1,2

| Threat | STRIDE | Control in code | Status / follow-up |
|---|---|---|---|
| Settle someone else's quote / replay | E/R | `AuthUser` required; settle verifies quote belongs to caller and is not expired; idempotent on `hold_reference` (`routes/settles.rs`). | Control. |
| Fee schedule swap after quote (user charged different fee) | T | Quote stores `fee_minor` + `schedule_version`; settle re-checks version/schedule exists; uses stored fee (`settles.rs`). | Control (append-only schedule assumption stated). |
| Quote/settle abuse (resource exhaustion) | D | Rate limiting middleware exists globally (`middleware/rate_limit.rs`). | **PARTIAL** — per-route limits/policies need confirmation. |

### 6) Naira on/off-ramp (SEP-24 / anchor) — boundaries 1,2,5

| Threat | STRIDE | Control in code | Status / follow-up |
|---|---|---|---|
| Spoofed anchor callback / status to credit funds | S/T | Current flow builds interactive URL and polls/tracks anchor transaction status (`routes/naira.rs`); no generic inbound webhook endpoint exposed. | **PARTIAL** — if/when webhooks are added they MUST verify anchor signatures/HMAC and bind to known tx ids. Follow-up: define webhook authenticity before adding callbacks. |
| Amount/currency mismatch credited | T | Amounts parsed/validated; credit path should use confirmed anchor amount/asset. | **PARTIAL** — requires code-level audit of credit path vs. anchor-confirmed fields; add invariant test. |
| Replay of completion -> double credit/debit | R/T | Transactions tracked by internal/sep24 ids in DB. | **PARTIAL** — confirm idempotency key on credit/debit. Follow-up: explicit idempotency on anchor completion. |
| PII / bank detail leakage | I | Bank account data handled server-side. | **PARTIAL** — log redaction/encryption-at-rest review needed. |

### 7) Operator / internal commands & DLQ — boundaries 3,6

| Threat | STRIDE | Control in code | Status / follow-up |
|---|---|---|---|
| Public access to `/internal/*` (fee oracle, create-wallet, tx status, balances) | E/S | Mounted as a separate internal router (`chain/routes/mod.rs`) intended for private network only. | **PARTIAL** — no in-code authn on internal routes shown; security relies on network isolation. Follow-up: add service-to-service auth (mTLS/shared token) + network policy. |
| Unauthorized DLQ replay/resolve causing wrong credit | E/T | DLQ commands exist (`chain/dlq_commands.rs`); DLQ records reason+payload. | **PARTIAL** — operator access control/audit logging required. Follow-up: authenticated, audited operator interface. |
| Operator key misuse | S/R | N/A in code beyond key isolation. | **MISSING** (process control). Follow-up: runbook, least-privilege, MFA, audit trail. |

### 8) Keys & secrets — all boundaries

| Threat | STRIDE | Control in code | Status / follow-up |
|---|---|---|---|
| Chain signing key compromise | S/E | Keys live in chain service only; API has no signing keys (architecture noted in `docs/issue-notes/372-deposit-attribution.md`; `chain` config). | **PARTIAL** — protect env/secret storage, restrict who can deploy/exec into chain service. Follow-up: secret manager + rotation + access audit. |
| JWT secret leak / weak secret | S | HS256 secret from config (`auth/jwt.rs`, `config.rs`). | **PARTIAL** — strength/rotation not enforced in code. Follow-up: minimum entropy check + rotation procedure. |
| Stellar server secret leak (SEP-10) | S | Loaded from config (`routes/auth/stellar.rs` requires it). | **PARTIAL** — same secret-handling follow-up. |
| Secrets in logs/errors | I | Logging middleware exists; errors mapped to `ApiError`. | **PARTIAL** — needs redaction audit. Follow-up: verify no secrets/PII in logs. |

## Follow-up issues

The following existing issues track related work:

- [#873 — List and revoke signed-in sessions](https://github.com/The-Engineer-Network/engipay/issues/873) covers user session revocation. Confirm revocation checks across every authenticated route and define retention/cleanup for revoked `jti` values and expired nonces.
- [#372 — Decide how Base and Bitcoin deposits are attributed](https://github.com/The-Engineer-Network/engipay/issues/372) records the design decision; [#522 — Per-user Base deposit addresses with CREATE2 forwarders](https://github.com/The-Engineer-Network/engipay/issues/522) is closed as not planned. Per-user Base and Bitcoin deposit attribution remains unresolved in code; see [`372-deposit-attribution.md`](../issue-notes/372-deposit-attribution.md).

The following gaps still need separate tracker issues:

- Authenticate chain-service `/internal/*` routes ([`chain/src/routes/mod.rs`](../../backend/crates/chain/src/routes/mod.rs)).
- Bind withdrawal fees to server-side quotes and verify create/broadcast/settle idempotency ([`routes/withdrawals.rs`](../../backend/crates/api/src/routes/withdrawals.rs), [`chain/src/workers/withdrawal.rs`](../../backend/crates/chain/src/workers/withdrawal.rs)).
- Replace placeholder destination screening ([`services/destination_screen.rs`](../../backend/crates/api/src/services/destination_screen.rs)).
- Make SEP-24 completion crediting idempotent and authenticate any future callbacks ([`routes/naira.rs`](../../backend/crates/api/src/routes/naira.rs)).
- Authenticate and audit DLQ/operator actions ([`chain/src/dlq_commands.rs`](../../backend/crates/chain/src/dlq_commands.rs)).
- Harden secret storage, rotation, entropy, and log redaction ([`backend/crates/api/src/config.rs`](../../backend/crates/api/src/config.rs), [`backend/crates/chain/src/lib.rs`](../../backend/crates/chain/src/lib.rs), [`auth/jwt.rs`](../../backend/crates/api/src/auth/jwt.rs)).

Issue creation was attempted, but the repository did not grant this account `CreateIssue` permission. A maintainer needs to file and link these follow-ups before they can be considered tracked.

## How to keep this current

- Update this document in any PR that changes a money-moving path, auth, key handling, or an `/internal/*` route.
- When a follow-up is fixed, link the PR and flip its status here.
- Revisit the threat model before mainnet / real-customer-funds launch (per `SECURITY.md` supported-versions note).
