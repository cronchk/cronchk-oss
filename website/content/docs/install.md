+++
title = "Install"
description = "Install cronchk with Docker Compose, the container image or the binary, and prepare it for use."
weight = 1
+++

This guide installs cronchk on a server and prepares it for use: the engine, the database, a TLS reverse proxy, the notification providers, the watchdog, the backups and the upgrades. The [configuration](@/docs/configuration.md) page lists each setting.

There are three ways to install the engine:

| Way | Use it when |
| --- | --- |
| [Docker Compose](#install-with-docker-compose) | You want the engine and Postgres on one server. This is the easiest way. |
| [Container image](#install-with-the-container-image) | You have a Postgres server, or you use an orchestrator. |
| [Binary](#install-the-binary) | You want no containers. The engine runs as a systemd service. |

## Before you start

- **A server.** One engine instance with 1 CPU and 1 GiB memory takes about 1,800 pings each second and 100,000 jobs (see [the capacity test](https://github.com/bbcoimbra/cronchk-oss/blob/main/docs/capacity.md)). Linux on x86_64 or arm64.
- **A DNS name and TLS.** The engine speaks plain HTTP. Put a TLS reverse proxy in front of it, such as Caddy or nginx. The examples use `cronchk.example.com`.
- **Postgres 16 or later.** Docker Compose starts it for you.
- **At least one provider account:** a Telegram bot or an SMTP account. Use two providers, so that the alerts still arrive when one provider stops.
- **A watchdog:** another cronchk install or a heartbeat service. It sends an alarm when this install stops. See the [watchdog guide](@/docs/watchdog.md).

Each release has a binary for each platform, a `SHA256SUMS` file and the container image `cronchk:<version>`. Until the first public release, build them with `make release` (see [Release builds](https://github.com/bbcoimbra/cronchk-oss#release-builds) in the README), or build the image from the repository with Docker Compose.

## Choose the sign-up mode

`signup` sets who can make an account:

- `invite_only` (the default): you make the first user with `cronchk create-user`. Other people need an invitation from an organization.
- `open`: each person can make an account and an organization.

Use `invite_only` when you can. Read this note before you use `open`.

### Open sign-up

With `signup = "open"`, any person can make an account and an organization. The providers of the install (its SMTP account and its Telegram bot) then send messages to receivers that any user chooses. A person can use the install to send unwanted messages. Spam reports can block your email domain. With `signup = "open"`:

- Set `allowed_providers` to the providers that organizations can use, and `allowed_email_domains` to the email domains that can get alerts. Only the domain itself matches: `example.com` does not allow `ops.example.com`.
- An email receiver gets the alerts of an organization only after it confirms. When an admin adds the receiver to a channel, the engine sends it an email with a link: the person opens the link and clicks "Confirm". A link works for 7 days. A confirmation is for one organization only. Until the confirmation, the dispatcher sends nothing to the receiver, and the alert log shows "the receiver is not confirmed". Telegram receivers need no confirmation: a bot can only write to chats that added it.
- The confirmation messages have limits: 20 each hour for each organization, and 5 each day for each receiver (from all organizations together).
- When an install that already has channels changes to `signup = "open"`, its email receivers do not get alerts until they confirm. An admin sends the messages from the channels page.
- The provider test on the settings page sends an email only to a receiver that confirmed.
- Test sends have a limit of 10 each hour for each organization, and 5 each minute for each user.

A person can still make many accounts and organizations. The limits of each organization ([Limits for each organization](@/docs/configuration.md#limits-for-each-organization)) keep one organization from using up the install.

## Install with Docker Compose

The repository has a `docker-compose.yml` with the engine and Postgres 16. The engine port is bound to `127.0.0.1:8080` of the host. Postgres has no published port.

1. Install Docker with the Compose plugin.
2. Get the files. To build the image from source, clone the engine repository and the provider catalog into `providers/` ([Development](https://github.com/bbcoimbra/cronchk-oss#development) in the README). To use a release image, you need only `docker-compose.yml` and `cronchk.toml.example`.
3. Write the file `.env` next to `docker-compose.yml`:

   ```sh
   POSTGRES_PASSWORD=<output of: openssl rand -hex 32>
   CRONCHK_PUBLIC_URL=https://cronchk.example.com
   CRONCHK_CONFIG_FILE=./cronchk.toml
   # Only with a release image:
   # CRONCHK_IMAGE=cronchk:<version>
   ```

   The password goes into the database URL of the engine: use only letters and digits. Postgres reads it only at the first start with an empty volume.

4. Copy `cronchk.toml.example` to `cronchk.toml`, and set the sign-up mode, the [providers](#set-up-the-providers) and the limits. Each setting of the example is a comment with its default value. The engine runs as user 65532, so the file must be readable by it: `chmod 644 cronchk.toml`. Keep no secret in this file.
5. Put the secrets in the file `engine.env` next to `docker-compose.yml`, one `NAME=value` on each line, and give the file the mode 600. The engine gets each variable of this file. Use the `_env` settings in `cronchk.toml` to read them, for example `bot_token_env = "CRONCHK_TELEGRAM_TOKEN"`.
6. Check the configuration, then start:

   ```sh
   docker compose build engine                       # not with a release image
   docker compose run --rm --no-deps engine check-config
   docker compose up --detach --wait                 # with a release image: add --no-build
   ```

   The engine applies the database migrations at the start. Its health check is `cronchk healthcheck`.

7. Make the first user and its organization:

   ```sh
   docker compose exec engine /cronchk create-user --email ana@example.com --name "Ana" --organization "Acme"
   ```

   The command asks for the password two times. It prints the slug of the new organization.

8. Put the [TLS reverse proxy](#put-a-tls-reverse-proxy-in-front) in front of the engine, then continue with [the first steps](#first-steps).

`docker compose exec engine /cronchk status` prints the queues and the lags of the install. The metrics listener is on `engine:9464` in the Compose network, with no published port ([Metrics](https://github.com/bbcoimbra/cronchk-oss#metrics) in the README).

## Install with the container image

The image has one static binary (`/cronchk`) and the CA certificates. It has no shell and no curl. It runs as user 65532, listens on port 8080 and runs `serve` by default.

1. Make the database and its user (see [The database](#the-database)).
2. Write `/etc/cronchk/cronchk.toml` (mode 644, no secrets) and `/etc/cronchk/engine.env` (mode 600) with the secrets, for example:

   ```sh
   CRONCHK_DATABASE_URL=postgres://cronchk:<password>@db.example.net:5432/cronchk?sslmode=verify-full
   CRONCHK_PUBLIC_URL=https://cronchk.example.com
   CRONCHK_TELEGRAM_TOKEN=<token>
   ```

3. Check the configuration, then start the engine:

   ```sh
   docker run --rm --env-file /etc/cronchk/engine.env \
     -v /etc/cronchk/cronchk.toml:/etc/cronchk/cronchk.toml:ro -e CRONCHK_CONFIG=/etc/cronchk/cronchk.toml \
     cronchk:<version> check-config
   docker run --detach --name cronchk --restart unless-stopped --stop-timeout 30 \
     --env-file /etc/cronchk/engine.env \
     -v /etc/cronchk/cronchk.toml:/etc/cronchk/cronchk.toml:ro -e CRONCHK_CONFIG=/etc/cronchk/cronchk.toml \
     -p 127.0.0.1:8080:8080 \
     cronchk:<version>
   ```

   The image has no shell, so a health check must use the exec form, such as `["CMD", "/cronchk", "healthcheck"]` in Docker Compose. `docker run --health-cmd` uses a shell and does not work with this image.

4. Make the first user: `docker exec -it cronchk /cronchk create-user --email ana@example.com --name "Ana" --organization "Acme"`.

In Kubernetes, use `GET /livez` as the liveness probe and `GET /readyz` as the readiness probe, and give the pod a termination grace period of 30 s. Do not use `/readyz` as the liveness probe: a database outage would then restart all instances.

## Install the binary

The Linux binaries are static: they need no library. The examples use x86_64; use the `aarch64` file on arm64.

1. Check and install the binary:

   ```sh
   sha256sum --check --ignore-missing SHA256SUMS
   sudo install -m 755 cronchk-<version>-x86_64-unknown-linux-musl /usr/local/bin/cronchk
   cronchk --version
   ```

2. Make a system user and the configuration folder:

   ```sh
   sudo useradd --system --home-dir /nonexistent --shell /usr/sbin/nologin cronchk
   sudo install -d -m 755 /etc/cronchk
   sudo install -m 644 cronchk.toml.example /etc/cronchk/cronchk.toml
   sudo install -m 600 /dev/null /etc/cronchk/engine.env
   ```

   Set `database_url`, `public_url`, the sign-up mode and the providers. Put the secrets in `/etc/cronchk/engine.env` (one `NAME=value` on each line, as in the image install), and read them with the `_env` settings or the `CRONCHK_<SETTING>` variables. Keep `listen = "127.0.0.1:8080"` when the proxy is on the same host.

3. Write the service file `/etc/systemd/system/cronchk.service`:

   ```ini
   [Unit]
   Description=cronchk heartbeat monitor
   Wants=network-online.target
   After=network-online.target postgresql.service

   [Service]
   User=cronchk
   Group=cronchk
   Environment=CRONCHK_CONFIG=/etc/cronchk/cronchk.toml
   EnvironmentFile=/etc/cronchk/engine.env
   ExecStart=/usr/local/bin/cronchk serve
   Restart=on-failure
   RestartSec=5
   TimeoutStopSec=30
   LimitNOFILE=8192
   NoNewPrivileges=true
   ProtectSystem=strict
   ProtectHome=true
   PrivateTmp=true

   [Install]
   WantedBy=multi-user.target
   ```

   systemd reads `engine.env` as root, so the file can stay at mode 600. The engine stops in at most 30 s after SIGTERM. It needs more than 1,024 open files.

4. Run the other commands with the environment of the service. This alias runs `cronchk` as the service user, with `engine.env`:

   ```sh
   alias cronchk-admin='sudo systemd-run --quiet --pty --collect --uid=cronchk --property=EnvironmentFile=/etc/cronchk/engine.env /usr/local/bin/cronchk --config /etc/cronchk/cronchk.toml'
   cronchk-admin check-config
   ```

5. Start the service and make the first user:

   ```sh
   sudo systemctl daemon-reload
   sudo systemctl enable --now cronchk
   journalctl -u cronchk -f     # the `starting` line shows the settings
   cronchk-admin create-user --email ana@example.com --name "Ana" --organization "Acme"
   ```

## The database

cronchk needs Postgres 16 or later. Make a user and a database for it:

```sql
CREATE USER cronchk PASSWORD '<password>';
CREATE DATABASE cronchk OWNER cronchk;
```

- The engine applies the migrations at the start (`cronchk serve`), or with `cronchk migrate`. Two instances can do it at the same time: an advisory lock puts them in sequence.
- Each engine instance uses at most 21 connections: a pool of 20, and one for the install stats.
- Two or more engine instances can use one database. They share the work: each job is checked by one instance at a time.
- When Postgres is on another host, use TLS with a certificate check: add `?sslmode=verify-full` to `database_url`, and `&sslrootcert=/path/ca.pem` when the certificate of the server comes from a private CA. With no mode, the connection tries TLS with no certificate check and can fall back to clear text.

## Put a TLS reverse proxy in front

The engine speaks HTTP/1.1 with no TLS. Put a reverse proxy in front of it, and set `trusted_proxies` to the address of the proxy as the engine sees it:

- the proxy is on the same host and the engine listens on `127.0.0.1`: `trusted_proxies = ["127.0.0.1"]`;
- Docker Compose with a proxy on the host: the gateway of the Compose network (`docker network inspect cronchk_default`, field `Gateway`);
- a proxy container in the same Compose project: the address of that container in the network.

Only a trusted proxy can give the client address (`X-Forwarded-For`) and the request id (`X-Request-Id`). The limits of the log-in and of the ping API use the client address: with no `trusted_proxies`, all clients share one limit, and the engine logs a warning. The proxy must replace an `X-Request-Id` header that the client sends.

Caddy (it gets and renews the certificate itself):

```caddy
cronchk.example.com {
	reverse_proxy 127.0.0.1:8080 {
		header_up X-Request-Id {http.request.uuid}
	}
}
```

nginx:

```nginx
upstream cronchk {
    server 127.0.0.1:8080;
    keepalive 16;
    keepalive_timeout 20s;    # less than the 30 s of the engine
}

server {
    listen 443 ssl;
    http2 on;
    server_name cronchk.example.com;
    ssl_certificate     /etc/letsencrypt/live/cronchk.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/cronchk.example.com/privkey.pem;

    location / {
        proxy_pass http://cronchk;
        proxy_http_version 1.1;
        proxy_set_header Connection "";
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Request-Id $request_id;
    }
}
```

`public_url` must be the address that people use, with `https`. Alerts use it in their links, and the session cookie is `Secure` only with `https`. With an `http` public URL on a host that is not local, the engine logs a warning at the start.

## First steps

1. Open `https://cronchk.example.com/login` and log in with the first user.
2. Make an API key on the API keys page of the organization. The page shows the full key one time only.
3. Send a ping from a job host:

   ```sh
   curl -fsS -m 10 --retry 3 -H "Authorization: Bearer $CRONCHK_KEY" \
     -d '{"job":"nightly-backup","expected_duration":"15m"}' https://cronchk.example.com/api/v1/ping
   ```

   For real jobs, use `cronchk.sh` ([cronchk.sh](@/docs/cronchk-sh.md)): it sends the start and the result of a command.

4. Add a channel on the channels page: a name, a provider and its receivers. Send a test to the channel. The alert log shows the result.
5. Invite the other people from the members page.

## Set up the providers

Add at least one provider to `cronchk.toml`, and keep its secret in `engine.env`. The [providers](@/docs/providers.md) page has the steps for Telegram and email.

## Set up the watchdog

The watchdog is the main signal that the install is down. Set `watchdog_url` to another cronchk install or to a heartbeat service. The [watchdog guide](@/docs/watchdog.md) has the steps.

## Logs, health and metrics

- **Logs.** The engine writes its log on stderr (Docker: `docker compose logs engine`; systemd: `journalctl -u cronchk`). `log_format = "json"` gives one JSON object on each line. The engine logs one line for each request at INFO: a busy install can drop these lines with `log_level = "info,tower_http=warn"`. Keep the `security` target at INFO for the security events ([Headers and logs](https://github.com/bbcoimbra/cronchk-oss#headers-and-logs) in the README). Do not use TRACE for other crates (for example `RUST_LOG=trace`): the HTTP crates then write raw protocol data, which can hold API keys and passwords. The log of the engine itself never has a secret, a receiver or ping content.
- **A failed delivery.** A log line of the dispatcher has `delivery_id`, but not the receiver. To find the receiver, read the database:

  ```sql
  SELECT d.provider, d.receiver, d.last_error, d.attempts FROM deliveries d WHERE d.id = <delivery_id>;
  ```

- **Health.** `GET /livez` (the process) and `GET /readyz` (the process and the database). See [Health endpoints](https://github.com/bbcoimbra/cronchk-oss#health-endpoints) in the README.
- **Metrics.** Set `metrics_listen` (and `metrics_token`) for Prometheus. Do not publish the port. See [Metrics](https://github.com/bbcoimbra/cronchk-oss#metrics) in the README.
- **Status.** `cronchk status` prints the queues and the lags of the checker and of the dispatcher, from the database.

## Back up and restore

The database holds all the data: users, organizations, jobs, runs, channels and alerts. Also keep a copy of `cronchk.toml`, `.env` and `engine.env` (or their secrets) in a safe place.

Back up each day with `pg_dump`, and keep the files on another machine. With Docker Compose:

```sh
docker compose exec -T postgres pg_dump -U cronchk -d cronchk --format=custom > cronchk-$(date +%F).dump
```

With another Postgres, run `pg_dump --format=custom` with the URL of the database. The dump is consistent: the engine can run during the backup.

To restore, stop the engine, restore the dump into the empty database, and start the engine again. With Docker Compose:

```sh
docker compose stop engine
docker compose exec -T postgres dropdb -U cronchk cronchk
docker compose exec -T postgres createdb -U cronchk cronchk
docker compose exec -T postgres pg_restore -U cronchk -d cronchk --no-owner < cronchk-2026-12-10.dump
docker compose start engine
```

Test a restore from time to time, for example into a second Compose project. After a restore, the runs that were open at the time of the dump continue: a run whose deadline passed turns Late at the next checker cycle.

## Requests of users

The engine sends no email for a forgotten password, and the webapp has no page to delete an account. Do these requests with the command line: `docker compose exec engine /cronchk …` with Docker Compose, or the `cronchk-admin` alias of the binary install.

- **A forgotten password:** `cronchk reset-password --email ana@example.com`. It asks for the new password two times, and it closes each session of the user. Give the new password to the person in a safe way.
- **The deletion of an organization:** `cronchk delete-organization --slug acme`. It deletes all the data of the organization: jobs, runs, alerts, channels, API keys, members and invitations. The users stay.
- **The deletion of a user:** `cronchk delete-user --email ana@example.com`. It deletes the user, the sessions and the memberships. It refuses the last owner of an organization: delete that organization first, or make another member an owner.

Each delete command shows what it deletes, and asks you to type the slug or the email address again. A backup can still hold the data until the backup expires: say so in your privacy policy.

## Upgrade

1. Read the notes of the new version.
2. Back up the database.
3. Change the version:
   - Docker Compose from source: `git pull` in the engine repository and in `providers/`, then `docker compose up --detach --build --wait`.
   - Docker Compose with a release image: change `CRONCHK_IMAGE` in `.env`, then `docker compose up --detach --no-build --wait`.
   - Container image: start a new container with the new image.
   - Binary: install the new binary, then `sudo systemctl restart cronchk`.
4. The engine applies the new migrations at the start. With more than one instance, run `cronchk migrate` once first, then restart the instances one at a time.

An older version cannot start on a database that a newer version changed. To go back, restore the backup from before the upgrade.
