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

const TOKEN: &str = "s3cret-token";

/// A request with a method, optional Origin and Cookie, and a form body.
async fn send(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    origin: Option<&str>,
    cookie: Option<&str>,
    body: &str,
) -> Reply {
    let origin = origin
        .map(|o| format!("Origin: {o}\r\n"))
        .unwrap_or_default();
    let cookie = cookie
        .map(|c| format!("Cookie: {c}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost:8080\r\n{origin}{cookie}\
         Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    exchange(addr, &request).await
}

const ORIGIN: &str = "http://localhost:8080";

async fn get_with_cookie(addr: std::net::SocketAddr, path: &str, cookie: &str) -> Reply {
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
    );
    exchange(addr, &request).await
}

/// Logs in with the right token and returns the `name=value` cookie pair.
async fn login(addr: std::net::SocketAddr) -> String {
    let r = send(
        addr,
        "POST",
        "/ui/login",
        Some(ORIGIN),
        None,
        &format!("token={TOKEN}"),
    )
    .await;
    assert_eq!(r.status, 303);
    r.header("set-cookie")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn a_token_sends_the_gui_to_the_login_form() {
    let addr = serve(&[], Some(TOKEN)).await;
    for path in ["/ui", "/ui/other"] {
        let r = get(addr, path, "localhost", None).await;
        assert_eq!(r.status, 303, "{path}");
        assert_eq!(r.header("location"), Some("/ui/login"));
        assert_security_headers(&r);
    }
    for path in ["/ui/login", "/ui/style.css"] {
        let r = get(addr, path, "localhost", None).await;
        assert_eq!(r.status, 200, "{path}");
        assert_security_headers(&r);
    }
    let login = get(addr, "/ui/login", "localhost", None).await;
    assert_eq!(login.header("cache-control"), Some("no-store"));
    assert!(login.body.contains("type=\"password\""));
    assert!(login.body.contains("action=\"/ui/login\""));
    assert!(!login.body.to_ascii_lowercase().contains("<script"));
}

#[tokio::test]
async fn the_bearer_header_does_not_open_the_gui() {
    let addr = serve(&[], Some(TOKEN)).await;
    let r = get(addr, "/ui", "localhost", Some("Bearer s3cret-token")).await;
    assert_eq!(r.status, 303);
    assert_eq!(r.header("location"), Some("/ui/login"));
}

#[tokio::test]
async fn a_write_without_a_session_is_unauthorized() {
    let addr = serve(&[], Some(TOKEN)).await;
    let r = send(addr, "POST", "/ui", Some(ORIGIN), None, "").await;
    assert_eq!(r.status, 401);
    assert_security_headers(&r);
    let r = send(addr, "POST", "/ui/logout", Some(ORIGIN), None, "").await;
    assert_eq!(r.status, 401);
}

#[tokio::test]
async fn a_wrong_token_is_refused_with_no_cookie() {
    let addr = serve(&[], Some(TOKEN)).await;
    for body in ["token=nope", "", "other=1", "token="] {
        let r = send(addr, "POST", "/ui/login", Some(ORIGIN), None, body).await;
        assert_eq!(r.status, 401, "{body:?}");
        assert!(r.header("set-cookie").is_none(), "{body:?}");
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert_security_headers(&r);
        assert!(r.body.contains("wrong token"));
        assert!(r.body.contains("type=\"password\""));
    }
}

#[tokio::test]
async fn the_right_token_opens_a_session_cookie() {
    let addr = serve(&[], Some(TOKEN)).await;
    // The token is trimmed, as the configured one is; `+` and %20 are blanks.
    let r = send(
        addr,
        "POST",
        "/ui/login",
        Some(ORIGIN),
        None,
        "token=%20s3cret-token+",
    )
    .await;
    assert_eq!(r.status, 303);
    assert_eq!(r.header("location"), Some("/ui"));
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_security_headers(&r);
    let cookie = r.header("set-cookie").unwrap();
    assert!(cookie.starts_with("schemacard_session="), "{cookie}");
    let id = cookie.split(';').next().unwrap().split_once('=').unwrap().1;
    assert_eq!(id.len(), 64);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    for attr in ["Path=/ui", "HttpOnly", "SameSite=Strict"] {
        assert!(cookie.split("; ").any(|a| a == attr), "{attr} in {cookie}");
    }
    assert!(!cookie.to_ascii_lowercase().contains("secure"));
    assert!(!cookie.to_ascii_lowercase().contains("max-age"));
    assert!(!cookie.to_ascii_lowercase().contains("expires"));

    let pair = cookie.split(';').next().unwrap();
    let page = get_with_cookie(addr, "/ui", pair).await;
    assert_eq!(page.status, 200);
    assert_security_headers(&page);
    assert!(page.body.contains("action=\"/ui/logout\""));
    // Two logins give two different sessions.
    assert_ne!(login(addr).await, pair);
}

#[tokio::test]
async fn a_session_cookie_never_opens_mcp() {
    let addr = serve(&[], Some(TOKEN)).await;
    let pair = login(addr).await;
    let r = get_with_cookie(addr, "/mcp", &pair).await;
    assert_eq!(r.status, 401);
    assert!(r.header("content-security-policy").is_none());
    let bearer = get(addr, "/mcp", "localhost", Some("Bearer s3cret-token")).await;
    assert_ne!(bearer.status, 401);
    let other = get_with_cookie(addr, "/elsewhere", &pair).await;
    assert_eq!(other.status, 401);
}

#[tokio::test]
async fn an_invented_session_id_opens_nothing() {
    let addr = serve(&[], Some(TOKEN)).await;
    let fake = format!("schemacard_session={}", "0".repeat(64));
    let r = get_with_cookie(addr, "/ui", &fake).await;
    assert_eq!(r.status, 303);
}

#[tokio::test]
async fn logout_ends_the_session() {
    let addr = serve(&[], Some(TOKEN)).await;
    let pair = login(addr).await;
    assert_eq!(get_with_cookie(addr, "/ui", &pair).await.status, 200);
    let r = send(addr, "POST", "/ui/logout", Some(ORIGIN), Some(&pair), "").await;
    assert_eq!(r.status, 303);
    assert_eq!(r.header("location"), Some("/ui/login"));
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_security_headers(&r);
    let cleared = r.header("set-cookie").unwrap();
    assert!(cleared.starts_with("schemacard_session=;"), "{cleared}");
    for attr in ["Path=/ui", "HttpOnly", "SameSite=Strict", "Max-Age=0"] {
        assert!(
            cleared.split("; ").any(|a| a == attr),
            "{attr} in {cleared}"
        );
    }
    let after = get_with_cookie(addr, "/ui", &pair).await;
    assert_eq!(after.status, 303);
    assert_eq!(after.header("location"), Some("/ui/login"));
}

#[tokio::test]
async fn a_write_needs_an_allowed_origin() {
    let addr = serve(&[], Some(TOKEN)).await;
    let body = "token=s3cret-token";
    for origin in [
        None,
        Some("null"),
        Some("http://evil.example"),
        Some("https://evil.example:8080"),
        Some("localhost"),
        Some("ftp://localhost"),
        Some("http://"),
        Some("http://local host"),
        Some("http://localhost/path"),
    ] {
        let r = send(addr, "POST", "/ui/login", origin, None, body).await;
        assert_eq!(r.status, 403, "{origin:?}");
        assert!(r.header("set-cookie").is_none(), "{origin:?}");
        assert_security_headers(&r);
    }
    for origin in [
        "http://localhost",
        "https://LOCALHOST:8443",
        "http://[::1]:80",
    ] {
        let r = send(addr, "POST", "/ui/login", Some(origin), None, body).await;
        assert_eq!(r.status, 303, "{origin}");
    }
}

#[tokio::test]
async fn an_origin_entry_with_a_port_matches_only_that_port() {
    // `send` uses the Host `localhost:8080`, so that one is allowed too.
    let addr = serve(&["localhost", "catalog.example:8443"], Some(TOKEN)).await;
    let body = "token=s3cret-token";
    let ok = send(
        addr,
        "POST",
        "/ui/login",
        Some("https://catalog.example:8443"),
        None,
        body,
    )
    .await;
    assert_eq!(ok.status, 303);
    for origin in ["https://catalog.example:9000", "https://catalog.example"] {
        let r = send(addr, "POST", "/ui/login", Some(origin), None, body).await;
        assert_eq!(r.status, 403, "{origin}");
    }
}

#[tokio::test]
async fn with_no_token_there_is_no_login_but_origin_is_checked() {
    let addr = serve(&[], None).await;
    assert_eq!(get(addr, "/ui", "localhost", None).await.status, 200);
    let r = get(addr, "/ui/login", "localhost", None).await;
    assert_eq!(r.status, 303);
    assert_eq!(r.header("location"), Some("/ui"));
    assert_security_headers(&r);
    let page = get(addr, "/ui", "localhost", None).await;
    assert!(!page.body.contains("/ui/logout"));
    for path in ["/ui/login", "/ui/logout"] {
        let bad = send(addr, "POST", path, Some("http://evil.example"), None, "").await;
        assert_eq!(bad.status, 403, "{path}");
        assert_security_headers(&bad);
        let none = send(addr, "POST", path, None, None, "").await;
        assert_eq!(none.status, 403, "{path}");
        let ok = send(addr, "POST", path, Some(ORIGIN), None, "").await;
        assert_eq!(ok.status, 303, "{path}");
        assert_eq!(ok.header("location"), Some("/ui"));
        assert!(ok.header("set-cookie").is_none());
    }
}

#[tokio::test]
async fn mcp_without_bearer_is_unauthorized_and_unmarked() {
    let addr = serve(&[], Some(TOKEN)).await;
    let mcp = get(addr, "/mcp", "localhost", None).await;
    assert_eq!(mcp.status, 401);
    assert!(mcp.header("content-security-policy").is_none());
    assert_eq!(get(addr, "/nowhere", "localhost", None).await.status, 401);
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
async fn paths_outside_ui_are_not_checked_by_the_gui_guard() {
    let addr = serve(&[], Some(TOKEN)).await;
    let bearer = "Bearer s3cret-token";
    let r = get(addr, "/nowhere", "localhost", Some(bearer)).await;
    assert_eq!(r.status, 404);
    let request = format!(
        "POST /nowhere HTTP/1.1\r\nHost: localhost\r\nAuthorization: {bearer}\r\n\
         Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    assert_eq!(exchange(addr, &request).await.status, 404);

    let addr = serve(&[], None).await;
    let r = send(addr, "POST", "/nowhere", None, None, "").await;
    assert_eq!(r.status, 404);
}

#[tokio::test]
async fn the_gui_boundary_is_the_ui_path_prefix() {
    // A write to an unknown path under /ui is still guarded.
    let addr = serve(&[], Some(TOKEN)).await;
    for path in ["/ui/anything", "/ui/a/b"] {
        let r = send(addr, "POST", path, None, None, "").await;
        assert_eq!(r.status, 403, "{path}");
        assert_security_headers(&r);
        let r = send(addr, "POST", path, Some(ORIGIN), None, "").await;
        assert_eq!(r.status, 401, "{path}");
    }
    // A near-miss prefix is outside the GUI: the bearer guards it, the GUI
    // guard does not.
    for path in ["/uix", "/ui-x"] {
        let r = get(addr, path, "localhost", Some("Bearer s3cret-token")).await;
        assert_eq!(r.status, 404, "{path}");
        assert_eq!(get(addr, path, "localhost", None).await.status, 401);
    }
    let addr = serve(&[], None).await;
    for path in ["/uix", "/ui-x"] {
        let r = send(addr, "POST", path, None, None, "").await;
        assert_eq!(r.status, 404, "{path}");
    }
    let r = send(addr, "POST", "/ui/anything", None, None, "").await;
    assert_eq!(r.status, 403);
}

#[tokio::test]
async fn logout_needs_an_allowed_origin_even_with_a_live_session() {
    let addr = serve(&[], Some(TOKEN)).await;
    let pair = login(addr).await;
    for origin in [None, Some("http://evil.example")] {
        let r = send(addr, "POST", "/ui/logout", origin, Some(&pair), "").await;
        assert_eq!(r.status, 403, "{origin:?}");
        assert_eq!(get_with_cookie(addr, "/ui", &pair).await.status, 200);
    }
    let r = send(addr, "POST", "/ui/logout", Some(ORIGIN), Some(&pair), "").await;
    assert_eq!(r.status, 303);
    assert_eq!(r.header("location"), Some("/ui/login"));
}

#[tokio::test]
async fn a_malformed_host_is_a_bad_request() {
    let addr = serve(&[], None).await;
    let r = get(addr, "/ui", "bad host", None).await;
    assert_eq!(r.status, 400);
    assert_security_headers(&r);
}
