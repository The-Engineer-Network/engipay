# Database Backup and Restore Runbook

This runbook covers every step needed to back up the EngiPay PostgreSQL database, verify that backups are usable, and recover from a failure. It is written for the hosting choice described in the [infrastructure notes](#hosting-choice-supabase--managed-postgres) section at the bottom.

---

## Overview

The ledger is the source of truth for every balance. A backup that has never been restored is not a backup. This runbook therefore treats the restore procedure as the primary thing to understand, and treats the backup procedure as the prerequisite.

**What we back up:** the full logical contents of the `engipay` database using `pg_dump --format=custom`. This format captures all tables, views, triggers, functions, and constraints, so a restore recreates an identical schema and all data.

**Encryption:** every backup file is AES-256-CBC encrypted with a passphrase before it leaves the host. No unencrypted dump file ever touches disk or object storage.

**Verification:** a CI job (`backup-restore`) seeds a database, backs it up, restores the dump to a fresh database, and runs the full ledger guarantee checks on the restore. The job must pass before any PR is merged.

---

## Scripts

| Script | Purpose |
|--------|---------|
| `ops/backup/backup.sh` | Dump and encrypt the database |
| `ops/backup/restore.sh` | Decrypt and restore a backup file |
| `backend/scripts/test-backup-restore.sh` | CI: seed → backup → restore → guarantee checks |

---

## Encryption Key Management

The encryption key is a long random passphrase. **Never store it in code or in a `.env` file that is committed.**

### Generating a key

```bash
openssl rand -base64 48
```

### Where to store it

| Environment | Storage |
|-------------|---------|
| Production | A secrets manager (e.g., AWS Secrets Manager, GCP Secret Manager, HashiCorp Vault). Inject as `BACKUP_ENCRYPTION_KEY` at runtime. |
| Staging | The same secrets manager under a different path. |
| Local development | Your shell's secret store or a local `.env` that is git-ignored. Never the backend `.env.example`. |

Rotate the key annually or immediately after any suspected compromise. After rotation, old backups remain decryptable only with the old key — keep a record of which key encrypted which backup.

---

## Taking a Backup

### Prerequisites

- `pg_dump` (postgresql-client 16 or later) is installed on the machine running the script.
- `openssl` is installed (ships with every Linux distribution and macOS).
- `DATABASE_URL` and `BACKUP_ENCRYPTION_KEY` are set in the environment.
- The backup directory is writable.

### Steps

```bash
export DATABASE_URL="postgres://engipay:<password>@<host>:5432/engipay"
export BACKUP_ENCRYPTION_KEY="$(your-secret-manager-cli get backup-key)"
export BACKUP_DIR="/mnt/backups/engipay"

bash ops/backup/backup.sh
```

The script prints the path to the written file on stdout. Example output:

```
[backup] dumping 'engipay' → /mnt/backups/engipay/engipay_20260601T120000Z.pgdump.enc
[backup] complete: 4.2M → /mnt/backups/engipay/engipay_20260601T120000Z.pgdump.enc
/mnt/backups/engipay/engipay_20260601T120000Z.pgdump.enc
```

The file is safe to upload to any object store (S3, GCS, Azure Blob Storage) immediately after creation.

### Scheduling backups

For continuous production databases, run backups at least once per day via a cron job or a scheduled cloud function. Example crontab entry:

```cron
0 2 * * * BACKUP_ENCRYPTION_KEY="$(cat /run/secrets/backup_key)" DATABASE_URL="$(cat /run/secrets/db_url)" BACKUP_DIR=/mnt/backups/engipay /app/ops/backup/backup.sh >> /var/log/engipay-backup.log 2>&1
```

Upload the resulting file to object storage and delete local copies older than 7 days.

---

## Restoring from a Backup

### When to restore

- Disaster recovery: the primary database is unrecoverable.
- Point-in-time recovery: restoring to a specific backup to investigate data loss.
- Testing: verifying that a backup is valid (do this regularly, and always before you need it).

### Prerequisites

- `pg_restore` (postgresql-client 16 or later) is installed.
- `openssl` is installed.
- The target database exists and is reachable.
- You have the `BACKUP_ENCRYPTION_KEY` that was active when the backup was created.

### Steps

**1. Create a fresh target database** (skip if restoring in-place):

```bash
psql -U postgres -c "CREATE DATABASE engipay_restored;"
```

**2. Set environment variables:**

```bash
export BACKUP_FILE="/path/to/engipay_20260601T120000Z.pgdump.enc"
export DATABASE_URL="postgres://engipay:<password>@<host>:5432/engipay_restored"
export BACKUP_ENCRYPTION_KEY="$(your-secret-manager-cli get backup-key)"
```

**3. Run the restore script:**

```bash
bash ops/backup/restore.sh
```

The script prints progress to stderr and exits non-zero on any error.

**4. Verify the restore:**

After the restore completes, verify the data is coherent:

```bash
# Count of ledger transactions (should match the source)
psql "$DATABASE_URL" -c "SELECT count(*) FROM ledger_transactions;"

# Account balances (no negative balances should exist)
psql "$DATABASE_URL" -c "
  SELECT user_id, asset, bucket, SUM(amount) AS balance
  FROM ledger_postings
  WHERE owner_kind = 'user'
  GROUP BY user_id, asset, bucket
  HAVING SUM(amount) < 0;
"

# Triggers and functions are present (the schema came with the data)
psql "$DATABASE_URL" -c "
  SELECT trigger_name FROM information_schema.triggers
  WHERE trigger_schema = 'public'
  ORDER BY trigger_name;
"
```

**5. Point the application at the restored database:**

Update `DATABASE_URL` in the application's deployment configuration and restart the service. If you are restoring to the same host, rename or swap the databases rather than changing the URL.

---

## Verifying a Backup Without Restoring to Production

Run the backup-restore CI script against the development Docker stack:

```bash
cd backend
echo "POSTGRES_PASSWORD=ci-only-not-a-secret" > .env
docker compose up -d --wait postgres
bash ./scripts/test-backup-restore.sh
```

The script creates two throwaway databases, exercises a full backup-restore cycle, runs the ledger guarantee checks on the restored database, and drops everything when it finishes.

---

## Point-in-Time Recovery

The scripts above give you logical backups: the state of the database at the moment `pg_dump` ran. For point-in-time recovery (restoring to any moment between two scheduled backups) you need WAL archiving. The procedure depends on your hosting choice.

### Hosting choice: Supabase / Managed Postgres

Supabase projects on the Pro plan and above include continuous WAL-based backups. Point-in-time recovery is available from the Supabase dashboard:

1. Open the project → **Database** → **Backups**.
2. Under **Point in Time Recovery**, choose the target timestamp and click **Restore**.
3. Supabase applies WAL segments to the base backup to roll forward to the chosen moment.
4. After restore completes, verify balances and trigger presence as described in [Restoring from a Backup](#restoring-from-a-backup) step 4.

Supabase retains WAL for 7 days on Pro and 30 days on Enterprise.

### Self-managed Postgres (e.g., EC2 or bare metal)

Enable WAL archiving in `postgresql.conf`:

```ini
wal_level = replica
archive_mode = on
archive_command = 'aws s3 cp %p s3://your-wal-bucket/wal/%f'
archive_timeout = 300
```

To recover to a point in time:

1. Stop the database.
2. Restore the most recent base backup (using `ops/backup/restore.sh`) to a fresh data directory.
3. Write a `recovery.conf` (Postgres 11 and earlier) or set `recovery_target_time` in `postgresql.conf` (Postgres 12+):

```ini
restore_command = 'aws s3 cp s3://your-wal-bucket/wal/%f %p'
recovery_target_time = '2026-06-01 11:45:00 UTC'
recovery_target_action = promote
```

4. Touch `recovery.signal` in the data directory (Postgres 12+).
5. Start Postgres. It will apply WAL segments up to the target time, then promote to a writable primary.
6. Verify the restore as described above.

### RDS / Aurora

RDS automated backups and Aurora continuous backups support point-in-time recovery natively:

```bash
# Restore RDS instance to a specific time
aws rds restore-db-instance-to-point-in-time \
  --source-db-instance-identifier engipay-prod \
  --target-db-instance-identifier engipay-pitr-$(date +%Y%m%d) \
  --restore-time 2026-06-01T11:45:00Z
```

After the restore completes, run the verification steps above before promoting the instance.

---

## Retention Policy

| Backup type | Minimum retention |
|-------------|------------------|
| Daily logical backup (this runbook) | 30 days |
| WAL / continuous backup | 7 days (Pro) or 30 days (Enterprise) |

Delete backups older than the retention window to control storage costs. Automate deletion with lifecycle rules on the object store (S3 Object Lifecycle, GCS Object Lifecycle Management).

---

## Checklist: Before Declaring a Restore Complete

- [ ] `pg_restore` exited with code 0.
- [ ] `SELECT count(*) FROM ledger_transactions` matches the source (or is consistent with the backup timestamp).
- [ ] No rows returned by the negative-balance query above.
- [ ] All expected triggers are present (`ledger_transactions_append_only`, `ledger_postings_append_only`, `ledger_holds_transition`, `ledger_postings_balanced`).
- [ ] Application connects and health check passes.
- [ ] At least one read-only query against `account_balances` returns expected data for a known account.
