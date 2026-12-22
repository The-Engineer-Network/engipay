# Runbook: Reconciliation Discrepancy

The `ReconcileWorker` runs once every 24 hours (configurable via `RECONCILE_INTERVAL_SECONDS`). It compares EngiPay's ledger liabilities — what the ledger says is owed to users — against the on-chain custody balance for each asset. Any gap is logged, recorded in `reconciliation_runs`, and raised as an operator alert when it exceeds the asset's alert threshold.

A **shortfall** (custody balance below ledger liability) means the chain holds less than it owes users. This is the most serious case and requires immediate action.

A **surplus** (custody balance above ledger liability) usually means unprocessed inbound deposits or a float from collected fees, but a large one may indicate an accounting bug.

A **failed run** (the worker could not read a chain or the ledger) is retried on the next interval; two failures in a row raise an alert too, because a reconciliation that cannot run is itself an incident.

---

## Symptoms

- Log alert with field `alert = "custody_reconciliation_shortfall"` at `error` level.
- Log warning with no alert field: `RECONCILIATION: custody surplus exceeds tolerance`.
- Webhook alert delivered to `RECONCILIATION_WEBHOOK_URL` (Slack/Discord-compatible JSON) with an `alert` field of `custody_reconciliation_discrepancy`, `custody_reconciliation_cleared`, or `reconciliation_run_failed`.
- A user reports a balance that does not match their on-chain activity.

---

## Step 0: Alert thresholds, repeats, and metrics

A discrepancy alerts when its magnitude exceeds the asset's threshold:

```bash
# In the chain service's environment
RECONCILE_ALERT_THRESHOLD=0                       # every drift alerts
RECONCILE_ALERT_THRESHOLD_USDC=1000000            # 1 USDC for USDC only
```

Per-asset variables (`RECONCILE_ALERT_THRESHOLD_<SYMBOL>`) win over the shared one; both default to zero. The same discrepancy value alerts once and stays silent on later runs until the value changes or the drift returns inside the threshold, which sends a single `custody_reconciliation_cleared` alert.

The latest run per chain and asset is exposed on the chain service metrics endpoint:

```bash
curl -s http://127.0.0.1:8081/metrics | grep chain_reconciliation_discrepancy_minor
```

Each row is labelled `chain` and `asset`; the value is `custody_balance - ledger_liability` in the asset's smallest unit, and the reconciliation is asset-level across the networks that asset lives on.

---

## Step 1: Read the most recent reconciliation runs

```sql
SELECT ran_at, asset, ledger_liability::text, custody_balance::text,
       discrepancy::text,
       CASE
         WHEN discrepancy < 0 THEN 'SHORTFALL'
         WHEN discrepancy > 0 THEN 'surplus'
         ELSE 'balanced'
       END AS verdict
FROM   reconciliation_runs
ORDER  BY ran_at DESC
LIMIT  20;
```

The `discrepancy` column is `custody_balance - ledger_liability`. A negative value is a shortfall.

---

## Step 2: Confirm the numbers independently

Do not rely solely on `reconciliation_runs` — confirm both sides fresh.

**Ledger liability (what EngiPay owes users):**
```sql
-- Sum of all user postings, net, per asset and bucket.
SELECT asset, bucket, SUM(amount) AS total
FROM   ledger_postings
WHERE  owner_kind = 'user'
GROUP  BY asset, bucket
ORDER  BY asset, bucket;

-- Available net liability (available - held sums to total user claim)
SELECT asset,
       SUM(amount) FILTER (WHERE bucket = 'available') AS available,
       SUM(amount) FILTER (WHERE bucket = 'held')      AS held,
       SUM(amount)                                      AS total_liability
FROM   ledger_postings
WHERE  owner_kind = 'user'
GROUP  BY asset;
```

**On-chain custody balance (what the chain holds):**

Stellar custody account balances via Horizon:
```bash
# Mainnet
curl -s "https://horizon.stellar.org/accounts/$STELLAR_CUSTODY_ACCOUNT" \
  | jq '.balances[] | {asset: (.asset_type // .asset_code), balance}'

# Testnet
curl -s "https://horizon-testnet.stellar.org/accounts/$STELLAR_CUSTODY_ACCOUNT" \
  | jq '.balances[] | {asset: (.asset_type // .asset_code), balance}'
```

The Horizon balance is in decimal (e.g. `"100.0000000"` for XLM); EngiPay stores in minor units (stroops for XLM: 1 XLM = 10,000,000 stroops). Convert before comparing.

---

## Step 3: Identify the gap

Compute the difference manually:

```
discrepancy = custody_balance_minor - ledger_liability_minor
```

If discrepancy is negative, proceed to **Step 4a (shortfall)**.  
If discrepancy is positive and large, proceed to **Step 4b (surplus)**.

---

## Step 4a: Shortfall — custody holds less than owed

**This is a serious incident. The fund is under-collateralised.**

Possible causes:

