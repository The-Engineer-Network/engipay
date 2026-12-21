# Runbook: Hot Wallet Running Low

The EngiPay chain service holds a signing key for the custody account (Stellar) and the Bitcoin hot wallet. When the balance on these accounts falls too low to cover outbound transactions, withdrawals will fail with insufficient-fund errors. This runbook explains how to detect, diagnose, and top up each chain's hot wallet.

---

## Symptoms

- Withdrawal rows stuck in `pending_broadcast` with `failure_reason` containing `InsufficientFunds`.
- Stellar withdrawals failing because the custody account does not have enough XLM to maintain its minimum reserve.
- Bitcoin withdrawals failing with `BitcoinSenderError::InsufficientFunds` in `engipay-chain` logs.
- Reconciliation showing a custody balance that is approaching the ledger liability (discrepancy close to zero or negative).

---

## Stellar

### Minimum reserve requirement

Stellar accounts must maintain a minimum XLM balance called the base reserve. The formula is:

```
minimum_balance = (2 + number_of_entries) × base_reserve
```

The base reserve is 0.5 XLM as of 2026. The custody account has at least: the account itself (2 base reserves = 1 XLM), plus one entry per active trustline (e.g. USDC). With one USDC trustline, the minimum is 1.5 XLM. The account also needs XLM to pay transaction fees (~0.00001 XLM per operation).

### Step 1: Check the current balance

```bash
curl -s "https://horizon.stellar.org/accounts/$STELLAR_CUSTODY_ACCOUNT" \
  | jq '{xlm: (.balances[] | select(.asset_type == "native") | .balance),
         usdc: (.balances[] | select(.asset_code == "USDC") | .balance)}'
```

Compare against the ledger liability:
```sql
SELECT asset,
       SUM(amount) FILTER (WHERE bucket = 'available') AS available_liability,
       SUM(amount) FILTER (WHERE bucket = 'held')      AS held_liability,
       SUM(amount)                                      AS total_liability
FROM   ledger_postings
WHERE  owner_kind = 'user'
  AND  asset IN ('XLM', 'USDC')
GROUP  BY asset;
```

The on-chain balance should exceed the total liability by enough to cover:
- Stellar minimum reserve (~1.5 XLM)
- Pending outbound fees (a few hundred stroops per withdrawal)
- A float of at least 1–5 XLM as a buffer

### Step 2: Send XLM to the custody account

Top up from cold storage or treasury. Use whatever signing mechanism your production setup uses (KMS, hardware wallet, Fireblocks). The custody account's address is `STELLAR_CUSTODY_ACCOUNT`.

For **testnet** only, you can use the testnet faucet:
```bash
curl "https://friendbot.stellar.org?addr=$STELLAR_CUSTODY_ACCOUNT"
```

Do not use the testnet faucet or `STELLAR_TESTNET_SECRET` on mainnet — that environment variable is refused on mainnet by the application.

### Step 3: Confirm the top-up landed

```bash
curl -s "https://horizon.stellar.org/accounts/$STELLAR_CUSTODY_ACCOUNT" \
  | jq '.balances[] | select(.asset_type == "native") | .balance'
```

The balance should reflect the top-up. Stellar finality is typically within 5 seconds.

### Step 4: Unblock stuck withdrawals

Withdrawals that failed with a Stellar insufficient-funds error land in `pending_manual_review` or stay in `pending_broadcast` depending on where in the flow the error occurred.

```sql
-- Find Stellar withdrawals that failed due to insufficient funds
SELECT id, status, failure_reason, amount::text, estimated_network_fee::text, created_at
FROM   withdrawals
WHERE  chain = 'stellar'
  AND  status IN ('pending_broadcast', 'pending_manual_review', 'failed')
  AND  (failure_reason ILIKE '%insufficient%' OR failure_reason ILIKE '%reserve%')
ORDER  BY created_at ASC;
```

For rows in `failed` that should actually succeed now that funds are available, the simplest path is to have the user re-submit the withdrawal (the API creates a fresh row). Alternatively, if the user cannot retry, manually reset eligible `failed` rows to `pending_broadcast`:

```sql
-- Only do this if the original transaction is confirmed NOT on-chain.
UPDATE withdrawals
SET    status         = 'pending_broadcast',
       failure_reason = NULL,
       updated_at     = now()
WHERE  id = '<WITHDRAWAL_ID>'
  AND  status = 'failed'
  AND  tx_hash IS NULL;  -- No hash means nothing was broadcast
```

