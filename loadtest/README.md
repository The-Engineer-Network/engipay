# k6 load tests

These tests exercise balances, transaction history and USDC transfers against
local Docker Compose. The scripts use deterministic seed users and require a
local-only JWT secret.

## Start and seed the stack

From `backend/`:

```bash
export POSTGRES_PASSWORD='ci-only-not-a-secret'
export JWT_SECRET='loadtest-only-secret-change-me'
docker compose -f docker-compose.yml -f ../loadtest/docker-compose.loadtest.yml up -d --wait postgres api
```

After migrations finish, seed the deterministic users and ledger data:

```bash
cd backend
./../loadtest/seed.sh
```

The seed script is idempotent and can be rerun. To start from an empty database:

```bash
cd backend
POSTGRES_PASSWORD='ci-only-not-a-secret' JWT_SECRET='loadtest-only-secret-change-me' \
  docker compose -f docker-compose.yml -f ../loadtest/docker-compose.loadtest.yml down -v
POSTGRES_PASSWORD='ci-only-not-a-secret' JWT_SECRET='loadtest-only-secret-change-me' \
  docker compose -f docker-compose.yml -f ../loadtest/docker-compose.loadtest.yml up -d --wait postgres api
./../loadtest/seed.sh
```

PowerShell: set `$env:POSTGRES_PASSWORD` and `$env:JWT_SECRET`, run the Compose
commands, and then execute `..\loadtest\seed.ps1` from `backend/`.

## Run the tests

With k6 installed on the host:

```bash
k6 run loadtest/balances.js
k6 run loadtest/transactions.js
k6 run loadtest/transfers.js
```

Or run the scripts through the Compose helper service:

```bash
cd backend
JWT_SECRET='loadtest-only-secret-change-me' POSTGRES_PASSWORD='ci-only-not-a-secret' \
  docker compose -f docker-compose.yml -f ../loadtest/docker-compose.loadtest.yml run --rm k6 run /loadtest/balances.js
```

Substitute `transactions.js` or `transfers.js` for `balances.js`.

Set `BASE_URL` to a different API only for authorized test environments.
Production credentials must never be used with these scripts.

## Thresholds

Every script fails when:

- `http_req_failed` exceeds 1%; or
- `http_req_duration` p95 exceeds 500 ms.

The transfer script sends 0.0000001 USDC in alternating directions between the
deterministic seed users and gives every request a unique reference.

## Baseline

Local baseline workload: 75 seconds, 20 read VUs, and 10 transfer VUs, recorded
against the normal Compose API on a workstation with no competing load.

| Operation | p95 target | Error-rate target | Status |
|---|---:|---:|---|
| Balances | < 500 ms | < 1% | Threshold baseline |
| Transactions | < 500 ms | < 1% | Threshold baseline |
| Transfers | < 500 ms | < 1% | Threshold baseline |

Record actual `http_req_duration` p95 and `http_req_failed` values here after
a Docker host run. Do not compare results across differently sized hosts.
