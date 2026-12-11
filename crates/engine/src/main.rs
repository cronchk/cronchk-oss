//! The `cronchk` command.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use cronchk::config::Config;
use cronchk::users::{self, InputError, SignupError, SignupInput};
use sqlx::postgres::PgConnectOptions;

/// Heartbeat monitor for scheduled jobs.
#[derive(Debug, Parser)]
#[command(name = "cronchk", version = cronchk::VERSION, about, arg_required_else_help = true)]
struct Cli {
    /// The path of the config file. Default: cronchk.toml in the current
    /// directory, if it exists.
    #[arg(long, global = true, env = "CRONCHK_CONFIG")]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Read the config file and show each error.
    CheckConfig,
    /// Apply the database migrations that are not applied yet.
    Migrate,
    /// Apply the migrations, then serve the ping API until SIGTERM or SIGINT.
    Serve,
    /// Send GET /readyz to the local server. Exit 0 for HTTP 200, else 1.
    Healthcheck {
        /// The URL to check. Default: /readyz at the `listen` address of the
        /// config (127.0.0.1 for 0.0.0.0, [::1] for [::]).
        #[arg(long)]
        url: Option<String>,
    },
    /// Print the queues and the lags of the install (the install stats):
    /// one line for each Golden Signal of the checker and the dispatcher.
    /// Exit 1 when the database does not answer.
    Status,
    /// Create a user, a new organization and the owner membership. Use it to
    /// make the first user of an install. It applies the migrations first.
    CreateUser(CreateUserArgs),
    /// Set a new password for a user (the password rules of the sign-up),
    /// and close all the sessions of the user.
    ResetPassword(ResetPasswordArgs),
    /// Delete an organization and all its data: jobs, runs, alerts,
    /// deliveries, channels, API keys, members and invitations. For a
    /// deletion on request. The command asks you to type the slug again.
    DeleteOrganization(DeleteOrganizationArgs),
    /// Delete a user, with its sessions and memberships. It refuses the last
    /// owner of an organization. For a deletion on request. The command asks
    /// you to type the email address again.
    DeleteUser(DeleteUserArgs),
}

#[derive(Debug, Args)]
struct ResetPasswordArgs {
    /// The email address of the user.
    #[arg(long)]
    email: String,
    /// Read the new password from the first line of stdin. Without this
    /// option, the command asks for it two times on the terminal.
    #[arg(long)]
    password_stdin: bool,
}

#[derive(Debug, Args)]
struct DeleteOrganizationArgs {
    /// The slug of the organization, as in its URL (/o/<slug>).
    #[arg(long)]
    slug: String,
    /// Do not ask: delete at once.
    #[arg(long)]
    yes: bool,
}

#[derive(Debug, Args)]
struct DeleteUserArgs {
    /// The email address of the user.
    #[arg(long)]
    email: String,
    /// Do not ask: delete at once.
    #[arg(long)]
    yes: bool,
}

#[derive(Debug, Args)]
struct CreateUserArgs {
    /// The email address of the user. The user logs in with it.
    #[arg(long)]
    email: String,
    /// The name of the user.
    #[arg(long)]
    name: String,
    /// The name of the new organization. Its slug comes from this name.
    #[arg(long)]
    organization: String,
    /// The language of the user and of the organization: en-US or pt-BR.
    #[arg(long, default_value = "en-US")]
    language: String,
    /// Read the password from the first line of stdin. Without this option,
    /// the command asks for the password two times on the terminal.
    #[arg(long)]
    password_stdin: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    // Before any TLS connection, also the database connection of `migrate`.
    cronchk::server::install_crypto_provider();
    // Each command starts the log output after its config loads (`start_logs`).
    match cli.command {
        Command::CheckConfig => check_config(cli.config.as_deref()),
        Command::Migrate => migrate(cli.config.as_deref()),
        Command::Serve => serve(cli.config.as_deref()),
        Command::Healthcheck { url } => healthcheck(cli.config.as_deref(), url),
        Command::Status => status(cli.config.as_deref()),
        Command::CreateUser(args) => create_user(cli.config.as_deref(), args),
        Command::ResetPassword(args) => reset_password(cli.config.as_deref(), args),
        Command::DeleteOrganization(args) => delete_organization(cli.config.as_deref(), args),
        Command::DeleteUser(args) => delete_user(cli.config.as_deref(), args),
    }
}

