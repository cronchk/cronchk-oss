//! Tests for the `cronchk` command line.

use std::process::Command;

/// The `cronchk` command with an empty environment, so that `CRONCHK_*`
/// variables of the developer do not change the result.
fn cronchk() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cronchk"));
    command.env_clear();
    command
}

#[test]
fn version_prints_the_package_version() {
    let output = cronchk().arg("--version").output().expect("run cronchk");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 output");
    assert_eq!(
        stdout.trim(),
        format!("cronchk {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn unknown_argument_fails() {
    let output = cronchk()
        .arg("--no-such-flag")
        .output()
        .expect("run cronchk");
    assert!(!output.status.success());
}

fn write_config(text: &str) -> tempfile::NamedTempFile {
    use std::io::Write;
    let mut file = tempfile::NamedTempFile::new().expect("temp file");
    file.write_all(text.as_bytes()).expect("write config");
    file
}

#[test]
fn check_config_accepts_a_valid_file() {
    let file = write_config(
        "database_url = \"postgres://x/y\"\npublic_url = \"https://c.example.com\"\n\
         [providers.telegram]\nbot_token_env = \"TEST_TELEGRAM_TOKEN\"\n",
    );
    let output = cronchk()
        .args(["check-config", "--config"])
        .arg(file.path())
        .env("TEST_TELEGRAM_TOKEN", "123456:test-token")
        .output()
        .expect("run cronchk");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 output");
    assert!(stdout.ends_with(": the config is valid.\n"), "{stdout}");
}

#[test]
fn check_config_lists_each_error() {
    let file = write_config("signup = \"closed\"\n");
    let output = cronchk()
        .args(["check-config", "--config"])
        .arg(file.path())
        .output()
        .expect("run cronchk");
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    assert!(
        stderr.contains(": the config has 3 error(s):\n"),
        "{stderr}"
    );
    assert!(
        stderr.contains("  - database_url: missing value\n"),
        "{stderr}"
    );
    assert!(
        stderr.contains("  - public_url: missing value\n"),
        "{stderr}"
    );
    assert!(
        stderr.contains("  - signup: \"closed\" is not open or invite_only\n"),
        "{stderr}"
    );
}

#[test]
fn check_config_reads_the_path_from_the_environment() {
    let output = cronchk()
        .arg("check-config")
        .env("CRONCHK_CONFIG", "/no/such/dir/cronchk.toml")
        .output()
        .expect("run cronchk");
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    assert!(
        stderr.contains("cannot read the config file /no/such/dir/cronchk.toml"),
        "{stderr}"
    );
}

#[test]
fn check_config_uses_the_environment_when_the_default_file_is_missing() {
    let dir = tempfile::tempdir().expect("temp dir");
    let output = cronchk()
        .arg("check-config")
        .current_dir(dir.path())
        .env("CRONCHK_DATABASE_URL", "postgres://db/cronchk")
        .env("CRONCHK_PUBLIC_URL", "https://c.example.com")
        .output()
        .expect("run cronchk");
    assert!(output.status.success(), "{output:?}");
}

/// `cronchk migrate` applies the migrations to a new, empty test database.
#[sqlx::test(migrations = false)]
async fn migrate_applies_the_migrations(
    pool_options: sqlx::postgres::PgPoolOptions,
    connect_options: sqlx::postgres::PgConnectOptions,
) {
    // The test database has the credentials of DATABASE_URL and its own name.
    let mut url = url::Url::parse(
        &std::env::var("DATABASE_URL").expect("DATABASE_URL (run the tests with make test)"),
    )
    .expect("valid DATABASE_URL");
    url.set_path(connect_options.get_database().expect("test database name"));
    let dir = tempfile::tempdir().expect("temp dir");
    let output = cronchk()
        .arg("migrate")
        .current_dir(dir.path())
        .env("CRONCHK_DATABASE_URL", url.as_str())
        .env("CRONCHK_PUBLIC_URL", "https://c.example.com")
        .output()
        .expect("run cronchk");
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 output");
    assert_eq!(stdout, "The database migrations are applied.\n");

    let pool = pool_options
        .connect_with(connect_options)
        .await
        .expect("connect to the test database");
    let applied: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .expect("count migrations");
    let known = i64::try_from(cronchk::db::MIGRATOR.iter().count()).expect("small number");
    assert_eq!(applied, known);
}

#[test]
fn migrate_reports_a_database_connection_error() {
    // Use a database that does not exist on the development server: Postgres
    // refuses it at once, also with trust authentication. Nothing is changed.
    let mut url = url::Url::parse(
        &std::env::var("DATABASE_URL").expect("DATABASE_URL (run the tests with make test)"),
    )
    .expect("valid DATABASE_URL");
    url.set_path("cronchk_no_such_database");
    let dir = tempfile::tempdir().expect("temp dir");
    let output = cronchk()
        .arg("migrate")
        .current_dir(dir.path())
        .env("CRONCHK_DATABASE_URL", url.as_str())
        .env("CRONCHK_PUBLIC_URL", "https://c.example.com")
        .output()
        .expect("run cronchk");
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    assert!(
        stderr.starts_with("cannot connect to the database: "),
        "{stderr}"
    );
}

/// `cronchk serve` answers the health endpoints and `cronchk healthcheck`,
/// then stops cleanly on SIGTERM.
#[cfg(unix)]
#[sqlx::test(migrations = false)]
async fn serve_answers_and_stops_on_sigterm(
    _pool_options: sqlx::postgres::PgPoolOptions,
    connect_options: sqlx::postgres::PgConnectOptions,
) {
    use std::io::{BufRead, BufReader, Read, Write};

    let mut url = url::Url::parse(
        &std::env::var("DATABASE_URL").expect("DATABASE_URL (run the tests with make test)"),
    )
    .expect("valid DATABASE_URL");
    url.set_path(connect_options.get_database().expect("test database name"));
    let dir = tempfile::tempdir().expect("temp dir");
    let mut child = cronchk()
        .arg("serve")
        .current_dir(dir.path())
        .env("CRONCHK_DATABASE_URL", url.as_str())
        .env("CRONCHK_PUBLIC_URL", "https://c.example.com")
        .env("CRONCHK_LISTEN", "127.0.0.1:0")
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start cronchk serve");

    // Read the logs in a thread. The "listening" line gives the address.
    let stderr = child.stderr.take().expect("stderr");
    let (lines, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = lines.send(line);
        }
    });
    let mut no_user_warning = false;
    let address = loop {
        let line = received
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("a log line before the timeout");
        // The new install has no user: the start logs a warning.
        if line.contains("WARN")
            && line.contains("the install has no user: run cronchk create-user")
        {
            no_user_warning = true;
        }
        if line.contains("listening") {
            let address = line
                .split_whitespace()
                .find_map(|word| word.strip_prefix("address="))
                .expect("an address in the line")
                .to_string();
            break address;
        }
    };
    assert!(no_user_warning, "no warning about the first user");

    for path in ["/healthz", "/livez", "/readyz"] {
        let mut stream = std::net::TcpStream::connect(&address).expect("connect");
        stream
            .write_all(
                format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .expect("send request");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("read response");
        assert!(response.starts_with("HTTP/1.1 200"), "{path}: {response}");
    }
    let output = cronchk()
        .args(["healthcheck", "--url", &format!("http://{address}/readyz")])
        .current_dir(dir.path())
        .output()
        .expect("run cronchk healthcheck");
    assert!(output.status.success(), "{output:?}");

    let killed = std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("run kill");
    assert!(killed.success());
    let status = child.wait().expect("wait for cronchk");
    assert!(status.success(), "{status:?}");
}

/// With `log_format = "json"`, each line of `cronchk serve` on stderr is a
/// JSON object: the `starting` line, the `listening` line and the response
/// lines with the request id of the answer.
#[cfg(unix)]
#[sqlx::test(migrations = false)]
async fn serve_writes_json_logs(
    _pool_options: sqlx::postgres::PgPoolOptions,
    connect_options: sqlx::postgres::PgConnectOptions,
) {
    use std::io::{BufRead, BufReader, Read, Write};

    let mut url = url::Url::parse(
        &std::env::var("DATABASE_URL").expect("DATABASE_URL (run the tests with make test)"),
    )
    .expect("valid DATABASE_URL");
    url.set_path(connect_options.get_database().expect("test database name"));
    let dir = tempfile::tempdir().expect("temp dir");
    let mut child = cronchk()
        .arg("serve")
        .current_dir(dir.path())
        .env("CRONCHK_DATABASE_URL", url.as_str())
        .env("CRONCHK_PUBLIC_URL", "https://c.example.com")
        .env("CRONCHK_LISTEN", "127.0.0.1:0")
        .env("CRONCHK_LOG_FORMAT", "json")
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start cronchk serve");
    let stderr = child.stderr.take().expect("stderr");
    let (lines, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = lines.send(line);
        }
    });
    let next_line = || {
        let line = received
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("a log line before the timeout");
        let value: serde_json::Value = serde_json::from_str(&line)
            .unwrap_or_else(|error| panic!("not JSON ({error}): {line}"));
        assert!(value["timestamp"].is_string(), "{line}");
        assert!(value["level"].is_string(), "{line}");
        assert!(value["message"].is_string(), "{line}");
        value
    };

    let starting = next_line();
    assert_eq!(starting["message"], "starting", "the first line");
    assert_eq!(starting["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(starting["log_format"], "json");
    assert_eq!(starting["log_level"], "info");
    assert_eq!(starting["log_level_source"], "log_level");
    // The database with no user name and no password (the starting line
    // test in tests/logs.rs checks the secrets).
    assert_eq!(
        starting["database"],
        format!(
            "{}:{}{}",
            url.host_str().expect("host"),
            url.port_or_known_default().expect("port"),
            url.path()
        )
    );
    assert!(!starting.to_string().contains("postgres://"));
    let address = loop {
        let line = next_line();
        if line["message"] == "listening" {
            break line["address"].as_str().expect("address").to_string();
        }
    };

    let mut stream = std::net::TcpStream::connect(&address).expect("connect");
    stream
        .write_all(
            b"GET /livez HTTP/1.1\r\nHost: test\r\nX-Request-Id: client-id\r\nConnection: close\r\n\r\n",
        )
        .expect("send request");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    // The client is not a trusted proxy: the engine makes a new id.
    let request_id = response
        .lines()
        .find_map(|line| line.strip_prefix("x-request-id: "))
        .expect("X-Request-Id in the answer")
        .to_string();
    assert_ne!(request_id, "client-id");
    loop {
        let line = next_line();
        if line["message"] == "finished processing request" {
            assert_eq!(line["span"]["name"], "request");
            assert_eq!(line["span"]["route"], "/livez");
            assert_eq!(line["span"]["request_id"], request_id.as_str());
            break;
        }
    }

    let killed = std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("run kill");
    assert!(killed.success());
    let status = child.wait().expect("wait for cronchk");
    assert!(status.success(), "{status:?}");
}

/// With `metrics_listen`, `cronchk serve` serves `GET /metrics` on a second
/// listener, with the token. The main listener has no `/metrics`. The log
/// has the address and never the token. A SIGTERM stops both listeners.
#[cfg(unix)]
#[sqlx::test(migrations = false)]
async fn serve_starts_the_metrics_listener(
    _pool_options: sqlx::postgres::PgPoolOptions,
    connect_options: sqlx::postgres::PgConnectOptions,
) {
    use std::io::{BufRead, BufReader, Read, Write};

    const TOKEN: &str = "cli-metrics-token-0123456789-abcdefgh";
    let mut url = url::Url::parse(
        &std::env::var("DATABASE_URL").expect("DATABASE_URL (run the tests with make test)"),
    )
    .expect("valid DATABASE_URL");
    url.set_path(connect_options.get_database().expect("test database name"));
    let dir = tempfile::tempdir().expect("temp dir");
    let mut child = cronchk()
        .arg("serve")
        .current_dir(dir.path())
        .env("CRONCHK_DATABASE_URL", url.as_str())
        .env("CRONCHK_PUBLIC_URL", "https://c.example.com")
        .env("CRONCHK_LISTEN", "127.0.0.1:0")
        .env("CRONCHK_METRICS_LISTEN", "127.0.0.1:0")
        .env("CRONCHK_METRICS_TOKEN", TOKEN)
        .env("CRONCHK_LOG_FORMAT", "json")
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start cronchk serve");
    let stderr = child.stderr.take().expect("stderr");
    let (lines, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = lines.send(line);
        }
    });
    let next_line = || {
        let line = received
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("a log line before the timeout");
        assert!(!line.contains(TOKEN), "the token is in the log: {line}");
        let value: serde_json::Value = serde_json::from_str(&line)
            .unwrap_or_else(|error| panic!("not JSON ({error}): {line}"));
        value
    };
    let starting = next_line();
    assert_eq!(starting["message"], "starting");
    assert_eq!(starting["metrics_listen"], "127.0.0.1:0");
    assert_eq!(starting["metrics_auth"], "token");
    let (mut address, mut metrics_address) = (None, None);
    while address.is_none() || metrics_address.is_none() {
        let line = next_line();
        let found = line["address"].as_str().map(ToString::to_string);
        match line["message"].as_str() {
            Some("listening") => address = found,
            Some("metrics listening") => metrics_address = found,
            _ => {}
        }
    }
    let (address, metrics_address) = (address.unwrap(), metrics_address.unwrap());

    let get = |address: &str, path: &str, token: Option<&str>| {
        let mut stream = std::net::TcpStream::connect(address).expect("connect");
        let authorization = token
            .map(|token| format!("Authorization: Bearer {token}\r\n"))
            .unwrap_or_default();
        stream
            .write_all(
                format!(
                    "GET {path} HTTP/1.1\r\nHost: test\r\n{authorization}Connection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .expect("send request");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("read response");
        response
    };
    let response = get(&metrics_address, "/metrics", Some(TOKEN));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response
            .contains("content-type: application/openmetrics-text; version=1.0.0; charset=utf-8"),
        "{response}"
    );
    assert!(response.contains("cronchk_build_info{"), "{response}");
    assert!(response.ends_with("# EOF\n"), "{response}");
    let response = get(&metrics_address, "/metrics", None);
    assert!(response.starts_with("HTTP/1.1 401"), "{response}");
    let response = get(&metrics_address, "/livez", Some(TOKEN));
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
    let response = get(&address, "/metrics", Some(TOKEN));
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");

    // An idle keep-alive connection to the metrics listener does not hold
    // up the stop.
    let mut idle = std::net::TcpStream::connect(&metrics_address).expect("connect");
    idle.write_all(
        format!("GET /metrics HTTP/1.1\r\nHost: test\r\nAuthorization: Bearer {TOKEN}\r\n\r\n")
            .as_bytes(),
    )
    .expect("send request");
    let killed = std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("run kill");
    assert!(killed.success());
    let started = std::time::Instant::now();
    let status = child.wait().expect("wait for cronchk");
    assert!(status.success(), "{status:?}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "the stop took {:?}",
        started.elapsed()
    );
    drop(idle);
}

