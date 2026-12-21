-- Add EURC (Circle's euro stablecoin on Base and Stellar) to asset CHECK constraints.
--
-- All statements are idempotent so re-running migrations on an already-migrated
-- database succeeds cleanly. `buy_orders` intentionally remains USDC-only.

ALTER TABLE ledger_postings DROP CONSTRAINT IF EXISTS ledger_postings_asset_check;
ALTER TABLE ledger_postings
    ADD CONSTRAINT ledger_postings_asset_check
    CHECK (asset IN ('ETH', 'USDC', 'BTC', 'XLM', 'EURC'));

ALTER TABLE ledger_holds DROP CONSTRAINT IF EXISTS ledger_holds_asset_check;
ALTER TABLE ledger_holds
    ADD CONSTRAINT ledger_holds_asset_check
    CHECK (asset IN ('ETH', 'USDC', 'BTC', 'XLM', 'EURC'));

ALTER TABLE fee_schedules DROP CONSTRAINT IF EXISTS fee_schedules_asset_check;
ALTER TABLE fee_schedules
    ADD CONSTRAINT fee_schedules_asset_check
    CHECK (asset IN ('ETH', 'USDC', 'BTC', 'XLM', 'EURC'));

ALTER TABLE quotes DROP CONSTRAINT IF EXISTS quotes_asset_check;
ALTER TABLE quotes
    ADD CONSTRAINT quotes_asset_check
    CHECK (asset IN ('ETH', 'USDC', 'BTC', 'XLM', 'EURC'));

ALTER TABLE payment_requests DROP CONSTRAINT IF EXISTS payment_requests_asset_check;
ALTER TABLE payment_requests
    ADD CONSTRAINT payment_requests_asset_check
    CHECK (asset IN ('XLM', 'ETH', 'USDC', 'BTC', 'EURC'));

ALTER TABLE payment_request_payments DROP CONSTRAINT IF EXISTS payment_request_payments_asset_check;
ALTER TABLE payment_request_payments
    ADD CONSTRAINT payment_request_payments_asset_check
    CHECK (asset IN ('XLM', 'ETH', 'USDC', 'BTC', 'EURC'));

ALTER TABLE withdrawals DROP CONSTRAINT IF EXISTS withdrawals_asset_check;
ALTER TABLE withdrawals
    ADD CONSTRAINT withdrawals_asset_check
    CHECK (asset IN ('XLM', 'ETH', 'USDC', 'BTC', 'EURC'));

ALTER TABLE p2p_money_requests DROP CONSTRAINT IF EXISTS p2p_money_requests_asset_check;
ALTER TABLE p2p_money_requests
    ADD CONSTRAINT p2p_money_requests_asset_check
    CHECK (asset IN ('XLM', 'ETH', 'USDC', 'BTC', 'EURC'));
