# Capacity

This page gives the results of the load test (T23). It shows how many pings one engine instance takes each second, the ping latency, the delay of the Late alarms and the time of the install stats read, for 1,000, 10,000 and 100,000 jobs, on a Docker machine with 4 CPUs and on a box with 1 CPU and 1 GiB memory. Use it to size an install.

## Summary

On a Docker machine with 4 CPUs (the engine, Postgres and the test tool together):

- One engine instance takes about **5,300 to 6,800 pings each second**. The job count (1,000 to 100,000) does not change this value. A run sends 2 pings (a start and a success), so this is about 3,000 runs each second.
- At 500 pings each second, the ping latency is **p99 6 ms** at the client and **≤ 10 ms** in the engine. One test (1,000 jobs) had a short stall with a p99 of 125 ms: see "Findings".
- A Late alarm comes **0 to 5 seconds after the deadline** (median 2.5 s). `check_interval_seconds` (default 5) sets this delay. The job count does not change it.
- The checker handles 100 runs that turn Late together in one cycle of 0.1 s or less. The ping latency does not increase in a way that the test can measure. The checker batch stays at 100 runs.
- The install stats read (`/metrics`, `cronchk status`) takes **12 ms** with 1,000 jobs and **18 ms** with 100,000 jobs. The limit is 2 s.

On a box with 1 CPU and 1 GiB memory (the engine and Postgres; the test tool runs outside the box):

- One engine instance takes about **1,700 to 2,000 pings each second**, about 30 % of the 4-CPU value. The job count does not change this value.
- At 500 pings each second, the client p99 is **8 to 13 ms** when the test path has no wait (the 5 s before the Late batch).
- The Late alarms come **0 to 5 seconds after the deadline** (median 2.5 s), as on 4 CPUs. The checker cycles take 0.25 s or less.
- 1 GiB memory is enough for 100,000 jobs (database 101 MB at the end).
- The client had waits of 1 to 25 s in some tests. They came from the network path between the Mac and the VM of the box, not from the engine or the box: see "Box with 1 CPU and 1 GiB".

Sizing: keep the usual ping rate below half of the measured maximum, about 2,500 to 3,000 pings each second on a machine like the test machine, and about 900 on a box with 1 CPU. Many cron jobs start in the same second (at the start of a minute or an hour), so the peak rate can be much higher than the mean rate. For example, 100,000 jobs that run each hour send a mean of 56 pings each second, and 10,000 jobs that run each minute send a mean of 333 pings each second.

## Test machine

- Host: Apple M5, 10 CPUs, 24 GiB memory, macOS 27.2.1.
- Docker: 29.5.2 in a Colima VM (Ubuntu 24.04.4, aarch64) with **4 CPUs and 3.8 GiB memory**. The engine, Postgres and the test tool use the same 4 CPUs.
- Engine: cronchk 0.1.0, the image of the `Dockerfile` (release build, musl).
- Database: PostgreSQL 16.16 (`postgres:16-alpine`) with the default settings.
- Date: 2026-12-10. The numbers come from one full run (`target/load-test/20261210T171745Z/report.md`).

## Method

`make load-test` runs `scripts/load-test.sh`. For each job count, the script:

1. starts a clean `docker-compose.yml` install in its own Compose project (`cronchk-load`), with `scripts/load-test.toml`: `rate_limit_per_second = 10000` and `max_jobs_per_organization = 100000`. The other settings have their defaults (`check_interval_seconds = 5`, `log_level = "info"`: the engine logs each request).
2. makes the first user with `cronchk create-user`, logs in and makes an API key.
3. runs the load test tool (`crates/loadtest`) in a container on the Compose network. The tool sends the pings to `engine:8080` and reads `engine:9464/metrics`. The ports of the host are not used.
4. reads the delay of each first Late alarm from the database: the time of the alert minus the deadline of the run.

All jobs are in one organization and use one API key. No job has a channel: the alerts have no deliveries, so the dispatcher sends nothing. The report goes to `target/load-test/<time>/report.md`.

The tests of the tool, in this order:

