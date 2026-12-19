-- Add fiat currency columns to buy_orders, bank_accounts and anchor_transactions.
-- Existing rows default to NGN.

ALTER TABLE buy_orders
    ADD COLUMN currency VARCHAR(3) NOT NULL DEFAULT 'NGN';

ALTER TABLE buy_orders
    ADD CONSTRAINT buy_orders_currency_check
        CHECK (currency IN ('NGN', 'GHS', 'KES'));

ALTER TABLE bank_accounts
    ADD COLUMN currency VARCHAR(3) NOT NULL DEFAULT 'NGN';

ALTER TABLE bank_accounts
    ADD CONSTRAINT bank_accounts_currency_check
        CHECK (currency IN ('NGN', 'GHS', 'KES'));

ALTER TABLE anchor_transactions
    ADD COLUMN currency VARCHAR(3) NOT NULL DEFAULT 'NGN';

ALTER TABLE anchor_transactions
    ADD CONSTRAINT anchor_transactions_currency_check
        CHECK (currency IN ('NGN', 'GHS', 'KES'));