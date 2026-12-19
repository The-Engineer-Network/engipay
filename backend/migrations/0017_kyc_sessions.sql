-- Country-specific KYC tiers and daily limits.
--
-- Adds a country column to user_profiles (default 'NG' so existing Nigerian
-- users are unchanged) and a country_kyc_limits table storing per-country,
-- per-tier daily limits in local-currency minor units plus the currency code.

ALTER TABLE user_profiles
    ADD COLUMN IF NOT EXISTS country TEXT NOT NULL DEFAULT 'NG';

COMMENT ON COLUMN user_profiles.country IS 'ISO 3166-1 alpha-2 country code used to select KYC tier definitions and daily limits.';

CREATE TABLE IF NOT EXISTS country_kyc_limits (
    country         TEXT NOT NULL,
    tier            INTEGER NOT NULL CHECK (tier >= 0),
    currency        TEXT NOT NULL,
    daily_limit_minor BIGINT NOT NULL CHECK (daily_limit_minor >= 0),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (country, tier)
);

COMMENT ON TABLE  country_kyc_limits                   IS 'Per-country, per-tier daily limits expressed in local-currency minor units.';
COMMENT ON COLUMN country_kyc_limits.currency          IS 'ISO 4217 currency code for daily_limit_minor (e.g. NGN, GHS, KES).';
COMMENT ON COLUMN country_kyc_limits.daily_limit_minor IS 'Daily limit in minor units of the local currency (e.g. kobo for NGN).';

-- Nigeria: keep current limits exactly as they are.
-- Tier 0 = 500 USDC equivalent in NGN (500 * 1500 = 750,000 NGN = 75,000,000 kobo),
-- scaling by tier + 1.
INSERT INTO country_kyc_limits (country, tier, currency, daily_limit_minor) VALUES
    ('NG', 0, 'NGN', 75000000),
    ('NG', 1, 'NGN', 150000000),
    ('NG', 2, 'NGN', 225000000),
    ('NG', 3, 'NGN', 300000000)
ON CONFLICT (country, tier) DO NOTHING;

-- Ghana: GHS limits in pesewas.
INSERT INTO country_kyc_limits (country, tier, currency, daily_limit_minor) VALUES
    ('GH', 0, 'GHS', 750000),
    ('GH', 1, 'GHS', 1500000),
    ('GH', 2, 'GHS', 2250000),
    ('GH', 3, 'GHS', 3000000)
ON CONFLICT (country, tier) DO NOTHING;

-- Kenya: KES limits in cents.
INSERT INTO country_kyc_limits (country, tier, currency, daily_limit_minor) VALUES
    ('KE', 0, 'KES', 6500000),
    ('KE', 1, 'KES', 13000000),
    ('KE', 2, 'KES', 19500000),
    ('KE', 3, 'KES', 26000000)
ON CONFLICT (country, tier) DO NOTHING;