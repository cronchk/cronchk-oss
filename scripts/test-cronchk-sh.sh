#!/usr/bin/env bash
# Test cronchk.sh with the fake server of scripts/fake-server.py.
#
#   /bin/bash scripts/test-cronchk-sh.sh
#
# The test runs cronchk.sh with the bash that runs this file ($BASH), so
# "/bin/bash scripts/test-cronchk-sh.sh" tests bash 3.2 on macOS. The test
# needs curl and python3: the fake server and the checks use python3, but
# cronchk.sh does not. The test sets HOME to a temporary folder.
#
# The test uses CRONCHK_TEST_EUID and CRONCHK_TEST_SYSTEM_CONFIG for the user
# and root configuration paths. When it runs as root and /etc/cronchk.conf
# does not exist (as in the Docker test), it also tests the real file
# /etc/cronchk.conf, then removes it.

# The "sh -c" scripts and the Python checks expand their own variables.
# shellcheck disable=SC2016
set -u
unset LANG LC_ALL LC_MESSAGES LC_CTYPE LANGUAGE CRONCHK_URL CRONCHK_KEY \
  CRONCHK_TEST_EUID CRONCHK_TEST_SYSTEM_CONFIG

HERE=$(cd "$(dirname "$0")" && pwd)
SCRIPT=$HERE/cronchk.sh
SH=$BASH
WORK=$(mktemp -d "${TMPDIR:-/tmp}/cronchk-sh-test.XXXXXX") || exit 1
SERVER_PID=
REAL_ROOT_CONFIG=

