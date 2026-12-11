# cronchk

cronchk is an open-source, self-hosted heartbeat monitor for scheduled jobs. A job tells cronchk when it starts and how long it can take. cronchk sends an alarm when the job does not report a success in time.

The project is in development.

## Parts

- **Engine:** a Rust service with the ping API, the timeout engine, the alert dispatcher and the webapp. It uses Postgres.
- **cronchk.sh:** a bash wrapper. It sends the start and the result of a command to the engine.
- **Provider catalog:** the `cronchk-providers` crate (Telegram and email). It is a separate git repository in `providers/`.

## Configuration

The engine reads `cronchk.toml` in the current directory. The `--config` option or the `CRONCHK_CONFIG` environment variable gives a different path. If no path is given and `cronchk.toml` does not exist, the environment variables must give all required settings. Run `cronchk check-config` to check the configuration. It shows each error.

| Setting | Default | Meaning |
| --- | --- | --- |
| `database_url` | required | The Postgres URL. |
| `listen` | `0.0.0.0:8080` | The address and port of the HTTP server. |
| `public_url` | required | The public URL of the install. Alerts use it in links. |
| `api_url` | the `public_url` | The public URL of the ping API, when a reverse proxy serves it on another host than the webapp (such as `https://api.cronchk.com`). The API keys page and the empty dashboard show it: it is the server URL of `cronchk.sh init` (`CRONCHK_URL`). The path of the ping API stays `/api/v1/ping`. |
| `watchdog_url` | not set | The URL that the engine pings every minute while its checker is current: a heartbeat service (`GET`), or the ping URL of another cronchk install with the key in the path (`https://<install>/api/v1/ping/ck_…`), which gets a start of a new run and a success of the run before, for the job `cronchk <host of public_url>`. See [the watchdog guide](https://cronchk.com/docs/watchdog/) ([source](website/content/docs/watchdog.md)). |
| `signup` | `invite_only` | `open`: each person can sign up. `invite_only`: only people with an invitation can sign up. The operator makes the first user with `cronchk create-user`. Read "Open sign-up" in the "Security" section before you use `open`. |
| `terms_url` | not set | The terms of use of the install. When it is set, the sign-up and invitation pages say that the person accepts them, and the footer of each page links them. |
| `privacy_url` | not set | The privacy policy of the install, shown as `terms_url`. |
| `rate_limit_per_second` | `20` | The ping limit for each API key, and for all keys of one organization together, from 1 to 10000. |
| `check_interval_seconds` | `5` | The time between two checker cycles, from 1 to 10. |
| `trusted_proxies` | `[]` | IP addresses or networks of reverse proxies. Only these proxies can give the client address in `X-Forwarded-For` and the request id in `X-Request-Id`. |
| `metrics_listen` | not set (off) | The address and port of the metrics listener, for example `127.0.0.1:9464`. It must not use the port of `listen` on the same address (`0.0.0.0` counts as each IPv4 address, `::` as each address). See [Metrics](#metrics). |
| `metrics_token` | not set | The bearer token of `/metrics`: 32 visible ASCII characters or more, with no spaces. It needs `metrics_listen`. A secret: use `metrics_token_env` to keep it out of the file. |
| `log_format` | `text` | The format of the log lines on stderr: `text` or `json`. See [Logs](#logs). |
| `log_level` | `info` | The log filter in the `RUST_LOG` syntax, for example `info,tower_http=warn`. `RUST_LOG` wins when it is set. |
| `allowed_providers` | each configured provider | The providers that organizations can use for their channels, such as `["telegram", "email"]`. Each name must have a `[providers.<name>]` table. An empty list is an error. |
| `allowed_email_domains` | `[]` (each domain) | The domains of email receivers, such as `["example.com"]`. Only the domain itself matches: `example.com` does not allow `ops.example.com`. Write each domain that you allow. |
| `max_jobs_per_organization` | `1000` | The most jobs of one organization, from 1 to 100000. See [Limits for each organization](#limits-for-each-organization). |
| `max_open_runs_per_job` | `100` | The most open runs of one job, from 1 to 10000. |
| `max_channels_per_organization` | `50` | The most channels of one organization, from 1 to 1000. |
| `max_deliveries_per_organization_per_day` | `5000` | The most deliveries that the alerts of one organization write in 24 hours, from 1 to 100000. |
| `retention_days` | `90` | The retention task deletes closed runs, alerts and deliveries that are older than this number of days, from 1 to 3650. |
| `provider_check_interval_minutes` | `60` | The time between two settings checks of each provider, from 1 to 10080 (one week). The first check runs at the start. A change from `ok` to failed logs a WARN line; a change back logs an INFO line. |
| `[providers.<name>]` | not set | The settings of a notification provider. |

An environment variable `CRONCHK_<SETTING>` overrides a top-level setting of the file, for example `CRONCHK_DATABASE_URL`. For `trusted_proxies`, `allowed_providers` and `allowed_email_domains`, separate the values with commas. An empty value turns off `watchdog_url` and `metrics_listen`, and clears `trusted_proxies`, `allowed_email_domains` and `metrics_token`. An empty `CRONCHK_METRICS_LISTEN` turns the metrics listener off also when the file has `metrics_token`: then the token is not used. For other settings, an empty value has no effect. Provider settings come only from the file.

To keep a secret out of the file, add `_env` to the name of the setting and give the name of an environment variable. This also works in provider tables:

```toml
database_url_env = "CRONCHK_DB"

[providers.telegram]
bot_token_env = "CRONCHK_TELEGRAM_TOKEN"
```

## Commands

| Command | Action |
| --- | --- |
| `cronchk check-config` | Read the configuration, with the provider settings, and show each error. It does not connect to the providers. |
| `cronchk migrate` | Apply the database migrations that are not applied yet. Two instances can run it at the same time: an advisory lock in Postgres puts them in sequence. It reads the full configuration, so a configuration error stops it. |
| `cronchk serve` | Apply the migrations, then serve the webapp (at `/`, in en-US or pt-BR, with sign-up, log-in, a profile page, members, invitations, API keys, channels, settings, a dashboard, a page for each job and an alert log for each organization), the ping API and the health endpoints (and `/metrics` on the metrics listener, when `metrics_listen` is set), and run the background tasks. The checker marks runs Late after their deadline and writes the Late alarms. The dispatcher sends the alerts through the providers, and tries again after 1, 5, 15, 30 and 60 minutes. The watchdog pings `watchdog_url` every minute while the checker is current (see [the watchdog guide](https://cronchk.com/docs/watchdog/) ([source](website/content/docs/watchdog.md))); its start line `watchdog started` gives the kind of the URL (`cronchk` or `heartbeat`). At the start, and again every `provider_check_interval_minutes`, the engine tests the settings of each provider; it logs the first result and each change. With `signup = "invite_only"`, it also logs a warning when the install has no user. SIGTERM or SIGINT stops the server after the open requests complete (at most 30 s). The background tasks stop after their current work (at most 25 s). Give the engine a stop timeout of 30 s (for example `stop_grace_period: 30s` in Docker Compose). At the start, it logs a `starting` line with the version and the settings that are not secret. The retention task deletes old rows once each hour (see [Limits for each organization](#limits-for-each-organization)). |
| `cronchk healthcheck [--url URL]` | Send `GET /readyz` to the local server and exit 0 for HTTP 200, else 1 (with a short message on stderr). The default URL uses the `listen` address of the configuration: `127.0.0.1` for `0.0.0.0`, and `[::1]` for `[::]`. The command reads and checks the configuration as `serve` does, so give it the same `--config` (or `CRONCHK_CONFIG`) and environment. With `--url`, the command does not read the configuration. It uses no proxy and follows no redirects. The time limit is 3 s. The container image has no curl: use this command as its health check, for example `test: ["CMD", "/cronchk", "healthcheck"]` in Docker Compose. |
| `cronchk status` | Print the queues and the lags of the install, from the database: one line for each Golden Signal of the checker and of the dispatcher (latency: the lags; traffic: the alerts and deliveries of the last hour; errors: the alerts with no channel and the failed deliveries; saturation: the due runs and the pending deliveries of each provider), and the open runs. It reads the configuration as `serve` does. It exits 1, with a message on stderr, when the database does not answer in 5 s, or when it refuses the query (for example before `cronchk migrate`). |
| `cronchk create-user --email EMAIL --name NAME --organization NAME [--language TAG] [--password-stdin]` | Create a user, a new organization and the owner membership. Use it to make the first user of an install. It works in both sign-up modes, also when the install has users. It reads the full configuration, so a configuration error stops it. It applies the migrations first. It asks for the password two times on the terminal, with no echo. With `--password-stdin`, it reads the password from the first line of stdin. The language is `en-US` (the default) or `pt-BR`. It prints the slug of the new organization on stdout. It opens no session. An error, such as an email address in use or a short password, gives exit code 1. |
| `cronchk reset-password --email EMAIL [--password-stdin]` | Set a new password for a user, with the password rules of the sign-up, and close all the sessions of the user. It asks for the password two times on the terminal, or reads the first line of stdin with `--password-stdin`. For a user who forgot the password: the engine sends no reset email. |
| `cronchk delete-organization --slug SLUG [--yes]` | Delete an organization and all its data: jobs, runs, alerts, deliveries, channels, API keys, members, invitations and receiver confirmations. Use it for a deletion on request (LGPD, GDPR). It shows the organization, then asks you to type the slug again (`--yes`: no question). The users stay. |
| `cronchk delete-user --email EMAIL [--yes]` | Delete a user, its sessions, its memberships, its open invitations and each invitation to its address, for a deletion on request. It refuses the last owner of an organization (also of an organization with no other member): delete the organization first, or make another member an owner. It shows the organizations of the user, then asks you to type the email address again (`--yes`: no question). |

## Install with Docker Compose

The docs of the website have the full steps. Until cronchk.com is published, read them with `make website` or the preview of "Website" (the source files are Zola pages in `website/content/docs/`): [the install guide](https://cronchk.com/docs/install/) ([source](website/content/docs/install.md)) ([pt-BR](https://cronchk.com/pt-BR/docs/install/)) for Docker Compose, the container image and the binary, the database, the reverse proxy, backups and upgrades; [the providers](https://cronchk.com/docs/providers/) ([source](website/content/docs/providers.md)) ([pt-BR](https://cronchk.com/pt-BR/docs/providers/)); and [the watchdog guide](https://cronchk.com/docs/watchdog/) ([source](website/content/docs/watchdog.md)) ([pt-BR](https://cronchk.com/pt-BR/docs/watchdog/)). This section is the short form.

The repository has a `Dockerfile` (one static binary and the CA certificates, with no shell) and a `docker-compose.yml` with the engine and Postgres 16.

1. Clone the engine and the provider catalog into `providers/` (see "Development").
2. Write a file `.env` next to `docker-compose.yml`:

   ```sh
   POSTGRES_PASSWORD=<output of: openssl rand -hex 32>
   CRONCHK_PUBLIC_URL=https://cronchk.example.com
   CRONCHK_CONFIG_FILE=./cronchk.toml
   ```

   The password goes into the database URL of the engine: use only letters and digits. Postgres reads it only at the first start with an empty volume: to change it later, run `ALTER USER cronchk PASSWORD '…'` in the database, then change `.env`. `CRONCHK_PUBLIC_URL` is required.

3. Copy `cronchk.toml.example` to `cronchk.toml`, and set your providers and limits. Each setting of the example is a comment with its default. Read "Open sign-up" before you set `signup = "open"`. Keep secrets in the environment with the `_env` settings: put those variables in a file `engine.env` next to `docker-compose.yml` (one `NAME=value` on each line). The engine gets each variable of this file; Git and the image build ignore it. The engine runs as user 65532, so the file must be readable by it (`chmod 644 cronchk.toml`); with no secret in it, this is safe. Keep `listen` at `0.0.0.0:8080` in the container.
4. Build and start: `docker compose up --detach --build --wait`. The engine applies the migrations at the start. Its health check is `cronchk healthcheck`.
5. Make the first user: `docker compose exec engine /cronchk create-user --email ana@example.com --name "Ana" --organization "Acme"`.
6. Put a TLS reverse proxy (for example Caddy or nginx) in front of the engine. The engine port is bound to `127.0.0.1:8080` (`CRONCHK_PORT` changes the port). Set `trusted_proxies` to the address of the proxy as the engine sees it: a proxy on the host comes from the gateway of the Compose network (`docker network inspect cronchk_default`, field `Gateway`), and a proxy container in the same project comes from its own address in that network.

The metrics listener is on `engine:9464` in the Compose network, with no published port: a Prometheus container in the same project can scrape it. `CRONCHK_METRICS_LISTEN` in `.env` changes the address, and an empty value turns the listener off; this variable wins over `metrics_listen` of the file. Add `CRONCHK_METRICS_TOKEN` (32 characters or more) to `engine.env` to require a token. In Compose, `metrics_listen` of the config file has no effect: `CRONCHK_METRICS_LISTEN` wins. `docker compose exec engine /cronchk status` prints the queues and the lags. `scripts/smoke-test.sh` (`make smoke-test`) tests a full install in its own Compose project.

## First steps

1. Write `cronchk.toml` with `database_url` and `public_url`, or set the environment variables. Run `cronchk check-config`.
2. Make the first user and its organization:

   ```sh
   cronchk create-user --email ana@example.com --name "Ana" --organization "Acme"
   ```

   In a script, send the password on stdin: `printf '%s\n' "$PASSWORD" | cronchk create-user … --password-stdin`.
3. Start the engine with `cronchk serve`, and log in at `<public_url>/login`.
4. Invite other people from the members page of the organization. With `signup = "invite_only"` (the default), a web sign-up needs an invitation. While such an install has no user, the sign-up page and the start log of `serve` tell you to run `cronchk create-user`.
5. Create an API key on the API keys page of the organization, and send pings (see "Ping API").
6. Add a channel on the channels page of the organization: a name, a provider and its receivers (one on each line). Jobs with no channels of their own send their alerts to the default channels. Send a test to the channel: the alert log shows the result. Use two providers, so that the alerts still arrive when one provider stops. The settings page shows the status of each provider and sends a test message to a receiver that you write. A user can send 5 tests each minute, and an organization 10 tests each hour. With `signup = "open"`, email receivers must confirm first (see "Open sign-up").

## Ping API

Send a ping with `POST /api/v1/ping` and the header `Authorization: Bearer ck_…`, or with `POST /api/v1/ping/ck_…`. The body is JSON, at most 16 KB, with any `Content-Type`:

```sh
curl -fsS -m 10 --retry 3 -H "Authorization: Bearer $CRONCHK_KEY" \
  -d '{"job":"nightly-backup","expected_duration":"15m"}' "$CRONCHK_URL/api/v1/ping"
```

| Status | Meaning |
| --- | --- |
| 202 | The engine recorded the ping. The body gives `job`, `run_id`, `status` and `deadline`. |
| 400 | The body is not a valid ping. `error` gives each problem. |
| 401 | No API key, or a key that is not valid or revoked, or a key of a deleted organization. |
| 413 | The body is larger than 16 KB. |
| 429 | The key, or all keys of its organization together, sent more pings each second than the limit, or the client sent too many unknown keys in one second: wait one second. Or a limit of the organization stops the ping: its job limit (a ping for a new job), or the open run limit of the job (a start for a new run). Then `error` names the limit and `Retry-After` is 60. |
| 503 | The server is busy, or the request took more than 30 seconds. Send the ping again. |

The server can record a ping and still answer 503, for example after a timeout. Send a `run_id` with each start: then a repeated start changes nothing. `cronchk.sh` always sends one.

[The ping API page](https://cronchk.com/docs/api/) ([source](website/content/docs/api.md)) gives the fields of the body. Each instance keeps a confirmed key in memory for 30 seconds, so a revoked key can work for up to 30 seconds more on other instances. Behind a reverse proxy, set `trusted_proxies`, so that the limits use the client address from `X-Forwarded-For`. If you do not, all clients behind the proxy share one limit, and the engine logs a warning. An IPv6 client counts by its /64 network.

## cronchk.sh

`scripts/cronchk.sh` runs a command and sends its pings: a start before the command, then a success, or a fail with the exit code and the last 1,000 characters of the output. It needs bash 3.2 or later and curl.

Install it on each machine that runs jobs, then run `init`:

```sh
install -m 755 scripts/cronchk.sh /usr/local/bin/cronchk.sh
cronchk.sh init
```

`cronchk.sh init` asks for the server URL and an API key. It saves them with mode 600 in `~/.config/cronchk/config`, or in `/etc/cronchk.conf` when root runs it. Then it sends a test ping (a start and a success) for the job `cronchk-sh-test`. Press Enter to keep the value that a prompt shows. With no input (for example in a provisioning script), `init` uses `CRONCHK_URL` and `CRONCHK_KEY` from the environment.

Use it in a crontab:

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

Put the command after `--`. It runs as a program, not as a shell builtin. For a shell command, use `-- sh -c '...'`.

- The bytes of stdout and stderr do not change, and stdin goes to the command. When stdout and stderr go to the same file (as in cron), they stay one stream in the same order. When stdout or stderr is a terminal, the script does not copy the output: the command keeps the terminal, and the fail ping has no output.
- Each ping makes 4 attempts or less in 30 seconds or less. It tries again after a network error, 408, 429 and 5xx. It does not try again after 400, 401 or 413. When a ping fails, the script writes a warning on stderr, and the command runs. After a 401 for the start, the script does not send the end ping.
- A signal to the process group (for example Ctrl-C, `timeout` or a systemd stop) stops the command. Then the script sends the fail ping with the exit code (130 for SIGINT, 143 for SIGTERM). With bash 4.3 or later, the script also sends a SIGTERM that it gets to the command (for example as PID 1 in a container). Older bash (such as `/bin/bash` on macOS) cannot do this. If a signal comes before the command starts, the command does not run, and the script sends a fail ping.
- The messages are in pt-BR when `LC_ALL`, `LC_MESSAGES` or `LANG` (the first one that is set) starts with `pt`. Else they are in en-US.

`CRONCHK_URL` and `CRONCHK_KEY` in the environment override the values of the file. The script reads the file as data: it does not run it.

| Exit code | Meaning |
| --- | --- |
| The exit code of the command | A ping failure never changes it. |
| 2 | An argument is not valid. The command does not run. The command can also exit with 2: look for `cronchk.sh: error:` on stderr. |
| 127 | The command is not found. |
| 128 + the signal number | A stop signal came before the command started. |

`cronchk.sh init` exits with 0 when the test ping is correct, 1 when the test ping fails or the file cannot be written (the file stays), and 2 when an answer is not valid or the input stops.

## Logs

The engine writes its log lines to stderr. A config error comes before the log output starts: it goes to stderr as plain text. `cronchk migrate`, `cronchk create-user`, `cronchk reset-password`, `cronchk delete-organization`, `cronchk delete-user` and `cronchk healthcheck` also print their result and their errors as plain text.

- `log_format = "text"` (the default): one line for a person, with colors only on a terminal.
- `log_format = "json"`: one JSON object on each line, for a log platform (Loki, Elasticsearch, Datadog). Each object has `timestamp` (RFC 3339, UTC), `level`, `target`, `message`, the event fields at the top level, and the current span in `span` (its `name` and its fields). The statement lines of sqlx (DEBUG) have `summary` in place of `message`.
- `log_level` is a filter in the `RUST_LOG` syntax. Examples: `warn,security=info` (problems and security events only), `info,tower_http=warn` (no line for each response). The `RUST_LOG` environment variable wins when it is set. A `RUST_LOG` value that is not a valid filter is ignored, with a warning. Do not use TRACE for other crates in production: HTTP crates can write raw protocol data at TRACE.

At the start, `cronchk serve` logs a `starting` line. It has the version and the settings that are not secret: `listen`, `public_url` (the origin only: scheme, host and port), `database` (`host:port/name` only), `watchdog` (the host of the URL, or `off`), `signup`, `rate_limit_per_second`, `check_interval_seconds`, `metrics_listen` (the address, or `off`), `metrics_auth` (`token` or `none`; never the token itself), `trusted_proxies`, `providers` (the names only), `allowed_providers` and `allowed_email_domains` (`all` with no limit), `max_jobs_per_organization`, `max_open_runs_per_job`, `max_channels_per_organization`, `max_deliveries_per_organization_per_day`, `retention_days`, `provider_check_interval_minutes`, `log_format`, `log_level` (the active filter) and `log_level_source` (`log_level` or `RUST_LOG`).

Each HTTP request has a request id. The answer gives it in the `X-Request-Id` header. The engine keeps the `X-Request-Id` header of a request only when it comes from an address in `trusted_proxies`, the request has one such header, and the value has 1 to 64 characters from `A-Z`, `a-z`, `0-9`, `.`, `_` and `-`. Else the engine makes a new id (16 hex characters). Set the reverse proxy to send its own request id, so that its log and the engine log have the same id. The proxy must replace an `X-Request-Id` that the client sends (for nginx: `proxy_set_header X-Request-Id $request_id;`). If it passes the client header on, a client can choose the id of its requests in the engine log.

The spans:

| Span | Fields | Lines |
| --- | --- | --- |
| `request` | `request_id`, `method`, `route` (the route pattern, never the path) | The lines of one HTTP request, and one INFO line for each response (`status`, `latency`). |
| `checker_cycle` | none | The lines of one checker cycle. |
| `retention_cycle` | none | The lines of one cycle of the retention task, and one INFO line with the counts when it deleted rows. |
| `dispatch` | `delivery_id`, `provider`, `attempt` | The send of one delivery and the record of its result. |
| `watchdog_turn` | `kind` (`heartbeat` or `cronchk`) | One watchdog turn: one `GET`, or the requests to another cronchk install (see [the watchdog guide](https://cronchk.com/docs/watchdog/) ([source](website/content/docs/watchdog.md))). |

A log line has ids (`organization_id`, `job_id`, `run_number`, `alert_id`, `delivery_id`, `key_id`, `user_id`), never secrets and never user text. It never has a password, a token, an API key, a session, an invitation token, an email address, a receiver, ping content (job name, `run_id`, message, metadata, host, tags), an organization name or slug, a URL path, the `database_url`, the `watchdog_url` or a provider setting. A provider error in a log line has its receiver replaced by `<receiver>`, and its email addresses and phone numbers replaced by `<redacted>`. The full text stays in the delivery row, for the alert log of the organization. To find the receiver of a delivery, look up `delivery_id` in the `deliveries` table.

## Security

Put a TLS reverse proxy (for example Caddy or nginx) in front of the engine. With an `http` public URL on a host that is not local, the engine logs a warning at the start: then passwords, session cookies and API keys go over the network in clear text.

The HTTP server speaks HTTP/1.1 only (set the reverse proxy to send HTTP/1.1 to the engine). It has these limits:

- A client must send the full request head in 30 seconds. A keep-alive connection with no request for 30 seconds closes. A reverse proxy that keeps idle connections to the engine must close them earlier (for example `keepalive_timeout 20s` in an nginx `upstream` block).
- At most 512 connections are open. When all are in use, new clients wait until a connection closes, and the engine logs `connections_full` at most once a minute. Keep the open-file limit of the process above 1,024.
- A request head can have at most 64 KB. A webapp form can have at most 16 KB (413 above). A ping body can have at most 16 KB.

### Open sign-up

With `signup = "open"`, any person can make an account and an organization. The providers of the install (its SMTP account and its Telegram bot) then send messages to receivers that any user chooses. A person can use the install to send unwanted messages. Spam reports can block your email domain. Use `signup = "invite_only"` (the default) when you can. With `signup = "open"`:

- Set `allowed_providers` to the providers that organizations can use, and `allowed_email_domains` to the email domains that can get alerts.
- An email receiver gets the alerts of an organization only after it confirms. When an admin adds the receiver to a channel, the engine sends it an email with a link: the person opens the link and clicks "Confirm". A link works for 7 days. A confirmation of an email address is also for the other capitalizations of the address. A confirmation is for one organization only. Until the confirmation, the dispatcher sends nothing to the receiver, and the alert log shows "the receiver is not confirmed". The engine does not keep these alerts for later: the receiver gets the alerts that come after its confirmation. A channel test cannot go while no receiver of the channel can get it. Telegram receivers need no confirmation: a bot can only write to chats that added it.
- The confirmation messages have limits: 20 each hour for each organization, and 5 each day for each receiver (from all organizations together). A message that one limit stops does not count for the other one.
- When an install that already has channels changes to `signup = "open"`, its email receivers do not get alerts until they confirm. An admin sends the messages from the channels page: "Send a confirmation" for one receiver, or "Change" and "Save" on a channel for each of its receivers.
- The provider test on the settings page sends an email only to a receiver that confirmed.
- Test sends have a limit of 10 each hour for each organization, in addition to 5 each minute for each user.

A person can still make many accounts and organizations. The limits count in each instance and start again when the instance starts.

The dispatcher applies `allowed_providers`, `allowed_email_domains` and the confirmation before each send, also to channels from before a change of the settings. The channels page marks a channel whose provider is not allowed, and a receiver whose domain is not allowed.

### Limits for each organization

One organization, or one leaked API key, must not use up the install. These settings set the limits for each organization:

| Setting | Default | Above the limit |
| --- | --- | --- |
| `max_jobs_per_organization` | 1000 | A ping for a new job gets 429. The pings of the jobs that exist still work. |
| `max_open_runs_per_job` | 100 | A start that opens a new run gets 429. A success or a fail closes the open runs; the job page can remove them. |
| `max_channels_per_organization` | 50 | The channels page refuses a new channel. |
| `max_deliveries_per_organization_per_day` | 5000 | An alert whose deliveries would pass the limit in the last 24 hours gets no delivery at all. The alert log shows "Not sent: the organization reached its daily delivery limit". A channel test that would pass the limit cannot go. |
| `rate_limit_per_second` | 20 | The pings of all keys of an organization together have this limit too (429). One key that sends at the limit uses up the limit of the organization: revoke a key that floods. |

An organization can have at most 100 active API keys. Each delivery that an alert writes counts for the daily limit, also a delivery that the dispatcher refuses later (for example to a receiver that did not confirm). When an organization reaches its daily delivery limit, the engine logs the security event `organization_limit_reached` at most once each hour for each organization. The engine checks each limit in the transaction that adds the row, so two requests at the same time cannot pass a limit together. The rate limits count in each instance; the other limits count in the database.

The dispatcher sends the due deliveries in turns of the organizations: an organization with many deliveries in flight waits for the others. So a busy organization cannot delay the alarms of the other organizations.

The retention task runs once each hour in each instance (the first time one minute after the start). It deletes, in batches of 1,000 rows:

- alerts older than `retention_days`, with their deliveries. An alert with a pending delivery stays, and so does an alert of a run that stays;
- runs that closed (and whose incident closed) more than `retention_days` ago. Open runs and Failed runs with an open incident stay. For each job, the newest closed run that is not Removed stays, so that the job keeps its status and its last run;
- receiver confirmations that are not confirmed and whose message ended more than `retention_days` ago, and confirmations of receivers that no channel of the organization has had for `retention_days`.

### Headers and logs

Each answer has the security headers: a strict `Content-Security-Policy`, `X-Content-Type-Options`, `X-Frame-Options`, `Referrer-Policy`, `Cross-Origin-Opener-Policy` and `Permissions-Policy`. When `public_url` uses https, each answer also has `Strict-Transport-Security: max-age=31536000`.

The engine logs the security events with the log target `security` and an `event` field. Use `log_level = "info"` or `log_level = "warn,security=info"` to keep them. Each event of an HTTP request also has `request_id`.

| Event | Level | Fields |
| --- | --- | --- |
| `login_succeeded`, `login_failed` | info, warn | `user_id` or `account` (a short tag of the email), `client`, `reason = "too_long"` for an email or a password above the limits |
| `login_limited` | warn | `reason` (`client` or `account`), `account`, `client` (at most once a minute for each address or account) |
| `signup`, `signup_limited` | info, warn | `user_id`, `client` (`signup_limited`: at most once a minute for each address) |
| `session_closed` | info | `user_id` |
| `password_changed`, `password_change_failed`, `password_change_limited` | info, warn | `user_id` (`password_change_limited`: at most once a minute for each user) |
| `cross_origin_refused` | warn | `method`, `client` (at most once a minute for each address) |
| `api_key_rejected` | warn | `client` (at most once a minute for each address) |
| `api_lookup_limited` | warn | `client` (at most once a minute for each address) |
| `api_rate_limited` | warn | `reason` (`key` or `organization`), `key_id`, `organization_id` (at most once a minute for each key, or for each organization) |
| `organization_limit_reached` | warn | `limit` (`jobs`, `open_runs_per_job`, `channels` or `deliveries_per_day`), `max`, `organization_id`, `actor_id` (channels and channel tests), `alert_id` (an alert that the daily limit stopped). At most once a minute for each organization and limit; for a stopped alert at most once an hour |
| `role_changed`, `member_removed`, `member_left` | info | `organization_id`, `actor_id`, `user_id`, `role` |
| `invitation_created`, `invitation_revoked`, `invitation_accepted`, `invitation_signup` | info | `organization_id`, `actor_id`, `user_id`, `role`, `invitation_id`, `client` |
| `api_key_created`, `api_key_revoked` | info | `organization_id`, `actor_id`, `key_id` |
| `channel_created`, `channel_changed`, `channel_deleted`, `channel_tested` | info | `organization_id`, `actor_id`, `channel_id`, `alert_id` and `deliveries` (test) |
| `job_paused`, `job_resumed`, `job_settings_changed`, `job_deleted`, `run_removed`, `job_channels_changed` | info | `organization_id`, `actor_id`, `job_id`, `run_number`, `alarm_limit`, `recovery_notice`, `channels` (the number of channels) |
| `settings_changed` | info | `organization_id`, `actor_id` |
| `provider_tested` | info | `organization_id`, `actor_id`, `provider`, `result` (`sent`, `failed` or `timeout`) |
| `test_send_limited` | warn | `reason` (`user` or `organization`), `user_id`, `organization_id` (at most once a minute for each user and organization) |
| `confirmation_sent` | info | `organization_id`, `actor_id`, `provider`, `sent`, `failed` (counts) |
| `confirmation_limited` | warn | `organization_id`, `actor_id`, `receivers` (a count; at most once a minute for each organization) |
| `receiver_confirmed` | info | `organization_id`, `provider`, `method` (`link` or `code`), `actor_id` (code) |
| `confirmation_code_failed` | warn | `organization_id`, `actor_id` |
| `connections_full` | warn | `max_connections` |
| `metrics_token_rejected` | warn | `client` (a request to the metrics listener with no valid token; at most once a minute for each address) |
| `password_reset_by_operator` | info | `user_id` (`cronchk reset-password`) |
| `organization_deleted` | info | `organization_id` (`cronchk delete-organization`) |
| `user_deleted` | info | `user_id` (`cronchk delete-user`) |
| `http_public_url` | warn | (none) |

When more than 100,000 addresses, accounts or keys send refused requests in one minute, their new events share 60 lines each minute. An event never contains a password, a token, an API key, a URL path, an email address, a receiver or a confirmation code. The `account` tag lets you see many failed log-ins for one account. It is an HMAC of the email with a random key for each process: a person who reads the log cannot find the tag of a known email, and the tag changes at each start. A provider error in the dispatcher log has its receiver replaced by `<receiver>`, and its email addresses and phone numbers replaced by `<redacted>`. The full error text stays in the delivery row for the organization.

## Health endpoints

The answers are plain text. `HEAD` also works.

| Endpoint | Use | Answer |
| --- | --- | --- |
| `GET /livez` | Liveness probe. It does not use the database. | 200 `ok` while the process answers. |
| `GET /readyz` | Readiness probe. It runs `SELECT 1` with a 2 s limit, at most once each second for each instance. Other requests in that second get the last result. | 200 `ok`. 503 `not ready: database` when the database does not answer in time. 503 `not ready: stopping` after SIGTERM or SIGINT, on a connection that is still open (the server takes no new connections after the signal). |
| `GET /healthz` | The same as `/readyz`, for compatibility. | The same as `/readyz`. |

Readiness does not check the checker, the providers or the watchdog: a problem there does not stop the instance from taking pings. Do not use `/readyz` as a liveness probe: a database outage would then restart all instances.

## Metrics

With `metrics_listen`, the engine starts a second HTTP listener for Prometheus (or another scraper of the OpenMetrics text format). It is off by default.

- It serves `GET /metrics` only (`HEAD` also works). Other paths get 404. The answer has the content type `application/openmetrics-text; version=1.0.0; charset=utf-8`.
- With `metrics_token`, a request without `Authorization: Bearer <metrics_token>` gets 401.
- A request has at most 10 seconds. The listener has at most 16 connections. It stops with the same stop signal as the main server. It writes no request log lines. Each answer has an `X-Request-Id` header, as on the main listener.
- It has no TLS. Bind it to `127.0.0.1` or to a private network, and do not publish its port. In Docker Compose, set `CRONCHK_METRICS_LISTEN=0.0.0.0:9464` and do not publish the port: then only the containers on the compose network can scrape it. Use the token when other parties share the network.

Each instance counts its own work: add the instances up with `sum`. The metrics never have an organization, job, run, key, user, receiver, host, IP address, URL, path or error text. Each label has a fixed set of values; an unknown value counts as `other`, and a path with no route as `(no route)`. The series of each known label value start at 0. A scrape reads memory only: it runs no database query.

| Metric | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `cronchk_build_info` | info (always 1) | `version`, `providers_version` | The engine version and the provider catalog version. |
| `process_start_time_seconds` | gauge | | The start time, in Unix seconds. |
| `cronchk_http_requests_total` | counter | `route` (the route pattern, or `(no route)`), `method` (`GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE`, `OPTIONS`, `other`), `status` | The requests of the main listener. |
| `cronchk_http_request_duration_seconds` | histogram | `route` | The time to the response. Buckets 0.005 to 30 s. The ping latency is `route=~"/api/v1/ping.*"`; the log-in latency is `route="/login"`. |
| `cronchk_ping_requests_total` | counter | `outcome` (`accepted`, `bad_request`, `unauthorized`, `too_large`, `rate_limited`, `organization_rate_limited`, `limit_reached`, `lookup_limited`, `busy`, `error`), `auth` (`header`, `path`) | Each ping request. `rate_limited`: the limit of each key. `organization_rate_limited`: the rate limit of the organization (all its keys together). `limit_reached`: a limit of the organization, such as its job limit or the open runs of a job. `lookup_limited`: the limit of unknown keys for each client address. A timeout counts as `busy`: when it comes after the commit, the ping is recorded and also in `cronchk_ping_events_total`. |
| `cronchk_ping_events_total` | counter | `event` (`start`, `success`, `fail`) | The accepted pings. |
| `cronchk_api_key_lookups_total` | counter | `source` (`cache`, `database`) | The API key checks. `database` is a cache miss. |
| `cronchk_login_attempts_total` | counter | `outcome` (`ok`, `bad_credentials`, `rate_limited`) | The log-in attempts. |
| `cronchk_checker_cycles_total` | counter | `result` (`completed`, `budget_used`, `stopped`, `failed`, `panicked`) | The checker cycles. `budget_used`: the cycle used its 15 s, and the next cycle continues. |
| `cronchk_checker_cycle_duration_seconds` | histogram | | The time of a checker cycle. Buckets 0.01 to 15 s. |
| `cronchk_checker_last_cycle_age_seconds` | gauge | | The time since the last completed cycle (since the start, before the first cycle). The watchdog uses the same value. |
| `cronchk_checker_runs_late_total` | counter | | The runs that turned Late. |
| `cronchk_checker_job_errors_total` | counter | | The jobs that a cycle did not check because of an error of that job. They stay due. An error of a full batch (the claim or the commit) shows in `cronchk_checker_cycles_total{result="failed"}`. |
| `cronchk_alerts_written_total` | counter | `kind` (`late`, `failed`, `recovered`, `test`), `routed` (`true`, `false`) | The alerts. `routed="false"`: the alert has no delivery, so nobody gets it. |
| `cronchk_delivery_attempts_total` | counter | `provider` (each provider of the catalog, such as `telegram` and `email`, and `other`), `outcome` (`sent`, `retry`, `failed`, `not_recorded`, `released`, `refused`) | The send results. `failed` is final. `refused`: the receiver rules refused the delivery with no send (the provider or the email domain is not allowed, or the receiver is not confirmed); it is final and not a provider error. `not_recorded`: the result is not in the database (the lease ended first, the record failed, or the stop ended the send after its lease ended); the delivery is tried again. `released`: the stop gave the lease back. |
| `cronchk_delivery_send_duration_seconds` | histogram | `provider` | The time of a provider send, up to the 75 s limit. |
| `cronchk_alert_delivery_delay_seconds` | histogram | `provider` | The time from the alert to its sent delivery, with the retry waits: the delay that a person sees. Buckets 1 s to 1 h. |
| `cronchk_deliveries_in_flight` | gauge | `provider` | The sends in progress (at most 8, at most 3 for each provider). |
| `cronchk_provider_status` | gauge (1 for the current status) | `provider` (each provider of the catalog), `status` (`ok`, `failed`, `not_configured`, `unchecked`) | The result of the provider settings check at the start. |
| `cronchk_watchdog_turns_total` | counter | `result` (`pinged`, `skipped`, `failed`) | The watchdog turns. No series when `watchdog_url` is not set. |
| `cronchk_db_pool_connections` | gauge | `state` (`idle`, `in_use`) | The connections of the database pool. |
| `cronchk_db_pool_max_connections` | gauge | | The most connections of the pool (20). The install stats of the metrics use one more connection of their own, so an instance uses at most 21 connections. |
| `cronchk_argon2_jobs` | gauge | `state` (`in_use`, `max`) | The Argon2 slots of the log-in, the sign-up and the password change. |
| `cronchk_checker_due_runs` | gauge | `kind` (`deadline`, `repeat`) | Install gauge. Running runs after their deadline, and open Late runs with a due repeat alarm. Normal: near 0. |
| `cronchk_checker_lag_seconds` | gauge | `kind` (`deadline`, `repeat`) | Install gauge. The database time minus the oldest due time; 0 when nothing is due. Normal: less than `check_interval_seconds`. |
| `cronchk_runs_open` | gauge | `state` (`running`, `late`) | Install gauge. The open runs, for capacity. |
| `cronchk_deliveries_pending` | gauge | `provider` | Install gauge. The deliveries with the status `pending`. Each provider of the catalog starts at 0. |
| `cronchk_deliveries_oldest_pending_age_seconds` | gauge | `provider` | Install gauge. The age of the oldest pending delivery, from its creation (the retry waits included). |
| `cronchk_dispatcher_lag_seconds` | gauge | | Install gauge. The database time minus the oldest next attempt time of the due deliveries with no lease; 0 when none is due. Normal: less than 2 s. |
| `cronchk_db_stats_up` | gauge | | 1 when the last install stats read worked, else 0. |

The install gauges come from one stats query on the database, so each instance reports the same values: aggregate them with `max`, not `sum`. A scrape reads them again when the last read is older than 15 s; one read runs at a time, on its own database connection (a busy pool does not stop it), in a read-only transaction with a statement limit of 2 s and a total limit of 5 s. After a failed read, `cronchk_db_stats_up` is 0 and the other install gauges are not in the output, so that old values do not look current.

The four Golden Signals of each part of the engine:

| Part | Latency | Traffic | Errors | Saturation |
| --- | --- | --- | --- | --- |
| HTTP server and ping API | `cronchk_http_request_duration_seconds` | `cronchk_http_requests_total`, `cronchk_ping_events_total` | `cronchk_http_requests_total` (status 5xx), `cronchk_ping_requests_total` (`busy`, `error`, `rate_limited`) | `cronchk_db_pool_connections` against `cronchk_db_pool_max_connections` |
| Checker | `cronchk_checker_cycle_duration_seconds` | `cronchk_checker_runs_late_total`, `cronchk_alerts_written_total` | `cronchk_checker_job_errors_total`, `cronchk_checker_cycles_total` (`failed`, `panicked`), `cronchk_alerts_written_total` (`routed="false"`) | `cronchk_checker_cycles_total` (`budget_used`) |
| Dispatcher | `cronchk_delivery_send_duration_seconds`, `cronchk_alert_delivery_delay_seconds` | `cronchk_delivery_attempts_total` | `cronchk_delivery_attempts_total` (`retry`, `failed`), `cronchk_provider_status` | `cronchk_deliveries_in_flight` |
| Log-in | `cronchk_http_request_duration_seconds` (`route="/login"`) | `cronchk_login_attempts_total` | `cronchk_login_attempts_total` (`rate_limited`) | `cronchk_argon2_jobs` |

The install gauges complete the map: `cronchk_checker_lag_seconds` is a latency of the checker and `cronchk_checker_due_runs` its saturation; `cronchk_dispatcher_lag_seconds` is a latency of the dispatcher, and `cronchk_deliveries_pending` and `cronchk_deliveries_oldest_pending_age_seconds` its saturation. With no Prometheus, `cronchk status` prints the same values.

## Development

### Requirements

- Rust 1.96 with rustup. `rust-toolchain.toml` selects the version.
- Docker with Compose.
- sqlx-cli 0.8 (`cargo install sqlx-cli --version ^0.8 --no-default-features --features postgres,rustls`).
- cargo-nextest (`cargo install cargo-nextest`).
- shellcheck, curl and python3 for the cronchk.sh tests.
- Zola 0.23.6 for the website: the zola in `PATH` when it has this version, else this version when mise has installed it (`mise install zola@0.23.6`; `ZOLA_VERSION` changes the version). The scripts install nothing.
- The provider catalog in `providers/`. It is a separate git repository (`cronchk-providers`), and the engine uses it through a Cargo path dependency. Clone it into `providers/` before you build (`git clone https://github.com/bbcoimbra/cronchk-providers-oss.git providers`). The engine repository ignores this directory.

### Set up

Run all checks:

```sh
make check
```

`make check` starts Postgres and Mailpit when necessary. Then it runs the conflict marker check, the format check, clippy, the sqlx offline data check, the dependency check, the tests, the cronchk.sh tests and the link check of the website. The development database is at `postgres://cronchk:cronchk@localhost:5433/cronchk`. Mailpit receives email on port 1025 and shows it at http://localhost:8025.

Stop the services with `make db-down`. The database data stays in a Docker volume.

### Make targets

| Target | Action |
| --- | --- |
| `make markers-check` | Fail if a file of the repository (tracked or new) has a merge conflict marker (`<<<<<<<` or `>>>>>>>` at the start of a line). |
| `make fmt` | Format the code. |
| `make lint` | Run clippy. Warnings are errors. |
| `make sqlx-check` | Check that the sqlx offline data in `.sqlx/` is current. |
| `make sqlx-prepare` | Write the sqlx offline data. Run it after a change to a SQL query. |
| `make deps-check` | Fail if a dependency brings in `aws-lc-rs`. The project uses the `ring` crypto provider only. |
| `make test` | Run the tests. |
| `make test-sh` | Run shellcheck on `scripts/*.sh` and the cronchk.sh tests with `/bin/bash` (bash 3.2 on macOS). They need shellcheck, curl and python3, and take about 70 s. |
| `make test-sh-docker` | Run the cronchk.sh tests with bash 5 in Docker (image `bash:5` with curl and python3). |
| `make website` | Build the website (`website/`) into `target/website` with Zola. See "Website". |
| `make website-check` | Build the website into a temporary folder and check each internal link and anchor (`scripts/check-links.sh`, python3). |
| `make check` | Run all the checks above. |
| `make db-up`, `make db-down` | Start or stop the development services. |
| `make providers` | Check that the provider catalog is in `providers/`. The cargo targets run this check first. |
| `make smoke-test` | Build the image, start `docker-compose.yml` in its own Compose project and test an install: the first user, a log-in, an API key, a start and a success, the dashboard, `/readyz` and `/metrics`. It needs Docker and curl, and takes some minutes. It is not part of `make check`. |
| `make load-test` | Measure an install with 1,000, 10,000 and 100,000 jobs: the most pings each second, the ping latency, the checker delay and the time of the stats read. It starts a clean `docker-compose.yml` install for each job count and runs the load test tool (`crates/loadtest`) in a container on the Compose network. The report goes to `target/load-test/<time>/report.md`. It needs Docker and curl, and takes about 20 minutes. It is not part of `make check`. With `LOADTEST_DOCKER_CONTEXT` and `LOADTEST_BOX_ADDRESS`, the install runs on a separate box (another Docker, such as a small Colima VM) and the tool runs on this machine. See [docs/capacity.md](docs/capacity.md). |
| `make release` | Build a release in `dist/<version>/`: static Linux binaries for x86_64 and arm64 (musl, cargo-zigbuild), macOS binaries for arm64 and x86_64, `SHA256SUMS`, and the image `cronchk:<version>` for linux/amd64 and linux/arm64. It runs `cronchk --version` with each binary (the Linux binaries in a Debian container) and with the image on both platforms. See "Release builds". |
| `make db-migrate` | Start the services if necessary, then apply the migrations to the development database. The checks run this target first. |

## Release builds

`make release` runs `scripts/release.sh` on a macOS host. It needs:

- the Rust targets `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `aarch64-apple-darwin` and `x86_64-apple-darwin`. Run `rustup target add …` in the repository, so that the targets go to the toolchain of `rust-toolchain.toml`;
- cargo-zigbuild (`cargo install cargo-zigbuild --locked`) and zig: the zig in `PATH`, else zig 0.14.1 through mise (`mise install zig@0.14.1`; `ZIG_VERSION` changes the version);
- Docker with buildx, an image store for more than one platform (the containerd image store) and emulation of the other platform (Docker Desktop, or Colima). With Colima, keep the repository under your home folder: Colima shares only that folder with its VM.

The build reads the sqlx offline data (`SQLX_OFFLINE=true`), so it needs no database. The Linux binaries have no dependency; the macOS binaries link only to system libraries. The image comes from the same Linux binaries (`release/image.Dockerfile`); the `Dockerfile` at the root builds an image from source.

## Website

`website/` is the website of cronchk.com: a static site for Zola, with each page in en-US (`page.md`) and pt-BR (`page.pt-BR.md`). The home page takes its text from the front matter of `content/_index.md` and `content/_index.pt-BR.md`; the docs are the Markdown pages in `content/docs/` (install, providers, configuration, cronchk.sh, ping API, examples, watchdog). `make website` builds the site into `target/website` and copies `scripts/cronchk.sh` to `/cronchk.sh`. For a local preview:

```sh
scripts/website.sh target/website-preview http://127.0.0.1:8000
python3 -m http.server --directory target/website-preview 8000
```

- Change the en-US and the pt-BR page together. `tests/website.rs` checks that each page has both files, that each template text (`[translations]` of `website/config.toml`) has both languages, and that the configuration page lists each setting in both languages.
- Zola renders the Markdown with its template engine, so `{{ … }}` and `{% … %}` in a page are code, not text. Put such text (for example `{{1}}`) in `{% raw %}…{% endraw %}`. `tests/website.rs` fails on template syntax outside a raw block.
- Link a docs page with `@/docs/<page>.md` (`@/docs/<page>.pt-BR.md` in pt-BR), so that Zola checks the link. Link a README section on GitHub.
- The pages use no external resources: no CDN, no web fonts, no analytics.

## License

MIT. See LICENSE.
