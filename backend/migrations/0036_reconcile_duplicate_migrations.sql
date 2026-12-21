-- Reconcile all migrations that previously shared numeric prefixes
-- (0002, 0012, 0018, 0020, 0021, 0022).
--
-- On a fresh database, migrations 0001..0035 already create every object below
-- and this migration is a safe no-op.
--
-- On an existing database that previously recorded only one file per colliding
-- version in _sqlx_migrations, this migration idempotently creates any missing
-- tables, columns, indexes, types, functions, triggers, seed rows, and widened
-- CHECK constraints (including restoring 'cancelled' on payment_requests if
-- 0026_payment_request_partial ran after 0030_payment_request_cancelled).

-- ── 0002_add_xlm.sql ─────────────────────────────────────────────────────────
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'ledger_postings_asset_check'
          AND conrelid = 'ledger_postings'::regclass
          AND pg_get_constraintdef(oid) LIKE '%XLM%'
    ) THEN
        ALTER TABLE ledger_postings DROP CONSTRAINT IF EXISTS ledger_postings_asset_check;
        ALTER TABLE ledger_postings ADD CONSTRAINT ledger_postings_asset_check
            CHECK (asset IN ('ETH', 'USDC', 'BTC', 'XLM'));
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'ledger_holds_asset_check'
          AND conrelid = 'ledger_holds'::regclass
          AND pg_get_constraintdef(oid) LIKE '%XLM%'
    ) THEN
        ALTER TABLE ledger_holds DROP CONSTRAINT IF EXISTS ledger_holds_asset_check;
        ALTER TABLE ledger_holds ADD CONSTRAINT ledger_holds_asset_check
            CHECK (asset IN ('ETH', 'USDC', 'BTC', 'XLM'));
    END IF;
END
$$;

-- ── 0023_fee_schedules.sql (was 0002_fee_schedules.sql) ──────────────────────
CREATE TABLE IF NOT EXISTS fee_schedules (
    id              UUID PRIMARY KEY,
    product         TEXT NOT NULL CHECK (product IN ('transfer', 'withdrawal', 'conversion', 'buy', 'sell')),
    asset           TEXT NOT NULL CHECK (asset IN ('ETH', 'USDC', 'BTC', 'XLM')),
    fixed_minor     NUMERIC(78, 0) NOT NULL DEFAULT 0 CHECK (fixed_minor >= 0),
    bps             INTEGER NOT NULL DEFAULT 0 CHECK (bps >= 0),
    min_fee_minor   NUMERIC(78, 0) NOT NULL DEFAULT 0 CHECK (min_fee_minor >= 0),
    max_fee_minor   NUMERIC(78, 0) CHECK (max_fee_minor IS NULL OR max_fee_minor > 0),
    effective_from  TIMESTAMPTZ NOT NULL DEFAULT now(),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS fee_schedules_lookup
    ON fee_schedules (product, asset, effective_from DESC);

CREATE TABLE IF NOT EXISTS quotes (
    id               UUID PRIMARY KEY,
    product          TEXT NOT NULL CHECK (product IN ('transfer', 'withdrawal', 'conversion', 'buy', 'sell')),
    asset            TEXT NOT NULL CHECK (asset IN ('ETH', 'USDC', 'BTC', 'XLM')),
    gross_minor      NUMERIC(78, 0) NOT NULL CHECK (gross_minor > 0),
    fee_minor        NUMERIC(78, 0) NOT NULL CHECK (fee_minor >= 0),
    schedule_version UUID NOT NULL REFERENCES fee_schedules (id),
    expires_at       TIMESTAMPTZ NOT NULL,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE OR REPLACE FUNCTION quotes_append_only() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'quotes are append-only: % on % is not allowed', TG_OP, TG_TABLE_NAME;
END;
$$;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_trigger
        WHERE tgname = 'quotes_append_only'
          AND tgrelid = 'quotes'::regclass
    ) THEN
        CREATE TRIGGER quotes_append_only
            BEFORE UPDATE OR DELETE ON quotes
            FOR EACH ROW EXECUTE FUNCTION quotes_append_only();
    END IF;
END
$$;

CREATE OR REPLACE FUNCTION fee_schedules_append_only() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'fee schedules are append-only: % on % is not allowed', TG_OP, TG_TABLE_NAME;
END;
$$;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_trigger
        WHERE tgname = 'fee_schedules_append_only'
          AND tgrelid = 'fee_schedules'::regclass
    ) THEN
        CREATE TRIGGER fee_schedules_append_only
            BEFORE UPDATE OR DELETE ON fee_schedules
            FOR EACH ROW EXECUTE FUNCTION fee_schedules_append_only();
    END IF;
