//! Tests for the HTTP accept loop (security finding F06): the header read
//! timeout, the idle keep-alive timeout, the connection limit, the client
//! address and the clean stop.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::ConnectInfo;
use axum::routing::get;
use cronchk::http_server::{self, Limits};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: x\r\n\r\n";

/// Start a server with the limits. The answer of `/` is the client address.
async fn start(limits: Limits) -> (SocketAddr, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let router = Router::new().route(
        "/",
        get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.to_string() }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(http_server::serve(listener, router, limits, async move {
        let _ = stopped.await;
    }));
    (address, stop, server)
}

fn limits(header_read_timeout: Duration, max_connections: usize) -> Limits {
    Limits {
        header_read_timeout,
        max_connections,
    }
}

/// Read until the server closes the connection, or until `limit`. Give the
/// bytes and true when the server closed the connection.
async fn read_until_close(stream: &mut TcpStream, limit: Duration) -> (Vec<u8>, bool) {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 4096];
    let deadline = Instant::now() + limit;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, stream.read(&mut buffer)).await {
            Ok(Ok(0)) | Ok(Err(_)) => return (bytes, true),
            Ok(Ok(count)) => bytes.extend_from_slice(&buffer[..count]),
            Err(_) => return (bytes, false),
        }
    }
}

/// Read one answer (small, with Content-Length) from a keep-alive connection.
async fn read_answer(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let count = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buffer))
            .await
            .expect("an answer in time")
            .expect("read");
        assert!(count > 0, "the server closed the connection");
        bytes.extend_from_slice(&buffer[..count]);
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .expect("a content length")
                .parse()
                .expect("a number");
            if body.len() >= length {
                return text;
            }
        }
    }
}

#[tokio::test]
async fn a_client_that_sends_nothing_is_closed_after_the_timeout() {
    let (address, _stop, _server) = start(limits(Duration::from_millis(500), 8)).await;
    let mut stream = TcpStream::connect(address).await.expect("connect");
    let started = Instant::now();
    let (_, closed) = read_until_close(&mut stream, Duration::from_secs(5)).await;
    assert!(closed, "the server must close the connection");
    assert!(started.elapsed() >= Duration::from_millis(400));
}

#[tokio::test]
async fn a_slow_request_head_is_closed_after_the_timeout() {
    let (address, _stop, _server) = start(limits(Duration::from_millis(800), 8)).await;
    let mut stream = TcpStream::connect(address).await.expect("connect");
    let started = Instant::now();
    // One byte every 200 ms: the head is never complete in time.
    let mut closed = false;
    for byte in REQUEST.iter().cycle().take(40) {
        if stream.write_all(&[*byte]).await.is_err() {
            closed = true;
            break;
        }
        let (_, gone) = read_until_close(&mut stream, Duration::from_millis(200)).await;
        if gone {
            closed = true;
            break;
        }
    }
    assert!(closed, "the server must close a slow request head");
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[tokio::test]
async fn an_idle_keep_alive_connection_is_closed_after_the_timeout() {
    let (address, _stop, _server) = start(limits(Duration::from_millis(500), 8)).await;
    let mut stream = TcpStream::connect(address).await.expect("connect");
    stream.write_all(REQUEST).await.expect("write");
    let answer = read_answer(&mut stream).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    // The answer is the client address, from ConnectInfo.
    let local = stream.local_addr().expect("local address").to_string();
    assert!(answer.ends_with(&local), "{answer}");
    // A second request on the same connection works.
    stream.write_all(REQUEST).await.expect("write");
    assert!(read_answer(&mut stream).await.starts_with("HTTP/1.1 200"));
    // Then the idle connection closes.
    let (_, closed) = read_until_close(&mut stream, Duration::from_secs(5)).await;
    assert!(closed, "the server must close an idle connection");
}

#[tokio::test]
async fn the_server_keeps_at_most_max_connections_open() {
    let (address, _stop, _server) = start(limits(Duration::from_secs(30), 2)).await;
    // Two idle connections use the two slots.
    let _first = TcpStream::connect(address).await.expect("connect");
    let _second = TcpStream::connect(address).await.expect("connect");
    tokio::time::sleep(Duration::from_millis(200)).await;
    // The third connection waits in the listen queue: no answer.
    let mut third = TcpStream::connect(address).await.expect("connect");
    third.write_all(REQUEST).await.expect("write");
    let mut buffer = [0u8; 64];
    let waited = tokio::time::timeout(Duration::from_millis(500), third.read(&mut buffer)).await;
    assert!(waited.is_err(), "the third connection must wait");
    // When a slot is free, the server accepts it and answers.
    drop(_first);
    let answer = read_answer(&mut third).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
}

#[tokio::test]
async fn the_stop_closes_idle_connections_and_ends_the_loop() {
    let (address, stop, server) = start(limits(Duration::from_secs(30), 8)).await;
    let mut stream = TcpStream::connect(address).await.expect("connect");
    stream.write_all(REQUEST).await.expect("write");
    assert!(read_answer(&mut stream).await.starts_with("HTTP/1.1 200"));
    stop.send(()).expect("stop");
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the loop ends after the stop")
        .expect("no panic");
    let (_, closed) = read_until_close(&mut stream, Duration::from_secs(1)).await;
    assert!(closed);
    assert!(
        TcpStream::connect(address).await.is_err(),
        "no new connection after the stop"
    );
}