| Test | What the tool does | What it measures |
| --- | --- | --- |
| Jobs | 32 clients send a start and a success for each job. The first ping of a job makes the job. | The time to make the jobs. |
| Throughput | 8, 32 and 128 clients. Each client sends a start, then its success, again and again, for 15 s (closed loop). | The accepted pings each second; the latency at the client (p50, p99, maximum); the histogram buckets of the p99 and of the maximum in the engine (`cronchk_http_request_duration_seconds`). The 4-CPU results have the p99 bucket only. |
| Steady load | 500 pings each second for 60 s (open loop: the send times do not wait for the answers). 1 % of the jobs (100 or more) do not get this load. In the first 40 s, each of them sends one start with an expected duration of 10 s and no success, so their runs turn Late. | The latency; `cronchk_checker_lag_seconds` (`kind` `deadline` and `repeat`) at each new stats read, each 16 s; the checker cycle time (`cronchk_checker_cycle_duration_seconds`); the delay of each Late alarm. |
| Late batch | 500 pings each second for 22 s. At 5 s, 100 jobs send a start with an expected duration of 5 s at the same time. The checker finds the 100 runs due in one cycle (`checker::BATCH_SIZE` is 100). | The latency before the batch, in the 7 s after the deadline, and in the worst second of these 7 s. |
| Stats read | After 16 s with no scrape, the tool reads `/metrics` once. This scrape reads the install stats again (O4). Then it reads `/metrics` again, from the cache. | The time of the stats read. |

At 500 pings each second, each of 100,000 jobs runs one time each 6.7 minutes.

## Results

### Jobs

| Jobs | Time | Pings each second | p99 (ms) |
| --- | --- | --- | --- |
| 1,000 | 0.8 s | 2,637 | 41.2 |
| 10,000 | 13.2 s | 1,519 | 53.9 |
| 100,000 | 282.4 s | 708 | 123.0 |

A new job is slower to make when its organization has many jobs: see "Findings".

### Throughput

Accepted pings each second, and the client p99 in milliseconds.

| Clients | 1,000 jobs | 10,000 jobs | 100,000 jobs |
| --- | --- | --- | --- |
| 8 | 5,680 (p99 2.9) | 5,520 (p99 3.4) | 5,299 (p99 3.3) |
| 32 | 6,843 (p99 8.4) | 6,609 (p99 9.0) | 6,151 (p99 10.4) |
| 128 | 6,535 (p99 30.4) | 6,218 (p99 32.4) | 5,988 (p99 38.3) |

The engine p99 was in the bucket ≤ 5 ms with 8 clients, ≤ 10 or ≤ 25 ms with 32 clients, and ≤ 50 ms with 128 clients. The rate stops at about 6,000 to 6,800 pings each second, and more clients only make the wait longer. The 4 CPUs of the Docker machine are the probable limit. 3 pings got 429 (32 clients, 10,000 jobs): see "Findings". No other ping got an error.

### Steady load and Late runs

| Value | 1,000 jobs | 10,000 jobs | 100,000 jobs |
| --- | --- | --- | --- |
| Accepted pings each second | 500 | 500 | 500 |
| Client p50 / p99 / max (ms) | 2.1 / 125.1 / 603.4 | 2.1 / 5.8 / 147.9 | 2.0 / 5.9 / 52.3 |
| Engine p99 (bucket) | ≤ 250 ms | ≤ 10 ms | ≤ 10 ms |
| Runs that turned Late | 100 of 100 | 100 of 100 | 1,000 of 1,000 |
| Late alarm delay p50 / p99 / max (database) | 2.54 / 4.95 / 5.27 s | 2.56 / 4.96 / 4.97 s | 2.40 / 4.84 / 4.92 s |
| `cronchk_checker_lag_seconds`, highest of 3 stats reads (deadline / repeat) | 4.80 / 0 s | 2.00 / 0 s | 4.16 / 0 s |
| Longest checker cycle (bucket) | ≤ 1 s | ≤ 0.1 s | ≤ 0.25 s |

No ping got an error. The 1,000-job column has a short stall: see "Findings".

### Late batch

Client p99 (and maximum) in milliseconds.