END
$$;

CREATE TABLE IF NOT EXISTS quote_settles (
    id                BIGSERIAL PRIMARY KEY,
    settle_reference  TEXT NOT NULL UNIQUE CHECK (length(btrim(settle_reference)) > 0),
    quote_id          UUID NOT NULL REFERENCES quotes (id),
    fee_minor         NUMERIC(78, 0) NOT NULL CHECK (fee_minor >= 0),
    schedule_version  UUID NOT NULL REFERENCES fee_schedules (id),
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO fee_schedules (id, product, asset, fixed_minor, bps, min_fee_minor, max_fee_minor, effective_from)
VALUES
    ('00000000-0000-0000-0000-000000000001', 'transfer',   'USDC', 1000000,   0,  0,       NULL,         '2025-01-01 00:00:00+00'),
    ('00000000-0000-0000-0000-000000000002', 'withdrawal',  'USDC', 5000000,  30,  5000000, 100000000,    '2025-01-01 00:00:00+00'),
    ('00000000-0000-0000-0000-000000000003', 'conversion',  'USDC', 0,        30,  1000000, 50000000,     '2025-01-01 00:00:00+00'),
    ('00000000-0000-0000-0000-000000000004', 'buy',         'USDC', 0,       100,  5000000, NULL,         '2025-01-01 00:00:00+00'),
    ('00000000-0000-0000-0000-000000000005', 'sell',        'USDC', 0,       100,  5000000, NULL,         '2025-01-01 00:00:00+00')
ON CONFLICT (id) DO NOTHING;

-- ── 0012_withdrawal_destinations.sql ─────────────────────────────────────────
CREATE TABLE IF NOT EXISTS withdrawal_destinations (
    id             UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id        UUID        NOT NULL REFERENCES users (id),
    destination    TEXT        NOT NULL,
    first_seen_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (user_id, destination)
);

-- ── 0024_withdrawal_asset_chain.sql (was 0012_withdrawal_asset_chain.sql) ────
ALTER TABLE withdrawals
    ADD COLUMN IF NOT EXISTS asset TEXT NOT NULL DEFAULT 'USDC',
    ADD COLUMN IF NOT EXISTS chain TEXT NOT NULL DEFAULT 'base';

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'withdrawals_asset_check'
          AND conrelid = 'withdrawals'::regclass
    ) THEN
        ALTER TABLE withdrawals
            ADD CONSTRAINT withdrawals_asset_check
                CHECK (asset IN ('XLM', 'ETH', 'USDC', 'BTC'));
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'withdrawals_chain_check'
          AND conrelid = 'withdrawals'::regclass
    ) THEN
        ALTER TABLE withdrawals
            ADD CONSTRAINT withdrawals_chain_check
                CHECK (chain IN ('stellar', 'base', 'bitcoin'));
    END IF;
END
$$;

-- ── 0018_batch_payments.sql ──────────────────────────────────────────────────
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'batch_status') THEN
        CREATE TYPE batch_status AS ENUM (
            'pending',
            'awaiting_approval',
            'processing',
            'completed',
            'cancelled'
        );
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'row_status') THEN
        CREATE TYPE row_status AS ENUM (
            'pending',
            'success',
            'failed'
        );
    END IF;
END
$$;

CREATE TABLE IF NOT EXISTS batch_payments (
    batch_id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id),
    status batch_status NOT NULL DEFAULT 'pending',
    total_rows INTEGER NOT NULL CHECK (total_rows > 0),
    processed_rows INTEGER NOT NULL DEFAULT 0 CHECK (processed_rows >= 0 AND processed_rows <= total_rows),
    successful INTEGER NOT NULL DEFAULT 0 CHECK (successful >= 0),
    failed INTEGER NOT NULL DEFAULT 0 CHECK (failed >= 0),
    requires_approval BOOLEAN NOT NULL DEFAULT FALSE,
    approved_by UUID REFERENCES users(id),
    approved_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (NOT requires_approval OR approved_by IS NULL OR approved_by != user_id),
    CHECK ((approved_by IS NULL) = (approved_at IS NULL))
);

