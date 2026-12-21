#!/usr/bin/env bash
# Logical backup of the EngiPay PostgreSQL database.
#
# Produces a single encrypted file:
#   <BACKUP_DIR>/<dbname>_<timestamp>.pgdump.enc
#
# The dump uses pg_dump custom format (-Fc), which is compressed and supports
# selective restore with pg_restore.  The file is then encrypted with
# AES-256-CBC + PBKDF2 (512 iterations of SHA-256) via openssl so it is safe
# to store on any object store without additional protection.
#
# No unencrypted bytes are written to disk — the pipeline is:
#   pg_dump | openssl enc > <file>
#
# Required tools: pg_dump (postgresql-client), openssl
# Required environment:
#   DATABASE_URL          postgres://user:pass@host:port/dbname
#   BACKUP_ENCRYPTION_KEY passphrase — long, random, never stored in code
# Optional environment:
#   BACKUP_DIR            directory to write the file (default: /var/backups/engipay)
#
# Usage:
#   BACKUP_ENCRYPTION_KEY="$(cat /run/secrets/backup_key)" \
#   DATABASE_URL="postgres://..." \
#   ./ops/backup/backup.sh
#
# The final line of stdout is the absolute path to the written file so callers
# can capture it:
#   out=$(./ops/backup/backup.sh)
#
set -euo pipefail

# ── Validate required environment ─────────────────────────────────────────────
: "${DATABASE_URL:?DATABASE_URL must be set}"
: "${BACKUP_ENCRYPTION_KEY:?BACKUP_ENCRYPTION_KEY must be set}"

BACKUP_DIR="${BACKUP_DIR:-/var/backups/engipay}"
mkdir -p "$BACKUP_DIR"

# ── Derive a safe filename ────────────────────────────────────────────────────
# Strip the scheme and credentials to get  host:port/dbname, then take only
# the final segment (the database name), then remove any ?querystring.
db_name="${DATABASE_URL##*/}"
db_name="${db_name%%\?*}"
# Replace any characters that are unsafe in filenames.
db_name="${db_name//[^a-zA-Z0-9_-]/_}"

timestamp=$(date -u +%Y%m%dT%H%M%SZ)
out_file="${BACKUP_DIR}/${db_name}_${timestamp}.pgdump.enc"

# ── Dump and encrypt in one pipeline ─────────────────────────────────────────
echo "[backup] dumping '${db_name}' → ${out_file}" >&2
pg_dump \
  --format=custom \
  --no-password \
  "${DATABASE_URL}" \
| openssl enc \
    -aes-256-cbc \
    -pbkdf2 \
    -iter 100000 \
    -pass "env:BACKUP_ENCRYPTION_KEY" \
    -out "${out_file}"

size=$(du -sh "${out_file}" | cut -f1)
echo "[backup] complete: ${size} → ${out_file}" >&2

# Print the path so callers can capture it.
echo "${out_file}"
