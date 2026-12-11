#!/usr/bin/env bash
# Load test of an install (T23). For each job count, it starts a clean
# docker-compose.yml install in its own Compose project, makes the first user
# and an API key, and runs the load test tool (crates/loadtest) in a
# container on the Compose network. Then it reads the checker delay of each
# Late run and the size of the database. docs/capacity.md has the method.
#
# It writes the report to target/load-test/<time>/report.md, the error output
# of the run to run.log, and the end of the engine log to engine.log after a
# failure. It needs Docker with Compose and curl. Each job count takes some
# minutes.
#
# Usage:
#   scripts/load-test.sh [job count ...]    (default: 1000 10000 100000)
#   LOADTEST_ARGS="--rate 1000" scripts/load-test.sh 1000
# LOADTEST_ARGS gives more arguments to the tool (`--help` lists them). The
# script gives --jobs (from the job counts), --url, --metrics-url and
# --check-interval (check_interval_seconds of scripts/load-test.toml, else 5)
# itself.
#
# A separate box: set LOADTEST_DOCKER_CONTEXT (the Docker context of the box)
# and LOADTEST_BOX_ADDRESS (the address of the box). The install then runs on
# the box, with scripts/load-test.box.yml (the ports 18090 and 19464 on each
# address of the box: use a box on a private network). The tool runs outside
# the box, so it uses no CPU of the box: by default on this machine (built
# with cargo), or in a container on LOADTEST_TOOL_CONTEXT. Either one must
# reach the box address. The script builds the images on the Docker of this
# machine and copies them to the other contexts, so each one must have the
# CPU architecture of this Docker. The box must see this folder at the same
# path, for the config file (a Colima VM mounts the home folder). On macOS, a
# program on this machine needs the Local Network permission to reach a VM
# address. Do not use 127.0.0.1 and the ports that Colima forwards: the
# forward runs in the box and uses its CPU. docs/capacity.md has an example.
set -euo pipefail

cd "$(dirname "$0")/.."

counts=("$@")
[ "${#counts[@]}" -gt 0 ] || counts=(1000 10000 100000)
# The tool needs 200 jobs or more; scripts/load-test.toml allows 100,000.
for jobs in "${counts[@]}"; do
    case $jobs in
    '' | *[!0-9]* | 0*)
        echo "load test: '$jobs' is not a job count" >&2
        exit 2
        ;;
    esac
    if [ "$jobs" -lt 200 ] || [ "$jobs" -gt 100000 ]; then
        echo "load test: use a job count from 200 to 100000, not $jobs" >&2
        exit 2
    fi
done
read -r -a tool_args <<<"${LOADTEST_ARGS:-}"
for arg in ${tool_args[@]+"${tool_args[@]}"}; do
    case $arg in
    --jobs* | --url* | --metrics-url* | --check-interval*)
        echo "load test: the script sets ${arg%%=*}; remove it from LOADTEST_ARGS" >&2
        exit 2
        ;;
    esac
done

box_context=${LOADTEST_DOCKER_CONTEXT:-}
box_address=${LOADTEST_BOX_ADDRESS:-}
tool_context=${LOADTEST_TOOL_CONTEXT:-}
if { [ -n "$box_context" ] && [ -z "$box_address" ]; } ||
    { [ -z "$box_context" ] && [ -n "$box_address" ]; }; then
    echo "load test: set LOADTEST_DOCKER_CONTEXT and LOADTEST_BOX_ADDRESS together" >&2
    exit 2
fi
if [ -n "$tool_context" ] && [ -z "$box_context" ]; then
    echo "load test: LOADTEST_TOOL_CONTEXT needs LOADTEST_DOCKER_CONTEXT and LOADTEST_BOX_ADDRESS" >&2
    exit 2
fi

# The settings of the shell must not change the test install.
while IFS= read -r name; do
    unset "$name"
done < <(compgen -e | grep '^CRONCHK_' || true)

export COMPOSE_PROJECT_NAME=cronchk-load
export POSTGRES_PASSWORD=load-test-password
export CRONCHK_PORT=${LOADTEST_PORT:-18081}
export CRONCHK_CONFIG_FILE=./scripts/load-test.toml
# The check interval of the install: the tool uses it for its wait times.
check_interval=$(sed -n 's/^check_interval_seconds *= *\([0-9][0-9]*\).*/\1/p' \
    "$CRONCHK_CONFIG_FILE")