CREATE TABLE IF NOT EXISTS batch_payment_rows (
    row_id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    batch_id UUID NOT NULL REFERENCES batch_payments(batch_id) ON DELETE CASCADE,
    row_number INTEGER NOT NULL CHECK (row_number > 0),
    destination TEXT NOT NULL,
    asset TEXT NOT NULL,
    amount TEXT NOT NULL,
    memo TEXT,
    status row_status NOT NULL DEFAULT 'pending',
    tx_hash TEXT,
    error TEXT,
    withdrawal_id UUID REFERENCES withdrawals(id),
    transfer_id UUID REFERENCES ledger_transactions(id),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (batch_id, row_number),
    CHECK (status != 'success' OR tx_hash IS NOT NULL OR transfer_id IS NOT NULL),
    CHECK (status != 'failed' OR error IS NOT NULL),
    CHECK ((withdrawal_id IS NULL) OR (transfer_id IS NULL))
);

CREATE INDEX IF NOT EXISTS idx_batch_payments_user ON batch_payments(user_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_batch_payments_status ON batch_payments(status, created_at);
CREATE INDEX IF NOT EXISTS idx_batch_payment_rows_batch ON batch_payment_rows(batch_id, row_number);
CREATE INDEX IF NOT EXISTS idx_batch_payment_rows_pending ON batch_payment_rows(batch_id, status)
    WHERE status = 'pending';

CREATE OR REPLACE FUNCTION update_updated_at() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    NEW.updated_at = NOW();
    RETURN NEW;
END;
$$;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_trigger
        WHERE tgname = 'update_batch_payments_updated_at'
          AND tgrelid = 'batch_payments'::regclass
    ) THEN
        CREATE TRIGGER update_batch_payments_updated_at
            BEFORE UPDATE ON batch_payments
            FOR EACH ROW
            EXECUTE FUNCTION update_updated_at();
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_trigger
        WHERE tgname = 'update_batch_payment_rows_updated_at'
          AND tgrelid = 'batch_payment_rows'::regclass
    ) THEN
        CREATE TRIGGER update_batch_payment_rows_updated_at
            BEFORE UPDATE ON batch_payment_rows
            FOR EACH ROW
            EXECUTE FUNCTION update_updated_at();
    END IF;
END
$$;

CREATE OR REPLACE FUNCTION update_batch_counters()
RETURNS TRIGGER AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND OLD.status != NEW.status THEN
        UPDATE batch_payments
        SET
            processed_rows = (
                SELECT COUNT(*)
                FROM batch_payment_rows
                WHERE batch_id = NEW.batch_id
                AND status IN ('success', 'failed')
            ),
            successful = (
                SELECT COUNT(*)
                FROM batch_payment_rows
                WHERE batch_id = NEW.batch_id
                AND status = 'success'
            ),
            failed = (
                SELECT COUNT(*)
                FROM batch_payment_rows
                WHERE batch_id = NEW.batch_id
                AND status = 'failed'
            ),
            status = CASE
                WHEN (SELECT COUNT(*) FROM batch_payment_rows WHERE batch_id = NEW.batch_id AND status = 'pending') = 0
                THEN 'completed'::batch_status
                ELSE status
            END,
            updated_at = NOW()
        WHERE batch_id = NEW.batch_id;
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_trigger
        WHERE tgname = 'update_batch_counters_trigger'
          AND tgrelid = 'batch_payment_rows'::regclass
    ) THEN
        CREATE TRIGGER update_batch_counters_trigger
            AFTER UPDATE ON batch_payment_rows
            FOR EACH ROW
            EXECUTE FUNCTION update_batch_counters();
    END IF;
END
$$;

-- ── 0025_outbox.sql (was 0018_outbox.sql) ────────────────────────────────────
CREATE TABLE IF NOT EXISTS outbox_events (
    id              UUID        PRIMARY KEY,
    aggregate_id    UUID        NOT NULL,
    sequence        BIGSERIAL   NOT NULL,
    event_type      TEXT        NOT NULL CHECK (length(event_type) > 0),
    payload         JSONB       NOT NULL,
    ledger_ref      TEXT,
    published_at    TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS outbox_events_unpublished
    ON outbox_events (sequence)
    WHERE published_at IS NULL;

CREATE INDEX IF NOT EXISTS outbox_events_by_aggregate
    ON outbox_events (aggregate_id, sequence);

CREATE TABLE IF NOT EXISTS outbox_consumed (
    consumer_name   TEXT        NOT NULL,
    event_id        UUID        NOT NULL REFERENCES outbox_events (id),
    consumed_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer_name, event_id)
);

