# Runbook: Stuck Withdrawal

A withdrawal is "stuck" when it has been sitting in a non-terminal status for longer than expected and needs operator intervention to either confirm it landed, unblock it, or write it off.

---

## Status Reference

```
pending_broadcast  → broadcasting  → broadcast_accepted  → confirmed  → completed
       │                  │                │
       │                  ▼                ▼
       ├──────────► pending_manual_review ──┘ (also from broadcasting)
       │
       ▼
   cooling_off → pending_broadcast (after 24 h)
       │
       ▼
    failed
```

Terminal statuses: **completed**, **failed**.  
Every other status is transient and should resolve within minutes.

---

## Symptoms

| Status seen in DB | Expected duration | Alert |
|---|---|---|
| `pending_broadcast` | Seconds (the worker polls every 5 s) | — |
| `cooling_off` | Up to 24 h (by design) | — |
| `broadcasting` | Seconds | None, but a row stuck here after a crash means the worker died mid-flight |
| `broadcast_accepted` | Minutes (finality polling) | — |
| `pending_manual_review` | Indefinite — requires human action | Log alert `withdrawal_ambiguous_broadcast` |
| `confirmed` | Seconds (settlement worker) | — |

**Signs you have an incident:**
- A row has been in `broadcasting` for more than 10 minutes.
- Alert `withdrawal_ambiguous_broadcast` fires in your log aggregator.
- A user reports a sent withdrawal that never arrived and is not `completed`.

---

## Step 1: Identify the stuck withdrawal

```sql
-- All non-terminal withdrawals older than 15 minutes
SELECT id, user_id, chain, asset, amount::text, status, tx_hash, failure_reason,
       created_at, updated_at,
       now() - updated_at AS age
FROM   withdrawals
WHERE  status NOT IN ('completed', 'failed')
  AND  updated_at < now() - interval '15 minutes'
ORDER  BY updated_at ASC;
```

Note the `id`, `chain`, `status`, and `tx_hash` (if present).

---

## Step 2a: Row stuck in `broadcasting` (worker crash)

The broadcast worker claimed the row but died before recording the outcome. The transaction may or may not be on-chain.

**Do not simply reset the status to `pending_broadcast`.** If the transaction reached the network, resetting would cause the worker to sign and broadcast again with a new sequence number, paying twice.

### Check the chain

**Stellar:**
```bash
# Replace <TX_HASH> with the tx_hash from the row (if present).
# If tx_hash is NULL, search Horizon by the custody account's recent transactions.
curl "https://horizon.stellar.org/transactions/<TX_HASH>"
# or for testnet:
curl "https://horizon-testnet.stellar.org/transactions/<TX_HASH>"
```

Horizon returns `"successful": true` when the transaction landed, or 404 when it has not.

**Base / EVM:**
```bash
# Check via your Base RPC endpoint
cast tx <TX_HASH> --rpc-url "$BASE_RPC_URL"
```

**Bitcoin:**
```bash
# Query your Esplora instance or mempool.space
curl "https://mempool.space/api/tx/<TX_HASH>"
```

### If the transaction DID land (confirmed on-chain)

Advance the row to `pending_manual_review` with the hash, then let the settlement worker pick it up:

```sql
UPDATE withdrawals
SET    status    = 'pending_manual_review',
       tx_hash   = '<TX_HASH>',
       updated_at = now()
WHERE  id = '<WITHDRAWAL_ID>'
  AND  status = 'broadcasting';
```

Then follow **Step 2b** to confirm and settle it.

### If the transaction did NOT land (not on-chain)

It is safe to reset to `pending_broadcast` for the worker to retry:

```sql
UPDATE withdrawals
SET    status    = 'pending_broadcast',
       updated_at = now()
WHERE  id = '<WITHDRAWAL_ID>'
  AND  status = 'broadcasting';
```

Confirm the worker picks it up within one poll interval (5 s):

```sql
SELECT status, updated_at FROM withdrawals WHERE id = '<WITHDRAWAL_ID>';
```

---

## Step 2b: Row in `pending_manual_review`

The outcome was ambiguous at broadcast time (network timeout, Horizon unreachable). The hold stays in place. You must determine whether the transaction landed.

### Check the chain (same commands as Step 2a)

**Transaction confirmed on-chain:**

```sql
-- Move to confirmed so the settlement worker can close the hold.
UPDATE withdrawals
SET    status           = 'confirmed',
       confirmed_ledger = <LEDGER_SEQUENCE>,   -- from Horizon / block explorer
       updated_at       = now()
WHERE  id = '<WITHDRAWAL_ID>'
  AND  status = 'pending_manual_review';
```

The settlement worker will advance it to `completed` and settle the ledger hold automatically within its next poll.

Confirm:
```sql
SELECT status, confirmed_ledger FROM withdrawals WHERE id = '<WITHDRAWAL_ID>';
-- Should become 'completed' within seconds.
```

