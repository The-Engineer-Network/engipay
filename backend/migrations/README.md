# Database Migrations

Migrations are applied in ascending numeric version order by `sqlx::migrate!`
(on API startup in `backend/crates/api/src/main.rs`) and by
`sqlx migrate run --source migrations` (in `backend/scripts/verify-migrations.sh`).

Every migration file **must** have a unique numeric prefix. Verify locally
without a running database:

```bash
cd backend
bash ./scripts/verify-migrations.sh --check-prefixes
```

## Repairing Duplicate Migration Prefixes (Issue #794)

Previously, six numeric prefixes were shared by multiple migration files:
`0002`, `0012`, `0018`, `0020`, `0021`, and `0022`.

Because `sqlx` 0.8.6 stores applied migrations in `_sqlx_migrations` keyed by
`version BIGINT PRIMARY KEY` and caches that table in a `HashMap` before
looping:

- On a **fresh** database, `sqlx` reads files in OS `read_dir()` order, applies
  whichever file it sees first per version, and fails with a duplicate primary
  key error on `_sqlx_migrations_pkey` for the next file sharing that version.
- On a database upgraded **incrementally** as PRs merged to `main`, the
  **first-merged** file won each `_sqlx_migrations.version` slot and later
  files sharing that prefix hit `VersionMismatch` or were never applied.

### Version Mapping

The first-merged file kept its original version so its existing
`_sqlx_migrations` row and checksum remain valid. File contents were not
modified, so SHA-384 checksums are unchanged for every renamed file.

| Old version | File | First merged on `main` | New version |
|---|---|---|---|
| `0002` | `0002_add_xlm.sql` | 2026-09-28 (PR #254) | `0002_add_xlm.sql` (kept) |
| `0002` | `0002_fee_schedules.sql` | 2026-10-20 (PR #569) | `0023_fee_schedules.sql` |
| `0012` | `0012_withdrawal_destinations.sql` | 2026-10-02 (PR #332) | `0012_withdrawal_destinations.sql` (kept) |
| `0012` | `0012_withdrawal_asset_chain.sql` | 2026-11-21 (PR #742) | `0024_withdrawal_asset_chain.sql` |
| `0018` | `0018_batch_payments.sql` | 2026-10-20 08:39 (PR #563) | `0018_batch_payments.sql` (kept) |
| `0018` | `0018_outbox.sql` | 2026-10-20 08:56 (PR #559) | `0025_outbox.sql` |
| `0018` | `0018_payment_request_partial.sql` | 2026-10-20 08:56 (PR #560) | `0026_payment_request_partial.sql` |
| `0020` | `0020_receipts.sql` | 2026-10-21 14:56 (PR #578) | `0020_receipts.sql` (kept) |
| `0020` | `0020_idempotency_keys.sql` | 2026-10-21 21:58 (PR #590) | `0027_idempotency_keys.sql` |
| `0021` | `0021_quote_price_sources.sql` | 2026-10-22 08:46 (PR #594) | `0021_quote_price_sources.sql` (kept) |
| `0021` | `0021_p2p_money_requests.sql` | 2026-10-22 08:47 (PR #596) | `0028_p2p_money_requests.sql` |
| `0021` | `0021_freeze.sql` | 2026-10-22 08:52 (PR #602) | `0029_freeze.sql` |
| `0022` | `0022_transfer_note.sql` | 2026-11-21 09:09 (PR #748) | `0022_transfer_note.sql` (kept) |
| `0022` | `0022_money_request_cancelled.sql` | 2026-11-21 09:09 (PR #748) | `0035_money_request_cancelled.sql` |

`0022_money_request_cancelled.sql` was moved to `0035` so it runs after
`0028_p2p_money_requests.sql`, which creates the `p2p_money_requests` table.
`0036_reconcile_duplicate_migrations.sql` idempotently ensures every object
from the formerly colliding files exists (and preserves `'cancelled'` alongside
`'partially_paid'` on `payment_requests_status_check` if `0026` ran after
`0030` on an existing database).

### Upgrading an Existing Local Database

#### Option 1: Drop and recreate (recommended for local dev)

```bash
cd backend
docker compose exec -T postgres psql -U "${POSTGRES_USER:-engipay}" -d postgres \
  -c "DROP DATABASE IF EXISTS engipay; CREATE DATABASE engipay;"
```

Then start the API or run `sqlx migrate run --source migrations`.

#### Option 2: Repair `_sqlx_migrations` in place

If you want to keep local data in a database migrated by `sqlx`, first inspect
which files currently occupy each version:

```sql
SELECT version, description, success
FROM _sqlx_migrations
WHERE version IN (2, 12, 18, 20, 21, 22)
ORDER BY version;
```

Then re-key any non-canonical duplicate row to its new unique version. Each
`UPDATE` is a no-op if that row is not present, and preserves the SHA-384
checksum because the renamed file contents were not modified:

```sql
BEGIN;

UPDATE _sqlx_migrations SET version = 23 WHERE version = 2  AND description = 'fee schedules';
UPDATE _sqlx_migrations SET version = 24 WHERE version = 12 AND description = 'withdrawal asset chain';
UPDATE _sqlx_migrations SET version = 25 WHERE version = 18 AND description = 'outbox';
UPDATE _sqlx_migrations SET version = 26 WHERE version = 18 AND description = 'payment request partial';
UPDATE _sqlx_migrations SET version = 27 WHERE version = 20 AND description = 'idempotency keys';
UPDATE _sqlx_migrations SET version = 28 WHERE version = 21 AND description = 'p2p money requests';
UPDATE _sqlx_migrations SET version = 29 WHERE version = 21 AND description = 'freeze';
UPDATE _sqlx_migrations SET version = 35 WHERE version = 22 AND description = 'money request cancelled';

COMMIT;
```

Finally, run the migrator (API startup or
`sqlx migrate run --source migrations`). Any previously skipped migrations
(`0023`–`0029`, `0035`, or any original version freed by the `UPDATE`s above)
and `0036_reconcile_duplicate_migrations.sql` will apply cleanly, leaving
every table, column, index, trigger, and constraint in place.

> **Note:** If your local database was populated with the old `psql -f` loop
> (before PR #743) and has no `_sqlx_migrations` table, use Option 1 (drop and
> recreate).