| Window | 1,000 jobs | 10,000 jobs | 100,000 jobs |
| --- | --- | --- | --- |
| Before the batch (0 to 5 s) | 6.1 (27.9) | 4.7 (7.9) | 21.0 (70.4) |
| 7 s after the deadline | 5.8 (49.8) | 3.7 (6.8) | 4.2 (7.1) |
| Worst second of these 7 s | 32.2 (49.8), at 15 s | 4.7 (5.9), at 15 s | 6.5 (7.1), at 12 s |
| The 100 starts of the batch | 26.6 (30.1) | 38.9 (39.9) | 101.4 (102.7) |
| Late alarm delay (all 100 runs) | 3.05 to 3.07 s | 0.89 to 0.91 s | 1.41 to 1.46 s |

The checker cycle of the batch took 0.1 s or less, and the p99 after the deadline was not higher than the p99 before the batch. With 1,000 jobs, the worst second (15 s) came 2 s after the batch cycle (at about 13 s), so the checker did not cause it. An earlier run of the same tests had its worst second at 15 s too.

### Stats read

| Jobs | Scrape with the stats read | Scrape from the cache | Database at the end |
| --- | --- | --- | --- |
| 1,000 | 11.8 ms | 0.6 ms | 85 MB, 164,741 runs |
| 10,000 | 16.8 ms | 0.5 ms | 93 MB, 168,414 runs |
| 100,000 | 17.8 ms | 0.5 ms | 146 MB, 252,485 runs |

`cronchk status` took 0.09 s, with the start of `docker compose exec`.

## Findings

- **Checker batch size.** The plan says: make the batch smaller if the ping latency is too high while the checker handles a batch of 100. The latency did not increase in a way that the test can measure. The batch stays at 100 runs.
- **Late alarm delay.** The checker runs each `check_interval_seconds`, so a Late alarm comes up to that time after the deadline, plus the cycle time. For faster alarms, set a lower value (1 to 10 s): the checker then runs more often.
- **The checker lag gauge.** `cronchk_checker_lag_seconds` gives the state at the time of the stats read (at most each 15 s). It is 0 when nothing is due at that time, so it does not give the alarm delay of each run. Use it to find a checker that falls behind: a value above `check_interval_seconds` plus some seconds, again and again. The alarm delay of each run is in the database (the alert time minus the run deadline).
- **A stall in the steady test with 1,000 jobs.** The ping time in the engine (p99 bucket ≤ 250 ms) and a checker cycle (≤ 1 s) were slow at the same time. A short slow period of the database is the probable cause, but the test does not record the activity of Postgres (autovacuum, checkpoints). The same test had a p99 of 4.5 ms in an earlier run, and the 10,000 and 100,000-job tests of this run had 5.8 and 5.9 ms. Expect such stalls on a small shared machine.
- **New jobs in a large organization.** A ping for a new job counts the jobs of its organization under the job-create lock (`max_jobs_per_organization`, security F03). The count reads up to the limit, so with a limit of 100,000 a new job is slower when the organization has many jobs: 2,637 pings each second at 1,000 jobs, 708 at 100,000 jobs on average. Only new jobs wait. The pings of existing jobs do not. With the default limit (1,000), the count reads at most 1,000 rows. This is an open problem of the project.
- **The key cache and the lookup limit.** The engine keeps each API key in a cache for 30 s. When the entry expires, or after a restart, the next pings of the key read it from the database, and the engine allows 20 such reads each second from one client address. When many pings of one address come at that time, some get 429. The 3 errors of the throughput test probably came from this: at 6,600 pings each second the rate limit (10,000) cannot refuse a ping. A trial run with a cold cache got 9 errors of 1,000 in the job test (32 clients). cronchk.sh tries again after a 429. The test tool sends one ping before the job test. This is an open problem of the project.

## Box with 1 CPU and 1 GiB

The same tests, with the install on a small box. The script runs in box mode (see "Run the test again"): the engine and Postgres run in the box, and the test tool runs on the Mac, so that the tool uses no CPU of the box.

