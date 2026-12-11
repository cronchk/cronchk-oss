//! The cronchk engine: ping API, timeout engine, dispatcher and webapp.

pub mod alert_text;
pub mod alerts;
pub mod api;
pub mod api_keys;
pub mod channels;
pub mod checker;
pub mod client_ip;
pub mod config;
pub mod confirmations;
pub mod dashboard;
pub mod db;
pub mod dispatcher;
pub mod health;
pub mod http_server;
pub mod i18n;
pub mod jobs;
pub mod keys;
pub mod limits;
pub mod logs;
pub mod members;
pub mod metrics;
pub mod orgs;
pub mod ping;
pub mod provider_status;
pub mod ratelimit;
pub mod receivers;
pub mod request_id;
pub mod retention;
pub mod runs;
pub mod security;
pub mod server;
pub mod stats;
mod tasks;
pub mod users;
pub mod watchdog;
pub mod web;

/// The version of the engine, from `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
