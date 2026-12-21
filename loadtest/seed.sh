#!/usr/bin/env sh
set -eu

COMPOSE="docker compose -f docker-compose.yml -f ../loadtest/docker-compose.loadtest.yml"
$COMPOSE exec -T postgres psql -v ON_ERROR_STOP=1 \
  -U "${POSTGRES_USER:-engipay}" -d "${POSTGRES_DB:-engipay}" < ../loadtest/seed.sql