- Box: a Colima VM (`--vm-type vz`, Ubuntu 24.04.4, aarch64) with **1 CPU and 1 GiB memory** (Docker sees 956 MiB), Docker 29.5.2. The VM has its own address (`--network-address`).
- Tool: the release build of `crates/loadtest`, on the host of the 4-CPU test (Apple M5, macOS 27.2.1). It sends to the address of the VM.
- Engine, database and settings: the same as the 4-CPU test.
- Date: 2026-12-10 and 2026-12-11. The numbers come from one full run (`target/load-test/20261210T210503Z/report.md`). Two short runs with 1,000 jobs (`20261210T213948Z`, `20261211T051546Z`) give the engine maximum, the count of `connections_full` warnings and a capture of the connections in the box.

### Results

| Value | 1,000 jobs | 10,000 jobs | 100,000 jobs |
| --- | --- | --- | --- |
| Jobs: time, pings each second (p99) | 1.4 s, 1,394 (211.8 ms) | 18.0 s, 1,112 (76.8 ms) | 317.5 s, 630 (141.4 ms) |
| Throughput, 8 clients: pings each second (client p99) | 1,899 (8.7 ms) | 1,878 (9.3 ms) | 1,766 (8.6 ms) |
| Throughput, 32 clients | 1,874 (35.4 ms) | 1,712 (33.4 ms) | 1,868 (26.1 ms) |
| Throughput, 128 clients | 1,784 (110.3 ms) | 1,707 (117.9 ms) | 1,791 (130.5 ms) |
| 429 answers at 128 clients | 0 | 909 | 865 |
| Late batch: client p99 (max) in the 5 s before the batch, at 500 pings each second | 10.9 (24.4) ms | 12.7 (42.9) ms | 7.9 (19.2) ms |
| Late batch: client p99 (max) in the 7 s after the deadline | 22.4 (58.6) ms | 8.6 (17.5) ms | 3,008.0 (3,008.8) ms |
| Steady load: accepted pings each second (target 500) | 482 | 496 | 483 |
| Steady load: client p50 / p99 / max | 3.4 / 5,007 / 23,050 ms | 3.5 / 144 / 1,005 ms | 3.7 / 11,016 / 25,046 ms |
| Steady load: engine p99 (bucket) | ≤ 100 ms | ≤ 250 ms | ≤ 250 ms |
| Runs that turned Late | 100 of 100, and 100 of 100 in the batch | 100 of 100, and 100 of 100 | 1,000 of 1,000, and 100 of 100 |
| Late alarm delay p50 / p99 / max (database, steady load) | 2.50 / 4.90 / 4.93 s | 2.54 / 4.95 / 4.95 s | 2.51 / 4.84 / 4.95 s |
| Late alarm delay of the batch (p50 to max) | 1.03 to 1.06 s | 0.94 to 0.98 s | 1.75 to 1.78 s |
| Longest checker cycle (bucket) | ≤ 0.1 s | ≤ 0.1 s | ≤ 0.25 s |
| Stats read: scrape with the read / from the cache | 2,006.6 / 0.9 ms | 9.2 / 1.4 ms | 10.0 / 1.4 ms |
| Database at the end | 39 MB, 62,966 runs | 44 MB, 70,433 runs | 101 MB, 161,100 runs |

`cronchk status` took 0.08 to 0.12 s. The stats read of 2,006.6 ms (1,000 jobs) was one slow read; the two short runs with 1,000 jobs had 5.5 ms.

### Findings of the box

- **Throughput.** One CPU takes about 1,700 to 2,000 pings each second, for all job counts. With 128 clients, the engine p99 was in the bucket ≤ 100 or ≤ 250 ms: the clients wait for the one CPU.
- **Client waits from the test path.** Some pings waited 1 s or more at the client: the maximum of most throughput levels was about 1,000 to 1,080 ms, and the steady load had a p99 of 5 to 11 s with 1,000 and 100,000 jobs. The engine did not see these waits:
  - In a short run, the engine maximum (histogram bucket) was ≤ 25 to ≤ 100 ms in the throughput test and ≤ 250 ms in the steady load, but the client maximum was 1,003 ms and 12,033 ms.
  - The engine logged no `connections_full` warning: it never had all 512 connections in use.
  - A capture in the box (`tcpdump` of the SYN, FIN and RST packets on the VM address) had 507 connections. The box answered each SYN in 0.7 ms or less, no SYN came two times, and no connection got a reset.

  So the waits came before the box, on the path between the tool on the Mac and the VM (the macOS network stack and the NAT of the VM). The 4-CPU test, with the tool in a container next to the engine, had no such waits. The steady and batch values at the client with a wait include them. When the waiting requests come in together, the one CPU must answer all of them, so the engine p99 of the steady load (≤ 100 to ≤ 250 ms) is probably higher than the p99 of a steady stream. The 5 s before the Late batch had no wait: at 500 pings each second, the client p99 was 8 to 13 ms there.