/// A config error comes before the log output starts: it goes to stderr as
/// plain text, also with `log_format = "json"`.
#[test]
fn serve_reports_a_config_error_as_plain_text() {
    let output = cronchk()
        .arg("serve")
        .env(
            "CRONCHK_DATABASE_URL",
            "postgres://cronchk@localhost/cronchk",
        )
        .env("CRONCHK_PUBLIC_URL", "https://c.example.com")
        .env("CRONCHK_LOG_FORMAT", "json")
        .env("CRONCHK_LOG_LEVEL", "info,cronchk=loud")
        .current_dir(tempfile::tempdir().expect("temp dir").path())
        .output()
        .expect("run cronchk");
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    assert!(
        stderr.contains(": the config has 1 error(s):\n"),
        "{stderr}"
    );
    assert!(
        stderr.contains(
            "  - log_level (from CRONCHK_LOG_LEVEL): not a valid filter: error parsing level \
             filter: expected one of \"off\", \"error\", \"warn\", \"info\", \"debug\", \
             \"trace\", or a number 0-5\n"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains('{'), "{stderr}");
}

#[test]
fn check_config_checks_the_provider_settings() {
    let file = write_config(
        "database_url = \"postgres://cronchk@localhost/cronchk\"\n\
         public_url = \"https://cronchk.example.com\"\n\
         [providers.telegram]\n\
         token = \"123:abc\"\n",
    );
    let output = cronchk()
        .args(["check-config", "--config"])
        .arg(file.path())
        .output()
        .expect("run cronchk");
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    assert!(
        stderr.contains("  - providers.telegram.bot_token: is not set\n"),
        "{stderr}"
    );
    assert!(
        stderr.contains("  - providers.telegram.token: unknown setting\n"),
        "{stderr}"
    );
}

#[test]
fn check_config_shows_the_provider_errors_with_the_other_errors() {
    let file = write_config(
        "database_url = \"postgres://cronchk@localhost/cronchk\"\n\
         public_url = \"https://cronchk.example.com\"\n\
         listen = \"not an address\"\n\
         [providers.telegram]\n",
    );
    let output = cronchk()
        .args(["check-config", "--config"])
        .arg(file.path())
        .output()
        .expect("run cronchk");
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    assert!(stderr.contains("  - listen"), "{stderr}");
    assert!(
        stderr.contains("  - providers.telegram.bot_token: is not set\n"),
        "{stderr}"
    );
}

/// The URL of a test database: the credentials of DATABASE_URL and the name
/// `database`.
fn test_database_url(database: &str) -> String {
    let mut url = url::Url::parse(
        &std::env::var("DATABASE_URL").expect("DATABASE_URL (run the tests with make test)"),
    )
    .expect("valid DATABASE_URL");
    url.set_path(database);
    url.to_string()
}

/// `cronchk create-user` with `args` on the database at `url`.
fn create_user_command(url: &str, args: &[&str]) -> Command {
    let mut command = cronchk();
    command
        .arg("create-user")
        .args(args)
        .env("CRONCHK_DATABASE_URL", url)
        .env("CRONCHK_PUBLIC_URL", "https://c.example.com");
    command
}

/// Run a command with `stdin` as its input (`None`: no input), and wait.
fn run_with_stdin(mut command: Command, stdin: Option<&str>) -> std::process::Output {
    use std::io::Write;
    use std::process::Stdio;
    let dir = tempfile::tempdir().expect("temp dir");
    let mut child = command
        .current_dir(dir.path())
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start cronchk");
    if let (Some(text), Some(mut input)) = (stdin, child.stdin.take()) {
        // The command can stop before it reads: ignore a closed pipe.
        let _ = input.write_all(text.as_bytes());
    }
    child.wait_with_output().expect("wait for cronchk")
}

const ANA: &[&str] = &[
    "--email",
    "Ana@Example.com",
    "--name",
    "Ana",
    "--organization",
    "Acme Corp",
    "--password-stdin",
];

async fn count(pool: &sqlx::PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(pool)
        .await
        .expect("count")
}

/// `cronchk create-user` on a new, empty database: it applies the
/// migrations, then makes the user, the organization and the owner
/// membership, with no session.
#[sqlx::test(migrations = false)]
async fn create_user_makes_the_user_the_organization_and_the_owner(
    pool_options: sqlx::postgres::PgPoolOptions,
    connect_options: sqlx::postgres::PgConnectOptions,
) {
    let url = test_database_url(connect_options.get_database().expect("test database name"));
    let mut args = ANA.to_vec();
    args.extend(["--language", "pt-BR"]);
    let output = run_with_stdin(
        create_user_command(&url, &args),
        Some("correct horse battery\n"),
    );
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 output");
    assert_eq!(stdout, "acme-corp\n");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    assert!(
        stderr.contains("ana@example.com owns the new organization \"Acme Corp\""),
        "{stderr}"
    );

    let pool = pool_options
        .connect_with(connect_options)
        .await
        .expect("connect to the test database");
    let row: (String, String, String, String, String) = sqlx::query_as(
        "SELECT u.name, u.language, m.role, o.name, o.language
         FROM users u JOIN memberships m ON m.user_id = u.id
         JOIN organizations o ON o.id = m.organization_id
         WHERE u.email = 'ana@example.com' AND o.slug = 'acme-corp'",
    )
    .fetch_one(&pool)
    .await
    .expect("user, organization and membership");
    assert_eq!(
        row,
        (
            "Ana".to_string(),
            "pt-BR".to_string(),
            "owner".to_string(),
            "Acme Corp".to_string(),
            "pt-BR".to_string()
        )
    );
    assert_eq!(count(&pool, "SELECT count(*) FROM sessions").await, 0);
    let login = cronchk::users::authenticate(&pool, "ana@example.com", "correct horse battery")
        .await
        .expect("query");
    assert!(login.is_some(), "the password from stdin works");
}

/// A second run with the same email fails with a clear error. Another
/// email works when the install has users, also with open sign-up.
#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn create_user_refuses_an_email_in_use(pool: sqlx::PgPool) {
    let url = test_database_url(
        pool.connect_options()
            .get_database()
            .expect("test database name"),
    );
    let first = run_with_stdin(
        create_user_command(&url, ANA),
        Some("correct horse battery\n"),
    );
    assert!(first.status.success(), "{first:?}");
    let mut args = ANA.to_vec();
    args[1] = "ANA@example.com";
    let again = run_with_stdin(
        create_user_command(&url, &args),
        Some("correct horse battery\n"),
    );
    assert_eq!(again.status.code(), Some(1));
    let stderr = String::from_utf8(again.stderr).expect("UTF-8 output");
    assert!(
        stderr.contains("a user with the email address ana@example.com exists"),
        "{stderr}"
    );
    assert!(again.stdout.is_empty());
    assert_eq!(count(&pool, "SELECT count(*) FROM users").await, 1);
    assert_eq!(count(&pool, "SELECT count(*) FROM organizations").await, 1);

    // A line end with a carriage return is not part of the password.
    args[1] = "bia@example.com";
    let mut command = create_user_command(&url, &args);
    command.env("CRONCHK_SIGNUP", "open");
    let other = run_with_stdin(command, Some("another password\r\n"));
    assert!(other.status.success(), "{other:?}");
    assert_eq!(
        String::from_utf8(other.stdout).expect("UTF-8 output"),
        "acme-corp-2\n"
    );
    let login = cronchk::users::authenticate(&pool, "bia@example.com", "another password")
        .await
        .expect("query");
    assert!(login.is_some());
}

