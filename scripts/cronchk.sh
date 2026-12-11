#!/usr/bin/env bash
# cronchk.sh: run a command and send heartbeat pings to a cronchk server.
#
#   cronchk.sh init
#   cronchk.sh --job NAME --expect DURATION [--grace DURATION] [--tag TAG]...
#              [--meta KEY=VALUE]... -- COMMAND [ARG]...
#
# The script sends a start ping, runs COMMAND, then sends a success ping, or a
# fail ping with the exit code and the last 1,000 characters of the output.
# The script exits with the exit code of COMMAND. When a ping fails, the
# script writes a warning on stderr. A ping never stops COMMAND and never
# changes its exit code.
#
# Output: the bytes of stdout and stderr do not change. When stdout and
# stderr go to the same file (as in cron), they stay one stream in the same
# order. When stdout or stderr is a terminal, the script does not copy the
# output: COMMAND keeps the terminal, and the fail ping has no output.
#
# Signals: a signal to the process group (such as Ctrl-C) stops COMMAND, then
# the script sends the fail ping. With bash 4.3 or later, the script also
# sends a SIGTERM that it gets to COMMAND (for example as PID 1 in a
# container). Older bash cannot do this: COMMAND continues.
#
# Exit codes: the exit code of COMMAND, or 2 when an argument is not valid.
# Then COMMAND does not run. "init" exits with 0 when the test ping is correct,
# 1 when the test ping or the file write fails, and 2 when an answer is not
# valid.
#
# Configuration: CRONCHK_URL and CRONCHK_KEY in the environment, or the file
# that "cronchk.sh init" writes: ~/.config/cronchk/config, or
# /etc/cronchk.conf for root. The environment variables override the file.
#
# The script needs bash 3.2 or later and curl. Only the tests set these
# variables:
#   CRONCHK_TEST_EUID           The user id to use in place of the real one.
#   CRONCHK_TEST_SYSTEM_CONFIG  The file to use in place of /etc/cronchk.conf.

# This check must work in a POSIX shell, so it comes first.
if [ -z "${BASH_VERSION:-}" ]; then
  echo "cronchk.sh: run this script with bash 3.2 or later." >&2
  exit 2
fi
case $BASH_VERSION in
  1.* | 2.* | 3.0.* | 3.1.*)
    echo "cronchk.sh: run this script with bash 3.2 or later." >&2
    exit 2
    ;;
esac
# "sh cronchk.sh" can start bash in POSIX mode. Bash before 5.1 has no process
# substitution in POSIX mode.
set +o posix

# The limits of the ping API (PROPOSAL.md, "Public API").
MAX_NAME_CHARS=100
MAX_HOST_CHARS=255
MAX_TAGS=10
MAX_TAG_CHARS=50
MAX_MESSAGE_CHARS=1000
MAX_METADATA_BYTES=4096
MIN_EXPECTED_SECONDS=5
MAX_DURATION_SECONDS=$((35 * 86400))

# Each ping: 1 attempt and 3 retries, in PING_BUDGET seconds or less.
PING_ATTEMPTS=4
PING_BUDGET=30
CONNECT_TIMEOUT=5
MAX_TIME=10
# After the command stops, wait 40 steps of 0.05 s or less for the copies of
# its output. A background process of the command can keep the output open.
TEE_WAIT_STEPS=40
# The number of bytes at the end of the output that the script keeps for the
# fail message: 8 for each character, because the control characters go.
COPY_BYTES=$((MAX_MESSAGE_CHARS * 8))

TEST_JOB=cronchk-sh-test

# Byte sets. The script uses the C locale, so bash sees one byte as one
# character. CTRL_BYTES are the ASCII control characters (NUL cannot be in a
# bash string). ESCAPE_BYTES are the control characters that JSON writes as
# \u00XX. CONT_BYTES are the UTF-8 continuation bytes. C1_BYTES are the second
# bytes of the C1 control characters (U+0080 to U+009F, after the byte \xc2).
# HIGH_BYTES are all the bytes that are not ASCII.
CTRL_BYTES=$'\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\x0f\x10\x11\x12\x13\x14\x15\x16\x17\x18\x19\x1a\x1b\x1c\x1d\x1e\x1f\x7f'
ESCAPE_BYTES=$'\x01\x02\x03\x04\x05\x06\x07\x0b\x0e\x0f\x10\x11\x12\x13\x14\x15\x16\x17\x18\x19\x1a\x1b\x1c\x1d\x1e\x1f'
C1_BYTES=$'\x80\x81\x82\x83\x84\x85\x86\x87\x88\x89\x8a\x8b\x8c\x8d\x8e\x8f\x90\x91\x92\x93\x94\x95\x96\x97\x98\x99\x9a\x9b\x9c\x9d\x9e\x9f'
CONT_BYTES=$C1_BYTES$'\xa0\xa1\xa2\xa3\xa4\xa5\xa6\xa7\xa8\xa9\xaa\xab\xac\xad\xae\xaf\xb0\xb1\xb2\xb3\xb4\xb5\xb6\xb7\xb8\xb9\xba\xbb\xbc\xbd\xbe\xbf'
HIGH_BYTES=$CONT_BYTES$'\xc0\xc1\xc2\xc3\xc4\xc5\xc6\xc7\xc8\xc9\xca\xcb\xcc\xcd\xce\xcf\xd0\xd1\xd2\xd3\xd4\xd5\xd6\xd7\xd8\xd9\xda\xdb\xdc\xdd\xde\xdf\xe0\xe1\xe2\xe3\xe4\xe5\xe6\xe7\xe8\xe9\xea\xeb\xec\xed\xee\xef\xf0\xf1\xf2\xf3\xf4\xf5\xf6\xf7\xf8\xf9\xfa\xfb\xfc\xfd\xfe\xff'

# Bash 4.3 and later can give SIGINT and SIGQUIT back to a background
# command. Then the script runs the command in the background, so that it can
# send SIGTERM to the command. Older bash runs the command in the foreground.
FORWARD_TERM=0
if [ "${BASH_VERSINFO[0]}" -gt 4 ] || { [ "${BASH_VERSINFO[0]}" -eq 4 ] && [ "${BASH_VERSINFO[1]}" -ge 3 ]; }; then
  FORWARD_TERM=1
fi

# The language of the messages: pt-BR for a pt* locale, else en-US.
case ${LC_ALL:-${LC_MESSAGES:-${LANG:-}}} in
  pt*) UI_LANG=pt ;;
  *) UI_LANG=en ;;
esac

# Use the C locale in the script. The command gets the locale of the caller
# (see restore_locale).
ORIG_LC_ALL_SET=${LC_ALL+x}
ORIG_LC_ALL=${LC_ALL-}
LC_ALL=C

