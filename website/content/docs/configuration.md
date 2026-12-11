+++
title = "Configuration"
description = "Each setting of cronchk.toml, the environment variables, and the limits for each organization."
weight = 3
+++

## The configuration file

The engine reads `cronchk.toml` in the current directory. The `--config` option or the `CRONCHK_CONFIG` environment variable gives a different path. If no path is given and `cronchk.toml` does not exist, the environment variables must give all required settings. Run `cronchk check-config` to check the configuration. It shows each error.

| Setting | Default | Meaning |
| --- | --- | --- |
| `database_url` | required | The Postgres URL. |
| `listen` | `0.0.0.0:8080` | The address and port of the HTTP server. |
| `public_url` | required | The public URL of the install. Alerts use it in links. |
| `api_url` | the `public_url` | The public URL of the ping API, when a reverse proxy serves it on another host than the webapp (such as `https://api.cronchk.com`). The API keys page and the empty dashboard show it: it is the server URL of `cronchk.sh init` (`CRONCHK_URL`). The path of the ping API stays `/api/v1/ping`. |
| `watchdog_url` | not set | The URL that the engine pings every minute while its checker is current: a heartbeat service (`GET`), or the ping URL of another cronchk install with the key in the path (`https://<install>/api/v1/ping/ck_…`), which gets a start of a new run and a success of the run before, for the job `cronchk <host of public_url>`. See the [watchdog guide](@/docs/watchdog.md). |
| `signup` | `invite_only` | `open`: each person can sign up. `invite_only`: only people with an invitation can sign up. The operator makes the first user with `cronchk create-user`. Read the [open sign-up note](@/docs/install.md#open-sign-up) before you use `open`. |
| `terms_url` | not set | The terms of use of the install. When it is set, the sign-up and invitation pages say that the person accepts them, and the footer of each page links them. |
| `privacy_url` | not set | The privacy policy of the install, shown as `terms_url`. |
| `rate_limit_per_second` | `20` | The ping limit for each API key, and for all keys of one organization together, from 1 to 10000. |
| `check_interval_seconds` | `5` | The time between two checker cycles, from 1 to 10. |
| `trusted_proxies` | `[]` | IP addresses or networks of reverse proxies. Only these proxies can give the client address in `X-Forwarded-For` and the request id in `X-Request-Id`. |
| `metrics_listen` | not set (off) | The address and port of the metrics listener, for example `127.0.0.1:9464`. It must not use the port of `listen` on the same address (`0.0.0.0` counts as each IPv4 address, `::` as each address). See [Metrics](https://github.com/bbcoimbra/cronchk-oss#metrics). |
| `metrics_token` | not set | The bearer token of `/metrics`: 32 visible ASCII characters or more, with no spaces. It needs `metrics_listen`. A secret: use `metrics_token_env` to keep it out of the file. |
| `log_format` | `text` | The format of the log lines on stderr: `text` or `json`. See [Logs](https://github.com/bbcoimbra/cronchk-oss#logs). |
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

## Limits for each organization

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