1. **Unprocessed outbound withdrawal:** A withdrawal was settled in the ledger but the transaction has not landed on-chain yet (or failed silently).

   ```sql
   -- Withdrawals not yet completed or failed
   SELECT id, chain, asset, amount::text, status, tx_hash, created_at
   FROM   withdrawals
   WHERE  asset IN ('XLM', 'USDC')
     AND  status NOT IN ('completed', 'failed')
   ORDER  BY created_at ASC;
   ```

   For each row in `confirmed` or `pending_manual_review`, follow the [stuck withdrawal runbook](stuck-withdrawal.md) to settle or fail it.

2. **Double-credit:** The same on-chain deposit was credited to the ledger twice.

   ```sql
   -- Duplicate references in ledger_transactions
   SELECT reference, count(*) AS n
   FROM   ledger_transactions
   GROUP  BY reference
   HAVING count(*) > 1;
   ```

   There should never be duplicates (the `UNIQUE` constraint prevents them). If any exist, something bypassed the constraint — escalate immediately and do not attempt to fix without a senior engineer.

3. **Manual ledger manipulation:** An INSERT without a matching debit created a phantom balance.

   ```sql
   -- Verify all deposit transactions balance to zero
   SELECT transaction_id, SUM(amount) AS net
   FROM   ledger_postings
   GROUP  BY transaction_id
   HAVING SUM(amount) <> 0;
   ```

   There should be no rows. Any non-zero result means an unbalanced transaction somehow bypassed the deferred trigger — escalate immediately.

4. **Hot wallet sweep not reflected:** Funds were moved out of the custody account for cold storage without a corresponding ledger entry.

   Check with the team whether a planned sweep occurred. If so, the custody balance drop is expected and the ledger needs a matching `external_outflow` system posting (requires a code change, not a hotfix).

5. **Chain reorganisation (rare on Stellar, more common on Bitcoin):** A confirmed deposit was orphaned.

   Check the asset's block explorer for the deposit transaction. If it no longer exists in the confirmed chain, the deposit credit needs to be reversed (this requires a code change).

**Immediate containment steps:**

- If the shortfall is small and unexplained: increase monitoring frequency (`RECONCILE_INTERVAL_SECONDS=3600`) and alert on duty.
- If the shortfall is large: consider temporarily pausing new withdrawals by stopping the chain service until the cause is found:

  ```bash
  # Docker
  docker compose stop chain
  # Kubernetes
  kubectl scale deploy/engipay-chain --replicas=0
  ```

---

## Step 4b: Surplus — custody holds more than owed

A surplus is usually benign but should be understood.

**Common causes:**

1. **Uncredited deposit in the DLQ:** An inbound deposit landed on-chain but was never credited to a user.

   ```sql
   SELECT count(*) FROM uncredited_deposits WHERE status = 'pending_investigation';
   ```

   Follow the [DLQ replay runbook](dlq-replay.md) to credit the deposit and clear the entry.

2. **Float from collected fees:** Fees settled to the `fees` system account represent profit, not user liability.

   ```sql
   SELECT asset, SUM(amount) AS fees_collected
   FROM   ledger_postings
   WHERE  owner_kind = 'system' AND system_account = 'fees'
   GROUP  BY asset;
   ```

   If the surplus equals or is explained by fees, the discrepancy is expected.

3. **Deposit credited to the wrong user:** Very rare (would require a bug in address resolution). Check whether any user has an unexpected large positive balance.

---

## Step 5: Backfill missed deposits with `STELLAR_START_LEDGER`

If the watcher was down for a period and you need it to re-scan from a known ledger sequence (to pick up deposits it missed), restart the chain service with the override:

```bash
STELLAR_START_LEDGER=<ledger_sequence> docker compose up chain
```

The override wins over the stored cursor in `chain_cursors`. The watcher re-processes from that ledger forward. Because each deposit reference is unique (`UNIQUE` constraint on `ledger_transactions.reference`), replaying an already-credited deposit is safe — the creditor returns `Replayed` and no duplicate credit is issued.

After the backfill completes, remove `STELLAR_START_LEDGER` and restart normally. The cursor in `chain_cursors` will be updated to the latest ledger by the watcher's normal operation.

---

## Step 6: Adjust the surplus tolerance (operational)

If you have a known standing surplus (e.g. from fees) that generates noise, raise the tolerance:

```bash
# In the chain service's environment
RECONCILE_SURPLUS_TOLERANCE=50000000  # 5 XLM in stroops
```

The reconciler warns only when `discrepancy > RECONCILE_SURPLUS_TOLERANCE`. Webhook alerting is governed separately by the alert thresholds in Step 0.

---

## Step 7: Confirm the reconciliation is clean

Restart the chain service or trigger a manual reconciliation run by temporarily setting a short interval:

```bash
RECONCILE_INTERVAL_SECONDS=60 docker compose up chain
```

Then check the most recent run:
```sql
SELECT ran_at, asset, discrepancy::text
FROM   reconciliation_runs
ORDER  BY ran_at DESC
LIMIT  5;
```

A `discrepancy` of 0 or a small positive value within your tolerance confirms the issue is resolved.
