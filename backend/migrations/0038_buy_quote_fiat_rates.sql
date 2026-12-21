-- Persist the fiat corridor, exact USD-to-fiat rate and per-provider timestamps.
-- Legacy quotes did not record their selected currency or rate provenance, so
-- those historical rows remain NULL rather than being assigned invented data.
ALTER TABLE buy_quotes
    ADD COLUMN currency TEXT
        CHECK (currency IS NULL OR currency IN ('NGN', 'GHS', 'KES')),
    ADD COLUMN fiat_rate_numerator NUMERIC(78, 0)
        CHECK (fiat_rate_numerator IS NULL OR fiat_rate_numerator > 0),
    ADD COLUMN fiat_rate_denominator NUMERIC(78, 0)
        CHECK (fiat_rate_denominator IS NULL OR fiat_rate_denominator > 0),
    ADD COLUMN rate_observations JSONB
        CHECK (rate_observations IS NULL OR jsonb_typeof(rate_observations) = 'array');
