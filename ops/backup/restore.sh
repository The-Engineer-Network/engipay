#!/usr/bin/env bash
# Restore an EngiPay database backup produced by ops/backup/backup.sh.
#
# Steps:
#   1. Decrypt the .pgdump.enc file with the same key used during backup.
#   2. Stream the decrypted dump into pg_restore on the target database.
#
# The target database must already exist and be empty (or accept --clean).
# The restore uses --no-owner --role-mismatch=ignore so it works against a
# database whose owner differs from the original — the typical case when
# restoring to a fresh CI or staging environment.
#
# Required tools: pg_restore (postgresql-client), openssl
# Required environment:
#   BACKUP_FILE           absolute path to the .pgdump.enc file to restore
#   DATABASE_URL          postgres://user:pass@host:port/dbname  (target)
#   BACKUP_ENCRYPTION_KEY the passphrase used when the backup was created
#
# Usage:
#   BACKUP_FILE=/path/to/engipay_20260101T000000Z.pgdump.enc \
#   DATABASE_URL="postgres://engipay:secret@localhost:5432/engipay_restore" \
#   BACKUP_ENCRYPTION_KEY="$(cat /run/secrets/backup_key)" \
#   ./ops/backup/restore.sh
#
set -euo pipefail

# ── Validate required environment ─────────────────────────────────────────────
: "${BACKUP_FILE:?BACKUP_FILE must be set}"
: "${DATABASE_URL:?DATABASE_URL must be set}"
: "${BACKUP_ENCRYPTION_KEY:?BACKUP_ENCRYPTION_KEY must be set}"

if [ ! -f "${BACKUP_FILE}" ]; then
  echo "[restore] ERROR: BACKUP_FILE '${BACKUP_FILE}' not found" >&2
  exit 1
fi

# ── Decrypt and restore in one pipeline ──────────────────────────────────────
echo "[restore] restoring '${BACKUP_FILE}' → ${DATABASE_URL}" >&2
openssl enc \
  -d \
  -aes-256-cbc \
  -pbkdf2 \
  -iter 100000 \
  -pass "env:BACKUP_ENCRYPTION_KEY" \
  -in "${BACKUP_FILE}" \
| pg_restore \
    --no-password \
    --no-owner \
    --no-privileges \
    --exit-on-error \
    --dbname "${DATABASE_URL}"

echo "[restore] complete" >&2
