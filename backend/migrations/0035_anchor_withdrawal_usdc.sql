-- Migration 0035: SEP-24 withdrawal holds and anchor transfer details (#829).
--
-- A Naira withdrawal used to debit nothing: the anchor waits in
-- pending_user_transfer_start for USDC that EngiPay never sent, so payouts
-- never happened. Now the withdrawal starts by holding the user's USDC, and the
-- anchor's withdraw_anchor_account/memo are stored so the USDC payment can go
-- out through the normal withdrawal pipeline (the `withdrawals` table and its
-- broadcast worker) once the anchor reports pending_user_transfer_start.
--
-- `anchor_transactions.withdrawal_id` becomes nullable-at-creation: the
-- on-chain withdrawal row only exists once there is a real destination to pay.
-- The old, unnamed CHECK constraints enforced "withdrawal rows always carry a
-- withdrawal_id"; they are replaced by named ones with the relaxed rule.

-- The ledger hold that locks the user's USDC for this anchor transaction.
ALTER TABLE anchor_transactions
    ADD COLUMN IF NOT EXISTS hold_reference TEXT;

-- Where the anchor wants the USDC sent (SEP-24 withdraw_anchor_account), the
-- memo it requires on that payment, and the memo's type.
ALTER TABLE anchor_transactions
    ADD COLUMN IF NOT EXISTS withdraw_anchor_account TEXT,
    ADD COLUMN IF NOT EXISTS withdraw_memo TEXT,
    ADD COLUMN IF NOT EXISTS withdraw_memo_type TEXT;

-- One anchor transaction per hold: settling a hold twice would pay twice.
CREATE UNIQUE INDEX IF NOT EXISTS anchor_transactions_hold_reference_key
    ON anchor_transactions (hold_reference)
    WHERE hold_reference IS NOT NULL;

-- Replace the direction CHECK constraints so a withdrawal anchor transaction
-- may be created (and hold the user's USDC) before the withdrawal row exists.
-- The deposit-side rule is re-created unchanged.
DO $$
DECLARE
    constraint_record RECORD;
BEGIN
    FOR constraint_record IN
        SELECT conname AS name
        FROM pg_constraint
        WHERE conrelid = 'anchor_transactions'::regclass
          AND contype = 'c'
          AND pg_get_constraintdef(oid) ILIKE '%withdrawal_id%'
    LOOP
        EXECUTE format(
            'ALTER TABLE anchor_transactions DROP CONSTRAINT %I',
            constraint_record.name
        );
    END LOOP;
END $$;

ALTER TABLE anchor_transactions
    ADD CONSTRAINT anchor_transactions_withdrawal_direction_check
        CHECK (direction = 'withdrawal' OR withdrawal_id IS NULL);

COMMENT ON COLUMN anchor_transactions.hold_reference IS
    'Ledger hold that locked the user''s USDC for this withdrawal';
COMMENT ON COLUMN anchor_transactions.withdraw_anchor_account IS
    'SEP-24 withdraw_anchor_account: where the anchor expects the USDC payment';
COMMENT ON COLUMN anchor_transactions.withdraw_memo IS
    'Memo the anchor requires on the USDC payment (text or numeric string)';
COMMENT ON COLUMN anchor_transactions.withdraw_memo_type IS
    'SEP-24 memo type for withdraw_memo (text or id)';
