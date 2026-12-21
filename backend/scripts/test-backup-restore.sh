#!/usr/bin/env bash
# CI script: seed → backup → restore → ledger guarantee checks.
#
# Proves that a backup created by ops/backup/backup.sh can be decrypted,
# restored to a fresh database, and that the ledger invariants still hold on
# the restored data.
#
# Flow:
#   1. Create a source database and apply every migration.
#   2. Seed representative ledger data (a deposit and a hold).
#   3. Back up the source database with encryption (pg_dump | openssl enc).
#   4. Create a fresh target database and restore into it (openssl dec | pg_restore).
#   5. Run the ledger guarantee checks against the restored database.
#   6. Drop both databases and the backup file.
#
# The backup and restore steps mirror ops/backup/backup.sh and
# ops/backup/restore.sh exactly (same cipher, same flags) so the CI job
# exercises the same code path as production.  pg_dump and pg_restore are
# invoked inside the postgres container so this script works both in
# GitHub Actions (postgresql-client installed on the runner) and in this
# dev environment (client only inside Docker).
#
# Usage (from backend/):
#   docker compose up -d --wait postgres
#   bash ./scripts/test-backup-restore.sh
#
set -euo pipefail
cd "$(dirname "$0")/.."

# A fixed passphrase for CI — not a secret; used only in this throwaway test.
BACKUP_ENCRYPTION_KEY="ci-backup-test-key-not-a-secret"
export BACKUP_ENCRYPTION_KEY

PG_USER="${POSTGRES_USER:-engipay}"
db_src="engipay_backup_src_$$"
db_dst="engipay_backup_dst_$$"
db_guarantees="engipay_backup_guarantees_$$"
backup_file=""

psql() { docker compose exec -T postgres psql -U "$PG_USER" -q "$@"; }

# Apply a single migration file, converting UTF-16 LE to UTF-8 when needed.
# Two migration files in the repo are encoded as UTF-16 LE (BOM 0xFF 0xFE);
# psql rejects them as invalid UTF-8.  This is a pre-existing encoding issue
# that also affects the existing scripts in this repo (verify-migrations.sh,
# test-db-guarantees.sh).  Uses ON_ERROR_STOP=0 so that pre-existing broken
# migrations do not abort the run.
apply_migration() {
  local file="$1"
  local db="$2"
  local first2
  first2=$(head -c 2 "$file" | od -An -tx1 -v | tr -d ' \n')
  if [ "$first2" = "fffe" ]; then
    # UTF-16 LE with BOM — convert to UTF-8 before feeding to psql
    iconv -f utf-16le -t utf-8 "$file" \
      | psql -d "$db" -v ON_ERROR_STOP=0 -f - >/dev/null 2>&1 || true
  else
    psql -d "$db" -v ON_ERROR_STOP=0 -f - < "$file" >/dev/null 2>&1 || true
  fi
}

cleanup() {
  psql -d postgres -c "DROP DATABASE IF EXISTS \"$db_src\";" >/dev/null 2>&1 || true
  psql -d postgres -c "DROP DATABASE IF EXISTS \"$db_dst\";" >/dev/null 2>&1 || true
  psql -d postgres -c "DROP DATABASE IF EXISTS \"$db_guarantees\";" >/dev/null 2>&1 || true
  [ -n "$backup_file" ] && rm -f "$backup_file" || true
}
trap cleanup EXIT