- **Late alarms.** The checker is on time on 1 CPU: the delay is 0 to 5 s, the same as on 4 CPUs, and the longest checker cycle was 0.25 s.
- **429 with 128 clients.** 909 and 865 pings got 429 with 128 clients and 10,000 or more jobs. The rate limit (10,000 each second) cannot refuse them at 1,800 pings each second, so the probable cause is the lookup limit of the key cache ("Findings"). With one CPU, a key read takes longer, so more pings miss the cache before the read fills it again. The test does not record the reason of a 429.
- **Memory.** With 100,000 jobs, the database was 101 MB at the end. 1 GiB memory was enough: the kernel log of the box has no out-of-memory kill.

## Limits of the test

- One Docker machine with 4 CPUs runs the engine, Postgres and the test tool. A dedicated database server and more CPUs give higher numbers.
- The box with 1 CPU is a VM on the Mac. Its client values include the waits of the network path to the VM (see "Box with 1 CPU and 1 GiB"). A real box on a network can give other client values.
- One organization and one API key. The rate limit of a key and of an organization was 10,000 each second; the default is 20.
- No deliveries: the dispatcher and the providers are not part of the test.
- Postgres has its default settings, and the database stays small (under 150 MB). The retention task ran, but it had nothing to delete: all rows were newer than `retention_days`.
- Each level ran 15 s, one time. The numbers change between runs: an earlier run gave the same maximum rates within 12 %, but not the stall of the 1,000-job steady test.

## Run the test again

```sh
make load-test                          # 1,000, 10,000 and 100,000 jobs, about 20 minutes
scripts/load-test.sh 1000               # one job count (200 to 100,000)
LOADTEST_ARGS="--rate 1000 --clients 16,64" scripts/load-test.sh 10000
```

To test a separate box, make a Docker machine of that size and give its Docker context and its address. The script copies the engine image to the box, starts the install there with `scripts/load-test.box.yml` (the ping port 18090 and the metrics port 19464 on each address of the box), and runs the tool on this machine with cargo, so that the tool uses no CPU of the box. The images build on this machine, so the box must have the same CPU architecture. The install is open on each address of the box during the test: use a box on a private network. With Colima on macOS:

```sh
colima start --profile cronchk-box --cpus 1 --memory 1 --network-address --dns 192.168.5.2
docker context use colima               # colima start makes the new VM the current context
LOADTEST_DOCKER_CONTEXT=colima-cronchk-box LOADTEST_BOX_ADDRESS=192.168.64.2 scripts/load-test.sh
colima delete --profile cronchk-box     # at the end
```

- `colima list` shows the address of the box.
- `--dns 192.168.5.2`: with `--network-address`, the VM had no DNS server, and the Docker setup in the VM failed.
- Two Colima VMs with `--network-address` cannot reach each other, so the tool cannot run in a second VM. It runs on the Mac.
- macOS asks for the Local Network permission before a program on the Mac can reach the VM address. Run the script from a terminal app with this permission (System Settings → Privacy & Security → Local Network). Else the tool gets `No route to host`.
- Do not use `127.0.0.1` as the box address. Colima forwards these ports with ssh in the VM, and the forward uses the CPU of the box.
- The box must see the repository at the same path, for the config file. A Colima VM mounts the home folder.
- The tool on the Mac can hold up to 768 connections. A macOS terminal often allows only 256 open files, and the tool then stops with `Too many open files`. The script sets the soft limit to 4,096 before it starts the tool.

`cargo run -p cronchk-loadtest -- --help` shows the arguments of the tool. The script gives `--jobs`, `--url`, `--metrics-url` and `--check-interval` itself. Each run starts clean installs and removes them at the end, with their volumes and their logs (the engine logs one line for each request).