CREATE TABLE IF NOT EXISTS outbox_relay_cursor (
    relay_name      TEXT        PRIMARY KEY,
    last_sequence   BIGINT,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO outbox_relay_cursor (relay_name, last_sequence)
VALUES ('default', NULL)
ON CONFLICT (relay_name) DO NOTHING;

-- ── 0026_payment_request_partial.sql (was 0018_payment_request_partial.sql) ──
-- Also ensures 'cancelled' from 0030_payment_request_cancelled.sql is preserved.
ALTER TABLE payment_requests
    ADD COLUMN IF NOT EXISTS allow_partial BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS min_amount    NUMERIC(78, 0),
    ADD COLUMN IF NOT EXISTS max_amount    NUMERIC(78, 0);

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'payment_requests_status_check'
          AND conrelid = 'payment_requests'::regclass
          AND pg_get_constraintdef(oid) LIKE '%partially_paid%'
          AND pg_get_constraintdef(oid) LIKE '%cancelled%'
    ) THEN
        ALTER TABLE payment_requests
            DROP CONSTRAINT IF EXISTS payment_requests_status_check;
        ALTER TABLE payment_requests
            ADD CONSTRAINT payment_requests_status_check
            CHECK (status IN ('pending', 'partially_paid', 'paid', 'expired', 'cancelled'));
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'payment_requests_min_amount_check'
          AND conrelid = 'payment_requests'::regclass
    ) THEN
        ALTER TABLE payment_requests
            ADD CONSTRAINT payment_requests_min_amount_check
            CHECK (min_amount IS NULL OR min_amount > 0);
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'payment_requests_max_amount_check'
          AND conrelid = 'payment_requests'::regclass
    ) THEN
        ALTER TABLE payment_requests
            ADD CONSTRAINT payment_requests_max_amount_check
            CHECK (
                max_amount IS NULL
                OR (
                    max_amount > 0
                    AND (min_amount IS NULL OR max_amount >= min_amount)
                )
            );
    END IF;
END
$$;