TMP_DIR=
# The PID of the command, and the first stop signal (see on_signal).
CHILD=
STOP_SIGNAL=
# shellcheck disable=SC2329 # The EXIT trap calls it.
cleanup() {
  if [ -n "$TMP_DIR" ]; then
    rm -rf "$TMP_DIR"
  fi
}
trap cleanup EXIT

# ---------------------------------------------------------------------------
# Messages

# Set MSG to the text of the message $1 in the language of the user.
msg() {
  case $UI_LANG.$1 in
    en.warning) MSG='warning' ;;
    pt.warning) MSG='aviso' ;;
    en.error) MSG='error' ;;
    pt.error) MSG='erro' ;;

    en.unknown_option) MSG='unknown option: %s. Use --help to see the options.' ;;
    pt.unknown_option) MSG='opção desconhecida: %s. Use --help para ver as opções.' ;;
    en.option_value) MSG='the option %s needs a value.' ;;
    pt.option_value) MSG='a opção %s precisa de um valor.' ;;
    en.no_job) MSG='give the job name with --job.' ;;
    pt.no_job) MSG='informe o nome do job com --job.' ;;
    en.no_expect) MSG='give the expected duration with --expect.' ;;
    pt.no_expect) MSG='informe a duração esperada com --expect.' ;;
    en.no_command) MSG='give the command after --.' ;;
    pt.no_command) MSG='informe o comando depois de --.' ;;
    en.bad_job) MSG='the job name must be UTF-8 text with 1 to 100 characters and no control characters.' ;;
    pt.bad_job) MSG='o nome do job deve ser texto UTF-8 com 1 a 100 caracteres e sem caracteres de controle.' ;;
    en.bad_duration) MSG='%s: "%s" is not a duration such as 90s, 15m, 1h30m or 2d.' ;;
    pt.bad_duration) MSG='%s: "%s" não é uma duração como 90s, 15m, 1h30m ou 2d.' ;;
    en.expect_range) MSG='--expect must be from 5 seconds to 35 days.' ;;
    pt.expect_range) MSG='--expect deve ser de 5 segundos a 35 dias.' ;;
    en.grace_range) MSG='--grace must be 35 days or less.' ;;
    pt.grace_range) MSG='--grace deve ser de no máximo 35 dias.' ;;
    en.bad_tag) MSG='the tag "%s" must be UTF-8 text with 1 to 50 characters and no control characters.' ;;
    pt.bad_tag) MSG='a tag "%s" deve ser texto UTF-8 com 1 a 50 caracteres e sem caracteres de controle.' ;;
    en.too_many_tags) MSG='give 10 different tags or less.' ;;
    pt.too_many_tags) MSG='informe no máximo 10 tags diferentes.' ;;
    en.bad_meta) MSG='--meta needs KEY=VALUE in UTF-8 text, with a key that is not empty: "%s".' ;;
    pt.bad_meta) MSG='--meta precisa de CHAVE=VALOR em texto UTF-8, com uma chave não vazia: "%s".' ;;
    en.meta_size) MSG='the metadata must be 4 KB or less as JSON.' ;;
    pt.meta_size) MSG='os metadados devem ter no máximo 4 KB em JSON.' ;;
    en.not_found) MSG='%s: command not found' ;;
    pt.not_found) MSG='%s: comando não encontrado' ;;

    en.not_configured) MSG='no server URL or API key. Run "cronchk.sh init", or set CRONCHK_URL and CRONCHK_KEY. The command runs with no pings.' ;;
    pt.not_configured) MSG='sem URL do servidor ou chave de API. Execute "cronchk.sh init" ou defina CRONCHK_URL e CRONCHK_KEY. O comando é executado sem pings.' ;;
    en.config_url) MSG='the server URL must start with http:// or https://. The command runs with no pings.' ;;
    pt.config_url) MSG='a URL do servidor deve começar com http:// ou https://. O comando é executado sem pings.' ;;
    en.config_key) MSG='the API key must be ck_ and 40 characters. The command runs with no pings.' ;;
    pt.config_key) MSG='a chave de API deve ser ck_ e 40 caracteres. O comando é executado sem pings.' ;;
    en.no_curl) MSG='curl is not installed. The command runs with no pings.' ;;
    pt.no_curl) MSG='o curl não está instalado. O comando é executado sem pings.' ;;
    en.no_capture) MSG='cannot make a temporary folder. The fail ping does not include the output.' ;;
    pt.no_capture) MSG='não foi possível criar uma pasta temporária. O ping de falha não inclui a saída.' ;;
    en.ping_failed) MSG='cannot send the %s ping (attempts: %s): %s.' ;;
    pt.ping_failed) MSG='não foi possível enviar o ping %s (tentativas: %s): %s.' ;;

    en.reason_key) MSG='the server refused the API key (HTTP 401)' ;;
    pt.reason_key) MSG='o servidor recusou a chave de API (HTTP 401)' ;;
    en.reason_refused) MSG='the server refused the ping (HTTP %s): %s' ;;
    pt.reason_refused) MSG='o servidor recusou o ping (HTTP %s): %s' ;;
    en.reason_redirect) MSG='the server sent a redirect (HTTP %s). Use the final URL' ;;
    pt.reason_redirect) MSG='o servidor enviou um redirecionamento (HTTP %s). Use a URL final' ;;
    en.reason_unexpected) MSG='the answer (HTTP %s) does not come from a cronchk server. Check the URL' ;;
    pt.reason_unexpected) MSG='a resposta (HTTP %s) não vem de um servidor cronchk. Verifique a URL' ;;
    en.reason_busy) MSG='the server is not available (HTTP %s)' ;;
    pt.reason_busy) MSG='o servidor não está disponível (HTTP %s)' ;;
    en.reason_resolve) MSG='cannot find the server host name' ;;
    pt.reason_resolve) MSG='não foi possível encontrar o nome do servidor' ;;
    en.reason_connect) MSG='cannot connect to the server' ;;
    pt.reason_connect) MSG='não foi possível conectar ao servidor' ;;
    en.reason_timeout) MSG='the server did not answer in time' ;;
    pt.reason_timeout) MSG='o servidor não respondeu a tempo' ;;
    en.reason_curl) MSG='curl error (exit code %s)' ;;
    pt.reason_curl) MSG='erro do curl (código de saída %s)' ;;

    en.prompt_url) MSG='Server URL' ;;
    pt.prompt_url) MSG='URL do servidor' ;;
    en.prompt_key) MSG='API key' ;;
    pt.prompt_key) MSG='Chave de API' ;;
    en.init_args) MSG='init takes no arguments.' ;;
    pt.init_args) MSG='init não aceita argumentos.' ;;
    en.init_url) MSG='the URL must start with http:// or https://, with no spaces.' ;;
    pt.init_url) MSG='a URL deve começar com http:// ou https://, sem espaços.' ;;
    en.init_key) MSG='the API key must be ck_ and 40 characters (a to z, 2 to 7).' ;;
    pt.init_key) MSG='a chave de API deve ser ck_ e 40 caracteres (a a z, 2 a 7).' ;;
    en.init_eof) MSG='no answer: the input stopped.' ;;
    pt.init_eof) MSG='sem resposta: a entrada terminou.' ;;
    en.no_home) MSG='HOME is not set, so there is no place for the configuration file.' ;;
    pt.no_home) MSG='HOME não está definido, então não há lugar para o arquivo de configuração.' ;;
    en.init_write) MSG='cannot write the file %s.' ;;
    pt.init_write) MSG='não foi possível gravar o arquivo %s.' ;;
    en.init_no_curl) MSG='curl is not installed. Install curl, then run "cronchk.sh init" again.' ;;
    pt.init_no_curl) MSG='o curl não está instalado. Instale o curl e execute "cronchk.sh init" de novo.' ;;
    en.init_saved) MSG='Saved the configuration in %s.' ;;
    pt.init_saved) MSG='Configuração gravada em %s.' ;;
    en.init_testing) MSG='Sending a test ping for the job %s.' ;;
    pt.init_testing) MSG='Enviando um ping de teste para o job %s.' ;;
    en.init_ok) MSG='The test ping is correct. Find the job %s on the dashboard.' ;;
    pt.init_ok) MSG='O ping de teste funcionou. Veja o job %s no painel.' ;;
    en.init_failed) MSG='the test ping failed. Check the URL and the API key, then run "cronchk.sh init" again.' ;;
    pt.init_failed) MSG='o ping de teste falhou. Verifique a URL e a chave de API e execute "cronchk.sh init" de novo.' ;;

    *) MSG=$1 ;;
  esac
}