/// A short or a too long password fails, and nothing is written.
#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn create_user_refuses_a_short_password(pool: sqlx::PgPool) {
    let url = test_database_url(
        pool.connect_options()
            .get_database()
            .expect("test database name"),
    );
    let long = format!("{}\n", "x".repeat(2000));
    for password in ["short\n", "", long.as_str()] {
        let output = run_with_stdin(create_user_command(&url, ANA), Some(password));
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
        assert!(
            stderr.contains("the password is too short or too long: give 10 characters or more"),
            "{stderr}"
        );
    }
    assert_eq!(count(&pool, "SELECT count(*) FROM users").await, 0);
}

/// With no `--password-stdin`, the command needs a terminal.
#[test]
fn create_user_needs_password_stdin_with_no_terminal() {
    let args = &ANA[..ANA.len() - 1];
    let output = run_with_stdin(create_user_command("postgres://x/y", args), None);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    assert!(
        stderr
            .contains("stdin is not a terminal: give the password on stdin with --password-stdin"),
        "{stderr}"
    );
}

/// The command checks the fields before it reads the password, and before
/// it connects to the database.
#[test]
fn create_user_checks_the_fields_first() {
    for (option, value, error) in [
        (
            "--email",
            "not an email",
            "--email: the email address is not valid",
        ),
        ("--language", "fr", "--language: use one of en-US, pt-BR"),
        ("--name", " ", "--name: give 1 to 80 characters"),
        (
            "--organization",
            "",
            "--organization: give 1 to 80 characters",
        ),
    ] {
        // Replace the value of the option, or add the option.
        let mut args = ANA.to_vec();
        match args.iter().position(|arg| *arg == option) {
            Some(index) => args[index + 1] = value,
            None => args.extend([option, value]),
        }
        let output = run_with_stdin(create_user_command("postgres://x/y", &args), None);
        assert_eq!(output.status.code(), Some(1), "{option}");
        let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
        assert!(stderr.contains(error), "{option}: {stderr}");
    }
}