**Transaction definitively NOT on-chain (e.g. timed out from mempool, never submitted):**

```sql
-- Mark failed; the hold is released to the user's available balance.
UPDATE withdrawals
SET    status    = 'failed',
       failure_reason = 'manual review: transaction not found on chain',
       updated_at = now()
WHERE  id = '<WITHDRAWAL_ID>'
  AND  status = 'pending_manual_review';
```

The hold release happens in the application via `release_hold`; this SQL only marks the row. If the user's hold is not released automatically within a minute (the settlement worker should detect the `failed` status), run:

```sql
-- Verify the hold is still open before touching it.
SELECT reference, state FROM ledger_holds
WHERE  reference = (SELECT hold_reference FROM withdrawals WHERE id = '<WITHDRAWAL_ID>');
```

If the hold is still `open`, the application failed to release it. See the settlement worker logs for errors, then manually release via the ledger:

```sql
-- Only run this after confirming the transaction is NOT on-chain.
-- Sets hold state to 'released' and credits the user's available bucket.
-- This is a multi-step ledger operation; use the application's release path
-- rather than raw SQL whenever possible.
BEGIN;
  -- Step 1: insert the release transaction
  INSERT INTO ledger_transactions (id, kind, reference, request)
  VALUES (gen_random_uuid(), 'release_hold',
          'manual-release-' || '<WITHDRAWAL_ID>',
          'operator manual release: transaction not found on chain');

  -- Step 2: reverse the postings (held → available)
  -- amount = the held amount from ledger_holds
  -- Adapt user_id and asset from the withdrawal row.
  WITH hold AS (
    SELECT lh.user_id, lh.asset, lh.amount, lt.id AS tx_id
    FROM   ledger_holds lh
    JOIN   ledger_transactions lt
           ON lt.reference = 'manual-release-' || '<WITHDRAWAL_ID>'
    WHERE  lh.reference = (SELECT hold_reference FROM withdrawals WHERE id = '<WITHDRAWAL_ID>')
  )
  INSERT INTO ledger_postings (transaction_id, owner_kind, user_id, asset, bucket, amount)
  SELECT tx_id, 'user', user_id, asset, 'held',      -amount FROM hold
  UNION ALL
  SELECT tx_id, 'user', user_id, asset, 'available', +amount FROM hold;

  -- Step 3: close the hold
  UPDATE ledger_holds
  SET    state = 'released', closed_at = now()
  WHERE  reference = (SELECT hold_reference FROM withdrawals WHERE id = '<WITHDRAWAL_ID>');
COMMIT;
```

---

## Step 2c: Row in `cooling_off` longer than 24 hours

A `cooling_off` row past its `cooling_off_until` timestamp was not requeued automatically, meaning the withdrawal worker (`engipay-chain withdrawals`) may not be running.

Check the worker:
```bash
# If running in Docker
docker compose ps chain

# If running in Kubernetes
kubectl get pods -l app=engipay-chain
```

If the worker is not running, start it. The worker's first poll will requeue all expired rows:

```bash
# In Docker
docker compose up -d chain

# Check it ran
docker compose logs --tail=20 chain
```

If the worker is running but rows are not moving, check for a database connection error in its logs.

---

## Step 3: Confirm the withdrawal is resolved

```sql
SELECT id, status, tx_hash, confirmed_ledger, updated_at
FROM   withdrawals
WHERE  id = '<WITHDRAWAL_ID>';
```

Expected end states:
- `completed` — transaction confirmed on-chain, hold settled, money left EngiPay.
- `failed` — transaction did not land, hold released, funds back in user's available balance.

Verify the user's balance is consistent:
```sql
SELECT bucket, SUM(amount) AS balance
FROM   ledger_postings
WHERE  user_id = (SELECT user_id FROM withdrawals WHERE id = '<WITHDRAWAL_ID>')
  AND  asset   = (SELECT asset   FROM withdrawals WHERE id = '<WITHDRAWAL_ID>')
GROUP  BY bucket;
```

---

## Stellar-specific: Sequence number after a failed broadcast

If the Stellar signing key's sequence number was incremented by the failed transaction, the next broadcast will fail with `tx_bad_seq`. Check the current sequence:

```bash
curl "https://horizon.stellar.org/accounts/<STELLAR_CUSTODY_ACCOUNT>"
# or testnet:
curl "https://horizon-testnet.stellar.org/accounts/<STELLAR_CUSTODY_ACCOUNT>"
```

The `sequence` field in the response is the current account sequence. The worker reads this fresh on each broadcast, so simply retrying (via `pending_broadcast`) will use the correct sequence.

---

## Bitcoin-specific: UTXO set health

A Bitcoin withdrawal stuck in `pending_broadcast` with reason `InsufficientFunds` means the hot wallet's UTXO set cannot cover the amount plus the estimated fee. See the [hot wallet runbook](hot-wallet-low.md) for the top-up procedure.
