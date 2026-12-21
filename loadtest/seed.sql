-- Deterministic users and balances for local k6 load tests.
-- Safe to run repeatedly against a fresh or existing local database.

INSERT INTO users (id, wallet_address)
VALUES
  ('11111111-1111-4111-8111-111111111111', '0x1111111111111111111111111111111111111111'),
  ('22222222-2222-4222-8222-222222222222', '0x2222222222222222222222222222222222222222')
ON CONFLICT (id) DO NOTHING;

INSERT INTO user_profiles (id, tier)
VALUES
  ('11111111-1111-4111-8111-111111111111', 0),
  ('22222222-2222-4222-8222-222222222222', 0)
ON CONFLICT (id) DO NOTHING;

UPDATE user_profiles SET tag = 'loadtest-a' WHERE id = '11111111-1111-4111-8111-111111111111';
UPDATE user_profiles SET tag = 'loadtest-b' WHERE id = '22222222-2222-4222-8222-222222222222';

-- Fund each seed user with 100 USDC (100 * 10,000,000 minor units).
INSERT INTO ledger_transactions (id, kind, reference, request)
SELECT 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', 'deposit', 'loadtest-seed-usdc-a', 'loadtest seed A'
WHERE NOT EXISTS (SELECT 1 FROM ledger_transactions WHERE reference = 'loadtest-seed-usdc-a');

INSERT INTO ledger_postings (transaction_id, owner_kind, user_id, system_account, asset, bucket, amount)
SELECT 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', 'system', NULL, 'external_inflow', 'USDC', 'available', -1000000000
WHERE NOT EXISTS (SELECT 1 FROM ledger_postings WHERE transaction_id = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa');

INSERT INTO ledger_postings (transaction_id, owner_kind, user_id, system_account, asset, bucket, amount)
SELECT 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', 'user', '11111111-1111-4111-8111-111111111111', NULL, 'USDC', 'available', 1000000000
WHERE NOT EXISTS (SELECT 1 FROM ledger_postings WHERE transaction_id = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa' AND owner_kind = 'user');

INSERT INTO ledger_transactions (id, kind, reference, request)
SELECT 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb', 'deposit', 'loadtest-seed-usdc-b', 'loadtest seed B'
WHERE NOT EXISTS (SELECT 1 FROM ledger_transactions WHERE reference = 'loadtest-seed-usdc-b');

INSERT INTO ledger_postings (transaction_id, owner_kind, user_id, system_account, asset, bucket, amount)
SELECT 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb', 'system', NULL, 'external_inflow', 'USDC', 'available', -1000000000
WHERE NOT EXISTS (SELECT 1 FROM ledger_postings WHERE transaction_id = 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb');

INSERT INTO ledger_postings (transaction_id, owner_kind, user_id, system_account, asset, bucket, amount)
SELECT 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb', 'user', '22222222-2222-4222-8222-222222222222', NULL, 'USDC', 'available', 1000000000
WHERE NOT EXISTS (SELECT 1 FROM ledger_postings WHERE transaction_id = 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb' AND owner_kind = 'user');

-- Add transaction history for the transactions endpoint.
INSERT INTO ramp_orders (
  id, user_id, direction, asset, crypto_amount, ngn_amount, rate, fee,
  partner, partner_ref, status, created_at
)
VALUES (
  'cccccccc-cccc-4ccc-8ccc-cccccccccccc',
  '11111111-1111-4111-8111-111111111111',
  'on_ramp', 'USDC', 10000000, 100.00, 10.00, 0,
  'loadtest', 'loadtest-ramp-a', 'completed', now()
)
ON CONFLICT (id) DO NOTHING;
