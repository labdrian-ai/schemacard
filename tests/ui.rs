//! The web GUI under `/ui`: base page, embedded CSS, Host check, security
//! headers and auth, over a real socket.

use std::sync::{Arc, Mutex};

use schemacard::mcp::http_router;
use schemacard::store::Store;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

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

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

async fn get(addr: std::net::SocketAddr, path: &str, host: &str, auth: Option<&str>) -> Reply {
    let auth = auth
        .map(|a| format!("Authorization: {a}\r\n"))
        .unwrap_or_default();
    let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n{auth}Connection: close\r\n\r\n");
    exchange(addr, &request).await
}

/// Sends a raw request and reads the whole reply.
async fn exchange(addr: std::net::SocketAddr, request: &str) -> Reply {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let mut lines = head.lines();
    let status = lines.next().unwrap()[9..12].parse().unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    Reply {
        status,
        headers,
        body: body.to_string(),
    }
}

#[tokio::test]
async fn a_request_with_no_host_is_a_bad_request() {
    let addr = serve(&[], None).await;
    // HTTP/1.0 allows a request with no Host header at all.
    let r = exchange(addr, "GET /ui HTTP/1.0\r\n\r\n").await;
    assert_eq!(r.status, 400);
    assert_security_headers(&r);
}

#[tokio::test]
async fn allowed_hosts_with_blanks_still_match() {
    let addr = serve(&[" catalog.example:8443 "], None).await;
    assert_eq!(
        get(addr, "/ui", "catalog.example:8443", None).await.status,
        200
    );
}

const CSP: &str = "default-src 'none'; style-src 'self'; img-src 'self'; form-action 'self'; \
                   frame-ancestors 'none'; base-uri 'none'";

fn assert_security_headers(r: &Reply) {
    assert_eq!(r.header("content-security-policy"), Some(CSP));
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(r.header("referrer-policy"), Some("no-referrer"));
    assert_eq!(r.header("x-frame-options"), Some("DENY"));
}

#[tokio::test]
async fn the_base_page_opens_without_a_token() {
    let addr = serve(&[], None).await;
    let r = get(addr, "/ui", "localhost:8080", None).await;
    assert_eq!(r.status, 200);
    assert!(r.header("content-type").unwrap().starts_with("text/html"));
    assert_security_headers(&r);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert!(r.body.contains("schemacard"));
    assert!(r.body.contains("<form"));
    assert!(r.body.contains("/ui/style.css"));
}

#[tokio::test]
async fn the_stylesheet_is_embedded_css() {
    let addr = serve(&[], None).await;
    let r = get(addr, "/ui/style.css", "127.0.0.1", None).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("text/css; charset=utf-8"));
    assert_security_headers(&r);
    assert!(r.body.contains("prefers-color-scheme: light"));
    assert!(!r.body.contains("http://") && !r.body.contains("https://"));
    assert!(!r.body.contains("@import") && !r.body.contains("url("));
}

#[tokio::test]
async fn a_foreign_host_is_refused() {
    let addr = serve(&[], None).await;
    for path in ["/ui", "/ui/style.css"] {
        for host in ["evil.example", "evil.example:8080"] {
            let r = get(addr, path, host, None).await;
            assert_eq!(r.status, 403, "{path} {host}");
            assert_security_headers(&r);
        }
        assert_eq!(get(addr, path, "[::1]:8080", None).await.status, 200);
    }
}

#[tokio::test]
async fn an_allowed_host_is_accepted() {
    let addr = serve(&["catalog.example"], None).await;
    assert_eq!(get(addr, "/ui", "catalog.example", None).await.status, 200);
    assert_eq!(
        get(addr, "/ui/style.css", "catalog.example:9000", None)
            .await
            .status,
        200
    );
    assert_eq!(get(addr, "/ui", "localhost", None).await.status, 403);
}

#[tokio::test]
async fn there_is_no_script_anywhere() {
    let addr = serve(&[], None).await;
    let r = get(addr, "/ui", "localhost", None).await;
    assert!(
        !r.header("content-security-policy")
            .unwrap()
            .contains("script-src")
    );
    assert!(!r.body.to_ascii_lowercase().contains("<script"));
}

#[tokio::test]
async fn a_token_keeps_the_gui_closed() {
    let addr = serve(&[], Some("s3cret-token")).await;
    assert_eq!(get(addr, "/ui", "localhost", None).await.status, 401);
    assert_eq!(
        get(addr, "/ui/style.css", "localhost", None).await.status,
        401
    );
    let ok = get(addr, "/ui", "localhost", Some("Bearer s3cret-token")).await;
    assert_eq!(ok.status, 200);
}

#[tokio::test]
async fn the_unauthorized_reply_carries_the_gui_headers() {
    let addr = serve(&[], Some("s3cret-token")).await;
    for path in ["/ui", "/ui/style.css", "/ui/other"] {
        let r = get(addr, path, "localhost", None).await;
        assert_eq!(r.status, 401, "{path}");
        assert_security_headers(&r);
    }
    let mcp = get(addr, "/mcp", "localhost", None).await;
    assert_eq!(mcp.status, 401);
    assert!(mcp.header("content-security-policy").is_none());
}

#[tokio::test]
async fn an_entry_with_a_port_matches_only_that_port() {
    let addr = serve(&["catalog.example:8443"], None).await;
    assert_eq!(
        get(addr, "/ui", "catalog.example:8443", None).await.status,
        200
    );
    assert_eq!(
        get(addr, "/ui", "catalog.example:9000", None).await.status,
        403
    );
    assert_eq!(get(addr, "/ui", "catalog.example", None).await.status, 403);
}

#[tokio::test]
async fn the_host_is_compared_in_lowercase() {
    let addr = serve(&[], None).await;
    assert_eq!(get(addr, "/ui", "LOCALHOST", None).await.status, 200);
    assert_eq!(get(addr, "/ui", "LocalHost:8080", None).await.status, 200);
}

#[tokio::test]
async fn an_unknown_path_under_ui_is_checked_and_marked() {
    let addr = serve(&[], None).await;
    for path in ["/ui/", "/ui/anything", "/ui/a/b"] {
        let ok = get(addr, path, "localhost", None).await;
        assert_eq!(ok.status, 404, "{path}");
        assert_security_headers(&ok);
        let bad = get(addr, path, "evil.example", None).await;
        assert_eq!(bad.status, 403, "{path}");
        assert_security_headers(&bad);
    }
}

#[tokio::test]
async fn a_malformed_host_is_a_bad_request() {
    let addr = serve(&[], None).await;
    let r = get(addr, "/ui", "bad host", None).await;
    assert_eq!(r.status, 400);
    assert_security_headers(&r);
}