/// Start the log output on stderr with `log_format` and `log_level` of the
/// config (`RUST_LOG` wins over `log_level`). Before this point, an error
/// goes to stderr as plain text.
fn start_logs(config: &Config) -> cronchk::logs::Filter {
    cronchk::logs::init(config.log_format, &config.log_level)
}

fn serve(path: Option<&std::path::Path>) -> ExitCode {
    let label = Config::source_label(path);
    let (config, catalog) = match Config::load(path)
        .and_then(|config| config.catalog().map(|catalog| (config, catalog)))
    {
        Ok(loaded) => loaded,
        Err(error) => return config_failure(&label, &error),
    };
    let filter = start_logs(&config);
    cronchk::logs::log_starting(&config, &filter);
    // From here, `serve` reports errors in the log (also in the JSON
    // format). The other commands print their result as plain text for the
    // operator.
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(error = %error, "cannot start the async runtime");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(cronchk::server::serve(config, catalog)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(error = %error, "the server stopped with an error");
            ExitCode::FAILURE
        }
    }
}

/// Print the config errors and return the failure exit code.
fn config_failure(label: &str, error: &cronchk::config::ConfigError) -> ExitCode {
    eprintln!("{label}: the config has {} error(s):", error.errors.len());
    for message in &error.errors {
        eprintln!("  - {message}");
    }
    ExitCode::FAILURE
}