# Write "cronchk.sh: KIND: MESSAGE" on stderr. $1 is the kind (warning or
# error), $2 the message name, and the other arguments go into the message.
say() {
  local kind fmt
  msg "$1"
  kind=$MSG
  msg "$2"
  fmt=$MSG
  shift 2
  # shellcheck disable=SC2059 # The format comes from msg.
  printf "cronchk.sh: %s: $fmt\n" "$kind" "$@" >&2
}

warn() {
  say warning "$@"
}

# Write an error about the arguments and exit with code 2.
usage_error() {
  say error "$@"
  exit 2
}

# Write a message on stdout. $1 is the message name.
info() {
  msg "$1"
  shift
  # shellcheck disable=SC2059 # The format comes from msg.
  printf "$MSG\n" "$@"
}

usage() {
  if [ "$UI_LANG" = pt ]; then
    printf '%s\n' \
      'Uso:' \
      '  cronchk.sh init' \
      '  cronchk.sh --job NOME --expect DURAÇÃO [OPÇÕES] -- COMANDO [ARG...]' \
      '' \
      'Executa COMANDO e envia pings ao servidor cronchk: um início antes dele, e um' \
      'sucesso ou uma falha depois dele. A saída de COMANDO não muda. O código de' \
      'saída de cronchk.sh é o código de saída de COMANDO.' \
      '' \
      'Comandos:' \
      '  init                Pede a URL do servidor e a chave de API, grava as duas' \
      '                      e envia um ping de teste.' \
      '' \
      'Opções:' \
      '  --job NOME          Nome do job (obrigatório), de 1 a 100 caracteres.' \
      '  --expect DURAÇÃO    Duração esperada (obrigatória), como 90s, 15m, 1h30m ou' \
      '                      2d. De 5 segundos a 35 dias.' \
      '  --grace DURAÇÃO     Tempo extra antes de o job ficar atrasado. No máximo 35 dias.' \
      '  --tag TAG           Uma tag, de 1 a 50 caracteres. Repita para mais tags' \
      '                      (no máximo 10).' \
      '  --meta CHAVE=VALOR  Um metadado. Repita para mais valores (no máximo 4 KB).' \
      '  -h, --help          Mostra esta ajuda.' \
      '' \
      'Configuração:' \
      '  CRONCHK_URL e CRONCHK_KEY no ambiente, ou o arquivo que "cronchk.sh init"' \
      '  grava: ~/.config/cronchk/config, ou /etc/cronchk.conf para o root.' \
      '  As variáveis de ambiente têm prioridade sobre o arquivo.' \
      '' \
      'Códigos de saída:' \
      '  O código de saída de COMANDO, ou 2 se um argumento não for válido (então' \
      '  COMANDO não é executado).'
  else
    printf '%s\n' \
      'Usage:' \
      '  cronchk.sh init' \
      '  cronchk.sh --job NAME --expect DURATION [OPTIONS] -- COMMAND [ARG...]' \
      '' \
      'Run COMMAND and send pings to the cronchk server: a start before it, and a' \
      'success or a fail after it. The output of COMMAND does not change. The exit' \
      'code of cronchk.sh is the exit code of COMMAND.' \
      '' \
      'Commands:' \
      '  init                Ask for the server URL and the API key, save them and' \
      '                      send a test ping.' \
      '' \
      'Options:' \
      '  --job NAME          The job name (required), 1 to 100 characters.' \
      '  --expect DURATION   The expected duration (required), such as 90s, 15m,' \
      '                      1h30m or 2d. 5 seconds to 35 days.' \
      '  --grace DURATION    Extra time before the job is late. 35 days or less.' \
      '  --tag TAG           A tag, 1 to 50 characters. Repeat for more tags' \
      '                      (10 or less).' \
      '  --meta KEY=VALUE    A metadata value. Repeat for more values (4 KB or less).' \
      '  -h, --help          Show this help.' \
      '' \
      'Configuration:' \
      '  CRONCHK_URL and CRONCHK_KEY in the environment, or the file that' \
      '  "cronchk.sh init" writes: ~/.config/cronchk/config, or /etc/cronchk.conf' \
      '  for root. The environment variables override the file.' \
      '' \
      'Exit codes:' \
      '  The exit code of COMMAND, or 2 if an argument is not valid (then COMMAND' \
      '  does not run).'
  fi
}

# ---------------------------------------------------------------------------
# Text checks and JSON

