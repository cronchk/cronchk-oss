+++
title = "Examples"
description = "Monitor a crontab, a Kubernetes CronJob and a scheduled GitHub Actions workflow."
weight = 6
+++

Each example puts [`cronchk.sh`](@/docs/cronchk-sh.md) in front of the command. The script needs the server URL and an API key: from `cronchk.sh init` (a file), or from the environment variables `CRONCHK_URL` and `CRONCHK_KEY`. With neither, the script writes a warning and runs the command with no pings.

Choose an expected duration that is longer than a normal run, but shorter than the time after which you want to know. Add a `--grace` time for jobs whose duration changes much.

## crontab

Run `cronchk.sh init` one time as the user of the crontab: the script then reads `~/.config/cronchk/config` of that user (or `/etc/cronchk.conf` for root). cron starts commands with a short `PATH`, so set it in the crontab, or write the full path `/usr/local/bin/cronchk.sh`.

```
PATH=/usr/local/bin:/usr/bin:/bin

# Each night at 03:00. A normal run takes 10 minutes.
0 3 * * *    cronchk.sh --job nightly-backup --expect 15m -- /opt/backup.sh

# Each 15 minutes, with 2 minutes of extra time and a tag.
*/15 * * * * cronchk.sh --job queue-drain --expect 5m --grace 2m --tag queues -- /opt/drain.sh

# A shell command with a pipe: give it to sh -c.
0 * * * *    cronchk.sh --job hourly-report --expect 10m -- sh -c '/opt/report.sh | gzip > /var/tmp/report.gz'
```

cron sends the output of a command by email when `MAILTO` is set. `cronchk.sh` does not change the output, so this works as before. A fail ping also carries the last 1,000 characters of the output.

## Kubernetes CronJob

Add `cronchk.sh` to the image of the job. The image needs bash and curl:

```dockerfile
RUN curl -fsSL https://cronchk.com/cronchk.sh -o /usr/local/bin/cronchk.sh \
 && chmod 755 /usr/local/bin/cronchk.sh
```

Keep the key in a secret:

```sh
kubectl create secret generic cronchk --from-literal=api-key=ck_…
```

Then run the command through `cronchk.sh`:

```yaml
apiVersion: batch/v1
kind: CronJob
metadata:
  name: nightly-backup
spec:
  schedule: "0 3 * * *"
  concurrencyPolicy: Forbid
  jobTemplate:
    spec:
      backoffLimit: 0
      template:
        spec:
          restartPolicy: Never
          containers:
            - name: backup
              image: registry.example.com/backup:1.4
              command: ["cronchk.sh", "--job", "nightly-backup", "--expect", "15m", "--", "/opt/backup.sh"]
              env:
                - name: CRONCHK_URL
                  value: https://cronchk.example.com
                - name: CRONCHK_KEY
                  valueFrom:
                    secretKeyRef:
                      name: cronchk
                      key: api-key
```

- The start ping carries the name of the pod as the host.
- `cronchk.sh` is PID 1 here. With bash 4.3 or later, it gives a SIGTERM of Kubernetes to the command, then sends a fail ping with the exit code 143.
- When the pod cannot start (for example the image cannot be pulled), no start ping comes, so cronchk cannot see the problem. Watch failed Jobs with the tools of the cluster too.

## GitHub Actions

A scheduled workflow downloads `cronchk.sh`, or uses a copy in the repository, and runs the step through it. Keep the URL in a variable and the key in a secret of the repository:

```yaml
name: nightly-export
on:
  schedule:
    - cron: "0 3 * * *"
  workflow_dispatch:

jobs:
  export:
    runs-on: ubuntu-latest
    timeout-minutes: 60
    steps:
      - uses: actions/checkout@v4
      - name: Get cronchk.sh
        run: |
          curl -fsSL https://cronchk.com/cronchk.sh -o "$RUNNER_TEMP/cronchk.sh"
          chmod 755 "$RUNNER_TEMP/cronchk.sh"
      - name: Export
        env:
          CRONCHK_URL: {% raw %}${{ vars.CRONCHK_URL }}{% endraw %}
          CRONCHK_KEY: {% raw %}${{ secrets.CRONCHK_KEY }}{% endraw %}
        run: '"$RUNNER_TEMP/cronchk.sh" --job nightly-export --expect 20m -- ./scripts/export.sh'
```

- GitHub can start a scheduled workflow late when it is busy. The deadline counts from the start ping, so a late start is not a Late run.
- The runner must reach the install. For an install in a private network, use a self-hosted runner in that network.
- A copy of `cronchk.sh` in the repository does not depend on cronchk.com at each run. Update the copy when a new version comes.