fn migrate(path: Option<&std::path::Path>) -> ExitCode {
    let label = Config::source_label(path);
    // The full check, with the provider settings, as for `serve`.
    let config = match Config::load(path).and_then(|config| config.catalog().map(|_| config)) {
        Ok(config) => config,
        Err(error) => return config_failure(&label, &error),
    };
    start_logs(&config);
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("cannot start the async runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    // The config check has made sure that sqlx accepts the URL.
    let options = match config.database_url.parse::<PgConnectOptions>() {
        Ok(options) => options,
        Err(error) => {
            eprintln!("cannot read database_url: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(cronchk::db::migrate(&options)) {
        Ok(()) => {
            println!("The database migrations are applied.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn check_config(path: Option<&std::path::Path>) -> ExitCode {
    let label = Config::source_label(path);
    // The provider settings are part of the check.
    match Config::load(path).and_then(|config| config.catalog()) {
        Ok(_) => {
            println!("{label}: the config is valid.");
            ExitCode::SUCCESS
        }
        Err(error) => config_failure(&label, &error),
    }
}

fn healthcheck(path: Option<&std::path::Path>, url: Option<String>) -> ExitCode {
    // With no URL, the config gives the `listen` address.
    let url = match url {
        Some(url) => url,
        None => match Config::load(path) {
            Ok(config) => {
                start_logs(&config);
                cronchk::health::default_url(config.listen)
            }
            Err(error) => return config_failure(&Config::source_label(path), &error),
        },
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("cannot start the async runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(cronchk::health::check(&url)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("not healthy: {message}");
            ExitCode::FAILURE
        }
    }
}

fn status(path: Option<&std::path::Path>) -> ExitCode {
    let config = match Config::load(path) {
        Ok(config) => config,
        Err(error) => return config_failure(&Config::source_label(path), &error),
    };
    let options = match config.database_url.parse::<PgConnectOptions>() {
        Ok(options) => options,
        Err(error) => {
            eprintln!("cannot read database_url: {error}");
            return ExitCode::FAILURE;
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("cannot start the async runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(async {
        // One connection, with a short wait: the command reports a database
        // that does not answer, and does not wait for it.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(cronchk::stats::READ_TIMEOUT)
            .connect_lazy_with(options);
        // Stop at the first error: a database that does not answer fails
        // in one `READ_TIMEOUT`.
        let result = cronchk::stats::read_status(&pool).await;
        pool.close().await;
        result
    });
    match result {
        Ok((stats, last_hour)) => {
            print!("{}", cronchk::stats::render(&stats, &last_hour));
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{}", status_error(&error));
            ExitCode::FAILURE
        }
    }
}

/// The message of `cronchk status` for a failed read: the cause that the
/// operator must fix.
fn status_error(error: &sqlx::Error) -> String {
    match error {
        // 42P01 undefined_table, 42703 undefined_column: the migrations of
        // this version are not applied yet.
        sqlx::Error::Database(db) if matches!(db.code().as_deref(), Some("42P01" | "42703")) => {
            format!(
                "the database has no tables of this version: {db}. Apply the migrations \
                 (cronchk migrate)"
            )
        }
        // Class 28 (a wrong user or password) and 3D000 (no such database):
        // the connection failed.
        sqlx::Error::Database(db)
            if db
                .code()
                .is_some_and(|code| code.starts_with("28") || code == "3D000") =>
        {
            format!("cannot connect to the database: {db}")
        }
        // 57014 query_canceled: the statement time limit of 2 s.
        sqlx::Error::Database(db) if db.code().as_deref() == Some("57014") => {
            format!("the stats query took more than 2 s: {db}")
        }
        sqlx::Error::Database(db) => format!("the database refused the stats query: {db}"),
        sqlx::Error::PoolTimedOut => format!(
            "the database does not answer in {} s",
            cronchk::stats::READ_TIMEOUT.as_secs()
        ),
        other => format!("cannot connect to the database: {other}"),
    }
}

fn create_user(path: Option<&std::path::Path>, args: CreateUserArgs) -> ExitCode {
    let label = Config::source_label(path);
    // The command uses only `database_url` and `public_url`, but it reads the
    // full config, as `migrate` does: a config error (also in the provider
    // settings) stops it.
    let config = match Config::load(path) {
        Ok(config) => config,
        Err(error) => return config_failure(&label, &error),
    };
    start_logs(&config);
    let mut input = SignupInput {
        name: args.name,
        email: args.email,
        password: String::new(),
        language: args.language,
        organization: args.organization,
    };
    // Check the other fields before the password prompt, so that the
    // operator does not type the password for a command that fails.
    let fields = match users::check_account(&input) {
        Ok(fields) => fields,
        Err(error) => {
            eprintln!("{}", input_error_message(error));
            return ExitCode::FAILURE;
        }
    };
    input.password = match read_password(args.password_stdin) {
        Ok(password) => password,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };
    let options = match config.database_url.parse::<PgConnectOptions>() {
        Ok(options) => options,
        Err(error) => {
            eprintln!("cannot read database_url: {error}");
            return ExitCode::FAILURE;
        }
    };
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("cannot start the async runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(async {
        // The users table must exist: apply the migrations, as `serve` does.
        cronchk::db::migrate(&options)
            .await
            .map_err(|error| error.to_string())?;
        let pool = cronchk::db::connect(&config.database_url)
            .await
            .map_err(|error| format!("cannot connect to the database: {error}"))?;
        let created = users::create_user(&pool, &input).await;
        pool.close().await;
        created.map_err(|error| match error {
            SignupError::Input(error) => input_error_message(error),
            SignupError::EmailTaken => {
                format!("a user with the email address {} exists", fields.email)
            }
            other => format!("cannot create the user: {other}"),
        })
    });
    match result {
        Ok(created) => {
            // A text for the operator on stderr; the slug alone on stdout,
            // for scripts.
            eprintln!(
                "The user {} owns the new organization \"{}\": {}/o/{}",
                created.user.email,
                fields.organization,
                config.public_url.trim_end_matches('/'),
                created.slug
            );
            println!("{}", created.slug);
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

/// The text of an input error, with the option that gives the value.
fn input_error_message(error: InputError) -> String {
    match error {
        InputError::Name => format!(
            "--name: give 1 to {} characters, with no control characters",
            users::MAX_NAME_CHARS
        ),
        InputError::Email => "--email: the email address is not valid".to_string(),
        InputError::Password => format!(
            "the password is too short or too long: give {} characters or more, and {} bytes or fewer",
            users::MIN_PASSWORD_CHARS,
            users::MAX_PASSWORD_BYTES
        ),
        InputError::Language => format!(
            "--language: use one of {}",
            cronchk::i18n::LANGUAGES.join(", ")
        ),
        InputError::OrganizationName => format!(
            "--organization: give 1 to {} characters, with no control characters",
            users::MAX_NAME_CHARS
        ),
    }
}

/// Read the password and check its length. With `from_stdin`, read the first
/// line of stdin. If not, ask for it two times on the terminal, with no echo.
fn read_password(from_stdin: bool) -> Result<String, String> {
    use std::io::{BufRead, IsTerminal, Read};

    let password = if from_stdin {
        // Read at most one byte more than the longest password, and the line
        // end. A longer line then fails the length check.
        let limit = u64::try_from(users::MAX_PASSWORD_BYTES + 3).unwrap_or(u64::MAX);
        let mut line = Vec::new();
        std::io::stdin()
            .lock()
            .take(limit)
            .read_until(b'\n', &mut line)
            .map_err(|error| format!("cannot read the password from stdin: {error}"))?;
        if line.ends_with(b"\n") {
            line.pop();
            if line.ends_with(b"\r") {
                line.pop();
            }
        }
        // Check the length before the text: the limit can cut a character.
        if line.len() > users::MAX_PASSWORD_BYTES {
            return Err(input_error_message(InputError::Password));
        }
        String::from_utf8(line).map_err(|_| "the password is not valid UTF-8".to_string())?
    } else {
        // rpassword reads the controlling terminal. Ask for the option when
        // stdin is not a terminal, so that a script does not wait for input.
        if !std::io::stdin().is_terminal() {
            return Err(
                "stdin is not a terminal: give the password on stdin with --password-stdin"
                    .to_string(),
            );
        }
        let prompt_error = |error: std::io::Error| format!("cannot read the password: {error}");
        let first = rpassword::prompt_password("Password: ").map_err(prompt_error)?;
        users::check_password(&first).map_err(input_error_message)?;
        let second = rpassword::prompt_password("Password again: ").map_err(prompt_error)?;
        if first != second {
            return Err("the two passwords are not the same".to_string());
        }
        first
    };
    users::check_password(&password).map_err(input_error_message)?;
    Ok(password)
}

/// Load the full config (a config error stops the command, as for
/// `migrate`) and start the log output, for an operator command.
fn operator_config(path: Option<&std::path::Path>) -> Result<Config, ExitCode> {
    match Config::load(path) {
        Ok(config) => {
            start_logs(&config);
            Ok(config)
        }
        Err(error) => Err(config_failure(&Config::source_label(path), &error)),
    }
}

/// Run `work` with a pool of the database of the config. The command does
/// not apply the migrations: it changes the data of a running install.
fn with_pool<T, F, Fut>(config: &Config, work: F) -> Result<T, String>
where
    F: FnOnce(sqlx::PgPool) -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let runtime = tokio::runtime::Runtime::new()
        .map_err(|error| format!("cannot start the async runtime: {error}"))?;
    runtime.block_on(async {
        let pool = cronchk::db::connect(&config.database_url)
            .await
            .map_err(|error| format!("cannot connect to the database: {error}"))?;
        let result = work(pool.clone()).await;
        pool.close().await;
        result
    })
}

/// The message of an operator command for a database error.
fn database_error(error: &sqlx::Error) -> String {
    match error {
        // 42P01 undefined_table, 42703 undefined_column.
        sqlx::Error::Database(db) if matches!(db.code().as_deref(), Some("42P01" | "42703")) => {
            format!(
                "the database has no tables of this version: {db}. Apply the migrations \
                 (cronchk migrate)"
            )
        }
        other => format!("database error: {other}"),
    }
}

/// Ask the operator to type `expected` (a slug or an email address, both in
/// lowercase) again: a prompt on stderr, a line of stdin. True when the line
/// is the same, with any capital letters.
fn confirm(prompt: &str, expected: &str) -> bool {
    use std::io::{BufRead, Write};
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).is_ok()
        && line.trim().to_lowercase() == expected.to_lowercase()
}

/// The exit of an operator command: the message on stderr, and the code.
fn finish(result: Result<String, String>) -> ExitCode {
    match result {
        Ok(message) => {
            eprintln!("{message}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn reset_password(path: Option<&std::path::Path>, args: ResetPasswordArgs) -> ExitCode {
    let config = match operator_config(path) {
        Ok(config) => config,
        Err(code) => return code,
    };
    // Check the address before the password prompt.
    if let Err(error) = users::check_email(&args.email) {
        eprintln!("{}", input_error_message(error));
        return ExitCode::FAILURE;
    }
    let password = match read_password(args.password_stdin) {
        Ok(password) => password,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };
    let email = args.email;
    finish(with_pool(&config, |pool| async move {
        match users::reset_password(&pool, &email, &password).await {
            Ok(_) => Ok(format!(
                "The user {} has a new password. Each session of the user is closed.",
                email.trim().to_lowercase()
            )),
            Err(users::ResetError::Input(error)) => Err(input_error_message(error)),
            Err(users::ResetError::NoUser) => Err(format!(
                "no user has the email address {}",
                email.trim().to_lowercase()
            )),
            Err(users::ResetError::Database(error)) => Err(database_error(&error)),
            Err(users::ResetError::Hash(error)) => {
                Err(format!("the password hash failed: {error}"))
            }
        }
    }))
}

fn delete_organization(path: Option<&std::path::Path>, args: DeleteOrganizationArgs) -> ExitCode {
    let config = match operator_config(path) {
        Ok(config) => config,
        Err(code) => return code,
    };
    let DeleteOrganizationArgs { slug, yes } = args;
    // A slug is in lowercase.
    let slug = slug.trim().to_lowercase();
    finish(with_pool(&config, |pool| async move {
        let summary = cronchk::orgs::find_by_slug(&pool, &slug)
            .await
            .map_err(|error| database_error(&error))?
            .ok_or_else(|| format!("no organization has the slug {slug}"))?;
        if !yes {
            eprintln!(
                "At this time, the organization \"{}\" ({slug}) has {} jobs and {} members. The command deletes it \
                 with all its data: jobs, runs, alerts, deliveries, channels, API keys, members \
                 and invitations.",
                summary.name, summary.jobs, summary.members
            );
            if !confirm("Type the slug again to delete it: ", &slug) {
                return Err("the slug is not the same: nothing is deleted".to_string());
            }
        }
        match cronchk::orgs::delete_organization(&pool, summary.id).await {
            Ok(true) => Ok(format!(
                "The organization \"{}\" ({slug}) is deleted.",
                summary.name
            )),
            Ok(false) => Err(format!("the organization {slug} does not exist any more")),
            Err(error) => Err(database_error(&error)),
        }
    }))
}

fn delete_user(path: Option<&std::path::Path>, args: DeleteUserArgs) -> ExitCode {
    let config = match operator_config(path) {
        Ok(config) => config,
        Err(code) => return code,
    };
    let DeleteUserArgs { email, yes } = args;
    let email = email.trim().to_lowercase();
    finish(with_pool(&config, |pool| async move {
        let summary = cronchk::members::find_user(&pool, &email)
            .await
            .map_err(|error| database_error(&error))?
            .ok_or_else(|| format!("no user has the email address {email}"))?;
        if !yes {
            let organizations = if summary.organizations.is_empty() {
                "no organization".to_string()
            } else {
                summary
                    .organizations
                    .iter()
                    .map(|(slug, role)| format!("{slug} ({role})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            eprintln!(
                "The user {email} is a member of: {organizations}. The command deletes the user, \
                 its sessions and its memberships."
            );
            if !confirm("Type the email address again to delete the user: ", &email) {
                return Err("the email address is not the same: nothing is deleted".to_string());
            }
        }
        match cronchk::members::delete_user(&pool, summary.id).await {
            Ok(()) => Ok(format!("The user {email} is deleted.")),
            Err(cronchk::members::DeleteUserError::LastOwner(slugs)) => Err(format!(
                "the user is the last owner of: {}. Delete each of these organizations first \
                 (cronchk delete-organization), or make another member an owner",
                slugs.join(", ")
            )),
            Err(cronchk::members::DeleteUserError::NoUser) => {
                Err(format!("the user {email} does not exist any more"))
            }
            Err(cronchk::members::DeleteUserError::Changed) => {
                Err("the organizations of the user changed: run the command again".to_string())
            }
            Err(cronchk::members::DeleteUserError::Database(error)) => Err(database_error(&error)),
        }
    }))
}