# Set TRIMMED to $1 with the white space removed at the two ends.
trim() {
  local text=$1
  text=${text#"${text%%[![:space:]]*}"}
  TRIMMED=${text%"${text##*[![:space:]]}"}
}

# The UTF-8 forms of the Unicode white space characters that are not ASCII:
# U+0085, U+00A0, U+1680, U+2000 to U+200A, U+2028, U+2029, U+202F, U+205F
# and U+3000.
UNICODE_SPACES=($'\xc2\x85' $'\xc2\xa0' $'\xe1\x9a\x80' $'\xe2\x80\x80' $'\xe2\x80\x81'
  $'\xe2\x80\x82' $'\xe2\x80\x83' $'\xe2\x80\x84' $'\xe2\x80\x85' $'\xe2\x80\x86'
  $'\xe2\x80\x87' $'\xe2\x80\x88' $'\xe2\x80\x89' $'\xe2\x80\x8a' $'\xe2\x80\xa8'
  $'\xe2\x80\xa9' $'\xe2\x80\xaf' $'\xe2\x81\x9f' $'\xe3\x80\x80')

# Set TRIMMED to $1 with the white space removed at the two ends, also the
# Unicode white space, as the server does (Rust str::trim).
trim_unicode() {
  local text=$1 space changed=1
  while [ "$changed" -eq 1 ]; do
    changed=0
    trim "$text"
    text=$TRIMMED
    for space in "${UNICODE_SPACES[@]}"; do
      case $text in
        "$space"*)
          text=${text#"$space"}
          changed=1
          ;;
      esac
      case $text in
        *"$space")
          text=${text%"$space"}
          changed=1
          ;;
      esac
    done
  done
  TRIMMED=$text
}

# Return 0 if $1 contains a control character (ASCII or C1).
has_control() {
  case $1 in
    *[$CTRL_BYTES]* | *$'\xc2'[$C1_BYTES]*) return 0 ;;
  esac
  return 1
}

# Read $1 as UTF-8, as the server reads it: no overlong forms, no surrogates
# and nothing above U+10FFFF. Set UTF8_STARTS to the offset of each
# character, and UTF8_BAD to the number of bytes that are not part of a valid
# sequence. Each such byte counts as one character: the server changes it
# into U+FFFD.
utf8_scan() {
  local text=$1 size=${#1} i=0 n=0 start byte need low high
  UTF8_STARTS=()
  UTF8_BAD=0
  while ((i < size)); do
    start=$i
    UTF8_STARTS[n]=$i
    n=$((n + 1))
    printf -v byte '%d' "'${text:i:1}"
    # For a byte above 127, bash 3.2 gives a negative value, and bash with
    # musl gives U+DF80 and the byte. The low 8 bits are the byte in each case.
    byte=$((byte & 255))
    i=$((i + 1))
    ((byte < 128)) && continue
    low=128
    high=191
    if ((byte >= 194 && byte <= 223)); then
      need=1
    elif ((byte == 224)); then
      need=2 low=160
    elif ((byte == 237)); then
      need=2 high=159
    elif ((byte >= 225 && byte <= 239)); then
      need=2
    elif ((byte == 240)); then
      need=3 low=144
    elif ((byte >= 241 && byte <= 243)); then
      need=3
    elif ((byte == 244)); then
      need=3 high=143
    else
      need=-1
    fi
    while ((need > 0 && i < size)); do
      printf -v byte '%d' "'${text:i:1}"
      byte=$((byte & 255))
      ((byte >= low && byte <= high)) || break
      low=128
      high=191
      i=$((i + 1))
      need=$((need - 1))
    done
    if ((need != 0)); then
      # Not a valid sequence: its first byte is one character. Read again
      # from the next byte.
      UTF8_BAD=$((UTF8_BAD + 1))
      i=$((start + 1))
    fi
  done
}

# Return 0 if $1 is valid UTF-8.
valid_utf8() {
  case $1 in
    *[$HIGH_BYTES]*) ;;
    *) return 0 ;;
  esac
  utf8_scan "$1"
  [ "$UTF8_BAD" -eq 0 ]
}

# Set COUNT to the number of UTF-8 characters in $1.
char_count() {
  local bare=${1//[$CONT_BYTES]/}
  COUNT=${#bare}
}

# Check a name such as the job name, a tag or the host name, as the server
# checks it. Set NAME to $1 with the white space removed at the two ends.
# Return 0 if NAME is valid UTF-8 with 1 to $2 characters and no control
# characters.
check_name() {
  trim_unicode "$1"
  NAME=$TRIMMED
  [ -n "$NAME" ] || return 1
  if has_control "$NAME" || ! valid_utf8 "$NAME"; then
    return 1
  fi
  char_count "$NAME"
  [ "$COUNT" -le "$2" ]
}

# Set DURATION to the number of seconds in the duration $1: a number of
# seconds (900), or whole numbers with the units d, h, m and s, from the
# largest to the smallest (90s, 15m, 1h30m, 2d). Return 1 if $1 is not a
# duration.
parse_duration() {
  local rest=$1 number unit rank last=0 factor
  DURATION=0
  case $rest in
    '' | *[!0-9dhms]*) return 1 ;;
  esac
  case $rest in
    *[!0-9]*) ;;
    *) rest=${rest}s ;;
  esac
  while [ -n "$rest" ]; do
    number=${rest%%[dhms]*}
    rest=${rest#"$number"}
    unit=${rest:0:1}
    rest=${rest:1}
    case $unit in
      d) rank=1 factor=86400 ;;
      h) rank=2 factor=3600 ;;
      m) rank=3 factor=60 ;;
      s) rank=4 factor=1 ;;
      *) return 1 ;;
    esac
    case $number in
      '' | *[!0-9]*) return 1 ;;
    esac
    # Each unit comes one time, from the largest to the smallest.
    [ "$rank" -gt "$last" ] || return 1
    last=$rank
    # Remove the leading zeros, so that bash does not read an octal number.
    number=${number#"${number%%[!0]*}"}
    # More than 9 digits is out of range. Stop before an overflow.
    if [ "${#number}" -gt 9 ]; then
      number=999999999
    fi
    DURATION=$((DURATION + ${number:-0} * factor))
  done
  return 0
}