/// Run `cronchk healthcheck` with `args` in an empty directory, out of the
/// async runtime of the test.
async fn healthcheck(args: Vec<String>) -> std::process::Output {
    tokio::task::spawn_blocking(move || {
        let dir = tempfile::tempdir().expect("temp dir");
        cronchk()
            .arg("healthcheck")
            .args(args)
            .current_dir(dir.path())
            .output()
            .expect("run cronchk healthcheck")
    })
    .await
    .expect("join")
}

/// A free TCP port on the local machine: nothing listens on it.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.local_addr().expect("address").port()
}

#[tokio::test]
async fn healthcheck_exits_0_when_the_listen_address_is_ready() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/readyz"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok\n"))
        .expect(1)
        .mount(&server)
        .await;
    // The server listens on 127.0.0.1. The default URL changes 0.0.0.0 to
    // 127.0.0.1.
    let file = write_config(&format!(
        "database_url = \"postgres://x/y\"\npublic_url = \"https://c.example.com\"\n\
         listen = \"0.0.0.0:{}\"\n",
        server.address().port()
    ));
    let output = healthcheck(vec![
        "--config".to_string(),
        file.path().display().to_string(),
    ])
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[tokio::test]
async fn healthcheck_exits_1_when_the_server_is_not_ready() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/readyz"))
        .respond_with(ResponseTemplate::new(503).set_body_string("not ready: database\n"))
        .expect(1)
        .mount(&server)
        .await;
    let url = format!("{}/readyz", server.uri());
    // With --url, the command does not read the config: the environment
    // gives no database_url, and no cronchk.toml exists.
    let output = healthcheck(vec!["--url".to_string(), url.clone()]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    assert_eq!(
        stderr,
        format!("not healthy: {url} answered HTTP 503: not ready: database\n")
    );
}

