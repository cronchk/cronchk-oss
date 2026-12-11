+++
title = "cronchk: know when a scheduled job is late"
description = "cronchk is an open-source, self-hosted heartbeat monitor for scheduled jobs. Each run tells cronchk how long it can take, and cronchk sends an alarm when the run does not report a success in time."

[extra]
hero_title = "Know when a scheduled job is late."
hero_text = "cronchk is an open-source, self-hosted heartbeat monitor for cron jobs, Kubernetes CronJobs and CI schedules. Each run tells cronchk how long it can take. When the run does not report a success in time, cronchk sends an alarm, and it repeats the alarm up to the alarm limit of the job."
hero_install = "Install cronchk"
hero_docs = "Read the docs"
hero_code = '''# Once on each machine that runs jobs
curl -fsSL https://cronchk.com/cronchk.sh -o /usr/local/bin/cronchk.sh
chmod +x /usr/local/bin/cronchk.sh
cronchk.sh init

# In the crontab
PATH=/usr/local/bin:/usr/bin:/bin
0 3 * * * cronchk.sh --job nightly-backup --expect 15m -- /opt/backup.sh'''

how_title = "How it works"
dash_title = "All jobs on one page"
dash_text = "The dashboard of each organization shows the jobs with a problem first, with their open runs, their deadlines and their recent runs. It reloads by itself."
features_title = "What cronchk does"
providers_title = "Your providers"
providers_text = "Each install uses its own provider accounts. Use two providers, so that the alerts still arrive when one provider stops."
providers_more = "Set up the providers"
examples_title = "cronchk.sh"
examples_text = "Put `cronchk.sh` in front of the command. The command runs as before: the same output and the same exit code."
examples_more = "Read the cronchk.sh reference"
install_title = "Install"
install_text = "Docker Compose starts the engine and Postgres on one server. Then put a TLS reverse proxy in front of the engine."
install_code = '''git clone https://github.com/bbcoimbra/cronchk-oss.git cronchk && cd cronchk
git clone https://github.com/bbcoimbra/cronchk-providers-oss.git providers
printf 'POSTGRES_PASSWORD=%s\nCRONCHK_PUBLIC_URL=https://cronchk.example.com\nCRONCHK_CONFIG_FILE=./cronchk.toml\n' \
  "$(openssl rand -hex 32)" > .env
cp cronchk.toml.example cronchk.toml && chmod 644 cronchk.toml
docker compose up --detach --build --wait
docker compose exec engine /cronchk create-user --email ana@example.com --name "Ana" --organization "Acme"'''
install_more = "Read the install guide"
faq_title = "Questions"

dash_counts = [
  { status = "running", count = 3 },
  { status = "ok", count = 41 },
  { status = "late", count = 1 },
  { status = "failed", count = 1 },
  { status = "paused", count = 2 },
]

[[extra.how]]
title = "Wrap the job"
text = "`cronchk.sh` runs your command. Before the command, it sends a start with the expected duration. After the command, it sends a success, or a fail with the exit code and the end of the output."

[[extra.how]]
title = "cronchk watches the deadline"
text = "The engine keeps each run open until its success. The runs of one job can overlap: each run has its own deadline."

[[extra.how]]
title = "You get the alarm"
text = "When a deadline passes, or a run fails, cronchk sends an alert through Telegram or email. A Late alarm repeats each expected duration, up to the alarm limit of the job, until the run ends. A Recovered alert tells you that the job is good again."

[[extra.dash_rows]]
job = "invoice-export"
status = "late"
last_start = "52 min ago"
open = "late by 7 min"
duration = "41 min"
recent = ["ok", "ok", "ok", "ok", "late"]

[[extra.dash_rows]]
job = "crm-sync"
status = "failed"
last_start = "8 min ago"
open = "–"
duration = "2 min"
recent = ["ok", "ok", "failed", "ok", "failed"]

[[extra.dash_rows]]
job = "nightly-backup"
status = "running"
last_start = "12 min ago"
open = "due in 3 min"
duration = "14 min"
recent = ["ok", "ok", "ok", "ok", "ok"]

[[extra.dash_rows]]
job = "search-reindex"
status = "running"
last_start = "3 min ago"
open = "due in 27 min"
duration = "29 min"
recent = ["ok", "ok", "late", "ok", "ok"]