# Set JSON to $1 as a JSON string, with the quotes. The escapes are the same
# as the escapes of the server (serde_json), so that the sizes agree. Bytes
# that are not ASCII do not change.
json_string() {
  local text=$1 i char hex
  text=${text//\\/\\\\}
  text=${text//\"/\\\"}
  text=${text//$'\n'/\\n}
  text=${text//$'\r'/\\r}
  text=${text//$'\t'/\\t}
  text=${text//$'\b'/\\b}
  text=${text//$'\f'/\\f}
  case $text in
    *[$ESCAPE_BYTES]*)
      i=0
      while [ "$i" -lt "${#ESCAPE_BYTES}" ]; do
        char=${ESCAPE_BYTES:i:1}
        case $text in
          *"$char"*)
            printf -v hex '%04x' "'$char"
            text=${text//"$char"/\\u$hex}
            ;;
        esac
        i=$((i + 1))
      done
      ;;
  esac
  JSON="\"$text\""
}

# Set TAIL to the last MAX_MESSAGE_CHARS UTF-8 characters of the file $1,
# with no NUL bytes and no newlines at the end.
output_tail() {
  local text size start=0 count window=$((MAX_MESSAGE_CHARS * 4 + 3))
  # The server removes the control characters, but not the tab and the
  # newline, before it cuts the message. Do the same, so that the cut is
  # correct. Read more bytes, because the removal makes the text shorter. The
  # C locale makes tr accept bytes that are not UTF-8.
  text=$(LC_ALL=C tail -c "$COPY_BYTES" "$1" 2>/dev/null |
    LC_ALL=C tr -d '\000-\010\013-\037\177')
  # Also remove the C1 control characters (U+0080 to U+009F).
  text=${text//$'\xc2'[$C1_BYTES]/}
  # 4 bytes for each character, and 3 bytes of a character that the cut splits.
  size=${#text}
  if [ "$size" -gt "$window" ]; then
    text=${text:size-window}
  fi
  # Remove the end of a character that a cut split.
  while [ "$start" -lt 3 ]; do
    case ${text:start:1} in
      [$CONT_BYTES]) start=$((start + 1)) ;;
      *) break ;;
    esac
  done
  text=${text:start}
  size=${#text}
  case $text in
    *[$HIGH_BYTES]*) ;;
    *)
      # ASCII: one byte is one character.
      if [ "$size" -gt "$MAX_MESSAGE_CHARS" ]; then
        text=${text:size-MAX_MESSAGE_CHARS}
      fi
      TAIL=$text
      return
      ;;
  esac
  utf8_scan "$text"
  count=${#UTF8_STARTS[@]}
  if [ "$count" -gt "$MAX_MESSAGE_CHARS" ]; then
    text=${text:${UTF8_STARTS[count - MAX_MESSAGE_CHARS]}}
  fi
  TAIL=$text
}

# ---------------------------------------------------------------------------
# Configuration

# Set CONFIG_PATH to the configuration file of the user: /etc/cronchk.conf
# for root, else ~/.config/cronchk/config. It is empty if HOME is not set.
config_path() {
  if [ "${CRONCHK_TEST_EUID:-$EUID}" = 0 ]; then
    CONFIG_PATH=${CRONCHK_TEST_SYSTEM_CONFIG:-/etc/cronchk.conf}
  elif [ -n "${HOME:-}" ]; then
    CONFIG_PATH=${HOME%/}/.config/cronchk/config
  else
    CONFIG_PATH=
  fi
}

# Set URL and KEY from the environment and the configuration file. The
# environment overrides the file. The script reads the file as data: it does
# not run it.
load_config() {
  local line name value file_url='' file_key=''
  config_path
  if [ -n "$CONFIG_PATH" ] && [ -f "$CONFIG_PATH" ] && [ -r "$CONFIG_PATH" ]; then
    # Each line is NAME=VALUE. Spaces around the "=", an "export" before the
    # name and one pair of quotes around the value are permitted.
    while IFS= read -r line || [ -n "$line" ]; do
      case $line in
        *=*) ;;
        *) continue ;;
      esac
      trim "${line%%=*}"
      name=$TRIMMED
      case $name in
        export[[:space:]]*)
          trim "${name#export}"
          name=$TRIMMED
          ;;
      esac
      trim "${line#*=}"
      value=$TRIMMED
      case $value in
        \"*\")
          value=${value#\"}
          value=${value%\"}
          ;;
        \'*\')
          value=${value#\'}
          value=${value%\'}
          ;;
      esac
      case $name in
        CRONCHK_URL) file_url=$value ;;
        CRONCHK_KEY) file_key=$value ;;
      esac
    done <"$CONFIG_PATH"
  fi
  URL=${CRONCHK_URL:-$file_url}
  KEY=${CRONCHK_KEY:-$file_key}
  URL=$(strip_slashes "$URL")
}

# Write $1 with no slashes at the end.
strip_slashes() {
  local url=$1
  while [ "${url%/}" != "$url" ]; do
    url=${url%/}
  done
  printf '%s' "$url"
}

valid_url() {
  case $1 in
    http://?* | https://?*) ;;
    *) return 1 ;;
  esac
  case $1 in
    *[[:space:]]* | *[$CTRL_BYTES]*) return 1 ;;
  esac
  return 0
}

valid_key() {
  [ "${#1}" -eq 43 ] || return 1
  case $1 in
    ck_*) ;;
    *) return 1 ;;
  esac
  case ${1#ck_} in
    *[!abcdefghijklmnopqrstuvwxyz234567]*) return 1 ;;
  esac
  return 0
}

# ---------------------------------------------------------------------------
# Pings

# Send the ping body $2 for the event $1, with retries. Return 0 when the
# server accepts it. On a failure, write a warning and set PING_KEY_REFUSED
# to 1 if the server refused the API key.
send_ping() {
  local event=$1 body=$2 attempt=1 started=$SECONDS max_time out status rc
  local reason='' retry delay
  PING_KEY_REFUSED=0
  while :; do
    max_time=$((PING_BUDGET - (SECONDS - started)))
    if [ "$max_time" -gt "$MAX_TIME" ]; then
      max_time=$MAX_TIME
    fi
    # The API key goes in a curl configuration on a pipe, not on the command
    # line, so that other users cannot see it with ps.
    out=$(printf '%s' "$body" | curl -s -A cronchk.sh \
      --connect-timeout "$CONNECT_TIMEOUT" --max-time "$max_time" \
      -H 'Content-Type: application/json' \
      -K <(printf 'header = "Authorization: Bearer %s"\n' "$KEY") \
      --data-binary @- -w '\n%{http_code}' \
      "$URL/api/v1/ping" 2>/dev/null)
    rc=$?
    status=${out##*$'\n'}
    out=${out%$'\n'*}
    retry=0
    case $status in
      2??)
        # Another web server at a wrong URL can also answer 2xx.
        case $out in
          *'"ok":true'*) return 0 ;;
        esac
        msg reason_unexpected
        # shellcheck disable=SC2059 # The format comes from msg.
        printf -v reason "$MSG" "$status"
        ;;
      401)
        msg reason_key
        reason=$MSG
        PING_KEY_REFUSED=1
        ;;
      3??)
        msg reason_redirect
        # shellcheck disable=SC2059 # The format comes from msg.
        printf -v reason "$MSG" "$status"
        ;;
      408 | 429 | 5??)
        msg reason_busy
        # shellcheck disable=SC2059 # The format comes from msg.
        printf -v reason "$MSG" "$status"
        retry=1
        ;;
      [1-4]??)
        # Show the error text of the server: {"ok":false,"error":"..."}.
        case $out in
          *'"error":'*)
            trim "${out#*\"error\":}"
            out=${TRIMMED#\"}
            out=${out%\"*}
            ;;
        esac
        if has_control "$out"; then
          out=''
        fi
        msg reason_refused
        # shellcheck disable=SC2059 # The format comes from msg.
        printf -v reason "$MSG" "$status" "${out:0:300}"
        ;;
      *)
        case $rc in
          6) msg reason_resolve ;;
          7) msg reason_connect ;;
          28) msg reason_timeout ;;
          *) msg reason_curl ;;
        esac
        # shellcheck disable=SC2059 # The format comes from msg.
        printf -v reason "$MSG" "$rc"
        # Do not retry a bad URL or a TLS certificate problem.
        case $rc in
          1 | 2 | 3 | 51 | 58 | 60 | 77 | 83) ;;
          *) retry=1 ;;
        esac
        ;;
    esac
    # After a stop signal, do not try again: stop soon.
    if [ "$retry" -eq 0 ] || [ "$attempt" -ge "$PING_ATTEMPTS" ] || [ -n "$STOP_SIGNAL" ]; then
      break
    fi
    delay=$((1 << (attempt - 1)))
    if [ $((SECONDS - started + delay + 1)) -ge "$PING_BUDGET" ]; then
      break
    fi
    sleep "$delay"
    if [ -n "$STOP_SIGNAL" ]; then
      break
    fi
    attempt=$((attempt + 1))
  done
  warn ping_failed "$event" "$attempt" "$reason"
  return 1
}