#[tokio::test]
async fn healthcheck_exits_1_when_no_server_answers() {
    let url = format!("http://127.0.0.1:{}/readyz", closed_port());
    let output = healthcheck(vec!["--url".to_string(), url.clone()]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    assert!(
        stderr.starts_with(&format!("not healthy: no answer from {url}: ")),
        "{stderr}"
    );
}

#[tokio::test]
async fn healthcheck_exits_1_when_the_server_does_not_answer_in_time() {
    // The listener accepts connections (the system does it), but nothing
    // reads the requests.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/readyz", listener.local_addr().expect("address"));
    let started = std::time::Instant::now();
    let output = healthcheck(vec!["--url".to_string(), url.clone()]).await;
    let elapsed = started.elapsed();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    assert_eq!(
        stderr,
        format!("not healthy: no answer from {url} in 3 s\n")
    );
    assert!(elapsed < std::time::Duration::from_secs(10), "{elapsed:?}");
    drop(listener);
}

#[tokio::test]
async fn healthcheck_exits_1_for_a_url_with_no_scheme() {
    let output = healthcheck(vec!["--url".to_string(), "127.0.0.1:1/readyz".to_string()]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    assert!(
        stderr.starts_with("not healthy: 127.0.0.1:1/readyz is not a valid URL: "),
        "{stderr}"
    );
}

#[tokio::test]
async fn healthcheck_reports_config_errors_with_no_url() {
    let output = healthcheck(Vec::new()).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    assert!(
        stderr.contains("  - database_url: missing value\n"),
        "{stderr}"
    );
}

#[tokio::test]
async fn healthcheck_does_not_use_a_proxy() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/readyz"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok\n"))
        .expect(1)
        .mount(&server)
        .await;
    // A proxy that does not answer. The check goes to the server directly.
    let proxy = format!("http://127.0.0.1:{}", closed_port());
    let url = format!("{}/readyz", server.uri());
    let output = tokio::task::spawn_blocking(move || {
        cronchk()
            .args(["healthcheck", "--url", &url])
            .env("HTTP_PROXY", &proxy)
            .env("http_proxy", &proxy)
            .env("ALL_PROXY", &proxy)
            .output()
            .expect("run cronchk healthcheck")
    })
    .await
    .expect("join");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

