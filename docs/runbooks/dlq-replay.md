# Runbook: Replaying the Dead-Letter Queue

Deposits that the chain watcher could not credit land in the `uncredited_deposits` table (the DLQ). Each row starts at `pending_investigation`. This runbook explains how to find them, understand why they failed, reprocess them, and mark them resolved.

---

## Background

The DLQ is written by `push_to_dlq` in `crates/chain/src/dlq.rs` whenever the deposit creditor encounters an error it cannot recover from. The possible reasons are:

| `reason` column value | Cause |
|---|---|
| `unknown_recipient` | The deposit address is not associated with any EngiPay user |
| `database_constraint` | A DB constraint (usually a duplicate reference) prevented the credit |
| `malformed_payload` | The on-chain data could not be parsed |
| `other:<detail>` | Any other error; the `<detail>` explains what went wrong |

---

## Operator commands

All DLQ commands are subcommands of `engipay-chain dlq`.

```
engipay-chain dlq list
engipay-chain dlq reprocess <id>
engipay-chain dlq resolve   <id> "<note>"
```

Run them in the same environment as the chain service, with `DATABASE_URL` set.

**Docker:**
```bash
docker compose run --rm chain dlq list
docker compose run --rm chain dlq reprocess 42
docker compose run --rm chain dlq resolve   42 "user account created; reprocessed"
```

**Kubernetes:**
```bash
kubectl exec -it deploy/engipay-chain -- engipay-chain dlq list
kubectl exec -it deploy/engipay-chain -- engipay-chain dlq reprocess 42
kubectl exec -it deploy/engipay-chain -- engipay-chain dlq resolve   42 "..."
```

---

## Step 1: List pending entries

```bash
engipay-chain dlq list
```

Output looks like:
```
id  created_at           reason              status
---  -------------------  ------------------  -----------------------
42   2026-06-01 09:12:34  unknown_recipient   pending_investigation
43   2026-06-01 09:15:01  database_constraint pending_investigation
```

Alternatively, query the database directly for richer detail:
```sql
SELECT id, created_at, reason, status,
       raw_payload->>'reference'    AS reference,
       raw_payload->>'address'      AS address,
       raw_payload->>'amount_minor' AS amount_minor,
       raw_payload->>'asset'        AS asset
FROM   uncredited_deposits
WHERE  status = 'pending_investigation'
ORDER  BY created_at ASC;
```

---

## Step 2: Diagnose the reason

### `unknown_recipient`

The deposit address in `raw_payload.address` does not match any row in `deposit_addresses`.

```sql
-- Confirm the address is unknown
SELECT * FROM deposit_addresses
WHERE  address = '<address from raw_payload>';

-- If Stellar muxed address, also check by muxed_id
-- The muxed_id is the numeric suffix of a Stellar M... address
SELECT * FROM deposit_addresses
WHERE  muxed_id = <muxed_id integer>;
```

**Common cause:** The deposit arrived before the user's account was fully provisioned (race condition between deposit arrival and address registration), or the sender used an address that belongs to a different platform.

**Resolution options:**

a. If the address now exists (user was provisioned after the deposit arrived):
   ```bash
   # Reprocess — the creditor's idempotency logic will credit it
   engipay-chain dlq reprocess <id>
   ```

b. If the address genuinely does not exist and the sender needs a refund:
   - Issue a refund via the chain's send capability (Stellar: `engipay-chain stellar-send`) and mark resolved:
   ```bash
   engipay-chain dlq resolve <id> "refunded to sender <address>; amount <amount>"
   ```

c. If the deposit is from a known entity and the address can be mapped:
   - Insert the address into `deposit_addresses` manually, then reprocess.

### `database_constraint`

A unique constraint prevented the insert. The most common cause is a duplicate `reference` — meaning the deposit was already credited, possibly by a previous successful run before the DLQ entry was written.

```sql
-- Check if the reference is already in the ledger
SELECT id, kind, reference, created_at
FROM   ledger_transactions
WHERE  reference = (
  SELECT raw_payload->>'reference'
  FROM   uncredited_deposits
  WHERE  id = <dlq_id>
);
```

If the ledger already has the reference, the user was credited. Mark the DLQ entry resolved:
```bash
engipay-chain dlq resolve <id> "already credited; reference found in ledger_transactions"
```

### `malformed_payload`

The `raw_payload` column contains a JSON snapshot of the deposit as received. Inspect it:

```sql
SELECT raw_payload FROM uncredited_deposits WHERE id = <id>;
```

Look for missing or unexpected fields. If the payload is genuinely corrupted (e.g. a testing error), mark it resolved with a note. If it represents real on-chain value, determine the correct amount and address manually, then credit the user via the ledger API or the SQL approach below.

### `other:<detail>`

Read the detail string. Common examples:

- `other:pool connection timeout` — transient; reprocess.
- `other:asset not supported` — the deposit was in an asset EngiPay does not support; check with the sender and arrange a refund.

---

## Step 3: Reprocess

Reprocessing calls the `DepositCreditor` with the original deposit data. The creditor's idempotency key is the `reference` field: if the ledger already has that reference, it returns `Replayed` without creating a duplicate credit.

```bash
engipay-chain dlq reprocess <id>
```

Expected output on success:
```
INFO  uncredited deposit 42 reprocessed and credited
```
or
```
INFO  uncredited deposit 42 was already credited; marking as reprocessed
```

If reprocessing fails again:
```
ERROR reprocessing uncredited deposit 42 failed again with reason "unknown_recipient";
      the deposit remains pending_investigation
```

This means the root cause has not been fixed. Resolve the underlying issue (Step 2) and retry.

---

## Step 4: Mark resolved (when reprocessing is not appropriate)

Use this for entries that cannot or should not be reprocessed (refunded on-chain, unsupported asset, confirmed duplicate):

```bash
engipay-chain dlq resolve <id> "clear description of what was done and why"
```

The note is logged at `INFO` level but not currently stored in the database. Write it in your incident log as well.

---

## Step 5: Confirm the queue is clear

```bash
engipay-chain dlq list
# Should return an empty list when all entries are resolved or reprocessed.
```

Or via SQL:
```sql
SELECT count(*) FROM uncredited_deposits WHERE status = 'pending_investigation';
```

---

## Bulk investigation

When many entries arrive at once (e.g. after a watcher outage), group by reason to triage:

```sql
SELECT reason, count(*) AS n, min(created_at) AS oldest
FROM   uncredited_deposits
WHERE  status = 'pending_investigation'
GROUP  BY reason
ORDER  BY n DESC;
```

For `unknown_recipient` entries where the address is now resolvable, reprocess in bulk by looping:
```bash
# Bash loop — adjust the query to match your filter
for id in $(psql "$DATABASE_URL" -tAc \
  "SELECT id FROM uncredited_deposits WHERE status = 'pending_investigation' AND reason = 'unknown_recipient'"); do
  engipay-chain dlq reprocess "$id"
done
```

---

## Quarantined transfers (related table)

Stellar deposits that were observed but never entered the DLQ — because they were rejected at the validation layer before the creditor ran — land in `quarantined_transfers` instead. These are deposits in an unsupported asset, failed transactions, or malformed Horizon records. They are informational only and do not need reprocessing.

```sql
SELECT id, reason, asset_code, asset_issuer, amount, from_account, created_at
FROM   quarantined_transfers
ORDER  BY created_at DESC
LIMIT  20;
```