CREATE TABLE IF NOT EXISTS payment_request_payments (
    id                  UUID PRIMARY KEY,
    payment_request_id  UUID NOT NULL REFERENCES payment_requests (id),
    amount              NUMERIC(78, 0) NOT NULL CHECK (amount > 0),
    asset               TEXT NOT NULL CHECK (asset IN ('XLM', 'ETH', 'USDC', 'BTC')),
    chain               TEXT NOT NULL,
    tx_hash             TEXT,
    payer_address       TEXT,
    note                TEXT,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_payment_request_payments_request
    ON payment_request_payments (payment_request_id, created_at ASC);

CREATE UNIQUE INDEX IF NOT EXISTS idx_payment_request_payments_tx_hash
    ON payment_request_payments (chain, tx_hash)
    WHERE tx_hash IS NOT NULL;

-- ── 0020_receipts.sql ────────────────────────────────────────────────────────
CREATE TABLE IF NOT EXISTS receipt_signing_keys (
    key_id      text PRIMARY KEY,
    public_key  text NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    retired_at  timestamptz
);

CREATE TABLE IF NOT EXISTS receipts (
    receipt_id       uuid PRIMARY KEY,
    receipt_type     text NOT NULL,
    ledger_reference text NOT NULL,
    user_id          uuid NOT NULL,
    canonical_payload jsonb NOT NULL,
    key_id           text NOT NULL REFERENCES receipt_signing_keys (key_id),
    signature        bytea NOT NULL,
    created_at       timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS receipts_user_id_idx
    ON receipts (user_id);

CREATE INDEX IF NOT EXISTS receipts_ledger_reference_idx
    ON receipts (ledger_reference);

-- ── 0027_idempotency_keys.sql (was 0020_idempotency_keys.sql) ────────────────
CREATE TABLE IF NOT EXISTS idempotency_keys (
    key          TEXT        NOT NULL,
    user_id      UUID,
    request_hash TEXT        NOT NULL,
    status_code  INTEGER     NOT NULL,
    response_body JSONB      NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at   TIMESTAMPTZ NOT NULL DEFAULT now() + INTERVAL '24 hours',
    PRIMARY KEY (key, user_id)
);

CREATE INDEX IF NOT EXISTS idx_idempotency_keys_expires_at
    ON idempotency_keys (expires_at);

-- ── 0021_quote_price_sources.sql ─────────────────────────────────────────────
ALTER TABLE conversions
    ADD COLUMN IF NOT EXISTS price_sources TEXT[] NOT NULL DEFAULT '{}';

ALTER TABLE buy_quotes
    ADD COLUMN IF NOT EXISTS price_sources TEXT[] NOT NULL DEFAULT '{}';

-- ── 0028_p2p_money_requests.sql & 0035_money_request_cancelled.sql ───────────
CREATE TABLE IF NOT EXISTS p2p_money_requests (
    id              UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    requester_id    UUID        NOT NULL REFERENCES users (id),
    recipient_id    UUID        NOT NULL REFERENCES users (id),
    recipient_tag   TEXT,
    asset           TEXT        NOT NULL CHECK (asset IN ('XLM', 'ETH', 'USDC', 'BTC')),
    amount          TEXT        NOT NULL CHECK (amount::NUMERIC > 0),
    note            TEXT        CHECK (char_length(note) <= 280),
    status          TEXT        NOT NULL DEFAULT 'pending'
                                CHECK (status IN ('pending', 'accepted', 'declined', 'expired', 'cancelled')),
    transfer_id     UUID        UNIQUE REFERENCES ledger_transactions (id),
    accept_idempotency_key  UUID UNIQUE,
    expires_at      TIMESTAMPTZ NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_p2p_money_requests_recipient
    ON p2p_money_requests (recipient_id, status, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_p2p_money_requests_requester
    ON p2p_money_requests (requester_id, created_at DESC);

CREATE UNIQUE INDEX IF NOT EXISTS idx_p2p_money_requests_transfer
    ON p2p_money_requests (transfer_id)
    WHERE transfer_id IS NOT NULL;

CREATE OR REPLACE FUNCTION set_p2p_money_requests_updated_at()
RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    NEW.updated_at = now();
    RETURN NEW;
END;
$$;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_trigger
        WHERE tgname = 'trg_p2p_money_requests_updated_at'
          AND tgrelid = 'p2p_money_requests'::regclass
    ) THEN
        CREATE TRIGGER trg_p2p_money_requests_updated_at
            BEFORE UPDATE ON p2p_money_requests
            FOR EACH ROW EXECUTE FUNCTION set_p2p_money_requests_updated_at();
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'p2p_money_requests_status_check'
          AND conrelid = 'p2p_money_requests'::regclass
          AND pg_get_constraintdef(oid) LIKE '%cancelled%'
    ) THEN
        ALTER TABLE p2p_money_requests
            DROP CONSTRAINT IF EXISTS p2p_money_requests_status_check;
        ALTER TABLE p2p_money_requests
            ADD CONSTRAINT p2p_money_requests_status_check
            CHECK (status IN ('pending', 'accepted', 'declined', 'expired', 'cancelled'));
    END IF;
END
$$;

-- ── 0029_freeze.sql (was 0021_freeze.sql) ────────────────────────────────────
ALTER TABLE user_profiles
    ADD COLUMN IF NOT EXISTS frozen         BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS frozen_reason  TEXT,
    ADD COLUMN IF NOT EXISTS frozen_by      UUID REFERENCES users (id);

CREATE INDEX IF NOT EXISTS idx_user_profiles_frozen
    ON user_profiles (frozen) WHERE frozen = true;

-- ── 0022_transfer_note.sql ───────────────────────────────────────────────────
ALTER TABLE ledger_transactions
    ADD COLUMN IF NOT EXISTS note TEXT;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'ledger_transactions_note_check'
          AND conrelid = 'ledger_transactions'::regclass
    ) THEN
        ALTER TABLE ledger_transactions
            ADD CONSTRAINT ledger_transactions_note_check
            CHECK (note IS NULL OR char_length(note) <= 140);
    END IF;
END
$$;
