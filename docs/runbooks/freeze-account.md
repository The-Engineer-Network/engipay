# Runbook: Freezing a Compromised Account

Freezing prevents new withdrawals from leaving for a user whose account may have been taken over. EngiPay does not have a single `freeze` toggle yet, so this runbook uses the available mechanisms in combination: blocking the destination screen, holding active withdrawals in `pending_manual_review`, and revoking the user's session tokens.

---

## When to freeze

- A user reports their account is compromised.
- Fraud or compliance team flags the account.
- An anomalous withdrawal pattern is detected (e.g. large withdrawal to a never-seen-before address at an unusual hour).

---

## What "frozen" means in EngiPay

EngiPay enforces account safety through several independent layers:

1. **Cooling-off period:** Every new withdrawal destination is held for 24 hours. A compromised account that sends to a fresh address is automatically slowed down.
2. **High-value review threshold:** Withdrawals above `WITHDRAWAL_REVIEW_THRESHOLD_USDC` (default $10,000 USDC) land in `pending_manual_review` automatically.
3. **Destination block list:** The `StaticBlockList` service (backed by `DESTINATION_BLOCK_LIST` env var or its in-memory equivalent) rejects withdrawals to listed addresses outright.
4. **Session revocation:** Invalidating the user's JWT nonces prevents new API calls from succeeding.

A freeze combines all of these: block the specific destination if known, place any in-flight withdrawals on hold, and revoke sessions.

---

## Step 1: Identify active and pending withdrawals

```sql
SELECT id, amount::text, asset, destination, status, tx_hash, created_at, updated_at
FROM   withdrawals
WHERE  user_id = '<USER_UUID>'
  AND  status NOT IN ('completed', 'failed')
ORDER  BY created_at DESC;
```

If any rows are in `pending_broadcast` or `broadcasting`, act quickly — the broadcast worker polls every 5 seconds.

---

## Step 2: Block any known attacker-controlled destinations

If you know the destination address the attacker intends to use:

Add it to the `DESTINATION_BLOCK_LIST` environment variable on the API service and redeploy, or if the block list is database-backed, insert it directly:

```sql
-- If using a database-backed block list table (check your deployment's schema)
INSERT INTO destination_block_list (address, reason, created_at)
VALUES ('<ATTACKER_ADDRESS>', 'account compromise: <USER_UUID>', now());
```

Verify the block is active by checking a withdrawal creation for that destination returns `400 Bad Request: withdrawal destination is blocked`.

---

## Step 3: Move pending withdrawals to `pending_manual_review`

Any withdrawal in `pending_broadcast` will be broadcast within seconds. Stop it by moving it to `pending_manual_review` before the worker claims it.

```sql
-- Move all pending_broadcast withdrawals to manual review for this user
UPDATE withdrawals
SET    status    = 'pending_manual_review',
       failure_reason = 'account freeze: pending operator review',
       updated_at = now()
WHERE  user_id  = '<USER_UUID>'
  AND  status   = 'pending_broadcast';
```

For rows already in `broadcasting` (the worker claimed them but has not broadcast yet), you need to act within the current poll window. Check immediately:

```sql
SELECT id, status FROM withdrawals
WHERE  user_id = '<USER_UUID>' AND status = 'broadcasting';
```

If any exist: the worker may have already submitted the transaction. Check the chain for the `tx_hash` and follow the [stuck withdrawal runbook](stuck-withdrawal.md) to determine whether the transaction landed.

---

## Step 4: Revoke the user's sessions

JWT nonces are stored in the `auth_nonces` table (migration 0014). Deleting the user's nonces invalidates all active sessions; every subsequent API call returns `401 Unauthorized`.

```sql
-- Revoke all active JWT sessions for the user
DELETE FROM auth_nonces
WHERE  user_id = '<USER_UUID>';
```

Confirm:
```sql
SELECT count(*) FROM auth_nonces WHERE user_id = '<USER_UUID>';
-- Should return 0
```

The user will need to re-authenticate (via wallet signature) to regain access. Only do this after you have communicated with the user or are confident the account is compromised.

---

## Step 5: Monitor for new activity

After freezing, watch for new withdrawals being created:

```sql
-- Poll this in a monitoring loop or set up an alert
SELECT id, amount::text, destination, status, created_at
FROM   withdrawals
WHERE  user_id = '<USER_UUID>'
  AND  created_at > now() - interval '5 minutes'
ORDER  BY created_at DESC;
```

If new withdrawals appear after the session revocation, the attacker may have re-authenticated. Re-apply Step 4.

---

## Step 6: Investigate the compromise

Check the user's recent login nonces for unusual patterns:

```sql
SELECT * FROM auth_nonces WHERE user_id = '<USER_UUID>' ORDER BY created_at DESC LIMIT 20;
```

Check the DLQ for any deposit anomalies:

```sql
SELECT * FROM uncredited_deposits
WHERE  raw_payload->>'address' IN (
  SELECT address FROM deposit_addresses WHERE user_id = '<USER_UUID>'
);
```

Review withdrawal history:
```sql
SELECT id, destination, amount::text, asset, status, created_at
FROM   withdrawals
WHERE  user_id = '<USER_UUID>'
ORDER  BY created_at DESC
LIMIT  50;
```

---

## Step 7: Unfreeze after resolution

Once the account owner has been re-verified and the threat is resolved:

1. Remove the destination block list entry if it was added.
2. Decide whether the blocked withdrawals should be released or cancelled:

   - **Cancel** (money back to user's available balance):
     ```sql
     UPDATE withdrawals
     SET    status    = 'failed',
            failure_reason = 'cancelled during account freeze; user re-verified',
            updated_at = now()
     WHERE  user_id = '<USER_UUID>'
       AND  status  = 'pending_manual_review'
       AND  failure_reason LIKE 'account freeze%';
     ```
     The hold release for each withdrawal must follow via the application or the manual hold release SQL in the [stuck withdrawal runbook](stuck-withdrawal.md).

   - **Approve** (let the withdrawal proceed):
     ```sql
     UPDATE withdrawals
     SET    status    = 'pending_broadcast',
            failure_reason = NULL,
            updated_at = now()
     WHERE  user_id = '<USER_UUID>'
       AND  status  = 'pending_manual_review'
       AND  failure_reason LIKE 'account freeze%';
     ```

3. Inform the user to re-authenticate. Their next wallet-signed request will create a new session.

---

## Cooling-off as a first line of defence

The 24-hour cooling-off period (migration 0012, `crates/api/src/services/cooling_off.rs`) is automatic and does not require operator intervention. When a user sends their first withdrawal to any address, it is held in `cooling_off` for 24 hours. This window is enough time to notice a compromise before money leaves.

The cooling-off period cannot be manually shortened — the `cooling_off_until` timestamp is set at creation time and the withdrawal worker will not advance the row until that time passes. Do not modify `cooling_off_until` to accelerate a withdrawal without confirming the account is not compromised.