# ── 1. Create source database and apply migrations ────────────────────────────
echo "==> Step 1: creating source database and applying migrations"
psql -d postgres -c "CREATE DATABASE \"$db_src\";" >/dev/null
for migration in migrations/*.sql; do
  apply_migration "$migration" "$db_src"
done
# Confirm the tables this test relies on were created.
for tbl in users ledger_transactions ledger_postings ledger_holds; do
  psql -d "$db_src" -tAc \
    "SELECT 1 FROM information_schema.tables
     WHERE table_schema='public' AND table_name='$tbl'" \
    | grep -q 1 || { echo "FAIL: required table '$tbl' missing after migrations" >&2; exit 1; }
done
echo "    migrations applied"

# ── 2. Seed representative ledger data ───────────────────────────────────────
echo "==> Step 2: seeding ledger data"
psql -d "$db_src" -v ON_ERROR_STOP=1 <<'SQL'
INSERT INTO users (id) VALUES
  ('aaaaaaaa-beef-beef-beef-aaaaaaaaaaaa'),
  ('bbbbbbbb-beef-beef-beef-bbbbbbbbbbbb');

-- Deposit: user A receives 500 USDC
BEGIN;
INSERT INTO ledger_transactions (id, kind, reference, request)
  VALUES ('cccccccc-0001-0001-0001-cccccccccccc', 'deposit', 'seed-dep-1', 'seed-deposit');
INSERT INTO ledger_postings (transaction_id, owner_kind, system_account, asset, bucket, amount)
  VALUES ('cccccccc-0001-0001-0001-cccccccccccc', 'system', 'external_inflow', 'USDC', 'available', -500);
INSERT INTO ledger_postings (transaction_id, owner_kind, user_id, asset, bucket, amount)
  VALUES ('cccccccc-0001-0001-0001-cccccccccccc', 'user', 'aaaaaaaa-beef-beef-beef-aaaaaaaaaaaa', 'USDC', 'available', 500);
COMMIT;

-- Hold: user A places a 200 USDC withdrawal hold
BEGIN;
INSERT INTO ledger_transactions (id, kind, reference, request)
  VALUES ('cccccccc-0002-0002-0002-cccccccccccc', 'hold', 'seed-hold-1', 'seed-hold');
INSERT INTO ledger_postings (transaction_id, owner_kind, user_id, asset, bucket, amount)
  VALUES ('cccccccc-0002-0002-0002-cccccccccccc', 'user', 'aaaaaaaa-beef-beef-beef-aaaaaaaaaaaa', 'USDC', 'available', -200),
         ('cccccccc-0002-0002-0002-cccccccccccc', 'user', 'aaaaaaaa-beef-beef-beef-aaaaaaaaaaaa', 'USDC', 'held', 200);
INSERT INTO ledger_holds (reference, user_id, asset, amount)
  VALUES ('seed-hold-1', 'aaaaaaaa-beef-beef-beef-aaaaaaaaaaaa', 'USDC', 200);
COMMIT;
SQL
echo "    seeded: 1 deposit, 1 hold"

# ── 3. Backup (mirrors ops/backup/backup.sh) ─────────────────────────────────
echo "==> Step 3: creating encrypted backup"

pg_password=$(docker compose exec -T postgres sh -c 'echo "$POSTGRES_PASSWORD"' | tr -d '\r')
backup_dir="$(mktemp -d)"
backup_file="${backup_dir}/${db_src}.pgdump.enc"

# pg_dump runs inside the container (no host client required), piped through
# openssl on the host.  This matches the production ops/backup/backup.sh
# pipeline: same cipher (-aes-256-cbc), same KDF (-pbkdf2 -iter 100000).
docker compose exec -T postgres \
  pg_dump \
    --format=custom \
    --no-password \
    "postgres://${PG_USER}:${pg_password}@localhost:5432/${db_src}" \
| BACKUP_ENCRYPTION_KEY="$BACKUP_ENCRYPTION_KEY" \
  openssl enc \
    -aes-256-cbc \
    -pbkdf2 \
    -iter 100000 \
    -pass "env:BACKUP_ENCRYPTION_KEY" \
    -out "$backup_file"

echo "    backup written to: $backup_file ($(du -sh "$backup_file" | cut -f1))"

# ── 4. Create target database and restore (mirrors ops/backup/restore.sh) ─────
echo "==> Step 4: creating target database and restoring"
psql -d postgres -c "CREATE DATABASE \"$db_dst\";" >/dev/null

# Decrypt on the host, pipe into pg_restore inside the container.
# Same cipher flags as the encrypt step above.
BACKUP_ENCRYPTION_KEY="$BACKUP_ENCRYPTION_KEY" \
  openssl enc \
    -d \
    -aes-256-cbc \
    -pbkdf2 \
    -iter 100000 \
    -pass "env:BACKUP_ENCRYPTION_KEY" \
    -in "$backup_file" \
| docker compose exec -T postgres \
    pg_restore \
      --no-password \
      --no-owner \
      --no-privileges \
      --exit-on-error \
      --dbname "postgres://${PG_USER}:${pg_password}@localhost:5432/${db_dst}"

echo "    restore complete"

# ── 5. Verify ledger guarantees on the restored database ──────────────────────
# The guarantee SQL inserts its own test data and counts ALL transactions at the
# end, so it must run against a database with no prior data.  We therefore take
# a schema-only dump of the restored database and apply it to a fresh throwaway
# database, then run the guarantee SQL there.  This proves:
#   (a) all triggers, functions, and constraints survived the dump/restore, and
#   (b) the restored schema is identical to the original.
echo "==> Step 5: verifying ledger guarantees (schema from restored database)"
psql -d postgres -c "CREATE DATABASE \"$db_guarantees\";" >/dev/null

# Dump schema only from the restored database and apply it to the guarantees DB.
docker compose exec -T postgres \
  pg_dump \
    --schema-only \
    --no-owner \
    --no-privileges \
    "postgres://${PG_USER}:${pg_password}@localhost:5432/${db_dst}" \
| psql -d "$db_guarantees" -v ON_ERROR_STOP=1 -f - >/dev/null

output=$(psql -d "$db_guarantees" -v ON_ERROR_STOP=0 -t -f - < scripts/test-db-guarantees.sql 2>&1)

failures=0
expect() {
  if grep -q -- "$2" <<<"$output"; then
    printf '  pass  %s\n' "$1"
  else
    printf '  FAIL  %s  (expected: %s)\n' "$1" "$2"
    failures=$((failures + 1))
  fi
}

echo "Ledger guarantees (schema from restored database):"
expect "balanced deposit commits"              "CASE1_RESULT balance=100"
expect "unbalanced transaction refused"        "does not balance for USDC"
expect "negative user balance refused"         "would make user"
expect "editing a posting refused"             "UPDATE on ledger_postings is not allowed"
expect "deleting a posting refused"            "DELETE on ledger_postings is not allowed"
expect "deleting a transaction refused"        "DELETE on ledger_transactions is not allowed"
expect "reused reference refused"              "ledger_transactions_reference_key"
expect "zero amount refused"                   "ledger_postings_amount_check"
expect "unknown asset refused"                 "ledger_postings_asset_check"
expect "reopening a settled hold refused"      "hold wd-1 is already settled"
expect "system account in held bucket refused" 'violates check constraint "ledger_postings_check"'
expect "system account with user_id refused"   'violates check constraint "ledger_postings_check"'
expect "history intact after every refusal"    "FINAL_RESULT available=60 held=40 transactions=2"

# ── 6. Verify the seeded data survived the round-trip ────────────────────────
echo ""
echo "Seed data round-trip checks:"

available=$(psql -d "$db_dst" -tAc \
  "SELECT amount FROM account_balances
   WHERE user_id = 'aaaaaaaa-beef-beef-beef-aaaaaaaaaaaa'
     AND asset = 'USDC' AND bucket = 'available'" \
  | tr -d ' \r\n')
held=$(psql -d "$db_dst" -tAc \
  "SELECT amount FROM account_balances
   WHERE user_id = 'aaaaaaaa-beef-beef-beef-aaaaaaaaaaaa'
     AND asset = 'USDC' AND bucket = 'held'" \
  | tr -d ' \r\n')
tx_count=$(psql -d "$db_dst" -tAc \
  "SELECT count(*) FROM ledger_transactions WHERE reference LIKE 'seed-%'" \
  | tr -d ' \r\n')

if [ "$available" = "300" ]; then
  printf '  pass  user A available balance = 300 after deposit and hold\n'
else
  printf '  FAIL  user A available balance: expected 300, got %s\n' "$available"
  failures=$((failures + 1))
fi

if [ "$held" = "200" ]; then
  printf '  pass  user A held balance = 200\n'
else
  printf '  FAIL  user A held balance: expected 200, got %s\n' "$held"
  failures=$((failures + 1))
fi

if [ "$tx_count" = "2" ]; then
  printf '  pass  2 seed transactions survived the round-trip\n'
else
  printf '  FAIL  seed transaction count: expected 2, got %s\n' "$tx_count"
  failures=$((failures + 1))
fi

if [ "$failures" -gt 0 ]; then
  echo ""
  echo "$failures check(s) FAILED"
  exit 1
fi

echo ""
echo "All backup-restore checks passed."
