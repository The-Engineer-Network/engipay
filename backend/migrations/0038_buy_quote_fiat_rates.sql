-- Persist the fiat corridor, exact USD-to-fiat rate and per-provider timestamps.
ALTER TABLE buy_quotes
    ADD COLUMN currency TEXT NOT NULL DEFAULT 'NGN'
        CHECK (currency IN ('NGN', 'GHS', 'KES')),
    ADD COLUMN fiat_rate_numerator NUMERIC(78, 0) NOT NULL DEFAULT 1
        CHECK (fiat_rate_numerator > 0),
    ADD COLUMN fiat_rate_denominator NUMERIC(78, 0) NOT NULL DEFAULT 1
        CHECK (fiat_rate_denominator > 0),
    ADD COLUMN rate_observations JSONB NOT NULL DEFAULT '[]'::jsonb
        CHECK (jsonb_typeof(rate_observations) = 'array');