[[extra.dash_rows]]
job = "cert-renew"
status = "ok"
last_start = "6 h ago"
open = "–"
duration = "18 s"
recent = ["ok", "ok", "ok", "ok", "ok"]

[[extra.dash_rows]]
job = "weekly-report"
status = "paused"
last_start = "3 days ago"
open = "–"
duration = "4 min"
recent = ["ok", "ok", "ok", "ok", "ok"]

[[extra.features]]
title = "A deadline for each run"
text = "Each start gives its own expected duration, so a job can take 5 minutes on Monday and 2 hours at the end of the month. You set up nothing for each job: its first ping makes it."

[[extra.features]]
title = "Runs that overlap"
text = "Two runs of one job can be open at the same time. cronchk tracks each run by its `run_id`."

[[extra.features]]
title = "Alarms that repeat"
text = "A Late alarm repeats each expected duration, up to the alarm limit of the job. A Failed alert comes at once, with the exit code and the end of the output."

[[extra.features]]
title = "A one-line wrapper"
text = "`cronchk.sh` is one bash file. It needs only bash 3.2 or later and curl. It never changes the output or the exit code of your command."

[[extra.features]]
title = "Self-hosted"
text = "One static binary or one container, and Postgres. Your job data and your provider accounts stay in your network."

[[extra.features]]
title = "Teams"
text = "Organizations with roles, invitations and API keys; channels for each job and default channels; an alert log with the result of each delivery."

[[extra.features]]
title = "Observability"
text = "Health endpoints, Prometheus metrics, `cronchk status`, and a watchdog that sends an alarm when the install itself stops."

[[extra.features]]
title = "Limits for each organization"
text = "Rate limits, and limits for jobs, open runs, channels and daily deliveries, so that one organization cannot use up the install."

[[extra.features]]
title = "English and Portuguese"
text = "The webapp, the alerts and `cronchk.sh` speak English and Brazilian Portuguese."

[[extra.providers]]
name = "Telegram"
text = "A bot sends to groups, channels and people."

[[extra.providers]]
name = "Email"
text = "Plain text messages through your SMTP server."

[[extra.examples]]
title = "A crontab line"
code = '''PATH=/usr/local/bin:/usr/bin:/bin
0 3 * * * cronchk.sh --job nightly-backup --expect 15m -- /opt/backup.sh'''

[[extra.examples]]
title = "Extra time, tags and metadata"
code = "cronchk.sh --job db-dump --expect 30m --grace 10m --tag db --tag prod --meta size=large -- /opt/db-dump.sh"

[[extra.examples]]
title = "A shell command"
code = "cronchk.sh --job cleanup --expect 5m -- sh -c 'find /tmp/exports -mtime +7 -delete'"

[[extra.faq]]
q = "How is cronchk different from an uptime monitor?"
a = "An uptime monitor checks that a service answers. cronchk checks that a scheduled job ran and ended in time. The job sends the pings, so cronchk needs no access to your machines."

[[extra.faq]]
q = "Does cronchk see a job that never starts?"
a = "No. cronchk sends an alarm for a run that started and did not end in time, and for a run that failed. A job that never starts sends no ping. Checks for missed starts are on the plan for a later version."

[[extra.faq]]
q = "Can a network problem or a cronchk outage break my jobs?"
a = "No. `cronchk.sh` tries each ping up to 4 times in 30 seconds or less, then writes a warning on stderr. The command always runs, and its exit code does not change."

[[extra.faq]]
q = "Who can see my data?"
a = "Only you. Each install keeps its data in its own Postgres; cronchk.com has no copy. The log of the engine never contains a secret, a receiver or the content of a ping."

[[extra.faq]]
q = "Can one install serve many teams?"
a = "Yes. An install has organizations, each with its own members, API keys, channels and limits. Before you open the sign-up to everybody, read the open sign-up note in the [install guide](@/docs/install.md#open-sign-up)."

[[extra.faq]]
q = "How do I know that cronchk itself works?"
a = "Set a [watchdog](@/docs/watchdog.md): each minute, the engine pings another cronchk install or a heartbeat service, and that service sends an alarm when the pings stop."

[[extra.faq]]
q = "What does it cost?"
a = "cronchk is free software under the MIT license. You pay only for your server and your providers, such as an SMTP service."
+++
