+++
title = "cronchk.sh"
description = "The job wrapper: install it, run init, and put it in front of each command."
weight = 4
+++

`cronchk.sh` runs a command and sends its pings: a start before the command, then a success, or a fail with the exit code and the last 1,000 characters of the output. It needs bash 3.2 or later and curl.

## Install

Install it on each machine that runs jobs, then run `init`:

```sh
curl -fsSL https://cronchk.com/cronchk.sh -o /usr/local/bin/cronchk.sh
chmod 755 /usr/local/bin/cronchk.sh
cronchk.sh init
```

The script is also in the engine repository, in `scripts/cronchk.sh`. [Download cronchk.sh](/cronchk.sh).

`cronchk.sh init` asks for the server URL and an API key. It saves them with mode 600 in `~/.config/cronchk/config`, or in `/etc/cronchk.conf` when root runs it. Then it sends a test ping (a start and a success) for the job `cronchk-sh-test`. Press Enter to keep the value that a prompt shows. With no input (for example in a provisioning script), `init` uses `CRONCHK_URL` and `CRONCHK_KEY` from the environment.

`CRONCHK_URL` and `CRONCHK_KEY` in the environment override the values of the file. The script reads the file as data: it does not run it.

## Use

Put the command after `--`:

```
0 3 * * * cronchk.sh --job nightly-backup --expect 15m -- /opt/backup.sh
```

| Option | Meaning |
| --- | --- |
| `--job NAME` | The job name (required). 1 to 100 characters. |
| `--expect DURATION` | The expected duration (required), such as `90s`, `15m`, `1h30m` or `2d`. 5 seconds to 35 days. |
| `--grace DURATION` | Extra time before the run is late. 35 days or less. |
| `--tag TAG` | A tag, 1 to 50 characters. Repeat the option for more tags (10 or less). |
| `--meta KEY=VALUE` | A metadata value, as a string. Repeat the option for more values (4 KB or less as JSON). |

The command runs as a program, not as a shell builtin. For a shell command, use `-- sh -c '...'`. The [examples](@/docs/examples.md) page has more uses.

## What the script does

- The bytes of stdout and stderr do not change, and stdin goes to the command. When stdout and stderr go to the same file (as in cron), they stay one stream in the same order. When stdout or stderr is a terminal, the script does not copy the output: the command keeps the terminal, and the fail ping has no output.
- Each ping makes 4 attempts or less in 30 seconds or less. It tries again after a network error, 408, 429 and 5xx. It does not try again after 400, 401 or 413. When a ping fails, the script writes a warning on stderr, and the command runs. After a 401 for the start, the script does not send the end ping.
- A signal to the process group (for example Ctrl-C, `timeout` or a systemd stop) stops the command. Then the script sends the fail ping with the exit code (130 for SIGINT, 143 for SIGTERM). With bash 4.3 or later, the script also sends a SIGTERM that it gets to the command (for example as PID 1 in a container). Older bash (such as `/bin/bash` on macOS) cannot do this. If a signal comes before the command starts, the command does not run, and the script sends a fail ping.
- The messages are in pt-BR when `LC_ALL`, `LC_MESSAGES` or `LANG` (the first one that is set) starts with `pt`. Else they are in en-US.

## Exit codes

| Exit code | Meaning |
| --- | --- |
| The exit code of the command | A ping failure never changes it. |
| 2 | An argument is not valid. The command does not run. The command can also exit with 2: look for `cronchk.sh: error:` on stderr. |
| 127 | The command is not found. |
| 128 + the signal number | A stop signal came before the command started. |

`cronchk.sh init` exits with 0 when the test ping is correct, 1 when the test ping fails or the file cannot be written (the file stays), and 2 when an answer is not valid or the input stops.
