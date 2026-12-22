-- Unsupported incoming payments: assets EngiPay does not credit.
--
-- A successful payment into the custody account of an unsupported asset (a
-- USDC from any issuer other than Circle's, EURC while the feature flag is
-- off, or any other token) is recorded here instead of being silently kept in
-- custody. Each row carries the sender, the raw asset code and issuer, and the
-- exact amount in stroops so the funds can be returned.
--
-- Lifecycle:
--   recorded -> refunded   the asset was sent back to the sender automatically
--   recorded -> flagged    no trustline, dust amount, no signer, or a failed
--                         send; an operator decides what to do
--
-- No FK to ledger_transactions: an unsupported deposit is never credited, so
-- no ledger transaction can exist for it.

CREATE TABLE IF NOT EXISTS unsupported_deposits (
    id              BIGSERIAL    PRIMARY KEY,
    created_at      TIMESTAMPTZ  NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ  NOT NULL DEFAULT now(),
    -- Canonical payment reference, e.g. stellar:<tx hash>:<paging token>.
    reference       TEXT         NOT NULL UNIQUE,
    -- The paying account the asset must be returned to.
    sender          TEXT         NOT NULL,
    -- Raw asset code as Horizon reported it (up to 12 characters).
    asset_code      TEXT         NOT NULL CHECK (length(btrim(asset_code)) > 0),
    -- Raw issuing account for the asset.
    asset_issuer    TEXT         NOT NULL CHECK (length(btrim(asset_issuer)) > 0),
    -- Exact amount received, in stroops (Stellar 7-decimal minor units).
    amount_stroops  BIGINT       NOT NULL CHECK (amount_stroops >= 0),
    -- True when the asset borrowed the USDC name from a foreign issuer.
    counterfeit_usdc BOOLEAN    NOT NULL DEFAULT false,
    -- recorded | refunded | flagged
    status          TEXT         NOT NULL DEFAULT 'recorded'
                                CHECK (status IN ('recorded', 'refunded', 'flagged')),
    refund_tx_hash  TEXT,
    flag_reason     TEXT
);

COMMENT ON TABLE unsupported_deposits IS
    'Incoming payments of assets EngiPay does not credit; refunded to the sender or flagged for an operator.';
COMMENT ON COLUMN unsupported_deposits.reference IS
    'Canonical payment reference stellar:<tx hash>:<paging token>; unique so a payment is recorded once.';
COMMENT ON COLUMN unsupported_deposits.sender IS
    'The paying account the unsupported asset must be returned to.';
COMMENT ON COLUMN unsupported_deposits.amount_stroops IS
    'Exact amount received in stroops; integer minor units, never floating point.';
COMMENT ON COLUMN unsupported_deposits.status IS
    'recorded -> refunded (sent back automatically) or flagged (operator review).';
COMMENT ON COLUMN unsupported_deposits.refund_tx_hash IS
    'Hash of the transaction that returned the asset to the sender, when status is refunded.';
COMMENT ON COLUMN unsupported_deposits.flag_reason IS
    'Stable reason the payment was not refunded: no_trustline | below_dust_threshold | missing_sender_or_amount | no_signer | trustline_check_failed | refund_failed.';

CREATE INDEX IF NOT EXISTS idx_unsupported_deposits_status_created
    ON unsupported_deposits (status, created_at DESC);
