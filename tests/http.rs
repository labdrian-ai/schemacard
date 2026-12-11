//! The streamable HTTP transport: bearer token and Host checks over a real
//! socket.

use std::sync::{Arc, Mutex};

use schemacard::mcp::http_router;
use schemacard::store::Store;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}"#;

/// Serves the app on a free loopback port and returns its address.
async fn serve(hosts: &[&str], token: Option<&str>) -> std::net::SocketAddr {
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let router = http_router(
        store,
        hosts.iter().map(|h| h.to_string()).collect(),
        token.map(String::from),
        CancellationToken::new(),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

/// Posts an initialize request and returns the HTTP status code.
async fn status(addr: std::net::SocketAddr, host: &str, authorization: Option<&str>) -> u16 {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let auth = authorization
        .map(|a| format!("Authorization: {a}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\n{auth}Content-Length: {}\r\n\
         Connection: close\r\n\r\n{INITIALIZE}",
        INITIALIZE.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut head = [0u8; 12];
    stream.read_exact(&mut head).await.unwrap();
    let line = String::from_utf8_lossy(&head);
    line[9..12].parse().unwrap()
}

#[tokio::test]
async fn the_token_is_required_when_set() {
    let addr = serve(&[], Some("s3cret-token")).await;
    assert_eq!(status(addr, "localhost", None).await, 401);
    assert_eq!(status(addr, "localhost", Some("Bearer wrong")).await, 401);
    assert_eq!(
        status(addr, "localhost", Some("Basic s3cret-token")).await,
        401
    );
    assert_eq!(
        status(addr, "localhost", Some("Bearer s3cret-token")).await,
        200
    );
    assert_eq!(
        status(addr, "localhost", Some("bearer s3cret-token")).await,
        200
    );
}

#[tokio::test]
async fn an_empty_host_list_means_loopback_only() {
    let addr = serve(&[], None).await;
    assert_eq!(status(addr, "localhost", None).await, 200);
    // Real clients send the port too.
    assert_eq!(status(addr, "localhost:8080", None).await, 200);
    assert_eq!(status(addr, "127.0.0.1:8080", None).await, 200);
    assert_eq!(status(addr, "[::1]:8080", None).await, 200);
    assert_eq!(status(addr, "evil.example", None).await, 403);
    assert_eq!(status(addr, "evil.example:8080", None).await, 403);

    let addr = serve(&["catalog.example"], None).await;
    assert_eq!(status(addr, "catalog.example", None).await, 200);
    assert_eq!(status(addr, "evil.example", None).await, 403);
}

#[test]
fn a_blank_token_is_refused() {
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    assert!(http_router(store, vec![], Some("  ".into()), CancellationToken::new()).is_err());
}
