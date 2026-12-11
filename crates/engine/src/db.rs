//! The database connection pool and the migrations.

use std::time::Duration;

use sqlx::Connection;
use sqlx::migrate::{MigrateError, Migrator};
use sqlx::postgres::{PgConnectOptions, PgConnection, PgPool, PgPoolOptions};

/// The migrations in `crates/engine/migrations`, inside the binary.
///
/// The migrator holds a Postgres advisory lock while it runs, so two engine
/// instances that start at the same time do not apply a migration two times.
pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// The maximum number of connections in the pool.
const MAX_CONNECTIONS: u32 = 20;

/// The time to wait for a free connection.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);

/// Connect to the database.
pub async fn connect(url: &str) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(MAX_CONNECTIONS)
        .acquire_timeout(ACQUIRE_TIMEOUT)
        .connect(url)
        .await
}

/// An error of [`migrate`].
#[derive(Debug, thiserror::Error)]
pub enum MigrationError {
    /// The migration connection did not open.
    #[error("cannot connect to the database: {0}")]
    Connect(#[source] sqlx::Error),
    /// A migration did not apply.
    #[error("cannot apply the migrations: {0}")]
    Apply(#[source] MigrateError),
}

/// Apply the migrations that are not applied yet.
///
/// The migration runs on its own connection, outside any pool. sqlx does not
/// release its advisory lock after an error, and a cancelled migration does
/// not release it either. Postgres releases the lock when this connection
/// closes or is dropped, so a later migration does not wait for ever.
pub async fn migrate(options: &PgConnectOptions) -> Result<(), MigrationError> {
    let mut connection = PgConnection::connect_with(options)
        .await
        .map_err(MigrationError::Connect)?;
    let result = MIGRATOR.run(&mut connection).await;
    let _ = connection.close().await;
    result.map_err(MigrationError::Apply)
}