cleanup() {
  if [ -n "$SERVER_PID" ]; then
    kill "$SERVER_PID" 2>/dev/null
    wait "$SERVER_PID" 2>/dev/null
  fi
  if [ -n "$REAL_ROOT_CONFIG" ]; then
    rm -f "$REAL_ROOT_CONFIG"
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

KEY=ck_abcdefghijklmnopqrstuvwxyz234567abcdefgh
KEY2=ck_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
OUT=$WORK/stdout
ERR=$WORK/stderr
IN=/dev/null
RC=
ELAPSED=
PASS=0
FAIL=0

# Run as a user by default, also when the test runs as root.
export CRONCHK_TEST_EUID=1000
export HOME=$WORK/home
mkdir -p "$HOME" "$WORK/etc"

# ---------------------------------------------------------------------------
# Helpers

ok() {
  PASS=$((PASS + 1))
  printf 'ok   %s\n' "$1"
}

not_ok() {
  FAIL=$((FAIL + 1))
  printf 'FAIL %s\n' "$1"
  shift
  if [ "$#" -gt 0 ]; then
    printf '%s\n' "$@" | sed 's/^/     /'
  fi
}

section() {
  printf '\n# %s\n' "$1"
}

# Run cronchk.sh with stdin from $IN. Keep stdout in $OUT, stderr in $ERR,
# the exit code in RC and the time in seconds in ELAPSED.
run() {
  local started=$SECONDS
  "$SH" "$SCRIPT" "$@" <"$IN" >"$OUT" 2>"$ERR"
  RC=$?
  ELAPSED=$((SECONDS - started))
}

# Run cronchk.sh with the fake server in the environment.
run_srv() {
  CRONCHK_URL=$URL CRONCHK_KEY=$KEY run "$@"
}

# Remove the recorded requests. $1 (optional) is the queue of statuses.
reset_server() {
  curl -fsS -X POST "$URL/_fake/reset" >/dev/null || not_ok "reset the fake server"
  if [ "$#" -gt 0 ]; then
    curl -fsS --data-binary "$1" "$URL/_fake/statuses" >/dev/null ||
      not_ok "set the statuses of the fake server"
  fi
}

expect_rc() {
  if [ "$RC" = "$2" ]; then
    ok "$1"
  else
    not_ok "$1" "exit code $RC, expected $2" "stderr: $(head -c 2000 "$ERR")"
  fi
}

# $1 description, $2 file, $3 the expected bytes.
expect_bytes() {
  printf '%s' "$3" >"$WORK/expected"
  if cmp -s "$WORK/expected" "$2"; then
    ok "$1"
  else
    not_ok "$1" "got:" "$(head -c 300 "$2" | od -c | head -8)" \
      "expected:" "$(head -c 300 "$WORK/expected" | od -c | head -8)"
  fi
}

# $1 description, $2 file, $3 the text that the file must contain.
expect_grep() {
  if grep -qF -- "$3" "$2"; then
    ok "$1"
  else
    not_ok "$1" "missing text: $3" "file: $(head -c 2000 "$2")"
  fi
}

# $1 description, $2 file, $3 a full line of the file.
expect_line() {
  if grep -qxF -- "$3" "$2"; then
    ok "$1"
  else
    not_ok "$1" "missing line: $3" "file: $(head -c 2000 "$2")"
  fi
}

expect_no_grep() {
  if grep -qF -- "$3" "$2"; then
    not_ok "$1" "unexpected text: $3" "file: $(head -c 2000 "$2")"
  else
    ok "$1"
  fi
}

expect_empty() {
  if [ -s "$2" ]; then
    not_ok "$1" "file: $(head -c 2000 "$2")"
  else
    ok "$1"
  fi
}

expect_mode_600() {
  local mode
  # stat has different options on macOS and in busybox. ls -ln is the same.
  # shellcheck disable=SC2012
  mode=$(ls -ln "$2" 2>/dev/null | cut -c1-10)
  if [ "$mode" = "-rw-------" ]; then
    ok "$1"
  else
    not_ok "$1" "mode of $2: '$mode', expected -rw-------"
  fi
}

# Check the recorded requests with a Python expression. In the expression, r
# is the list of requests and b the list of parsed bodies.
cat >"$WORK/check.py" <<'EOF'
import json
import re
import socket
import sys

r = json.load(open(sys.argv[1], encoding="utf-8"))
b = [x["json"] for x in r]


def clean(x):
    """True if the body is valid UTF-8 JSON with no raw control characters."""
    return x["utf8"] and x["json_error"] is None and all(ord(c) >= 0x20 for c in x["body"])


names = {"r": r, "b": b, "json": json, "re": re, "socket": socket, "clean": clean}
if not eval(sys.argv[2], names):
    print("false: " + sys.argv[2])
    sys.exit(1)
EOF

expect_py() {
  local out
  if ! curl -fsS "$URL/_fake/requests" >"$WORK/requests.json"; then
    not_ok "$1" "cannot get the requests from the fake server"
    return
  fi
  if out=$(python3 "$WORK/check.py" "$WORK/requests.json" "$2" 2>&1); then
    ok "$1"
  else
    not_ok "$1" "$out" "requests: $(head -c 3000 "$WORK/requests.json")"
  fi
}

# Set REPEATED to $1 repeated $2 times.
repeat() {
  local i=0
  REPEATED=
  while [ "$i" -lt "$2" ]; do
    REPEATED=$REPEATED$1
    i=$((i + 1))
  done
}

# ---------------------------------------------------------------------------
# The fake server

python3 "$HERE/fake-server.py" --port-file "$WORK/port" &
SERVER_PID=$!
i=0
while [ ! -s "$WORK/port" ] && [ "$i" -lt 100 ]; do
  sleep 0.1
  i=$((i + 1))
done
if [ ! -s "$WORK/port" ]; then
  echo "error: the fake server did not start." >&2
  exit 1
fi
URL=http://127.0.0.1:$(cat "$WORK/port")
# A port with no server: the connection fails at once.
DOWN_URL=http://127.0.0.1:$(python3 -c 'import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()')

printf 'Test cronchk.sh with bash %s (%s).\n' "$("$SH" -c 'echo "$BASH_VERSION"')" "$SH"

# ---------------------------------------------------------------------------
section "Help"

run --help
expect_rc "--help exits with 0" 0
expect_grep "--help writes the usage" "$OUT" "Usage:"
run
expect_rc "no arguments exits with 2" 2
expect_grep "no arguments writes the usage on stderr" "$ERR" "Usage:"
LANG=pt_BR.UTF-8 run --help
expect_grep "--help in pt-BR" "$OUT" "Uso:"

# "sh cronchk.sh": a sh that is bash (macOS) runs the script. Another sh
# (busybox, dash) gets a clear error.
sh "$SCRIPT" --help >"$OUT" 2>"$ERR"
RC=$?
if [ -n "$(sh -c 'echo "${BASH_VERSION:-}"')" ]; then
  expect_rc "sh cronchk.sh, with a sh that is bash: exit code 0" 0
else
  expect_rc "sh cronchk.sh, with a sh that is not bash: exit code 2" 2
  expect_grep "sh cronchk.sh, with a sh that is not bash: an error" "$ERR" \
    "cronchk.sh: run this script with bash 3.2 or later."
fi

# ---------------------------------------------------------------------------
section "Arguments that are not valid"

# $1 description, then the options. The command makes a marker file.
bad_args() {
  local name=$1
  shift
  rm -f "$WORK/marker"
  reset_server
  run_srv "$@" -- touch "$WORK/marker"
  if [ "$RC" = 2 ] && [ ! -e "$WORK/marker" ] && grep -q 'cronchk.sh: error:' "$ERR"; then
    ok "$name: exit code 2, the command does not run"
  else
    not_ok "$name: exit code 2, the command does not run" "exit code $RC" \
      "stderr: $(cat "$ERR")"
  fi
  expect_py "$name: no ping" 'len(r) == 0'
}

bad_args "no --job" --expect 15m
bad_args "no --expect" --job j
bad_args "unknown option" --job j --expect 15m --bogus
bad_args "duration with an unknown unit" --job j --expect 15x
bad_args "duration with the units in the wrong order" --job j --expect 30m1h
bad_args "duration with a number after the units" --job j --expect 1h30
bad_args "duration with a decimal point" --job j --expect 1.5m
bad_args "--expect too short" --job j --expect 4s
bad_args "--expect too long" --job j --expect 35d1s
bad_args "--expect too long, in seconds" --job j --expect 3024001
bad_args "--expect with too many digits" --job j --expect 99999999999999999999m
bad_args "--grace too long" --job j --expect 15m --grace 36d
bad_args "--grace not a duration" --job j --expect 15m --grace soon
bad_args "job name with spaces only" --job "   " --expect 15m
bad_args "job name with Unicode white space only" --job $'\xc2\xa0\xe3\x80\x80' --expect 15m
repeat x 101
bad_args "job name with 101 characters" --job "$REPEATED" --expect 15m
bad_args "job name with a tab" --job $'a\tb' --expect 15m
bad_args "job name with a C1 control character" --job $'a\xc2\x85b' --expect 15m
bad_args "job name in Latin-1, not UTF-8" --job $'relat\xf3rio' --expect 15m
bad_args "job name with an overlong UTF-8 form" --job $'a\xc0\xafb' --expect 15m
bad_args "job name with a UTF-8 surrogate" --job $'a\xed\xa0\x80b' --expect 15m
bad_args "job name with a code point above U+10FFFF" --job $'a\xf4\x90\x80\x80b' --expect 15m
bad_args "job name with a cut UTF-8 character" --job $'ab\xe6\x97' --expect 15m
bad_args "tag that is not UTF-8" --job j --expect 15m --tag $'t\xff'
repeat t 51
bad_args "tag with 51 characters" --job j --expect 15m --tag "$REPEATED"
bad_args "empty tag" --job j --expect 15m --tag ""
bad_args "tag with a newline" --job j --expect 15m --tag $'a\nb'
bad_args "11 different tags" --job j --expect 15m --tag 1 --tag 2 --tag 3 --tag 4 \
  --tag 5 --tag 6 --tag 7 --tag 8 --tag 9 --tag 10 --tag 11
bad_args "--meta with no =" --job j --expect 15m --meta owner
bad_args "--meta with an empty key" --job j --expect 15m --meta =value
bad_args "--meta with an empty key and = in the value" --job j --expect 15m --meta =a=b
bad_args "--meta value that is not UTF-8" --job j --expect 15m --meta $'k=caf\xe9'
# {"k":"..."} is 8 bytes and the value.
repeat v 4089
bad_args "metadata with 4097 bytes" --job j --expect 15m --meta "k=$REPEATED"

reset_server
run_srv --job j --expect 15m --
expect_rc "no command after -- exits with 2" 2
run_srv --job j --expect 15m
expect_rc "no command exits with 2" 2
run_srv --expect 15m --job
expect_rc "an option with no value exits with 2" 2
expect_grep "an option with no value: the message names the option" "$ERR" "--job"
expect_py "no ping for a missing command" 'len(r) == 0'

# ---------------------------------------------------------------------------
section "Arguments at the limits"

# $1 description, then the options.
good_args() {
  local name=$1
  shift
  reset_server
  run_srv "$@" -- true
  expect_rc "$name: exit code 0" 0
  expect_py "$name: start and success" \
    'len(r) == 2 and all(clean(x) for x in r) and [x["event"] for x in b] == ["start", "success"]'
}

good_args "--expect 5s" --job j --expect 5s
good_args "--expect 35d" --job j --expect 35d
good_args "--expect 3024000 (seconds)" --job j --expect 3024000
good_args "--expect 1d2h3m4s" --job j --expect 1d2h3m4s
good_args "--expect with leading zeros" --job j --expect 00000000000015m
good_args "--expect with spaces at the ends" --job j --expect " 15m "
expect_py "the spaces at the ends of --expect are removed" 'b[0]["expected_duration"] == "15m"'
good_args "--grace 0 and --grace=35d" --job j --expect 15m --grace 0 --grace=35d
expect_py "--grace: the last value wins" 'b[0]["grace"] == "35d"'
repeat é 100
good_args "job name with 100 characters that are not ASCII" --job "$REPEATED" --expect 1m
expect_py "the job name with 100 characters is correct" 'b[0]["job"] == "é" * 100'
good_args "job name with spaces at the ends" --job "  nightly  " --expect 1m
expect_py "the spaces at the ends of the job name are removed" 'b[0]["job"] == "nightly"'
good_args "job name with a tab and a newline at the ends" --job $'\tbackup\n' --expect 1m
expect_py "the white space at the ends of the job name is removed" 'b[0]["job"] == "backup"'
good_args "job name with Unicode white space at the ends" --job $'\xe3\x80\x80backup\xc2\xa0' --expect 1m
expect_py "the Unicode white space at the ends of the job name is removed" 'b[0]["job"] == "backup"'
repeat 日 50
good_args "tag with 50 characters that are not ASCII" --job j --expect 1m --tag "$REPEATED"
expect_py "the tag with 50 characters is correct" 'b[0]["tags"] == ["日" * 50]'
good_args "10 different tags and a copy" --job j --expect 1m --tag 1 --tag 2 --tag 3 \
  --tag 4 --tag 5 --tag 6 --tag 7 --tag 8 --tag 9 --tag 10 --tag 1
expect_py "the tags have no copies" 'b[0]["tags"] == [str(n) for n in range(1, 11)]'
repeat v 4088
good_args "metadata with 4096 bytes" --job j --expect 1m --meta "k=$REPEATED"
expect_py "the metadata has 4096 bytes as compact JSON" \
  'b[0]["metadata"] == {"k": "v" * 4088} and len(json.dumps(b[0]["metadata"], separators=(",", ":"), ensure_ascii=False).encode()) == 4096'
good_args "a --meta key that comes again" --job j --expect 1m --meta a=1 --meta b=2 --meta a=3
expect_py "the last value of a --meta key wins" 'b[0]["metadata"] == {"a": "3", "b": "2"}'
good_args "--meta with = in the value and an empty value" --job j --expect 1m \
  --meta 'url=a=b' --meta empty=
expect_py "--meta keeps = in the value and an empty value" \
  'b[0]["metadata"] == {"url": "a=b", "empty": ""}'
reset_server
run_srv --job j --expect 1m sh -c 'echo no-dashes'
expect_rc "a command with no -- before it: exit code 0" 0
expect_bytes "a command with no -- before it: the command runs" "$OUT" $'no-dashes\n'

# ---------------------------------------------------------------------------
section "Success"

reset_server
run_srv --job nightly-backup --expect 15m --grace 5m --tag prod --tag db \
  --meta owner=ops --meta ticket=OPS-1 -- sh -c 'echo hello'
expect_rc "success: exit code 0" 0
expect_bytes "success: stdout of the command" "$OUT" $'hello\n'
expect_empty "success: no output on stderr" "$ERR"
expect_py "success: a start, then a success" \
  'len(r) == 2 and all(clean(x) for x in r) and b[0]["event"] == "start" and b[1]["event"] == "success"'
expect_py "success: the start has the fields" \
  'b[0]["job"] == "nightly-backup" and b[0]["expected_duration"] == "15m" and b[0]["grace"] == "5m" and b[0]["tags"] == ["prod", "db"] and b[0]["metadata"] == {"owner": "ops", "ticket": "OPS-1"}'
expect_py "success: the host is the host name" 'b[0]["host"] == socket.gethostname()'
expect_py "success: the two pings have the same run_id" \
  'b[0]["run_id"] == b[1]["run_id"] and re.fullmatch(r"[0-9]+-[0-9]+-[0-9]+", b[0]["run_id"]) is not None'
expect_py "success: the success has no exit code and no message" \
  '"exit_code" not in b[1] and "message" not in b[1] and b[1]["job"] == "nightly-backup"'
expect_py "success: the requests use the ping API, JSON and the API key" \
  'all(x["method"] == "POST" and x["path"] == "/api/v1/ping" and x["headers"]["authorization"] == "Bearer '"$KEY"'" and x["headers"]["content-type"] == "application/json" for x in r)'

reset_server
run_srv --job two-runs --expect 1m -- true
run_srv --job two-runs --expect 1m -- true
expect_py "each run has a different run_id" 'len(r) == 4 and b[0]["run_id"] != b[2]["run_id"]'

# ---------------------------------------------------------------------------
section "Failure"

reset_server
run_srv --job j --expect 1m -- sh -c 'echo out-line; echo err-line >&2; exit 3'
expect_rc "failure: exit code 3" 3
expect_bytes "failure: stdout of the command" "$OUT" $'out-line\n'
expect_bytes "failure: stderr of the command" "$ERR" $'err-line\n'
expect_py "failure: a start, then a fail with the exit code" \
  'len(r) == 2 and all(clean(x) for x in r) and b[1]["event"] == "fail" and b[1]["exit_code"] == 3 and b[0]["run_id"] == b[1]["run_id"]'
expect_py "failure: the message has stdout and stderr" \
  '"out-line" in b[1]["message"] and "err-line" in b[1]["message"]'

reset_server
run_srv --job j --expect 1m -- sh -c 'head -c 1500 /dev/zero | tr "\000" x; printf END; exit 1'
expect_py "failure: the message is the last 1000 characters" \
  'b[1]["message"] == "x" * 997 + "END"'

python3 -c 'import sys; sys.stdout.buffer.write(("é" * 600 + "a" * 600).encode())' >"$WORK/two-bytes"
reset_server
run_srv --job j --expect 1m -- sh -c 'cat "$1"; exit 1' sh "$WORK/two-bytes"
expect_py "failure: the message counts characters, not bytes" \
  'b[1]["message"] == "é" * 400 + "a" * 600'

python3 -c 'import sys; sys.stdout.buffer.write(("\U0001f389" * 1100).encode())' >"$WORK/four-bytes"
reset_server
run_srv --job j --expect 1m -- sh -c 'cat "$1"; exit 1' sh "$WORK/four-bytes"
expect_py "failure: the message has 1000 characters of 4 bytes" \
  'b[1]["message"] == "\U0001f389" * 1000 and clean(r[1])'

# The server changes each byte that is not UTF-8 into one U+FFFD. The
# message must keep the end of the output, not the start of the cut.
reset_server
run_srv --job j --expect 1m -- sh -c 'head -c 3000 /dev/zero | tr "\000" "\260"; printf END; exit 1'
expect_py "failure with output that is not UTF-8: the message keeps the end" \
  'not r[1]["utf8"] and r[1]["json_error"] is None and b[1]["message"] == "�" * 997 + "END"'

# One stray byte must not make the message shorter than 1000 characters.
python3 -c 'import sys; sys.stdout.buffer.write(b"\xff" + ("日" * 1100).encode())' >"$WORK/stray-byte"
reset_server
run_srv --job j --expect 1m -- sh -c 'cat "$1"; exit 1' sh "$WORK/stray-byte"
expect_py "failure with one byte that is not UTF-8: 1000 characters" \
  'b[1]["message"] == "日" * 1000'

# The server removes control characters, so they do not count.
reset_server
run_srv --job j --expect 1m -- sh -c 'printf "start "; head -c 3000 /dev/zero | tr "\000" "\033"; printf "\r\nEND"; exit 1'
expect_py "failure: control characters do not count in the 1000 characters" \
  'b[1]["message"] == "start \nEND"'

python3 -c 'import sys; sys.stdout.buffer.write(b"a" + b"\xc2\x9b" * 1500 + b"END")' >"$WORK/c1"
reset_server
run_srv --job j --expect 1m -- sh -c 'cat "$1"; exit 1' sh "$WORK/c1"
expect_py "failure: C1 control characters do not count in the 1000 characters" \
  'b[1]["message"] == "aEND"'

# tr in a UTF-8 locale on macOS refuses bytes that are not UTF-8.
reset_server
LANG=en_US.UTF-8 run_srv --job j --expect 1m -- sh -c 'printf "\377\376 bad bytes"; exit 1'
expect_py "failure with bytes that are not UTF-8 and LANG=en_US.UTF-8: the message" \
  'b[1]["message"].endswith(" bad bytes")'

reset_server
run_srv --job j --expect 1m -- sh -c 'printf "a\000b\n\n\n"; exit 1'
expect_py "failure: the message has no NUL bytes and no newlines at the end" \
  'b[1]["message"] == "ab"'

reset_server
run_srv --job j --expect 1m -- sh -c 'exit 1'
expect_py "failure with no output: the fail has no message" \
  'b[1]["event"] == "fail" and "message" not in b[1]'

# ---------------------------------------------------------------------------
section "Exit codes"

printf 'echo no\n' >"$WORK/not-executable"
chmod 644 "$WORK/not-executable"

# $1 the expected exit code, then the command.
exit_code() {
  local code=$1
  shift
  reset_server
  run_srv --job j --expect 1m -- "$@"
  expect_rc "exit code $code: cronchk.sh exits with it" "$code"
  if [ "$code" = 0 ]; then
    expect_py "exit code 0: a success ping" 'b[-1]["event"] == "success"'
  else
    expect_py "exit code $code: the fail ping has it" \
      "b[-1][\"event\"] == \"fail\" and b[-1][\"exit_code\"] == $code"
  fi
}

exit_code 0 true
exit_code 1 false
exit_code 3 sh -c 'exit 3'
exit_code 127 /nonexistent/command
exit_code 127 no-such-command-for-cronchk
expect_grep "exit code 127: the message says that the command is not found" "$ERR" \
  "no-such-command-for-cronchk: command not found"
exit_code 126 "$WORK/not-executable"
exit_code 130 sh -c 'kill -INT $$'
exit_code 143 sh -c 'kill -TERM $$'
expect_empty "exit code 143: bash writes no message about the signal" "$ERR"
exit_code 255 sh -c 'exit 255'

# A signal to the process group (such as Ctrl-C on a terminal) stops the
# command. cronchk.sh continues and sends the fail ping. $1 is the signal and
# $2 the expected exit code. Python starts cronchk.sh in a new session, so
# that the test can send the signal to its process group.
group_signal() {
  reset_server
  CRONCHK_URL=$URL CRONCHK_KEY=$KEY python3 -c '
import os, signal, subprocess, sys, time
p = subprocess.Popen(sys.argv[1:3] + ["--job", "j", "--expect", "1m", "--", "sleep", "10"],
                     start_new_session=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
time.sleep(1.5)
os.killpg(p.pid, getattr(signal, sys.argv[3]))
print(p.wait())' "$SH" "$SCRIPT" "$1" >"$OUT" 2>"$ERR"
  expect_bytes "$1 to the process group: cronchk.sh exits with $2" "$OUT" "$2"$'\n'
  expect_py "$1 to the process group: the fail ping has exit code $2" \
    "len(r) == 2 and b[1][\"event\"] == \"fail\" and b[1][\"exit_code\"] == $2"
}

group_signal SIGINT 130
group_signal SIGTERM 143

# The copies of the output ignore the signal to the group, so the output that
# the command writes after the signal is not lost.
reset_server
CRONCHK_URL=$URL CRONCHK_KEY=$KEY python3 -c '
import os, signal, subprocess, sys, time
out = open(sys.argv[3], "wb")
p = subprocess.Popen(sys.argv[1:3] + ["--job", "j", "--expect", "1m", "--", "sh", "-c",
                     "trap \"echo cleanup-log; exit 3\" TERM; echo started; sleep 10 & wait"],
                     start_new_session=True, stdin=subprocess.DEVNULL, stdout=out, stderr=out)
time.sleep(1.5)
os.killpg(p.pid, signal.SIGTERM)
print(p.wait())' "$SH" "$SCRIPT" "$WORK/group-out" >"$OUT" 2>"$ERR"
expect_bytes "SIGTERM to the group, the command exits with 3: cronchk.sh exits with 3" "$OUT" $'3\n'
expect_grep "SIGTERM to the group: the output after the signal is not lost" "$WORK/group-out" \
  "cleanup-log"
expect_py "SIGTERM to the group: the fail ping has the output after the signal" \
  'b[1]["exit_code"] == 3 and b[1]["message"].startswith("started\ncleanup-log")'

# A SIGTERM while the start ping waits to try again: the command does not
# run, and a fail ping with exit code 143 goes.
reset_server "503,503"
rm -f "$WORK/marker"
CRONCHK_URL=$URL CRONCHK_KEY=$KEY python3 -c '
import signal, subprocess, sys, time
p = subprocess.Popen(sys.argv[1:3] + ["--job", "j", "--expect", "1m", "--", "touch", sys.argv[3]],
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                     stderr=open(sys.argv[4], "wb"))
time.sleep(1.5)
p.send_signal(signal.SIGTERM)
print(p.wait())' "$SH" "$SCRIPT" "$WORK/marker" "$ERR" >"$OUT"
expect_bytes "SIGTERM during the start ping: cronchk.sh exits with 143" "$OUT" $'143\n'
if [ -e "$WORK/marker" ]; then
  not_ok "SIGTERM during the start ping: the command does not run"
else
  ok "SIGTERM during the start ping: the command does not run"
fi
expect_grep "SIGTERM during the start ping: no more retries" "$ERR" \
  "cannot send the start ping (attempts: 2)"
expect_py "SIGTERM during the start ping: a fail ping with exit code 143" \
  'len(r) == 3 and b[2]["event"] == "fail" and b[2]["exit_code"] == 143 and b[2]["run_id"] == b[0]["run_id"]'

# SIGTERM to cronchk.sh only (as to PID 1 in a container). Bash 4.3 and later
# send it to the command. Older bash cannot: the command continues.
reset_server
CRONCHK_URL=$URL CRONCHK_KEY=$KEY python3 -c '
import signal, subprocess, sys, time
start = time.time()
p = subprocess.Popen(sys.argv[1:3] + ["--job", "j", "--expect", "1m", "--", "sleep", "4"],
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
time.sleep(1.5)
p.send_signal(signal.SIGTERM)
code = p.wait()
print(code, int(time.time() - start))' "$SH" "$SCRIPT" >"$OUT" 2>"$ERR"
read -r term_code term_seconds <"$OUT"
if [ "$("$SH" -c 'echo $((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1]))')" -ge 403 ]; then
  if [ "$term_code" = 143 ] && [ "$term_seconds" -lt 4 ]; then
    ok "SIGTERM to cronchk.sh only: the command stops (exit code 143)"
  else
    not_ok "SIGTERM to cronchk.sh only: the command stops (exit code 143)" \
      "exit code $term_code after ${term_seconds}s" "stderr: $(cat "$ERR")"
  fi
  expect_py "SIGTERM to cronchk.sh only: the fail ping has exit code 143" \
    'len(r) == 2 and b[1]["event"] == "fail" and b[1]["exit_code"] == 143'
else
  if [ "$term_code" = 0 ] && [ "$term_seconds" -ge 4 ]; then
    ok "SIGTERM to cronchk.sh only, bash before 4.3: the command continues"
  else
    not_ok "SIGTERM to cronchk.sh only, bash before 4.3: the command continues" \
      "exit code $term_code after ${term_seconds}s" "stderr: $(cat "$ERR")"
  fi
  expect_py "SIGTERM to cronchk.sh only, bash before 4.3: the success ping goes" \
    'len(r) == 2 and b[1]["event"] == "success"'
fi

# The command runs as a program: a name of a bash builtin or of a function
# of cronchk.sh does not run it.
reset_server
run_srv --job j --expect 1m -- exit 5
expect_rc "a bash builtin is not run as a builtin" 127
run_srv --job j --expect 1m -- send_ping start '{}'
expect_rc "a function of cronchk.sh is not run" 127

# ---------------------------------------------------------------------------
section "Output"

python3 -c 'import sys; sys.stdout.buffer.write(bytes(range(256)) * 2)' >"$WORK/bytes-out"
python3 -c 'import sys; sys.stdout.buffer.write(bytes(reversed(range(256))) + b"no newline")' >"$WORK/bytes-err"
reset_server
run_srv --job j --expect 1m -- sh -c 'cat "$1"; cat "$2" >&2' sh "$WORK/bytes-out" "$WORK/bytes-err"
expect_rc "binary output: exit code 0" 0
if cmp -s "$OUT" "$WORK/bytes-out"; then ok "binary output: stdout byte for byte"; else not_ok "binary output: stdout byte for byte"; fi
if cmp -s "$ERR" "$WORK/bytes-err"; then ok "binary output: stderr byte for byte"; else not_ok "binary output: stderr byte for byte"; fi

reset_server
run_srv --job j --expect 1m -- sh -c 'cat "$1"; cat "$2" >&2; exit 4' sh "$WORK/bytes-out" "$WORK/bytes-err"
if cmp -s "$OUT" "$WORK/bytes-out" && cmp -s "$ERR" "$WORK/bytes-err"; then
  ok "binary output and a failure: stdout and stderr byte for byte"
else
  not_ok "binary output and a failure: stdout and stderr byte for byte"
fi
# stdout and stderr go to the output file in an order that is not fixed.
expect_py "binary output and a failure: the fail ping is valid JSON" \
  'r[1]["json_error"] is None and b[1]["exit_code"] == 4 and "no newline" in b[1]["message"] and all(c in "\t\n" or (ord(c) >= 0x20 and ord(c) != 0x7f) for c in b[1]["message"])'

head -c 2000000 /dev/urandom >"$WORK/large"
reset_server
run_srv --job j --expect 1m -- cat "$WORK/large"
if cmp -s "$OUT" "$WORK/large"; then ok "large output: 2 MB byte for byte"; else not_ok "large output: 2 MB byte for byte"; fi

# stdout and stderr to the same file (as in cron): one stream, in order.
lines='i=0; while [ $i -lt 300 ]; do echo "out $i"; echo "err $i" >&2; i=$((i + 1)); done; exit 1'
sh -c "$lines" >"$WORK/expected-merged" 2>&1
reset_server
CRONCHK_URL=$URL CRONCHK_KEY=$KEY "$SH" "$SCRIPT" --job j --expect 1m -- sh -c "$lines" \
  </dev/null >"$OUT" 2>&1
if cmp -s "$OUT" "$WORK/expected-merged"; then
  ok "stdout and stderr to one file: the lines keep their order"
else
  not_ok "stdout and stderr to one file: the lines keep their order" \
    "$(diff "$WORK/expected-merged" "$OUT" | head -10)"
fi
expect_py "stdout and stderr to one file: the message keeps the order" \
  'b[1]["message"].endswith("out 298\nerr 298\nout 299\nerr 299")'

printf 'input data' >"$WORK/input"
IN=$WORK/input
reset_server
run_srv --job j --expect 1m -- cat
IN=/dev/null
expect_bytes "stdin goes to the command" "$OUT" "input data"

reset_server
started=$SECONDS
run_srv --job j --expect 1m -- sh -c 'sleep 6 & echo started'
expect_rc "a background process that keeps the output open: exit code 0" 0
if [ "$ELAPSED" -lt 5 ]; then
  ok "a background process that keeps the output open: no long wait (${ELAPSED}s)"
else
  not_ok "a background process that keeps the output open: no long wait" "${ELAPSED}s"
fi
expect_py "a background process that keeps the output open: the success ping goes" \
  'len(r) == 2 and b[1]["event"] == "success"'

# ---------------------------------------------------------------------------
section "JSON escapes"

job='job "q" \ ção 日本 🎉'
tag='t"\x'
# shellcheck disable=SC1003 # The key ends with a backslash.
meta_key='k"\'
meta_value=$'q"b\\s\tt\nn\x01\x1f\x7f\x08\x0c\r ção 🎉'
reset_server
run_srv --job "$job" --expect 1m --tag "$tag" --meta "$meta_key=$meta_value" -- \
  sh -c 'printf "msg \"q\" \\\\ \t tab\n\001\033[31m red \r\n ção 🎉"; exit 2'
expect_rc "JSON escapes: exit code 2 of the command" 2
expect_py "JSON escapes: the bodies are valid JSON with no raw control characters" \
  'len(r) == 2 and all(clean(x) for x in r)'
expect_py "JSON escapes: the job name" \
  'b[0]["job"] == "job \"q\" \\ ção 日本 \U0001f389" and b[1]["job"] == b[0]["job"]'
expect_py "JSON escapes: the tag" 'b[0]["tags"] == ["t\"\\x"]'
expect_py "JSON escapes: the metadata" \
  'b[0]["metadata"] == {"k\"\\": "q\"b\\s\tt\nn\x01\x1f\x7f\x08\x0c\r ção \U0001f389"}'
# As the server, cronchk.sh removes the control characters from the message,
# but not the tab and the newline.
expect_py "JSON escapes: the message" \
  'b[1]["message"] == "msg \"q\" \\ \t tab\n[31m red \n ção \U0001f389"'
expect_py "JSON escapes: the escapes are the short forms and \\u00XX" \
  '"\\u0001" in r[0]["body"] and "\\u001f" in r[0]["body"] and "\\b" in r[0]["body"] and "\\f" in r[0]["body"] and "\\t" in r[0]["body"] and "\\n" in r[0]["body"] and "\\r" in r[0]["body"]'

# ---------------------------------------------------------------------------
section "Retries"

reset_server "503,429,202"
run_srv --job j --expect 1m -- true
expect_rc "503, 429, then 202: exit code 0" 0
expect_empty "503, 429, then 202: no warning" "$ERR"
expect_py "503, 429, then 202: 3 starts with the same body, then a success" \
  'len(r) == 4 and r[0]["body"] == r[1]["body"] == r[2]["body"] and b[0]["event"] == "start" and b[3]["event"] == "success"'

reset_server "500,202,502,202"
run_srv --job j --expect 1m -- true
expect_empty "500 and 502: no warning" "$ERR"
expect_py "500 and 502: the start and the success are sent again" \
  'len(r) == 4 and [x["event"] for x in b] == ["start", "start", "success", "success"]'

reset_server "400"
run_srv --job j --expect 1m -- sh -c 'echo ran; exit 3'
expect_rc "400: the exit code of the command" 3
expect_bytes "400: the command runs" "$OUT" $'ran\n'
expect_grep "400: a warning with the error of the server" "$ERR" \
  "cronchk.sh: warning: cannot send the start ping (attempts: 1): the server refused the ping (HTTP 400): fake error 400."
expect_py "400: no retry, and the fail ping goes" \
  'len(r) == 2 and b[0]["event"] == "start" and b[1]["event"] == "fail"'

reset_server "401"
run_srv --job j --expect 1m -- sh -c 'echo ran; exit 3'
expect_rc "401: the exit code of the command" 3
expect_bytes "401: the command runs" "$OUT" $'ran\n'
expect_grep "401: a warning about the API key" "$ERR" "the server refused the API key (HTTP 401)"
expect_py "401: no retry and no end ping" 'len(r) == 1'

reset_server "413"
run_srv --job j --expect 1m -- true
expect_py "413: no retry" 'len(r) == 2'

reset_server "200"
run_srv --job j --expect 1m -- true
expect_rc "200 with HTML (a wrong URL): exit code 0" 0
expect_grep "200 with HTML (a wrong URL): a warning" "$ERR" \
  "cannot send the start ping (attempts: 1): the answer (HTTP 200) does not come from a cronchk server. Check the URL."
expect_py "200 with HTML (a wrong URL): no retry" 'len(r) == 2'

reset_server "503,503,503,503"
run_srv --job j --expect 1m -- true
expect_rc "503 four times: exit code 0" 0
expect_grep "503 four times: a warning after 4 attempts" "$ERR" \
  "cannot send the start ping (attempts: 4): the server is not available (HTTP 503)."
expect_py "503 four times: 4 starts, then the success" \
  'len(r) == 5 and [x["event"] for x in b] == ["start"] * 4 + ["success"]'

# ---------------------------------------------------------------------------
section "No server"

CRONCHK_URL=$DOWN_URL CRONCHK_KEY=$KEY run --job j --expect 1m -- \
  sh -c 'echo out; echo err >&2; exit 3'
expect_rc "no server: the exit code of the command" 3
expect_bytes "no server: stdout of the command" "$OUT" $'out\n'
expect_grep "no server: stderr of the command" "$ERR" "err"
expect_grep "no server: a warning for the start" "$ERR" \
  "cronchk.sh: warning: cannot send the start ping (attempts: 4): cannot connect to the server."
expect_grep "no server: a warning for the fail" "$ERR" \
  "cronchk.sh: warning: cannot send the fail ping (attempts: 4): cannot connect to the server."
if [ "$ELAPSED" -le 30 ]; then
  ok "no server: the pings take 30 seconds or less (${ELAPSED}s)"
else
  not_ok "no server: the pings take 30 seconds or less" "${ELAPSED}s"
fi

# ---------------------------------------------------------------------------
section "Configuration"

# Not configured.
HOME=$WORK/home-empty run --job j --expect 1m -- sh -c 'echo ran; exit 4'
expect_rc "not configured: the exit code of the command" 4
expect_bytes "not configured: the command runs" "$OUT" $'ran\n'
expect_grep "not configured: a warning" "$ERR" "cronchk.sh: warning: no server URL or API key."

CRONCHK_URL=ftp://example.com CRONCHK_KEY=$KEY run --job j --expect 1m -- true
expect_rc "a URL that is not http: exit code 0" 0
expect_grep "a URL that is not http: a warning" "$ERR" "the server URL must start with http:// or https://"

CRONCHK_URL=$URL CRONCHK_KEY=ck_short run --job j --expect 1m -- true
expect_grep "a key with a bad format: a warning" "$ERR" "the API key must be ck_ and 40 characters"

# The environment overrides the file.
mkdir -p "$WORK/home-env/.config/cronchk"
printf 'CRONCHK_URL=%s\nCRONCHK_KEY=%s\n' "$URL/from-file" "$KEY2" >"$WORK/home-env/.config/cronchk/config"
reset_server
HOME=$WORK/home-env run --job j --expect 1m -- true
expect_py "file only: the URL and the key of the file" \
  'r[0]["path"] == "/from-file/api/v1/ping" and r[0]["headers"]["authorization"] == "Bearer '"$KEY2"'"'
reset_server
HOME=$WORK/home-env CRONCHK_URL=$URL CRONCHK_KEY=$KEY run --job j --expect 1m -- true
expect_py "CRONCHK_URL and CRONCHK_KEY override the file" \
  'len(r) == 2 and r[0]["path"] == "/api/v1/ping" and r[0]["headers"]["authorization"] == "Bearer '"$KEY"'"'
reset_server
HOME=$WORK/home-env CRONCHK_KEY=$KEY run --job j --expect 1m -- true
expect_py "CRONCHK_KEY overrides the key of the file only" \
  'r[0]["path"] == "/from-file/api/v1/ping" and r[0]["headers"]["authorization"] == "Bearer '"$KEY"'"'
reset_server
HOME=$WORK/home-env CRONCHK_URL=$URL run --job j --expect 1m -- true
expect_py "CRONCHK_URL overrides the URL of the file only" \
  'r[0]["path"] == "/api/v1/ping" and r[0]["headers"]["authorization"] == "Bearer '"$KEY2"'"'

# A file with quotes, export, spaces around "=", comments and CRLF line ends.
mkdir -p "$WORK/home-quotes/.config/cronchk"
printf '# comment = x\r\nexport CRONCHK_URL = "%s/"\r\n  CRONCHK_KEY='"'"'%s'"'"'\r\n' "$URL" "$KEY" \
  >"$WORK/home-quotes/.config/cronchk/config"
reset_server
HOME=$WORK/home-quotes run --job j --expect 1m -- true
expect_empty "a file with quotes, export and CRLF: no warning" "$ERR"
expect_py "a file with quotes, export and CRLF: the pings go" \
  'len(r) == 2 and r[0]["path"] == "/api/v1/ping"'

# ---------------------------------------------------------------------------
section "init (user)"

export HOME=$WORK/home-init
mkdir -p "$HOME"
CONFIG=$HOME/.config/cronchk/config
reset_server
IN=$WORK/answers
printf '%s/\n%s\n' "$URL" "$KEY" >"$IN"
run init
expect_rc "init: exit code 0" 0
expect_mode_600 "init: the file has mode 600" "$CONFIG"
expect_line "init: the file has the URL with no slash at the end" "$CONFIG" "CRONCHK_URL=$URL"
expect_line "init: the file has the key" "$CONFIG" "CRONCHK_KEY=$KEY"
expect_grep "init: the prompts are on stderr" "$ERR" "Server URL: API key: "
expect_grep "init: the message names the file" "$OUT" "Saved the configuration in $CONFIG."
expect_grep "init: the message names the test job" "$OUT" "Find the job cronchk-sh-test"
expect_py "init: the test ping is a start and a success with one run_id" \
  'len(r) == 2 and all(clean(x) for x in r) and [x["job"] for x in b] == ["cronchk-sh-test"] * 2 and [x["event"] for x in b] == ["start", "success"] and b[0]["run_id"] == b[1]["run_id"] and b[0]["expected_duration"] and not b[0]["run_id"].startswith("auto-")'
expect_py "init: the test ping uses the API key" \
  'all(x["headers"]["authorization"] == "Bearer '"$KEY"'" for x in r)'
if [ -e "$WORK/etc/cronchk.conf" ]; then
  not_ok "init as a user does not write the root file"
else
  ok "init as a user does not write the root file"
fi

reset_server
run --job j --expect 1m -- true
expect_py "a run reads the file that init wrote" 'len(r) == 2 and r[0]["path"] == "/api/v1/ping"'

cp "$CONFIG" "$WORK/config-before"
printf '\n\n' >"$IN"
reset_server
run init
expect_rc "init again with empty answers: exit code 0" 0
expect_grep "init again: the prompt shows the URL" "$ERR" "Server URL [$URL]: "
expect_grep "init again: the prompt shows the start of the key only" "$ERR" "API key [${KEY:0:10}...]: "
expect_no_grep "init again: the prompt does not show the full key" "$ERR" "$KEY"
if cmp -s "$CONFIG" "$WORK/config-before"; then ok "init again: empty answers keep the values"; else not_ok "init again: empty answers keep the values"; fi

printf 'ftp://example.com\n%s\nck_bad\n%s\n' "$URL" "$KEY" >"$IN"
reset_server
run init
expect_rc "init with bad answers, then good answers: exit code 0" 0
expect_grep "init with a bad URL: an error" "$ERR" "cronchk.sh: error: the URL must start with http:// or https://"
expect_grep "init with a bad key: an error" "$ERR" "cronchk.sh: error: the API key must be ck_ and 40 characters"

printf '%s\nck_bad\n' "$URL" >"$IN"
HOME=$WORK/home-init-bad run init
expect_rc "init with a bad key and no more input: exit code 2" 2
IN=/dev/null
HOME=$WORK/home-init-none run init
expect_rc "init with no input and no file: exit code 2" 2
expect_grep "init with no input: an error" "$ERR" "cronchk.sh: error: no answer: the input stopped."
if [ -e "$WORK/home-init-none/.config/cronchk/config" ]; then
  not_ok "init with no input: no file"
else
  ok "init with no input: no file"
fi

reset_server
HOME=$WORK/home-init-env CRONCHK_URL=$URL CRONCHK_KEY=$KEY run init
expect_rc "init with no input and the environment: exit code 0" 0
expect_grep "init with no input and the environment: the file has the key" \
  "$WORK/home-init-env/.config/cronchk/config" "CRONCHK_KEY=$KEY"

reset_server "401"
IN=$WORK/answers
printf '%s\n%s\n' "$URL" "$KEY2" >"$IN"
HOME=$WORK/home-init-401 run init
expect_rc "init with a refused key: exit code 1" 1
expect_grep "init with a refused key: an error" "$ERR" "cronchk.sh: error: the test ping failed."
expect_grep "init with a refused key: the file is saved" \
  "$WORK/home-init-401/.config/cronchk/config" "CRONCHK_KEY=$KEY2"
expect_py "init with a refused key: no success ping" 'len(r) == 1'

reset_server
printf '%s\n%s\n' "$URL" "$KEY" >"$IN"
HOME=$WORK/home-init-pt LANG=pt_BR.UTF-8 run init
expect_rc "init in pt-BR: exit code 0" 0
expect_grep "init in pt-BR: the prompts" "$ERR" "URL do servidor: Chave de API: "
expect_grep "init in pt-BR: the messages" "$OUT" "Configuração gravada em"
IN=/dev/null

run init extra
expect_rc "init with an argument: exit code 2" 2

export HOME=$WORK/home

# ---------------------------------------------------------------------------
section "init (root)"

export HOME=$WORK/home-root
mkdir -p "$HOME"
ROOT_CONFIG=$WORK/etc/cronchk.conf
IN=$WORK/answers
printf '%s\n%s\n' "$URL" "$KEY" >"$IN"
reset_server
CRONCHK_TEST_EUID=0 CRONCHK_TEST_SYSTEM_CONFIG=$ROOT_CONFIG run init
IN=/dev/null
expect_rc "init as root: exit code 0" 0
expect_mode_600 "init as root: the file has mode 600" "$ROOT_CONFIG"
expect_grep "init as root: the file has the key" "$ROOT_CONFIG" "CRONCHK_KEY=$KEY"
expect_grep "init as root: the message names the root file" "$OUT" "Saved the configuration in $ROOT_CONFIG."
if [ -e "$HOME/.config/cronchk/config" ]; then
  not_ok "init as root does not write the user file"
else
  ok "init as root does not write the user file"
fi
expect_py "init as root: the test ping" 'len(r) == 2 and b[0]["job"] == "cronchk-sh-test"'

reset_server
CRONCHK_TEST_EUID=0 CRONCHK_TEST_SYSTEM_CONFIG=$ROOT_CONFIG run --job j --expect 1m -- true
expect_empty "a run as root reads the root file: no warning" "$ERR"
expect_py "a run as root reads the root file: the pings go" 'len(r) == 2'

reset_server
CRONCHK_TEST_SYSTEM_CONFIG=$ROOT_CONFIG run --job j --expect 1m -- true
expect_grep "a run as a user does not read the root file" "$ERR" "no server URL or API key"
expect_py "a run as a user does not read the root file: no ping" 'len(r) == 0'

if [ "$(id -u)" = 0 ] && [ ! -e /etc/cronchk.conf ]; then
  REAL_ROOT_CONFIG=/etc/cronchk.conf
  IN=$WORK/answers
  printf '%s\n%s\n' "$URL" "$KEY" >"$IN"
  reset_server
  env -u CRONCHK_TEST_EUID -u CRONCHK_TEST_SYSTEM_CONFIG "$SH" "$SCRIPT" init \
    <"$IN" >"$OUT" 2>"$ERR"
  RC=$?
  IN=/dev/null
  expect_rc "init as the real root: exit code 0" 0
  expect_mode_600 "init as the real root: /etc/cronchk.conf has mode 600" /etc/cronchk.conf
  expect_grep "init as the real root: /etc/cronchk.conf has the key" /etc/cronchk.conf "CRONCHK_KEY=$KEY"
  reset_server
  env -u CRONCHK_TEST_EUID -u CRONCHK_TEST_SYSTEM_CONFIG "$SH" "$SCRIPT" \
    --job j --expect 1m -- true </dev/null >"$OUT" 2>"$ERR"
  expect_py "a run as the real root reads /etc/cronchk.conf" 'len(r) == 2'
  rm -f /etc/cronchk.conf
  REAL_ROOT_CONFIG=
else
  printf 'skip the real /etc/cronchk.conf: the test does not run as root, or the file exists\n'
fi

export HOME=$WORK/home

# ---------------------------------------------------------------------------
section "Messages in pt-BR"

LANG=pt_BR.UTF-8 run_srv --job j --expect 15x -- true
expect_grep "pt-BR: an error about an argument" "$ERR" \
  'cronchk.sh: erro: --expect: "15x" não é uma duração como 90s, 15m, 1h30m ou 2d.'
LC_ALL=pt_BR.UTF-8 run_srv --job j --expect 15x -- true
expect_grep "pt-BR from LC_ALL" "$ERR" "cronchk.sh: erro:"
LANG=pt_BR.UTF-8 LC_ALL=en_US.UTF-8 run_srv --job j --expect 15x -- true
expect_grep "LC_ALL comes before LANG" "$ERR" "cronchk.sh: error:"
HOME=$WORK/home-empty LANG=pt_BR.UTF-8 run --job j --expect 1m -- true
expect_grep "pt-BR: a warning" "$ERR" "cronchk.sh: aviso: sem URL do servidor ou chave de API."

# The command gets the locale of the caller, not the C locale of the script.
LANG=pt_BR.UTF-8 run_srv --job j --expect 1m -- sh -c 'printf "%s|%s" "${LC_ALL-unset}" "$LANG"'
expect_bytes "the command gets LC_ALL and LANG of the caller (LC_ALL not set)" "$OUT" "unset|pt_BR.UTF-8"
LC_ALL=pt_BR.UTF-8 run_srv --job j --expect 1m -- sh -c 'printf "%s" "${LC_ALL-unset}"'
expect_bytes "the command gets LC_ALL of the caller" "$OUT" "pt_BR.UTF-8"

# ---------------------------------------------------------------------------
printf '\n%s passed, %s failed.\n' "$PASS" "$FAIL"
if [ "$FAIL" -ne 0 ]; then
  exit 1
fi
