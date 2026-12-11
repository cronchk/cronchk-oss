+++
title = "Watchdog"
description = "Get an alarm when the install itself stops: watch it with another cronchk install or a heartbeat service."
weight = 7
+++

cronchk sends an alarm when a job does not report a success in time. But a stopped install sends no alarm at all: its silence looks the same as "all jobs are good". The watchdog makes this silence an alarm. It is the main signal that an install is down. Set one for each install.

## How the watchdog works

With `watchdog_url`, each engine instance pings that URL every minute, while the checker works:

- The engine pings only when the last checker cycle completed less than 30 seconds ago. So the pings also stop when the checker is stuck, or when the database does not answer.
- The first ping comes one minute after the start.
- Each instance pings. With two or more instances on one database, the pings stop only when all instances stop pinging.
- The target of the URL sends the alarm when the pings stop. The engine never sends this alarm itself: a broken install cannot report that it is broken.

The URL can be one of two kinds:

| Target | URL | What the engine sends each minute |
| --- | --- | --- |
| [Another cronchk install](#watch-with-another-cronchk-install) | The ping API with the key in the path: `https://<other install>/api/v1/ping/ck_…` | `POST` a start of a new run with an expected duration of 5 minutes, then `POST` a success of the run of the turn before |
| [A heartbeat service](#watch-with-a-heartbeat-service) | Each other URL | `GET` the URL |

The URL holds a secret (an API key or a token). Keep it out of `cronchk.toml`: set the variable `CRONCHK_WATCHDOG_URL` (for example in `engine.env`), or use `watchdog_url_env`. The engine never writes the URL in its log: the `starting` line shows only the host, and the line `watchdog started` shows the kind (`cronchk` or `heartbeat`).

Each turn logs its result. A turn that failed logs a WARN line `the watchdog ping failed` with the error (with no URL). A turn with an old checker cycle logs a WARN line `the checker is not current: the watchdog did not ping`. The metric `cronchk_watchdog_turns_total` counts the turns by result: `pinged`, `skipped` or `failed`.

## Watch with another cronchk install

A second cronchk install can watch this one. Two installs can also watch each other: put them on different machines, and if you can, in different networks and with different providers.

In the examples, the install `a.example.com` is the watched install, and `b.example.net` watches it.

1. On B, choose an organization for the watchdog jobs. Make an API key for A on its API keys page. Add a channel that the watchdog alarms go to, or set the default channels of the organization.
2. On A, give the ping URL of B with the key in the path. Add this line to `engine.env` (or to the environment of the service):

   ```sh
   CRONCHK_WATCHDOG_URL=https://b.example.net/api/v1/ping/ck_<the key of step 1>
   ```

   Use the `https` URL: a redirect from `http` (status 301 or 302) changes the `POST` to a `GET`, and the ping API answers 405.

3. Restart A. Its log shows the line `watchdog started` with the field `kind` set to `cronchk`.
4. After one or two minutes, the dashboard of the organization on B shows the job `cronchk a.example.com` with a Running run.
5. On the job page on B, choose the channels of the job, and set the alarm limit and the recovery notice.

What A sends each minute:

1. A start of a new run with the expected duration `5m`.
2. A success of the run of the turn before. A success closes its own run and each earlier open run of the job. Because the start comes first, the job always has an open run with a deadline: also when a request fails, or when A stops between two requests.
3. The start of the new run again. It changes nothing, and its answer gives the state of the run. When B does not know the run of the turn before (someone deleted the job, or B restored its database), the success makes a new run that is later than each other run, and it closes the new run too. Then A starts another run.

A waits one second between two requests. When B refuses the start because the job has the most open runs that B allows (`max_open_runs_per_job`), A sends the success first, then the start again.

When A stops, or its checker stops, its last run passes its deadline about 5 minutes after the last ping. At its next cycle, the checker of B marks the run Late and sends the Late alarm. The alarm repeats each 5 minutes, up to the alarm limit of the job (3 by default). When A comes back, its next success closes the Late run, and B sends a Recovered alert (when the recovery notice of the job is on, the default). A restart of A that takes less than about 2 minutes sends no alarm.

Notes:

- The name of the job is `cronchk` and the host of the `public_url` of A (with the port and the path, when they are in the URL). So one install can watch many installs, each with its own job. Two installs that have the same `public_url` (such as two test installs on `http://localhost:8080`) share one job, and the pings of one hide the alarm of the other: give each one a key of a different organization on B.
- After a restart, A does not know its last run. Its first turn sends a start only, and its second turn closes the runs from before the restart.
- The job watches the install, not one instance: the instances of A share it, and it turns Late only when all of them stop. To see one instance that stops while the others work, watch each instance (see the next section).
- To stop the alarms during planned work on A, pause the job on B. Resume it after the work.
- A sends 3 pings each minute for each instance (sometimes 4), one second apart. The key and its organization on B must allow 1 ping each second (`rate_limit_per_second`, 20 by default). Use an organization for the watchdog jobs, not an organization whose jobs use all of its rate limit.

## Watch with a heartbeat service

Each service that takes a `GET` each minute and sends an alarm when the pings stop can watch the install, for example:

- [Healthchecks.io](https://healthchecks.io), hosted or self-hosted;
- [Uptime Kuma](https://github.com/louislam/uptime-kuma), with a "Push" monitor;
- Better Stack, Cronitor or Dead Man's Snitch (heartbeat monitors).

1. In the service, make a heartbeat check with a period of 1 minute and a grace time of 3 to 5 minutes.
2. Set the ping URL of the check in `CRONCHK_WATCHDOG_URL` (or `watchdog_url`), and restart the engine. Its log shows the line `watchdog started` with the field `kind` set to `heartbeat`.
3. Set the notifications of the service.

The engine follows up to 5 redirects. A status 2xx is a success. Each other status is a failed turn.

## Test the watchdog

Do this test after the setup, and after each change of the watchdog:

1. Stop the engine for 7 minutes: `docker compose stop engine`, or `sudo systemctl stop cronchk`.
2. The target sends an alarm: B sends a Late alarm for the job `cronchk a.example.com`, or the heartbeat service sends its alarm.
3. Start the engine again. B sends a Recovered alert, or the heartbeat service shows the check as up.

## What the watchdog does not see

The watchdog shows that the engine runs and that its checker completes its cycles. It does not show these problems:

| Problem | What to watch |
| --- | --- |
| The jobs cannot reach the install: DNS, TLS or the reverse proxy fails. The jobs then send no starts, so no run turns Late. | An uptime check from outside on `https://cronchk.example.com/readyz`, with any uptime monitor. |
| A provider does not send: the alerts are written, but they do not arrive. | The provider status on the settings page; the WARN lines of the provider check; `cronchk_provider_status` and `cronchk_delivery_attempts_total{outcome="failed"}`. |
| An alarm has no receiver: a job with no channel, in an organization with no default channel. | `cronchk_alerts_written_total{routed="false"}`. |
| The dispatcher falls behind. | `cronchk_dispatcher_lag_seconds` and `cronchk_deliveries_oldest_pending_age_seconds`. |
| The checker completes its cycles but falls behind. | `cronchk_checker_lag_seconds`. |
| One instance of several stops, or its checker is stuck, while the other instances work. | `up` and `cronchk_checker_last_cycle_age_seconds` of each instance, or `/readyz` of each instance. |

[Metrics](https://github.com/bbcoimbra/cronchk-oss#metrics) in the README has each metric, and `cronchk status` prints the same values from the database when you have no Prometheus. With Prometheus, these rules complete the watchdog:

| Alert | Expression | For |
| --- | --- | --- |
| Watchdog failing | `increase(cronchk_watchdog_turns_total{result=~"failed\|skipped"}[10m]) >= 3` | 0m |
| Checker stale | `cronchk_checker_last_cycle_age_seconds > 30` | 1m |
| Checker lagging | `max(cronchk_checker_lag_seconds) > 60` | 2m |
| Dispatcher lagging | `max(cronchk_dispatcher_lag_seconds) > 120` | 5m |
| Provider check failed | `max by (provider) (cronchk_provider_status{status="failed"}) == 1` | 10m |
| Deliveries failed | `sum by (provider) (increase(cronchk_delivery_attempts_total{outcome="failed"}[30m])) > 0` | 0m |
| Alarms with no receiver | `sum(increase(cronchk_alerts_written_total{routed="false", kind=~"late\|failed"}[1h])) > 0` | 0m |

In the Markdown source of this table, a backslash escapes each `|` in a regular expression: do not write the backslash in a rule file. Send these alerts through Alertmanager, never through cronchk itself.