check_interval=${check_interval:-5}
export CRONCHK_METRICS_LISTEN=0.0.0.0:9464
# Its own image names: the test never replaces the image of an install.
export CRONCHK_IMAGE=cronchk:load-test
TOOL_IMAGE=cronchk-loadtest:local
# The open file limit for the tool when it runs on this machine.
TOOL_OPEN_FILES=4096

# The Docker of the install, its Compose files, and the URLs of the engine:
# for the log-in on this machine (BASE), and for the tool.
docker_args=()
compose_files=(-f docker-compose.yml)
if [ -n "$box_context" ]; then
    docker_args=(--context "$box_context")
    compose_files+=(-f scripts/load-test.box.yml)
    BASE="http://${box_address}:${LOADTEST_BOX_PORT:-18090}"
    tool_url=$BASE
    tool_metrics_url="http://${box_address}:${LOADTEST_BOX_METRICS_PORT:-19464}/metrics"
else
    BASE="http://127.0.0.1:${CRONCHK_PORT}"
    tool_url=http://engine:8080
    tool_metrics_url=http://engine:9464/metrics
fi
export CRONCHK_PUBLIC_URL=$BASE
EMAIL=load@example.com
# A new password for each run: in box mode, the log-in page is open on each
# address of the box.
PASSWORD=$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')

out="target/load-test/$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$out"
report="$out/report.md"
# Keep the error output (the progress and the errors) in a file too. Bash
# starts a process substitution with SIGINT ignored, so tee lives through
# Ctrl-C and cleanup can still write (tested with bash 3.2 and 5.3). Do not
# add `trap '' INT` to it: with bash 5.3, tee then dies on Ctrl-C.
exec 2> >(tee -a "$out/run.log" >&2)
tee_pid=${!:-}

work=$(mktemp -d)
# Empty env files: the test does not read the .env or the engine.env of an
# install in this directory.
: >"$work/env"
export CRONCHK_ENGINE_ENV_FILE="$work/env"
compose() {
    docker ${docker_args[@]+"${docker_args[@]}"} compose --env-file "$work/env" \
        "${compose_files[@]}" "$@"
}
cleanup() {
    status=$?
    if [ "$status" -ne 0 ]; then
        echo "load test failed; the end of the engine log is in $out/engine.log:" >&2
        compose logs --no-color --tail 300 engine >"$out/engine.log" 2>&1 || true
        tail -n 30 "$out/engine.log" >&2 || true
    fi
    compose down --volumes --remove-orphans >/dev/null 2>&1 || true
    rm -rf "$work"
    # Close the pipe to tee, and give tee some time to write the last lines:
    # they must come before the prompt of the shell.
    exec 2>/dev/null
    if [ -n "$tee_pid" ]; then
        for _ in 1 2 3 4 5 6 7 8 9 10; do
            kill -0 "$tee_pid" 2>/dev/null || break
            sleep 0.1
        done
    fi
    exit "$status"
}
trap cleanup EXIT

step() { printf '== %s\n' "$*" >&2; }
fail() { printf 'load test: %s\n' "$*" >&2; exit 1; }
psql_lines() { compose exec -T postgres psql -U cronchk -d cronchk -X -At -c "$1"; }
# The images build on the Docker of this machine: a Docker context that runs
# one must have the same CPU architecture.
same_architecture() {
    local here there
    here=$(docker info --format '{{.Architecture}}') || fail "cannot read the Docker of this machine"
    there=$(docker --context "$1" info --format '{{.Architecture}}') ||
        fail "cannot read the Docker context $1"
    [ "$here" = "$there" ] ||
        fail "the Docker context $1 is $there, but the images build here for $here"
}

