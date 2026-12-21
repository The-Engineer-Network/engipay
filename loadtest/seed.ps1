$ErrorActionPreference = 'Stop'
$composeArgs = @('-f', 'docker-compose.yml', '-f', '../loadtest/docker-compose.loadtest.yml')
$user = if ($env:POSTGRES_USER) { $env:POSTGRES_USER } else { 'engipay' }
$db = if ($env:POSTGRES_DB) { $env:POSTGRES_DB } else { 'engipay' }
Get-Content -Raw '..\loadtest\seed.sql' | docker compose @composeArgs exec -T postgres psql -v ON_ERROR_STOP=1 -U $user -d $db