---

## Bitcoin

### Step 1: Check the UTXO set

The Bitcoin withdrawal sender (`BitcoinWithdrawalSender`) selects UTXOs using largest-first. If the total UTXO value is below the requested amount plus the estimated fee, it returns `BitcoinSenderError::InsufficientFunds`.

Query your Esplora instance or block explorer for the hot wallet address (`BITCOIN_CUSTODY_ADDRESS`):

```bash
# mempool.space API
curl -s "https://mempool.space/api/address/$BITCOIN_CUSTODY_ADDRESS/utxo" \
  | jq '[.[] | .value] | add'
# Returns total satoshis across all UTXOs
```

Compare against pending withdrawal amounts:
```sql
SELECT SUM(amount + estimated_network_fee)::text AS total_pending_sats
FROM   withdrawals
WHERE  chain  = 'bitcoin'
  AND  status IN ('pending_broadcast', 'broadcasting', 'cooling_off');
```

### Step 2: Check UTXO fragmentation

Many small UTXOs increase transaction size and fees. If the wallet has hundreds of small UTXOs but no single large one, coin selection may fail even when the aggregate balance is sufficient.

```bash
curl -s "https://mempool.space/api/address/$BITCOIN_CUSTODY_ADDRESS/utxo" \
  | jq 'sort_by(-.value) | .[:10] | .[] | {txid, vout, value}'
```

Look at the largest UTXOs. If none is large enough to cover a typical withdrawal (e.g. 100,000 sats + 452 sats fee for a standard 2-input transaction), consolidation is needed.

### Step 3: Top up the hot wallet

Send BTC from cold storage to `BITCOIN_CUSTODY_ADDRESS`. Use at least one UTXO large enough to cover the largest pending withdrawal plus the estimated fee (default: 2 sat/byte × 226 bytes = 452 sats for a 1-in-2-out transaction).

After the top-up transaction has at least 1 confirmation:
```bash
curl -s "https://mempool.space/api/tx/<TXID>/status"
# "confirmed": true means it has at least 1 confirmation
```

### Step 4: Adjust the fee rate (if needed)

The default fee rate is 2 sat/byte (testnet-appropriate). For mainnet, query the current recommended fee rate:

```bash
curl -s "https://mempool.space/api/v1/fees/recommended"
```

Update the `SenderConfig` via the `fee_rate_sats_per_byte` parameter at startup, or restart the chain service with an updated environment variable if one is exposed. Then retry the stuck withdrawals.

### Step 5: Retry stuck Bitcoin withdrawals

```sql
-- Bitcoin withdrawals that need retrying
SELECT id, status, failure_reason, amount::text, estimated_network_fee::text
FROM   withdrawals
WHERE  chain  = 'bitcoin'
  AND  status IN ('pending_broadcast', 'failed')
ORDER  BY created_at ASC;
```

For rows in `failed` with no `tx_hash`, reset to `pending_broadcast`:
```sql
UPDATE withdrawals
SET    status         = 'pending_broadcast',
       failure_reason = NULL,
       updated_at     = now()
WHERE  id = '<WITHDRAWAL_ID>'
  AND  chain  = 'bitcoin'
  AND  status = 'failed'
  AND  tx_hash IS NULL;
```

---

## Alerting

The reconciliation worker (`ReconcileWorker`) logs at `error` level when `discrepancy < 0`:

```
alert = "custody_reconciliation_shortfall"
```

Configure your log aggregator (Datadog, Loki, CloudWatch) to page on this field. Set up a separate alert on `custody_balance` values below a minimum threshold (e.g. 2 XLM for Stellar) so you are warned before withdrawals start failing.

A proactive approach is to monitor the `reconciliation_runs` table from your infrastructure health check:

```sql
-- Latest custody balance per asset, compared against a floor
SELECT asset, custody_balance::text,
       custody_balance < 20000000 AS below_2_xlm_floor  -- 2 XLM in stroops
FROM   reconciliation_runs
WHERE  ran_at = (SELECT MAX(ran_at) FROM reconciliation_runs WHERE asset = rr.asset)
-- Use a lateral or distinct-on query in production for multi-asset joins
```

Adjust the floor to match your expected withdrawal volume and top-up lead time.