# The host and the Docker machine, for the report.
machine() {
    local cpu cores memory os
    if [ "$(uname -s)" = Darwin ]; then
        cpu=$(sysctl -n machdep.cpu.brand_string)
        cores=$(sysctl -n hw.ncpu)
        memory=$(($(sysctl -n hw.memsize) / 1024 / 1024 / 1024))
        os="macOS $(sw_vers -productVersion)"
    else
        cpu=$(grep -m 1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ //') ||
            cpu=$(uname -m)
        cores=$(nproc)
        memory=$(($(awk '/MemTotal/ {print $2}' /proc/meminfo) / 1024 / 1024))
        os=$(uname -sr)
    fi
    printf -- '- Host: %s, %s CPUs, %s GiB memory, %s.\n' "$cpu" "$cores" "$memory" "$os"
    docker ${docker_args[@]+"${docker_args[@]}"} info --format \
        '- Docker of the install: {{.ServerVersion}} on {{.OperatingSystem}} ({{.Architecture}}), {{.NCPU}} CPUs and {{.MemTotal}} bytes of memory.'
    if [ -n "$box_context" ]; then
        printf -- '- The install runs on the box (Docker context %s, address %s).\n' \
            "$box_context" "$box_address"
        if [ -n "$tool_context" ]; then
            docker --context "$tool_context" info --format \
                '- The tool runs on another Docker: {{.ServerVersion}}, {{.NCPU}} CPUs and {{.MemTotal}} bytes of memory.'
        else
            printf -- '- The tool runs on the host.\n'
        fi
    else
        printf -- '- The install and the tool run on the same Docker machine.\n'
    fi
}

# The checker delay of each first Late alarm: the alert time minus the run
# deadline. The run names tell the test (crates/loadtest): `late-<job>` for
# the steady load and `batch-<job>` for the Late batch. Other Late runs (such
# as a run whose success failed) get their own row.
LATE_DELAY_SQL="
SELECT format('| %s | %s | %s | %s | %s |', test, count(*),
              round(percentile_cont(0.5) WITHIN GROUP (ORDER BY delay)::numeric, 2),
              round(percentile_cont(0.99) WITHIN GROUP (ORDER BY delay)::numeric, 2),
              round(max(delay)::numeric, 2))
FROM (SELECT CASE WHEN r.run_id LIKE 'batch-%' THEN 'Late batch'
                  WHEN r.run_id LIKE 'late-%' THEN 'Steady load'
                  ELSE 'Other runs' END AS test,
             extract(epoch FROM a.created_at - r.deadline) AS delay
      FROM alerts a
      JOIN runs r ON r.organization_id = a.organization_id AND r.id = a.run_number
      WHERE a.kind = 'late' AND a.alarm_number = 1) AS late
GROUP BY test ORDER BY test DESC;"

DATABASE_SQL="
SELECT format('Database at the end: %s, %s jobs, %s runs, %s alerts.',
              pg_size_pretty(pg_database_size(current_database())),
              (SELECT count(*) FROM jobs), (SELECT count(*) FROM runs),
              (SELECT count(*) FROM alerts));"

if [ -n "$box_context" ]; then
    same_architecture "$box_context"
    [ -z "$tool_context" ] || same_architecture "$tool_context"
fi

step "build the engine image and the tool"
# The images build on the Docker of this machine, also for a box: a small box
# is too slow for a Rust build.
docker compose --env-file "$work/env" -f docker-compose.yml build engine
# The key goes in the environment, not on the command line. In a container,
# --init stops the tool on Ctrl-C: the tool is PID 1 and has no signal
# handler.
if [ -n "$box_context" ]; then
    step "copy the engine image to the box"
    docker save "$CRONCHK_IMAGE" | docker --context "$box_context" load
    if [ -n "$tool_context" ]; then
        docker build -f scripts/load-test.Dockerfile -t "$TOOL_IMAGE" .
        step "copy the tool image to $tool_context"
        docker save "$TOOL_IMAGE" | docker --context "$tool_context" load
        tool=(docker --context "$tool_context" run --rm --init -e CRONCHK_LOADTEST_KEY
            "$TOOL_IMAGE")
    else
        cargo build --release --locked -p cronchk-loadtest
        target_dir=$(cargo metadata --format-version 1 --no-deps |
            sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
        tool=("$target_dir/release/cronchk-loadtest")
        [ -x "${tool[0]}" ] || fail "cannot find the tool at ${tool[0]}"
        # The tool can hold up to 768 connections (256 requests in flight and
        # 512 idle connections). A macOS shell often allows only 256 open
        # files.
        open_files=$(ulimit -Sn)
        if [ "$open_files" != unlimited ] && [ "$open_files" -lt "$TOOL_OPEN_FILES" ]; then
            ulimit -Sn "$TOOL_OPEN_FILES" ||
                fail "cannot set the open file limit (ulimit -n) to $TOOL_OPEN_FILES; it is $open_files"
        fi
    fi
else
    docker build -f scripts/load-test.Dockerfile -t "$TOOL_IMAGE" .
    tool=(docker run --rm --init --network "${COMPOSE_PROJECT_NAME}_default"
        -e CRONCHK_LOADTEST_KEY "$TOOL_IMAGE")
fi

{
    printf '# cronchk load test\n\n'
    printf -- '- Date: %s.\n' "$(date -u '+%Y-%m-%d %H:%M UTC')"
    machine
    printf -- '- Settings: scripts/load-test.toml; the other settings have their defaults.\n'
    printf -- '- Tool arguments: %s.\n' "${LOADTEST_ARGS:-none}"
} >"$report"

first=1
for jobs in "${counts[@]}"; do
    step "start a clean install for $jobs jobs"
    compose down --volumes --remove-orphans >/dev/null 2>&1 || true
    compose up --detach --wait
    if [ "$first" = 1 ]; then
        first=0
        engine=$(compose exec -T engine /cronchk --version) || fail "cannot read the engine version"
        database=$(compose exec -T postgres postgres --version) ||
            fail "cannot read the Postgres version"
        printf -- '- Engine: %s.\n- Database: %s, default settings.\n\n' \
            "$engine" "$database" >>"$report"
    fi

    step "make the first user and an API key"
    slug=$(printf '%s\n' "$PASSWORD" |
        compose exec -T engine /cronchk create-user --email "$EMAIL" --name "Load" \
            --organization "Load Org" --password-stdin)
    [ -n "$slug" ] || fail "create-user printed no slug"
    rm -f "$work/cookies"
    status=$(curl -sS -o /dev/null -w '%{http_code}' -c "$work/cookies" \
        --data-urlencode "email=$EMAIL" --data-urlencode "password=$PASSWORD" "$BASE/login")
    [ "$status" = 303 ] || fail "log-in answered $status, not 303"
    curl -fsS -o "$work/keys" -b "$work/cookies" --data-urlencode "name=load" \
        "$BASE/o/$slug/keys" || fail "the key form failed"
    CRONCHK_LOADTEST_KEY=$(grep -oE 'ck_[a-z2-7]{40}' "$work/keys" | head -n 1 || true)
    [ -n "$CRONCHK_LOADTEST_KEY" ] || fail "the keys page shows no new key"
    export CRONCHK_LOADTEST_KEY

    step "run the load test tool with $jobs jobs"
    "${tool[@]}" --jobs "$jobs" --url "$tool_url" --metrics-url "$tool_metrics_url" \
        --check-interval "$check_interval" ${tool_args[@]+"${tool_args[@]}"} | tee -a "$report"

    step "read the checker delay and the database"
    {
        printf '### Checker delay of each Late run (database)\n\n'
        printf 'The time of the first Late alarm minus the deadline of the run, in seconds.\n\n'
        printf '| Test | Runs | p50 | p99 | max |\n|---|---|---|---|---|\n'
        psql_lines "$LATE_DELAY_SQL"
        size=$(psql_lines "$DATABASE_SQL") || fail "cannot read the database size"
        printf '\n%s\n' "$size"
        TIMEFORMAT=%R
        seconds=$({ time compose exec -T engine /cronchk status >/dev/null 2>"$work/status"; } 2>&1) ||
            fail "cronchk status failed: $(cat "$work/status")"
        # shellcheck disable=SC2016 # Markdown code marks, not a command.
        printf '`cronchk status` took %s s, with the start of `docker compose exec`.\n' "$seconds"
        # When all its connections are in use, the engine accepts no new
        # connection, and new clients wait in the listen queue: their wait
        # is not in the engine histogram. The engine logs a warning at most
        # once each minute.
        compose logs --no-color engine >"$work/engine.log" 2>&1 ||
            fail "cannot read the engine log"
        full=$(grep -c connections_full "$work/engine.log" || true)
        rm -f "$work/engine.log"
        # shellcheck disable=SC2016 # Markdown code marks, not a command.
        printf 'Warnings `connections_full` in the engine log (all HTTP connections in use): %s.\n\n' \
            "$full"
    } | tee -a "$report"
    unset CRONCHK_LOADTEST_KEY
done

step "the report is in $report"
