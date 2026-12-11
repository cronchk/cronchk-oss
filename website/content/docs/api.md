+++
title = "Ping API"
description = "Send pings with curl or any HTTP client: the endpoint, the fields of the body and the answers."
weight = 5
+++

## The endpoint

Each install has one endpoint, on its own host (`$CRONCHK_URL` below). An API key of an organization signs each ping. Make the key on the API keys page of the organization: it is `ck_` and 40 characters, and the install keeps only a hash of it.

- `POST /api/v1/ping` with the header `Authorization: Bearer ck_…`. Use this form when you can.
- `POST /api/v1/ping/ck_…`, for tools that cannot set a header. The key is then in the URL, so keep such URLs out of logs.

The body is JSON, at most 16 KB, with any `Content-Type`, so a plain `curl -d` works:

```sh
curl -fsS -m 10 --retry 3 -H "Authorization: Bearer $CRONCHK_KEY" \
  -d '{"job":"nightly-backup","expected_duration":"15m"}' "$CRONCHK_URL/api/v1/ping"
```

## The fields of the body

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `job` | text, 1 to 100 characters | yes | The job name, unique in the organization. The first ping of a name makes the job. `script` is an alias. |
| `event` | `start`, `success` or `fail` | no (default `start`) | What happened. |
| `expected_duration` | seconds as a number, or text such as `90s`, `15m`, `1h30m`, `2d` | for `start` | 5 seconds to 35 days. The deadline of the run is the start time plus this duration and the grace. |
| `grace` | a duration | no (default 0) | Extra time before the run is late. 35 days or less. |
| `run_id` | text, 1 to 100 characters | no | The name of the run: it ties the `success` or `fail` to its start. With no `run_id`, the engine makes one for a start; a success then closes each open run of the job, and a fail closes the newest one. A start cannot use a name that starts with `auto-`: the engine makes such names. |
| `host` | text, up to 255 characters | no | The machine or the pod. |
| `tags` | a list of text values | no | Up to 10 tags, each 1 to 50 characters. |
| `message` | text | no | Free text, such as the end of an error. The engine keeps the first 1,000 characters. |
| `exit_code` | integer | no | The exit status of the process. |
| `metadata` | a JSON object | no | Other values, shown on the run. The engine adds the fields that it does not know. 4 KB or less as JSON. |

A run turns Late when its deadline passes without a success. A success closes its own run and each earlier open run of the job. A start never closes another run, so the runs of one job can overlap. Send a `run_id` with each start: then a repeated start (for example after a timeout) changes nothing. `cronchk.sh` always sends one.

## The answers

| Status | Meaning |
| --- | --- |
| 202 | The engine recorded the ping. The body gives `job`, `run_id`, `status` (the state of the run) and `deadline`. |
| 400 | The body is not a valid ping. `error` gives each problem. |
| 401 | No API key, or a key that is not valid or revoked, or a key of a deleted organization. |
| 413 | The body is larger than 16 KB. |
| 429 | The key, or all keys of its organization together, sent more pings each second than the limit, or the client sent too many unknown keys in one second: wait one second. Or a limit of the organization stops the ping: its job limit (a ping for a new job), or the open run limit of the job (a start for a new run). Then `error` names the limit and `Retry-After` is 60. |
| 503 | The server is busy, or the request took more than 30 seconds. Send the ping again. |

An example of a 202 answer:

```json
{"ok": true, "job": "nightly-backup", "run_id": "1765335600-4242", "status": "running", "deadline": "2026-12-10T03:15:00Z"}
```

The server can record a ping and still answer 503, for example after a timeout. With a `run_id`, a ping that you send again does no harm.

## A job with curl only

`cronchk.sh` covers most jobs. With curl only, a start and its end look like this:

```bash
RUN="$(date +%s)-$$"
ping() {
  curl -fsS -m 10 --retry 3 -H "Authorization: Bearer $CRONCHK_KEY" \
    -d "$1" "$CRONCHK_URL/api/v1/ping" >/dev/null
}
ping '{"job":"nightly-backup","expected_duration":"15m","run_id":"'"$RUN"'"}'
if /opt/backup.sh; then
  ping '{"job":"nightly-backup","event":"success","run_id":"'"$RUN"'"}'
else
  ping '{"job":"nightly-backup","event":"fail","run_id":"'"$RUN"'","exit_code":'"$?"'}'
fi
```

## Notes

- Each instance keeps a confirmed key in memory for 30 seconds, so a revoked key can work for up to 30 seconds more on other instances.
- Behind a reverse proxy, set `trusted_proxies`, so that the limits use the client address from `X-Forwarded-For`. If you do not, all clients behind the proxy share one limit, and the engine logs a warning. An IPv6 client counts by its /64 network.
- The default rate limit is 20 pings each second for each key, and for all keys of an organization together (`rate_limit_per_second`, see [Configuration](@/docs/configuration.md)).
