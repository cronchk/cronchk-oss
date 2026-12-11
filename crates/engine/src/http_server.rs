//! The HTTP/1 accept loop, with limits against slow and idle clients
//! (security F06).
//!
//! `axum::serve` gives hyper no timer, so hyper has no header read timeout,
//! and it has no limit on open connections. This loop sets both:
//!
//! - A client must send the full request head in `header_read_timeout`. The
//!   time also runs while a keep-alive connection waits for its next request,
//!   so an idle connection closes after this time too.
//! - At most `max_connections` connections are open. When all are in use, the
//!   loop accepts no new connection until one closes (new clients wait in the
//!   listen queue of the system).
//!
//! The time to read a body and to make the answer is the job of the timeout
//! layer of the router.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::ConnectInfo;
use hyper::body::Incoming;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

/// The limits of the HTTP server.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The most time to read a request head, and the most idle time of a
    /// keep-alive connection.
    pub header_read_timeout: Duration,
    /// The most open connections.
    pub max_connections: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            // The hyper default. A reverse proxy that keeps idle connections
            // to the engine must close them before this time.
            header_read_timeout: Duration::from_secs(30),
            // Below the usual open-file limit (1,024), so that the process
            // keeps files for the database, the logs and the providers.
            max_connections: 512,
        }
    }
}

/// The most bytes in the buffer for a request head (hyper default: about
/// 400 KB). The engine needs a few KB; 64 KB is enough for long cookies.
const MAX_HEAD_BYTES: usize = 64 * 1024;

/// After an accept error such as "too many open files", wait this time
/// before the next accept, so that the loop does not use all the CPU.
const ACCEPT_ERROR_WAIT: Duration = Duration::from_secs(1);

/// The most frequent "all connections in use" warning.
const FULL_WARNING_INTERVAL: Duration = Duration::from_secs(60);

/// Serve `router` on `listener` until `stop` completes. Then accept no new
/// connection, close the idle connections, and wait until the open requests
/// complete. Each request gets the client address as `ConnectInfo`.
pub async fn serve(
    listener: TcpListener,
    router: Router,
    limits: Limits,
    stop: impl Future<Output = ()>,
) {
    let slots = Arc::new(Semaphore::new(limits.max_connections));
    let graceful = GracefulShutdown::new();
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(limits.header_read_timeout)
        .max_buf_size(MAX_HEAD_BYTES);
    let mut stop = pin!(stop);
    let mut last_full_warning: Option<Instant> = None;
    loop {
        let slot = match slots.clone().try_acquire_owned() {
            Ok(slot) => slot,
            Err(_) => {
                if last_full_warning.is_none_or(|at| at.elapsed() >= FULL_WARNING_INTERVAL) {
                    last_full_warning = Some(Instant::now());
                    tracing::warn!(
                        target: "security",
                        event = "connections_full",
                        max_connections = limits.max_connections,
                        "all connections are in use; new clients wait"
                    );
                }
                tokio::select! {
                    slot = slots.clone().acquire_owned() => {
                        slot.expect("the semaphore is never closed")
                    }
                    () = &mut stop => break,
                }
            }
        };
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    if !is_connection_error(&error) {
                        tracing::error!(error = %error, "cannot accept a connection");
                        tokio::select! {
                            () = tokio::time::sleep(ACCEPT_ERROR_WAIT) => {}
                            () = &mut stop => break,
                        }
                    }
                    continue;
                }
            },
            () = &mut stop => break,
        };
        // Pings and pages are small: send each answer at once.
        let _ = stream.set_nodelay(true);
        // The router, with the client address in each request.
        let router = router.clone();
        let service = hyper::service::service_fn(move |mut request: hyper::Request<Incoming>| {
            request.extensions_mut().insert(ConnectInfo(peer));
            tower::Service::call(&mut router.clone(), request)
        });
        let connection = builder.serve_connection(TokioIo::new(stream), service);
        let connection = graceful.watch(connection);
        tokio::spawn(async move {
            if let Err(error) = connection.await {
                // A slow or closed client. Not an error of the engine.
                tracing::debug!(error = %error, "a connection closed with an error");
            }
            drop(slot);
        });
    }
    drop(listener);
    graceful.shutdown().await;
}

/// True for an error of one connection (the client went away before the
/// accept). The next accept can work at once.
fn is_connection_error(error: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(
        error.kind(),
        ErrorKind::ConnectionRefused | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset
    )
}
