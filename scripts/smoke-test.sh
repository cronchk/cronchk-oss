#!/usr/bin/env bash
# Smoke test of the install (T21). It builds and starts docker-compose.yml in
# its own Compose project, makes the first user with `cronchk create-user`,
# logs in with curl, makes an API key, sends a start and a success, finds the
# job on the dashboard, and reads /readyz and /metrics. At the end it removes
# the project, with its volume.
#
# It needs Docker with Compose and curl. Run it from any directory:
#   scripts/smoke-test.sh
set -euo pipefail

cd "$(dirname "$0")/.."

# The settings of the shell must not change the test install.
while IFS= read -r name; do
    unset "$name"
done < <(compgen -e | grep '^CRONCHK_' || true)

export COMPOSE_PROJECT_NAME=cronchk-smoke
export POSTGRES_PASSWORD=smoke-test-password
export CRONCHK_PORT=${CRONCHK_SMOKE_PORT:-18080}
export CRONCHK_PUBLIC_URL="http://localhost:${CRONCHK_PORT}"
export CRONCHK_CONFIG_FILE=./cronchk.toml.example
# Its own image name: the test never replaces the image of an install.
export CRONCHK_IMAGE=cronchk:smoke-test

BASE="http://127.0.0.1:${CRONCHK_PORT}"
EMAIL=smoke@example.com
PASSWORD=smoke-test-user-password
JOB=smoke-job
CURL_IMAGE=curlimages/curl:8.11.1

work=$(mktemp -d)
# Empty env files: the test does not read the .env or the engine.env of an
# install in this directory.
: >"$work/env"
export CRONCHK_ENGINE_ENV_FILE="$work/env"
export CRONCHK_METRICS_LISTEN=0.0.0.0:9464
compose() { docker compose --env-file "$work/env" -f docker-compose.yml "$@"; }
cleanup() {
    status=$?
    if [ "$status" -ne 0 ]; then
        echo "smoke test failed; the engine log:" >&2
        compose logs --no-color --tail 50 engine >&2 || true
    fi
    compose down --volumes --remove-orphans >/dev/null 2>&1 || true
    rm -rf "$work"
    exit "$status"
}
trap cleanup EXIT

step() { printf '== %s\n' "$*"; }
fail() { printf 'smoke test: %s\n' "$*" >&2; exit 1; }

step "build and start the install"
compose up --detach --build --wait

step "make the first user"
slug=$(printf '%s\n' "$PASSWORD" |
    compose exec -T engine /cronchk create-user --email "$EMAIL" --name "Smoke" \
        --organization "Smoke Org" --password-stdin)
[ -n "$slug" ] || fail "create-user printed no slug"

step "log in"
status=$(curl -sS -o /dev/null -w '%{http_code}' -c "$work/cookies" \
    --data-urlencode "email=$EMAIL" --data-urlencode "password=$PASSWORD" "$BASE/login")
[ "$status" = 303 ] || fail "log-in answered $status, not 303"

step "make an API key"
curl -fsS -o "$work/keys" -b "$work/cookies" --data-urlencode "name=smoke" "$BASE/o/$slug/keys" ||
    fail "the key form failed"
key=$(grep -oE 'ck_[a-z2-7]{40}' "$work/keys" | head -n 1 || true)
[ -n "$key" ] || fail "the keys page shows no new key"

step "send a start and a success"
for body in "{\"job\":\"$JOB\",\"expected_duration\":60,\"run_id\":\"r1\"}" \
    "{\"job\":\"$JOB\",\"event\":\"success\",\"run_id\":\"r1\"}"; do
    status=$(curl -sS -o "$work/ping" -w '%{http_code}' \
        -H "Authorization: Bearer $key" --data "$body" "$BASE/api/v1/ping")
    [ "$status" = 202 ] || fail "a ping answered $status: $(cat "$work/ping")"
done

step "find the job on the dashboard"
curl -fsS -o "$work/dashboard" -b "$work/cookies" "$BASE/o/$slug" ||
    fail "the dashboard did not load"
grep -q ">$JOB</a>" "$work/dashboard" || fail "the dashboard does not show $JOB"

step "read /readyz"
[ "$(curl -fsS "$BASE/readyz" || true)" = ok ] || fail "/readyz is not ok"

step "read /metrics on the Compose network"
metrics=$(docker run --rm --network "${COMPOSE_PROJECT_NAME}_default" "$CURL_IMAGE" \
    -fsS http://engine:9464/metrics) || fail "cannot read /metrics"
grep -q '^cronchk_ping_events_total{event="success"} 1$' <<<"$metrics" ||
    fail "/metrics has no success ping"
grep -q '^cronchk_db_stats_up 1$' <<<"$metrics" || fail "/metrics has no install stats"

step "the smoke test passed"
