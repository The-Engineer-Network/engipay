-- Migration 0020: pending deposits table.
--
-- Records inbound deposits as soon as the chain watcher first sees them,
-- before they have enough confirmations to be credited to the ledger.
-- This lets the UI show "2 of 2 confirmations" instead of a black hole.
--
-- Lifecycle:
--   The watcher inserts a row on first observation (status = 'pending').
--   Each subsequent poll updates confirmations while the row is pending.
--   The deposit creditor deletes the row once the deposit is credited.
--   The watcher also deletes the row if the deposit is never credited after
--   a chain reorganisation.
--
-- A row is keyed by (chain, reference), which is the same value used as the
-- ledger idempotency key, so there is never a mismatch between the pending
-- table and the ledger.

CREATE TABLE pending_deposits (
    id                  BIGSERIAL    PRIMARY KEY,
    -- Stable cross-table reference, e.g. "bitcoin:<txid>:<vout>"
    reference           TEXT         NOT NULL,
    -- Chain name matching chain_cursors: "stellar", "base", "bitcoin"
    chain               TEXT         NOT NULL,
    -- Asset code as stored in the ledger: "XLM", "USDC", "BTC", "ETH"
    asset               TEXT         NOT NULL,
    -- Amount in the asset's smallest unit (same precision as the ledger).
    -- Stored as TEXT because NUMERIC(78,0) requires a cast in every query and
    -- the application always reads it as a string.
    amount_minor        TEXT         NOT NULL,
    -- Deposit address (muxed Stellar M..., 0x..., or Bitcoin address).
    address             TEXT         NOT NULL,
    -- The user who owns this address (resolved from deposit_addresses).
    -- NULL when the address is not yet associated with a user (the row is
    -- useful for operators even when attribution is unknown).
    user_id             UUID         REFERENCES users (id),
    -- Confirmations seen on the most recent watcher poll.
    confirmations       INT          NOT NULL DEFAULT 0,
    -- Confirmations required by this chain before crediting.
    required_confirmations INT       NOT NULL,
    -- When the deposit was first observed on-chain.
    first_seen_at       TIMESTAMPTZ  NOT NULL DEFAULT now(),
    -- When confirmations was last updated.
    updated_at          TIMESTAMPTZ  NOT NULL DEFAULT now(),

    UNIQUE (chain, reference)
);

-- Fast per-user lookup for the API endpoint.
CREATE INDEX pending_deposits_by_user ON pending_deposits (user_id, first_seen_at DESC)
    WHERE user_id IS NOT NULL;

-- Operator view: all pending deposits ordered by age.
CREATE INDEX pending_deposits_by_chain_time ON pending_deposits (chain, first_seen_at DESC);

COMMENT ON TABLE pending_deposits IS
    'Inbound deposits seen by the chain watcher but not yet confirmed enough to credit. '
    'Deleted by the creditor once credited, or by the watcher on reorg.';
COMMENT ON COLUMN pending_deposits.reference IS
    'Matches ledger_transactions.reference when the deposit is credited.';
COMMENT ON COLUMN pending_deposits.amount_minor IS
    'Exact integer in the asset smallest unit (satoshis, stroops, wei cents). '
    'Stored as TEXT to avoid NUMERIC cast overhead; always parsed as i128 in application code.';
