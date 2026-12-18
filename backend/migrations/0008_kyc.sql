CREATE TABLE IF NOT EXISTS kyc_sessions (
    id              UUID PRIMARY KEY,
    user_id         UUID NOT NULL REFERENCES users (id),
    provider        TEXT NOT NULL,
    provider_ref    TEXT NOT NULL,
    status          TEXT NOT NULL DEFAULT 'pending',
    outcome         TEXT NOT NULL DEFAULT 'pending',
    tier_before     INTEGER NOT NULL DEFAULT 0,
    tier            INTEGER NOT NULL DEFAULT 0,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_kyc_sessions_provider_ref
    ON kyc_sessions (provider, provider_ref);
CREATE INDEX IF NOT EXISTS idx_kyc_sessions_user_created
    ON kyc_sessions (user_id, created_at DESC);