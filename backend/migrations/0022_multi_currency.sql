-- Migration: Add multi-currency support
-- Issue: #876
-- Description: Add currency fields to accounts and transactions, create exchange rates table

-- Add currency column to accounts table
ALTER TABLE accounts
ADD COLUMN IF NOT EXISTS currency VARCHAR(3) DEFAULT 'USD' NOT NULL;

-- Add comment
COMMENT ON COLUMN accounts.currency IS 'ISO 4217 currency code (e.g., USD, EUR, GBP)';

-- Add currency column to transactions table
ALTER TABLE transactions
ADD COLUMN IF NOT EXISTS currency VARCHAR(3) DEFAULT 'USD' NOT NULL,
ADD COLUMN IF NOT EXISTS original_amount DECIMAL(20, 8),
ADD COLUMN IF NOT EXISTS original_currency VARCHAR(3),
ADD COLUMN IF NOT EXISTS exchange_rate DECIMAL(20, 8);

-- Add comments
COMMENT ON COLUMN transactions.currency IS 'Currency of the transaction amount';
COMMENT ON COLUMN transactions.original_amount IS 'Original amount if currency conversion occurred';
COMMENT ON COLUMN transactions.original_currency IS 'Original currency if conversion occurred';
COMMENT ON COLUMN transactions.exchange_rate IS 'Exchange rate used for conversion (original -> transaction currency)';

-- Create exchange_rates table
CREATE TABLE IF NOT EXISTS exchange_rates (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    base_currency VARCHAR(3) NOT NULL,
    target_currency VARCHAR(3) NOT NULL,
    rate DECIMAL(20, 8) NOT NULL,
    source VARCHAR(50) NOT NULL, -- API source (e.g., 'coinbase', 'exchangerate-api')
    timestamp TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT unique_currency_pair_time UNIQUE(base_currency, target_currency, timestamp)
);

-- Create index for fast lookups
CREATE INDEX idx_exchange_rates_currencies ON exchange_rates(base_currency, target_currency);
CREATE INDEX idx_exchange_rates_timestamp ON exchange_rates(timestamp DESC);
CREATE INDEX idx_exchange_rates_lookup ON exchange_rates(base_currency, target_currency, timestamp DESC);

-- Create function to get latest exchange rate
CREATE OR REPLACE FUNCTION get_latest_exchange_rate(
    p_base_currency VARCHAR(3),
    p_target_currency VARCHAR(3)
)
RETURNS DECIMAL(20, 8) AS $$
DECLARE
    v_rate DECIMAL(20, 8);
BEGIN
    -- If currencies are the same, return 1
    IF p_base_currency = p_target_currency THEN
        RETURN 1.0;
    END IF;

    -- Get the most recent rate
    SELECT rate INTO v_rate
    FROM exchange_rates
    WHERE base_currency = p_base_currency
    AND target_currency = p_target_currency
    ORDER BY timestamp DESC
    LIMIT 1;

    -- If no rate found, try inverse rate
    IF v_rate IS NULL THEN
        SELECT 1.0 / rate INTO v_rate
        FROM exchange_rates
        WHERE base_currency = p_target_currency
        AND target_currency = p_base_currency
        ORDER BY timestamp DESC
        LIMIT 1;
    END IF;

    RETURN v_rate;
END;
$$ LANGUAGE plpgsql;

-- Create user preferences table for default currency
CREATE TABLE IF NOT EXISTS user_currency_preferences (
    user_id UUID PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    default_currency VARCHAR(3) NOT NULL DEFAULT 'USD',
    display_currency VARCHAR(3) NOT NULL DEFAULT 'USD',
    auto_convert BOOLEAN DEFAULT false,
    updated_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP
);

-- Add comments
COMMENT ON TABLE exchange_rates IS 'Historical exchange rates from various sources';
COMMENT ON TABLE user_currency_preferences IS 'User-specific currency display and conversion preferences';
COMMENT ON COLUMN user_currency_preferences.default_currency IS 'Default currency for new accounts';
COMMENT ON COLUMN user_currency_preferences.display_currency IS 'Currency to display amounts in dashboard';
COMMENT ON COLUMN user_currency_preferences.auto_convert IS 'Automatically convert transactions to display currency';

-- Create index
CREATE INDEX idx_user_currency_preferences_user ON user_currency_preferences(user_id);

-- Insert default preferences for existing users
INSERT INTO user_currency_preferences (user_id, default_currency, display_currency)
SELECT id, 'USD', 'USD'
FROM users
WHERE id NOT IN (SELECT user_id FROM user_currency_preferences);

-- Create function to set default preferences for new users
CREATE OR REPLACE FUNCTION create_default_currency_preferences()
RETURNS TRIGGER AS $$
BEGIN
    INSERT INTO user_currency_preferences (user_id, default_currency, display_currency)
    VALUES (NEW.id, 'USD', 'USD');
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- Create trigger for new users
CREATE TRIGGER trigger_create_currency_preferences
    AFTER INSERT ON users
    FOR EACH ROW
    EXECUTE FUNCTION create_default_currency_preferences();

-- Create view for account balances in user's display currency
CREATE OR REPLACE VIEW account_balances_converted AS
SELECT 
    a.id AS account_id,
    a.user_id,
    a.balance,
    a.currency AS account_currency,
    ucp.display_currency,
    CASE 
        WHEN a.currency = ucp.display_currency THEN a.balance
        ELSE a.balance * COALESCE(get_latest_exchange_rate(a.currency, ucp.display_currency), 1.0)
    END AS converted_balance
FROM accounts a
INNER JOIN user_currency_preferences ucp ON a.user_id = ucp.user_id;

COMMENT ON VIEW account_balances_converted IS 'Account balances converted to user display currency';