# Set RUN_ID to a new run name. A start must not use the prefix "auto-".
new_run_id() {
  RUN_ID="$(date +%s 2>/dev/null)-$$-$RANDOM$RANDOM"
}

# Set HOST_JSON to the host name as a JSON string, or to nothing if the
# server would refuse the host name.
host_json() {
  local host=${HOSTNAME:-}
  if [ -z "$host" ]; then
    host=$(uname -n 2>/dev/null)
  fi
  HOST_JSON=
  if check_name "$host" "$MAX_HOST_CHARS"; then
    json_string "$NAME"
    HOST_JSON=$JSON
  fi
}

# ---------------------------------------------------------------------------
# The command

# Give the command the locale of the caller. If the caller did not set
# LC_ALL, the LC_ALL=C of this script is not exported, so do nothing: "unset
# LC_ALL" in a subshell can crash bash with libintl on macOS (Homebrew), when
# no locale variable is set.
restore_locale() {
  if [ -n "$ORIG_LC_ALL_SET" ]; then
    LC_ALL=$ORIG_LC_ALL
  fi
}

# Run the command "$@" in a subshell. The subshell does not run functions or
# builtins of this script: exec runs a program only.
exec_command() {
  restore_locale
  case $1 in
    */*) [ -e "$1" ] ;;
    *) type -P -- "$1" >/dev/null 2>&1 ;;
  esac || {
    msg not_found
    # shellcheck disable=SC2059 # The format comes from msg.
    printf "cronchk.sh: $MSG\n" "$1" >&2
    exit 127
  }
  exec "$@"
}

# The trap of the stop signals INT, QUIT, HUP and TERM ($1). A signal to the
# process group stops the command, but not this script: the end ping must go.
# Record the first signal, so that the pings do not try again. Send a SIGTERM
# that the script gets to the command (bash 4.3 or later).
# shellcheck disable=SC2329 # The traps in cmd_run call it.
on_signal() {
  if [ -z "$STOP_SIGNAL" ]; then
    STOP_SIGNAL=$1
  fi
  if [ "$1" = TERM ] && [ "$FORWARD_TERM" -eq 1 ] && [ -n "$CHILD" ]; then
    kill -TERM "$CHILD" 2>/dev/null
  fi
}

# Set CODE to the exit code for the stop signal $1: 128 and its number.
signal_code() {
  case $1 in
    HUP) CODE=129 ;;
    INT) CODE=130 ;;
    QUIT) CODE=131 ;;
    *) CODE=143 ;;
  esac
}

# Wait until the processes $2... stop, for $1 steps of 0.05 s or less. Return
# 1 if a process still runs at the end.
wait_for_pids() {
  local steps=$1 pid running
  shift
  while :; do
    running=0
    for pid in "$@"; do
      if kill -0 "$pid" 2>/dev/null; then
        running=1
      fi
    done
    if [ "$running" -eq 0 ]; then
      return 0
    fi
    if [ "$steps" -le 0 ]; then
      return 1
    fi
    # A sleep with no fractions takes 1 s: count it as 20 steps.
    sleep 0.05 2>/dev/null || {
      sleep 1
      steps=$((steps - 19))
    }
    steps=$((steps - 1))
  done
}

# Run the command "$@" with the output of MODE ($1), and set CODE to its exit
# code. MODE "inherit": the stdout and stderr of this script. "merged": fd 6
# (the FIFO out) for stdout and stderr. "separate": fd 6 and fd 7 (the FIFO
# err). Fd 9 is the stderr of this script. The command does not get fd 6 to 9.
start_command() {
  local mode=$1
  shift
  if [ "$FORWARD_TERM" -eq 1 ]; then
    # A background command ignores SIGINT and SIGQUIT, and its stdin is
    # /dev/null. Give it the default signal actions and the stdin of the script.
    case $mode in
      inherit) (trap - INT QUIT && exec_command "$@") <&0 2>&9 8>&- 9>&- & ;;
      merged) (trap - INT QUIT && exec_command "$@") <&0 >&6 2>&6 6>&- 7>&- 8>&- 9>&- & ;;
      *) (trap - INT QUIT && exec_command "$@") <&0 >&6 2>&7 6>&- 7>&- 8>&- 9>&- & ;;
    esac
    CHILD=$!
    # A SIGTERM that came just before the command started.
    if [ "$STOP_SIGNAL" = TERM ]; then
      kill -TERM "$CHILD" 2>/dev/null
    fi
    # A signal with a trap stops wait. Wait again until the command stops,
    # then get its exit code.
    while kill -0 "$CHILD" 2>/dev/null; do
      wait "$CHILD"
    done
    wait "$CHILD"
    CODE=$?
    # The system can give the PID to a new process: do not signal it.
    CHILD=
  else
    case $mode in
      inherit) (exec_command "$@") 2>&9 8>&- 9>&- ;;
      merged) (exec_command "$@") >&6 2>&6 6>&- 7>&- 8>&- 9>&- ;;
      *) (exec_command "$@") >&6 2>&7 6>&- 7>&- 8>&- 9>&- ;;
    esac
    CODE=$?
  fi
}

# Run the command "$@" and set CODE to its exit code. $1 is 1 to keep the end
# of the output in OUTPUT_FILE, for the fail ping. When stdout or stderr is a
# terminal, the script does not copy the output: the command keeps the
# terminal.
run_command() {
  local capture=$1 mode=inherit out_pid err_pid='' tail_pid
  shift
  OUTPUT_FILE=
  if [ -n "$STOP_SIGNAL" ]; then
    # A stop signal came before the command started: do not start it.
    signal_code "$STOP_SIGNAL"
    return
  fi
  if [ "$capture" -eq 1 ] && [ ! -t 1 ] && [ ! -t 2 ]; then
    if TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/cronchk.XXXXXX" 2>/dev/null) &&
      mkfifo "$TMP_DIR/out" "$TMP_DIR/err" "$TMP_DIR/log" 2>/dev/null; then
      # The copies ignore the stop signals: they stop at the end of the
      # output, so that the output of the command after a signal is not lost.
      # tail keeps only the end of the output in memory: no disk space.
      (trap '' INT QUIT TERM HUP && exec tail -c "$COPY_BYTES") \
        <"$TMP_DIR/log" >"$TMP_DIR/output" 2>/dev/null &
      tail_pid=$!
      # Keep the log open until the copies stop, so that tail gets all of it.
      exec 8>"$TMP_DIR/log"
      (trap '' INT QUIT TERM HUP && exec tee "$TMP_DIR/log") <"$TMP_DIR/out" 8>&- &
      out_pid=$!
      if [ /dev/stdout -ef /dev/stderr ]; then
        # stdout and stderr go to the same file (as in cron, or with 2>&1):
        # keep one stream, so that the order of the lines does not change.
        mode=merged
      else
        (trap '' INT QUIT TERM HUP && exec tee "$TMP_DIR/log") <"$TMP_DIR/err" >&2 8>&- &
        err_pid=$!
        mode=separate
      fi
      # This script opens the FIFOs for the command. So each copy gets the
      # end of its input when this script and the command close them, also
      # if the command stops before it starts.
      exec 6>"$TMP_DIR/out"
      if [ "$mode" = separate ]; then
        exec 7>"$TMP_DIR/err"
      fi
    else
      warn no_capture
    fi
  fi
  # The stderr of start_command goes to /dev/null, so that bash writes no
  # message when a signal stops the command (such as "Terminated").
  {
    start_command "$mode" "$@"
  } 9>&2 2>/dev/null
  if [ "$mode" != inherit ]; then
    exec 6>&- 7>&-
    # Wait for the copies of the output for a short time only: a background
    # process of the command can keep the output open.
    if wait_for_pids "$TEE_WAIT_STEPS" "$out_pid" ${err_pid:+"$err_pid"}; then
      exec 8>&-
      if wait_for_pids "$TEE_WAIT_STEPS" "$tail_pid"; then
        OUTPUT_FILE=$TMP_DIR/output
      fi
    else
      exec 8>&-
    fi
  fi
}

# ---------------------------------------------------------------------------
# Subcommands

# Ask a question on stderr and set ANSWER to the trimmed answer. $1 is the
# message name of the question, $2 the default value to show, $3 is 1 to hide
# the answer on a terminal. Return 1 if the input stopped with no answer.
ask() {
  local rc
  msg "$1"
  if [ -n "$2" ]; then
    printf '%s [%s]: ' "$MSG" "$2" >&2
  else
    printf '%s: ' "$MSG" >&2
  fi
  ANSWER=
  if [ "$3" = 1 ] && [ -t 0 ]; then
    IFS= read -r -s ANSWER
    rc=$?
    printf '\n' >&2
  else
    IFS= read -r ANSWER
    rc=$?
  fi
  trim "$ANSWER"
  ANSWER=$TRIMMED
  [ "$rc" -eq 0 ] || [ -n "$ANSWER" ]
}

# Write the configuration file CONFIG_PATH with mode 600.
write_config() {
  local dir=${CONFIG_PATH%/*} tmp
  if [ ! -d "$dir" ]; then
    (umask 077 && mkdir -p "$dir") 2>/dev/null || return 1
  fi
  tmp=$(umask 077 && mktemp "$CONFIG_PATH.XXXXXX" 2>/dev/null) || return 1
  if printf '%s\n' \
    '# cronchk.sh configuration. "cronchk.sh init" writes this file.' \
    '# The environment variables CRONCHK_URL and CRONCHK_KEY override it.' \
    "CRONCHK_URL=$1" \
    "CRONCHK_KEY=$2" >"$tmp" &&
    chmod 600 "$tmp" && mv -f "$tmp" "$CONFIG_PATH"; then
    return 0
  fi
  rm -f "$tmp"
  return 1
}

cmd_init() {
  local default_url default_key shown url key got body
  if [ "$#" -ne 0 ]; then
    usage_error init_args
  fi
  load_config
  if [ -z "$CONFIG_PATH" ]; then
    say error no_home
    exit 1
  fi
  default_url=$URL
  default_key=$KEY

  while :; do
    ask prompt_url "$default_url" 0
    got=$?
    url=$(strip_slashes "${ANSWER:-$default_url}")
    if [ -z "$url" ] && [ "$got" -ne 0 ]; then
      usage_error init_eof
    fi
    if valid_url "$url"; then
      break
    fi
    say error init_url
    if [ "$got" -ne 0 ]; then
      exit 2
    fi
  done

  shown=
  if [ -n "$default_key" ]; then
    shown=${default_key:0:10}...
  fi
  while :; do
    ask prompt_key "$shown" 1
    got=$?
    key=${ANSWER:-$default_key}
    if [ -z "$key" ] && [ "$got" -ne 0 ]; then
      usage_error init_eof
    fi
    if valid_key "$key"; then
      break
    fi
    say error init_key
    if [ "$got" -ne 0 ]; then
      exit 2
    fi
  done

  if ! write_config "$url" "$key"; then
    say error init_write "$CONFIG_PATH"
    exit 1
  fi
  info init_saved "$CONFIG_PATH"

  if ! command -v curl >/dev/null 2>&1; then
    say error init_no_curl
    exit 1
  fi
  info init_testing "$TEST_JOB"
  URL=$url
  KEY=$key
  new_run_id
  host_json
  body="{\"job\":\"$TEST_JOB\",\"event\":\"start\",\"run_id\":\"$RUN_ID\",\"expected_duration\":\"1m\""
  if [ -n "$HOST_JSON" ]; then
    body="$body,\"host\":$HOST_JSON"
  fi
  if send_ping start "$body}" &&
    send_ping success "{\"job\":\"$TEST_JOB\",\"event\":\"success\",\"run_id\":\"$RUN_ID\"}"; then
    info init_ok "$TEST_JOB"
    exit 0
  fi
  say error init_failed
  exit 1
}

cmd_run() {
  local job='' expect='' grace='' expect_json grace_json='' job_json common
  local tags_json='' meta_json='' arg key value i pings=1 body
  local -a tags meta_keys meta_values
  tags=()
  meta_keys=()
  meta_values=()

  while [ "$#" -gt 0 ]; do
    arg=$1
    case $arg in
      --job | --expect | --grace | --tag | --meta)
        if [ "$#" -lt 2 ]; then
          usage_error option_value "$arg"
        fi
        value=$2
        shift 2
        ;;
      --job=* | --expect=* | --grace=* | --tag=* | --meta=*)
        value=${arg#*=}
        arg=${arg%%=*}
        shift
        ;;
      -h | --help)
        usage
        exit 0
        ;;
      --)
        shift
        break
        ;;
      -*) usage_error unknown_option "$arg" ;;
      *) break ;;
    esac
    case $arg in
      --job) job=$value ;;
      --expect) expect=$value ;;
      --grace) grace=$value ;;
      --tag)
        check_name "$value" "$MAX_TAG_CHARS" || usage_error bad_tag "$value"
        # The server keeps one copy of each tag.
        for i in ${tags[@]+"${tags[@]}"}; do
          if [ "$i" = "$NAME" ]; then
            continue 2
          fi
        done
        if [ "${#tags[@]}" -ge "$MAX_TAGS" ]; then
          usage_error too_many_tags
        fi
        tags[${#tags[@]}]=$NAME
        ;;
      --meta)
        case $value in
          *=*) ;;
          *) usage_error bad_meta "$value" ;;
        esac
        key=${value%%=*}
        # The server reads a byte that is not UTF-8 as U+FFFD (3 bytes), so
        # the size check here would not be correct.
        if [ -z "$key" ] || ! valid_utf8 "$value"; then
          usage_error bad_meta "$value"
        fi
        value=${value#*=}
        # A key that comes again replaces the value.
        i=0
        while [ "$i" -lt "${#meta_keys[@]}" ]; do
          if [ "${meta_keys[i]}" = "$key" ]; then
            meta_values[i]=$value
            continue 2
          fi
          i=$((i + 1))
        done
        meta_keys[${#meta_keys[@]}]=$key
        meta_values[${#meta_values[@]}]=$value
        ;;
    esac
  done

  # Check the arguments before the command runs.
  if [ -z "$job" ]; then
    usage_error no_job
  fi
  check_name "$job" "$MAX_NAME_CHARS" || usage_error bad_job
  job=$NAME
  # As the server, ignore the white space at the ends of a duration.
  trim "$expect"
  expect=$TRIMMED
  if [ -z "$expect" ]; then
    usage_error no_expect
  fi
  parse_duration "$expect" || usage_error bad_duration --expect "$expect"
  if [ "$DURATION" -lt "$MIN_EXPECTED_SECONDS" ] || [ "$DURATION" -gt "$MAX_DURATION_SECONDS" ]; then
    usage_error expect_range
  fi
  trim "$grace"
  grace=$TRIMMED
  if [ -n "$grace" ]; then
    parse_duration "$grace" || usage_error bad_duration --grace "$grace"
    if [ "$DURATION" -gt "$MAX_DURATION_SECONDS" ]; then
      usage_error grace_range
    fi
  fi
  if [ "${#meta_keys[@]}" -gt 0 ]; then
    i=0
    while [ "$i" -lt "${#meta_keys[@]}" ]; do
      json_string "${meta_keys[i]}"
      meta_json="$meta_json,$JSON"
      json_string "${meta_values[i]}"
      meta_json="$meta_json:$JSON"
      i=$((i + 1))
    done
    meta_json="{${meta_json#,}}"
    if [ "${#meta_json}" -gt "$MAX_METADATA_BYTES" ]; then
      usage_error meta_size
    fi
  fi
  if [ "$#" -eq 0 ]; then
    usage_error no_command
  fi

  # From here, a stop signal does not stop the script (see on_signal).
  trap 'on_signal INT' INT
  trap 'on_signal QUIT' QUIT
  trap 'on_signal HUP' HUP
  trap 'on_signal TERM' TERM

  load_config
  if [ -z "$URL" ] || [ -z "$KEY" ]; then
    warn not_configured
    pings=0
  elif ! valid_url "$URL"; then
    warn config_url
    pings=0
  elif ! valid_key "$KEY"; then
    warn config_key
    pings=0
  elif ! command -v curl >/dev/null 2>&1; then
    warn no_curl
    pings=0
  fi
  if [ "$pings" -eq 0 ]; then
    run_command 0 "$@"
    exit "$CODE"
  fi

  # The parts of the ping bodies.
  json_string "$job"
  job_json=$JSON
  json_string "$expect"
  expect_json=$JSON
  if [ -n "$grace" ]; then
    json_string "$grace"
    grace_json=",\"grace\":$JSON"
  fi
  for i in ${tags[@]+"${tags[@]}"}; do
    json_string "$i"
    tags_json="$tags_json,$JSON"
  done
  if [ -n "$tags_json" ]; then
    tags_json=",\"tags\":[${tags_json#,}]"
  fi
  if [ -n "$meta_json" ]; then
    meta_json=",\"metadata\":$meta_json"
  fi
  new_run_id
  host_json
  # The end pings also have the host, the tags and the metadata: if the start
  # ping was lost, the end ping makes the run.
  common="\"job\":$job_json,\"run_id\":\"$RUN_ID\""
  if [ -n "$HOST_JSON" ]; then
    common="$common,\"host\":$HOST_JSON"
  fi
  common="$common$tags_json$meta_json"

  send_ping start "{$common,\"event\":\"start\",\"expected_duration\":$expect_json$grace_json}"
  # With a refused API key, the end ping also fails. Do not send it.
  local end_ping=1
  if [ "$PING_KEY_REFUSED" -eq 1 ]; then
    end_ping=0
  fi

  run_command 1 "$@"

  if [ "$end_ping" -eq 1 ]; then
    if [ "$CODE" -eq 0 ]; then
      send_ping success "{$common,\"event\":\"success\"}"
    else
      body="{$common,\"event\":\"fail\",\"exit_code\":$CODE"
      if [ -n "$OUTPUT_FILE" ]; then
        output_tail "$OUTPUT_FILE"
        if [ -n "$TAIL" ]; then
          json_string "$TAIL"
          body="$body,\"message\":$JSON"
        fi
      fi
      send_ping fail "$body}"
    fi
  fi
  exit "$CODE"
}

case ${1:-} in
  init)
    shift
    cmd_init "$@"
    ;;
  -h | --help | help)
    usage
    exit 0
    ;;
  '')
    usage >&2
    exit 2
    ;;
  *) cmd_run "$@" ;;
esac
