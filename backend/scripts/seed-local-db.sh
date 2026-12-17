#!/usr/bin/env bash
set -euo pipefail

# Seed script for a realistic local database.
# Safe to run twice (idempotent) and refuses to run against non-local databases.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BACKEND_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"

# Load environment if present (does not override already-set variables).
if [[ -f "${BACKEND_DIR}/.env" ]]; then
  set -a
  # shellcheck disable=SC1091
  source "${BACKEND_DIR}/.env"
  set +a
fi

DATABASE_URL="${DATABASE_URL:-}"

if [[ -z "${DATABASE_URL}" ]]; then
  echo "ERROR: DATABASE_URL is not set. Set it in the environment or backend/.env." >&2
  exit 1
fi

# Refuse to run against non-local databases.
is_local_db() {
  local url="$1"
  # Accept localhost / 127.0.0.1 / ::1 / 0.0.0.0 hosts, or unix socket paths.
  if [[ "${url}" =~ @(localhost|127\.0\.0\.1|\[::1\]|0\.0\.0\.0)(:|/|$) ]]; then
    return 0
  fi
  if [[ "${url}" =~ ^(postgres(ql)?://)?/(.*)$ ]]; then
    # Unix socket connection without host.
    return 0
  fi
  if [[ "${url}" =~ host=(localhost|127\.0\.0\.1|/tmp) ]]; then
    return 0
  fi
  return 1
}

if ! is_local_db "${DATABASE_URL}"; then
  echo "ERROR: Refusing to seed a non-local database." >&2
  echo "DATABASE_URL must point to localhost/127.0.0.1." >&2
  exit 1
fi

PSQL_BIN="${PSQL_BIN:-psql}"
if ! command -v "${PSQL_BIN}" >/dev/null 2>&1; then
  echo "ERROR: psql not found. Install PostgreSQL client tools or set PSQL_BIN." >&2
  exit 1
fi

echo "Seeding local database..."

"${PSQL_BIN}" "${DATABASE_URL}" -v ON_ERROR_STOP=1 <<'SQL'
BEGIN;

-- Deterministic IDs keep the seed idempotent: re-running updates/ignores
-- existing rows instead of duplicating them.

-- ---------------------------------------------------------------------------
-- Users
-- ---------------------------------------------------------------------------
INSERT INTO users (id, email, name, created_at, updated_at)
VALUES
  ('00000000-0000-4000-8000-000000000001', 'alice@example.com',   'Alice Anderson',  now() - interval '30 days', now()),
  ('00000000-0000-4000-8000-000000000002', 'bob@example.com',     'Bob Brown',       now() - interval '25 days', now()),
  ('00000000-0000-4000-8000-000000000003', 'carol@example.com',   'Carol Clark',     now() - interval '20 days', now()),
  ('00000000-0000-4000-8000-000000000004', 'dave@example.com',    'Dave Davis',      now() - interval '15 days', now())
ON CONFLICT (id) DO NOTHING;

-- ---------------------------------------------------------------------------
-- Balances in every asset
-- ---------------------------------------------------------------------------
INSERT INTO balances (id, user_id, asset, amount, created_at, updated_at)
SELECT
  md5(u.id::text || ':' || a.asset)::uuid,
  u.id,
  a.asset,
  a.amount,
  now(),
  now()
FROM (VALUES
  ('00000000-0000-4000-8000-000000000001'::uuid, 1000.00000000),
  ('00000000-0000-4000-8000-000000000002'::uuid,  500.00000000),
  ('00000000-0000-4000-8000-000000000003'::uuid,  250.00000000),
  ('00000000-0000-4000-8000-000000000004'::uuid,   75.00000000)
) AS u(id, amount)
CROSS JOIN (VALUES
  ('BTC'), ('ETH'), ('USDC'), ('USDT'), ('XLM')
) AS a(asset)
ON CONFLICT (id) DO NOTHING;

-- ---------------------------------------------------------------------------
-- Transfers
-- ---------------------------------------------------------------------------
INSERT INTO transfers (id, sender_id, recipient_id, asset, amount, status, created_at, updated_at)
VALUES
  ('00000000-0000-4000-8000-000000000101', '00000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-000000000002', 'BTC',  0.01000000, 'completed', now() - interval '10 days', now()),
  ('00000000-0000-4000-8000-000000000102', '00000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-000000000003', 'ETH',  0.50000000, 'completed', now() - interval '8 days',  now()),
  ('00000000-0000-4000-8000-000000000103', '00000000-0000-4000-8000-000000000003', '00000000-0000-4000-8000-000000000004', 'USDC', 25.00000000, 'pending',  now() - interval '2 days',  now()),
  ('00000000-0000-4000-8000-000000000104', '00000000-0000-4000-8000-000000000004', '00000000-0000-4000-8000-000000000001', 'XLM',  100.00000000,'failed',   now() - interval '1 day',   now())
ON CONFLICT (id) DO NOTHING;

-- ---------------------------------------------------------------------------
-- Payments
-- ---------------------------------------------------------------------------
INSERT INTO payments (id, user_id, asset, amount, status, reference, created_at, updated_at)
VALUES
  ('00000000-0000-4000-8000-000000000201', '00000000-0000-4000-8000-000000000001', 'USDC', 42.00000000, 'completed', 'seed-payment-1', now() - interval '6 days', now()),
  ('00000000-0000-4000-8000-000000000202', '00000000-0000-4000-8000-000000000002', 'USDT', 15.50000000, 'pending',   'seed-payment-2', now() - interval '3 days', now()),
  ('00000000-0000-4000-8000-000000000203', '00000000-0000-4000-8000-000000000003', 'BTC',  0.00200000,  'failed',    'seed-payment-3', now() - interval '1 day',  now())
ON CONFLICT (id) DO NOTHING;

-- ---------------------------------------------------------------------------
-- Money requests
-- ---------------------------------------------------------------------------
INSERT INTO money_requests (id, requester_id, payer_id, asset, amount, status, note, created_at, updated_at)
VALUES
  ('00000000-0000-4000-8000-000000000301', '00000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-000000000002', 'USDC', 20.00000000, 'pending',  'Dinner split', now() - interval '4 days', now()),
  ('00000000-0000-4000-8000-000000000302', '00000000-0000-4000-8000-000000000003', '00000000-0000-4000-8000-000000000004', 'ETH',  0.10000000, 'paid',     'Concert tickets', now() - interval '7 days', now()),
  ('00000000-0000-4000-8000-000000000303', '00000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-000000000001', 'XLM',  50.00000000, 'declined', 'Lunch', now() - interval '2 days', now())
ON CONFLICT (id) DO NOTHING;

-- ---------------------------------------------------------------------------
-- Withdrawals in each status
-- ---------------------------------------------------------------------------
INSERT INTO withdrawals (id, user_id, asset, amount, status, destination, created_at, updated_at)
VALUES
  ('00000000-0000-4000-8000-000000000401', '00000000-0000-4000-8000-000000000001', 'BTC',  0.00500000, 'pending',    'seed-dest-1', now() - interval '5 days', now()),
  ('00000000-0000-4000-8000-000000000402', '00000000-0000-4000-8000-000000000002', 'ETH',  0.25000000, 'processing', 'seed-dest-2', now() - interval '4 days', now()),
  ('00000000-0000-4000-8000-000000000403', '00000000-0000-4000-8000-000000000003', 'USDC', 100.00000000,'completed',  'seed-dest-3', now() - interval '9 days', now()),
  ('00000000-0000-4000-8000-000000000404', '00000000-0000-4000-8000-000000000004', 'USDT', 30.00000000, 'failed',     'seed-dest-4', now() - interval '3 days', now()),
  ('00000000-0000-4000-8000-000000000405', '00000000-0000-4000-8000-000000000001', 'XLM',  75.00000000, 'cancelled',  'seed-dest-5', now() - interval '2 days', now())
ON CONFLICT (id) DO NOTHING;

-- ---------------------------------------------------------------------------
-- A batch
-- ---------------------------------------------------------------------------
INSERT INTO batches (id, user_id, status, total_amount, asset, created_at, updated_at)
VALUES
  ('00000000-0000-4000-8000-000000000501', '00000000-0000-4000-8000-000000000001', 'completed', 150.00000000, 'USDC', now() - interval '12 days', now())
ON CONFLICT (id) DO NOTHING;

INSERT INTO batch_items (id, batch_id, recipient_id, asset, amount, status, created_at, updated_at)
VALUES
  ('00000000-0000-4000-8000-000000000601', '00000000-0000-4000-8000-000000000501', '00000000-0000-4000-8000-000000000002', 'USDC', 50.00000000, 'completed', now() - interval '12 days', now()),
  ('00000000-0000-4000-8000-000000000602', '00000000-0000-4000-8000-000000000501', '00000000-0000-4000-8000-000000000003', 'USDC', 50.00000000, 'completed', now() - interval '12 days', now()),
  ('00000000-0000-4000-8000-000000000603', '00000000-0000-4000-8000-000000000501', '00000000-0000-4000-8000-000000000004', 'USDC', 50.00000000, 'completed', now() - interval '12 days', now())
ON CONFLICT (id) DO NOTHING;

COMMIT;
SQL

echo "Done. Local database seeded."
</｜｜DSML｜｜ parameter>
</｜｜DSML｜｜ invoke>
</｜｜DSML｜｜ calls>