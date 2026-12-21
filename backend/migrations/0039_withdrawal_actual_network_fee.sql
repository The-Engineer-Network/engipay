-- Migration 0039: retain the actual network fee reported by a broadcast signer.
--
-- estimated_network_fee remains the amount reserved when the withdrawal was
-- requested. actual_network_fee is populated once the signed transaction has
-- been accepted by its network, so the estimate is not overwritten.

ALTER TABLE withdrawals
    ADD COLUMN IF NOT EXISTS actual_network_fee NUMERIC(78, 0)
        CHECK (actual_network_fee IS NULL OR actual_network_fee >= 0);

COMMENT ON COLUMN withdrawals.actual_network_fee IS
    'Actual on-chain network fee in the withdrawal asset smallest unit; NULL until broadcast is accepted.';