/// Run `cronchk status` on the database at `url`, in an empty directory.
fn run_status(url: &str) -> std::process::Output {
    let dir = tempfile::tempdir().expect("temp dir");
    cronchk()
        .arg("status")
        .env("CRONCHK_DATABASE_URL", url)
        .env("CRONCHK_PUBLIC_URL", "https://c.example.com")
        .current_dir(dir.path())
        .output()
        .expect("run cronchk status")
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn status_prints_a_line_for_each_golden_signal(
    _pool_options: sqlx::postgres::PgPoolOptions,
    connect_options: sqlx::postgres::PgConnectOptions,
) {
    let url = test_database_url(connect_options.get_database().expect("test database name"));
    let output = tokio::task::spawn_blocking(move || run_status(&url))
        .await
        .expect("join");
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 output");
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(lines[0].starts_with(&format!(
        "cronchk {}: install status at ",
        env!("CARGO_PKG_VERSION")
    )));
    let signals: Vec<&str> = lines
        .iter()
        .filter_map(|line| {
            ["latency", "traffic", "errors", "saturation"]
                .into_iter()
                .find(|signal| line.split_whitespace().any(|word| word == *signal))
        })
        .collect();
    // Four signals for the checker, then four for the dispatcher.
    assert_eq!(
        signals,
        [
            "latency",
            "traffic",
            "errors",
            "saturation",
            "latency",
            "traffic",
            "errors",
            "saturation"
        ],
        "{stdout}"
    );
    assert!(
        stdout.contains("saturation  due runs: 0 (deadline), 0 (repeat)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("saturation  pending deliveries: 0"),
        "{stdout}"
    );
}

#[tokio::test]
async fn status_exits_1_when_the_database_does_not_answer() {
    let url = format!(
        "postgres://cronchk:secret-password@127.0.0.1:{}/none",
        closed_port()
    );
    let output = tokio::task::spawn_blocking(move || run_status(&url))
        .await
        .expect("join");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    // The pool tries again until its time limit.
    assert_eq!(stderr, "the database does not answer in 5 s\n");
    assert!(!stderr.contains("secret-password"), "{stderr}");
    assert!(output.stdout.is_empty());
}

#[sqlx::test(migrations = false)]
async fn status_tells_to_migrate_when_the_tables_are_missing(
    _pool_options: sqlx::postgres::PgPoolOptions,
    connect_options: sqlx::postgres::PgConnectOptions,
) {
    let url = test_database_url(connect_options.get_database().expect("test database name"));
    let output = tokio::task::spawn_blocking(move || run_status(&url))
        .await
        .expect("join");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    assert!(
        stderr.starts_with("the database has no tables of this version: "),
        "{stderr}"
    );
    assert!(stderr.contains("(cronchk migrate)"), "{stderr}");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn status_reports_a_wrong_password_as_a_connection_error(
    _pool_options: sqlx::postgres::PgPoolOptions,
    connect_options: sqlx::postgres::PgConnectOptions,
) {
    let mut url = url::Url::parse(&test_database_url(
        connect_options.get_database().expect("test database name"),
    ))
    .expect("url");
    url.set_password(Some("wrong-password")).expect("password");
    let url = url.to_string();
    let output = tokio::task::spawn_blocking(move || run_status(&url))
        .await
        .expect("join");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 output");
    assert!(
        stderr.starts_with("cannot connect to the database: ")
            || stderr.starts_with("the database does not answer in 5 s"),
        "{stderr}"
    );
    assert!(!stderr.contains("wrong-password"), "{stderr}");
}

/// Run an operator command against the test database, with `stdin`, from an
/// empty folder (no config file). Give the exit success and stderr.
fn operator_command(database_url: &str, args: &[&str], stdin: &str) -> (bool, String) {
    use std::io::Write;
    let dir = tempfile::tempdir().expect("temp dir");
    let mut child = cronchk()
        .args(args)
        .current_dir(dir.path())
        .env("CRONCHK_DATABASE_URL", database_url)
        .env("CRONCHK_PUBLIC_URL", "https://c.example.com")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run cronchk");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait for cronchk");
    (
        output.status.success(),
        String::from_utf8(output.stderr).expect("UTF-8 stderr"),
    )
}

/// The URL of the test database and a pool to it.
async fn test_database(
    pool_options: sqlx::postgres::PgPoolOptions,
    connect_options: sqlx::postgres::PgConnectOptions,
) -> (String, sqlx::PgPool) {
    let mut url = url::Url::parse(
        &std::env::var("DATABASE_URL").expect("DATABASE_URL (run the tests with make test)"),
    )
    .expect("valid DATABASE_URL");
    url.set_path(connect_options.get_database().expect("test database name"));
    let pool = pool_options
        .connect_with(connect_options)
        .await
        .expect("connect");
    (url.to_string(), pool)
}

async fn make_user(pool: &sqlx::PgPool, email: &str, organization: &str) -> String {
    cronchk::users::create_user(
        pool,
        &cronchk::users::SignupInput {
            name: "Ana".into(),
            email: email.into(),
            password: "correct horse battery".into(),
            language: "en-US".into(),
            organization: organization.into(),
        },
    )
    .await
    .expect("create user")
    .slug
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn reset_password_sets_a_new_password(
    pool_options: sqlx::postgres::PgPoolOptions,
    connect_options: sqlx::postgres::PgConnectOptions,
) {
    let (url, pool) = test_database(pool_options, connect_options).await;
    make_user(&pool, "ana@example.com", "Acme").await;
    let (ok, stderr) = operator_command(
        &url,
        &[
            "reset-password",
            "--email",
            "Ana@Example.com",
            "--password-stdin",
        ],
        "a new long password\n",
    );
    assert!(ok, "{stderr}");
    assert!(
        stderr.contains("The user ana@example.com has a new password"),
        "{stderr}"
    );
    assert!(!stderr.contains("a new long password"), "{stderr}");
    assert!(
        cronchk::users::authenticate(&pool, "ana@example.com", "a new long password")
            .await
            .expect("authenticate")
            .is_some()
    );
    let (ok, stderr) = operator_command(
        &url,
        &[
            "reset-password",
            "--email",
            "nobody@example.com",
            "--password-stdin",
        ],
        "a new long password\n",
    );
    assert!(!ok);
    assert!(
        stderr.contains("no user has the email address nobody@example.com"),
        "{stderr}"
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn delete_organization_asks_for_the_slug(
    pool_options: sqlx::postgres::PgPoolOptions,
    connect_options: sqlx::postgres::PgConnectOptions,
) {
    let (url, pool) = test_database(pool_options, connect_options).await;
    let slug = make_user(&pool, "ana@example.com", "Acme").await;
    let organizations = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM organizations")
            .fetch_one(&pool)
            .await
            .expect("count")
    };
    let (ok, stderr) = operator_command(&url, &["delete-organization", "--slug", &slug], "other\n");
    assert!(!ok);
    assert!(stderr.contains("has 0 jobs and 1 members"), "{stderr}");
    assert!(
        stderr.starts_with("At this time, the organization"),
        "{stderr}"
    );
    assert!(stderr.contains("nothing is deleted"), "{stderr}");
    assert_eq!(organizations().await, 1);
    // The slug can come with capital letters, in the option and the prompt.
    let (ok, stderr) = operator_command(
        &url,
        &["delete-organization", "--slug", &slug.to_uppercase()],
        &format!("{}\n", slug.to_uppercase()),
    );
    assert!(ok, "{stderr}");
    assert!(stderr.contains("is deleted"), "{stderr}");
    assert_eq!(organizations().await, 0);
    let (ok, stderr) =
        operator_command(&url, &["delete-organization", "--slug", &slug, "--yes"], "");
    assert!(!ok);
    assert!(
        stderr.contains(&format!("no organization has the slug {slug}")),
        "{stderr}"
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn delete_user_asks_for_the_email_and_keeps_the_owners(
    pool_options: sqlx::postgres::PgPoolOptions,
    connect_options: sqlx::postgres::PgConnectOptions,
) {
    let (url, pool) = test_database(pool_options, connect_options).await;
    let slug = make_user(&pool, "ana@example.com", "Acme").await;
    let (ok, stderr) = operator_command(
        &url,
        &["delete-user", "--email", "ana@example.com"],
        "ana@example.com\n",
    );
    assert!(!ok);
    assert!(
        stderr.contains(&format!("the user is the last owner of: {slug}")),
        "{stderr}"
    );
    let (ok, stderr) =
        operator_command(&url, &["delete-organization", "--slug", &slug, "--yes"], "");
    assert!(ok, "{stderr}");
    let (ok, stderr) = operator_command(
        &url,
        &["delete-user", "--email", "ANA@example.com"],
        // The typed address can have other capital letters.
        "Ana@Example.COM\n",
    );
    assert!(ok, "{stderr}");
    assert!(
        stderr.contains("The user ana@example.com is deleted."),
        "{stderr}"
    );
    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&pool)
        .await
        .expect("count users");
    assert_eq!(users, 0);
}
