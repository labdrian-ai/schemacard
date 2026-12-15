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

// ----- browse and read (U2a) -----

const SCRIPT: &str = "<script>alert(1)</script>";
const SCRIPT_ESCAPED: &str = "&#60;script&#62;alert(1)&#60;/script&#62;";

fn column(name: &str, data_type: &str, ordinal: i64) -> schemacard::model::Column {
    schemacard::model::Column {
        name: name.into(),
        data_type: data_type.into(),
        nullable: name != "id",
        default: None,
        ordinal,
        properties: Default::default(),
    }
}

fn shop_table(name: &str, columns: &[&str]) -> schemacard::model::Table {
    schemacard::model::Table {
        schema: "main".into(),
        name: name.into(),
        kind: schemacard::model::TableKind::Table,
        columns: columns
            .iter()
            .enumerate()
            .map(|(i, c)| column(c, "INTEGER", i as i64 + 1))
            .collect(),
        primary_key: vec!["id".into()],
        row_estimate: Some(42),
        properties: Default::default(),
    }
}

/// The fictional acme shop (customers, orders, products; orders point at
/// customers), a second source with one table, and catalog text holding HTML.
fn acme_store() -> Store {
    use schemacard::model::{ForeignKey, Snapshot};
    let mut store = Store::open_in_memory().unwrap();
    let acme = store.add_source("acme", "sqlite", b"sealed").unwrap();
    let mut evil_table = shop_table(SCRIPT, &["id", SCRIPT]);
    evil_table.columns[1].data_type = payload("type");
    evil_table.columns[1].default = Some(payload("default"));
    evil_table.columns[1]
        .properties
        .insert("k".into(), serde_json::Value::String(payload("colprop")));
    evil_table
        .properties
        .insert("k".into(), serde_json::Value::String(payload("prop")));
    let snapshot = Snapshot {
        tables: vec![
            shop_table("customers", &["id", "email"]),
            shop_table("orders", &["id", "customer_id", "total_cents"]),
            shop_table("products", &["id", "title"]),
            evil_table,
        ],
        foreign_keys: vec![
            ForeignKey {
                name: "orders_customer".into(),
                from_schema: "main".into(),
                from_table: "orders".into(),
                from_columns: vec!["customer_id".into()],
                to_schema: "main".into(),
                to_table: "customers".into(),
                to_columns: vec!["id".into()],
            },
            ForeignKey {
                name: payload("fkname"),
                from_schema: "main".into(),
                from_table: SCRIPT.into(),
                from_columns: vec![SCRIPT.into()],
                to_schema: "main".into(),
                to_table: "customers".into(),
                to_columns: vec!["id".into()],
            },
        ],
    };
    store.apply_snapshot(acme, 0, &snapshot).unwrap();
    let ledger = store.add_source("ledger", "sqlite", b"sealed").unwrap();
    let snapshot = Snapshot {
        tables: vec![shop_table("entries", &["id"])],
        foreign_keys: vec![],
    };
    store.apply_snapshot(ledger, 0, &snapshot).unwrap();

    let orders = store.resolve_table(None, "acme:orders").unwrap();
    store
        .set_description(orders.id, "One purchase by a customer.", "owner")
        .unwrap();
    store
        .add_note(orders.id, "Totals are in cents.", "owner")
        .unwrap();
    store
        .add_sample_query(
            orders.id,
            "Big orders",
            "SELECT id FROM orders WHERE total_cents > 100",
            "owner",
            true,
        )
        .unwrap();
    store
        .propose_description(orders.id, "A pending text.", "agent")
        .unwrap();
    let total = store
        .resolve_target(None, Some("acme:orders"), Some("total_cents"))
        .unwrap();
    store
        .set_description(total.id, "Order total in cents.", "owner")
        .unwrap();
    store
        .glossary_upsert("order", "A purchase.", "owner", &[orders.id])
        .unwrap();

    let evil = store
        .resolve_table(None, &format!("acme:{SCRIPT}"))
        .unwrap();
    store.set_description(evil.id, SCRIPT, "owner").unwrap();
    store.add_note(evil.id, SCRIPT, "owner").unwrap();
    let evil_column = store
        .resolve_target(None, Some(&format!("acme:{SCRIPT}")), Some(SCRIPT))
        .unwrap();
    store
        .set_description(evil_column.id, SCRIPT, "owner")
        .unwrap();
    let acme_db = store.resolve(Some("acme"), "").unwrap();
    store.set_description(acme_db.id, SCRIPT, "owner").unwrap();

    // Markup in every other field the table page prints.
    let customer_id = store
        .resolve_target(None, Some("acme:customers"), Some("id"))
        .unwrap();
    store
        .add_relation(&evil_column, &customer_id, "agent:x", "models/x.yml", "x")
        .unwrap();
    store
        .add_sample_query(evil.id, &payload("qtitle"), &payload("qsql"), "owner", true)
        .unwrap();
    store
        .glossary_upsert(&payload("term"), "A definition.", "owner", &[evil.id])
        .unwrap();
    store
        .propose_description(evil.id, &payload("proposal"), "agent")
        .unwrap();
    let repo = store
        .add_repo(&schemacard::store::NewRepo {
            name: "models",
            provider: schemacard::repos::Provider::Git,
            url: "https://git.acme.test/models.git",
            username: "",
            branch: "main",
            token_sealed: None,
        })
        .unwrap();
    let note = |text: &str| schemacard::store::NewEvidence::Note { text: text.into() };
    let path = payload("path");
    let (link, _) = store
        .link_code(
            evil.id,
            repo,
            &path,
            &payload("explanation"),
            "agent:x",
            &[note("a")],
        )
        .unwrap();
    store.review_link(link, true).unwrap();
    store
        .link_code(
            evil.id,
            repo,
            &path,
            &payload("linkproposal"),
            "agent:y",
            &[note("b")],
        )
        .unwrap();
    store
}

/// A markup payload tagged so a test sees which field it came out of.
fn payload(tag: &str) -> String {
    format!("<script>{tag}</script>")
}

fn evil_escaped(tag: &str) -> String {
    format!("&#60;script&#62;{tag}&#60;/script&#62;")
}

async fn serve_store(store: Store, token: Option<&str>) -> std::net::SocketAddr {
    serve_shared(Arc::new(Mutex::new(store)), token).await
}

async fn serve_shared(store: Arc<Mutex<Store>>, token: Option<&str>) -> std::net::SocketAddr {
    let router = http_router(
        store,
        vec![],
        token.map(String::from),
        CancellationToken::new(),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

/// The object id of a table, as the store gives it.
fn table_id(store: &Store, reference: &str) -> i64 {
    store.resolve_table(None, reference).unwrap().id
}

/// The left column of a page.
fn nav_of(body: &str) -> &str {
    let start = body.find("<nav").expect("a nav");
    let end = body.find("</nav>").expect("a closed nav");
    &body[start..end]
}

#[tokio::test]
async fn the_column_lists_every_source_and_expands_the_selected_one() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let addr = serve_store(store, None).await;
    let r = get(addr, "/ui?source=acme", "localhost", None).await;
    assert_eq!(r.status, 200);
    assert_security_headers(&r);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let nav = nav_of(&r.body);
    assert!(nav.contains("href=\"/ui?source=acme\""), "{nav}");
    assert!(nav.contains("href=\"/ui?source=ledger\""), "{nav}");
    assert!(
        nav.contains(&format!("href=\"/ui/table?id={orders}\"")),
        "{nav}"
    );
    assert!(nav.contains("main"), "{nav}");
    // The other source is listed but not expanded.
    assert!(!nav.contains("entries"), "{nav}");
    let r = get(addr, "/ui?source=ledger", "localhost", None).await;
    let nav = nav_of(&r.body);
    assert!(nav.contains("entries"), "{nav}");
    assert!(!nav.contains("orders"), "{nav}");
    // With no source picked, no source expands.
    let r = get(addr, "/ui", "localhost", None).await;
    let nav = nav_of(&r.body);
    assert!(nav.contains("href=\"/ui?source=acme\""), "{nav}");
    assert!(!nav.contains("orders") && !nav.contains("entries"), "{nav}");
    assert!(r.body.contains("pick a source"));
}

#[tokio::test]
async fn an_empty_store_says_no_sources_yet() {
    let addr = serve(&[], None).await;
    let r = get(addr, "/ui", "localhost", None).await;
    assert!(nav_of(&r.body).contains("no sources yet"));
}

#[tokio::test]
async fn a_source_page_shows_its_summary_and_tables() {
    let store = acme_store();
    let customers = table_id(&store, "acme:customers");
    let products = table_id(&store, "acme:products");
    let addr = serve_store(store, None).await;
    let r = get(addr, "/ui?source=acme", "localhost", None).await;
    assert_eq!(r.status, 200);
    let main = &r.body[r.body.find("<main").unwrap()..];
    assert!(main.contains("acme"));
    assert!(main.contains("sqlite"));
    assert!(main.contains("last sync"), "{main}");
    assert!(main.contains("<th>tables</th><td>4</td>"), "{main}");
    assert!(main.contains(&format!("href=\"/ui/table?id={customers}\"")));
    assert!(main.contains(&format!("href=\"/ui/table?id={products}\"")));
    assert!(!main.contains("entries"));
}

#[tokio::test]
async fn the_table_view_shows_columns_keys_and_a_note() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let customers = table_id(&store, "acme:customers");
    let products = table_id(&store, "acme:products");
    let addr = serve_store(store, None).await;
    // A hand-typed `?ref=` still opens the table.
    let r = get(addr, "/ui/table?ref=acme%3Amain.orders", "localhost", None).await;
    assert_eq!(r.status, 200);
    let by_ref = r.body;
    let r = get(addr, &format!("/ui/table?id={orders}"), "localhost", None).await;
    assert_eq!(by_ref, r.body);
    assert_eq!(r.status, 200);
    assert_security_headers(&r);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let main = &r.body[r.body.find("<main").unwrap()..];
    for text in [
        "acme:main.orders",
        "One purchase by a customer.",
        "total_cents",
        "Order total in cents.",
        "INTEGER",
        "Totals are in cents.",
        "orders_customer",
        "customer_id",
        "42",
        "A pending text.",
        "Big orders",
        "<pre>SELECT id FROM orders WHERE total_cents &#62; 100</pre>",
        "order",
    ] {
        assert!(main.contains(text), "{text} in {main}");
    }
    // The foreign key links the table it points at, and the source stays
    // expanded in the column with the open table.
    assert!(main.contains(&format!("href=\"/ui/table?id={customers}\"")));
    assert!(nav_of(&r.body).contains(&format!("href=\"/ui/table?id={products}\"")));
    // Read-only: no write form or button in the pane.
    assert!(!main.contains("<form") && !main.contains("<button"));
    // The referenced table sees the key coming in.
    let r = get(
        addr,
        &format!("/ui/table?id={customers}"),
        "localhost",
        None,
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("orders_customer"));
    assert!(r.body.contains(&format!("href=\"/ui/table?id={orders}\"")));
}

#[tokio::test]
async fn an_unknown_source_or_ref_is_a_404_with_the_layout() {
    let addr = serve_store(acme_store(), None).await;
    for path in [
        "/ui?source=%3Cscript%3Ealert(1)%3C/script%3E",
        "/ui/table?ref=%3Cb%3Ex%3C/b%3E",
        "/ui/table?ref=acme%3Amain.nope",
        "/ui/table?ref=",
        "/ui/table",
    ] {
        let r = get(addr, path, "localhost", None).await;
        assert_eq!(r.status, 404, "{path}");
        assert_security_headers(&r);
        assert_eq!(r.header("cache-control"), Some("no-store"), "{path}");
        assert!(r.body.contains("<nav"), "{path}");
        assert!(r.body.contains("href=\"/ui?source=acme\""), "{path}");
        assert!(!r.body.contains(SCRIPT), "{path}");
    }
    let r = get(
        addr,
        "/ui?source=%3Cscript%3Ealert(1)%3C/script%3E",
        "localhost",
        None,
    )
    .await;
    assert!(r.body.contains(SCRIPT_ESCAPED), "{}", r.body);
    let r = get(addr, "/ui/table?ref=acme%3Amain.nope", "localhost", None).await;
    assert!(r.body.contains("acme:main.nope"));
    let r = get(addr, "/ui/table?ref=%3Cb%3Ex%3C/b%3E", "localhost", None).await;
    assert!(r.body.contains("&#60;b&#62;x&#60;/b&#62;"), "{}", r.body);
    assert!(!r.body.contains("<b>x"));
}

#[tokio::test]
async fn catalog_text_holding_html_is_shown_escaped() {
    let addr = serve_store(acme_store(), None).await;
    let table_ref = "/ui/table?ref=acme%3Amain.%3Cscript%3Ealert(1)%3C/script%3E";
    for path in ["/ui?source=acme", table_ref] {
        let r = get(addr, path, "localhost", None).await;
        assert_eq!(r.status, 200, "{path}");
        assert!(!r.body.contains(SCRIPT), "{path}");
        assert!(
            !r.body.to_ascii_lowercase().contains("<script"),
            "{path}: {}",
            r.body
        );
        assert!(r.body.contains(SCRIPT_ESCAPED), "{path}");
    }
    // Description, note and column text of the open table.
    let r = get(addr, table_ref, "localhost", None).await;
    assert!(r.body.matches(SCRIPT_ESCAPED).count() >= 5, "{}", r.body);
}

/// The table with the caption, up to its closing tag.
fn section<'a>(body: &'a str, caption: &str) -> &'a str {
    let at = body
        .find(&format!("<caption>{caption}</caption>"))
        .unwrap_or_else(|| panic!("no {caption} table in {body}"));
    let rest = &body[at..];
    &rest[..rest.find("</table>").unwrap()]
}

#[tokio::test]
async fn every_field_of_the_table_page_is_escaped() {
    let store = acme_store();
    let id = table_id(&store, &format!("acme:{SCRIPT}"));
    let customers = table_id(&store, "acme:customers");
    let addr = serve_store(store, None).await;
    let r = get(addr, &format!("/ui/table?id={id}"), "localhost", None).await;
    assert_eq!(r.status, 200);
    assert!(
        !r.body.to_ascii_lowercase().contains("<script"),
        "{}",
        r.body
    );
    for (caption, tags) in [
        ("columns", vec!["type", "default", "colprop"]),
        ("foreign keys out", vec!["fkname"]),
        ("sample queries", vec!["qtitle", "qsql"]),
        ("glossary terms", vec!["term"]),
        ("code links", vec!["path", "explanation", "linkproposal"]),
        ("pending proposals", vec!["proposal"]),
    ] {
        let text = section(&r.body, caption);
        for tag in tags {
            assert!(text.contains(&evil_escaped(tag)), "{caption} {tag}: {text}");
        }
    }
    // A table property, and a relation that names the table.
    assert!(section(&r.body, "table").contains(&evil_escaped("prop")));
    assert!(section(&r.body, "relations").contains(SCRIPT_ESCAPED));
    // The table the key comes in to shows the other end escaped, too.
    let r = get(
        addr,
        &format!("/ui/table?id={customers}"),
        "localhost",
        None,
    )
    .await;
    assert!(!r.body.to_ascii_lowercase().contains("<script"));
    assert!(section(&r.body, "foreign keys in").contains(&evil_escaped("fkname")));
}

#[tokio::test]
async fn the_browse_pages_need_a_session_when_there_is_a_token() {
    let addr = serve_store(acme_store(), Some(TOKEN)).await;
    for path in ["/ui/table?ref=acme%3Amain.orders", "/ui?source=acme"] {
        let r = get(addr, path, "localhost", None).await;
        assert_eq!(r.status, 303, "{path}");
        assert_eq!(r.header("location"), Some("/ui/login"));
    }
    let pair = login(addr).await;
    let r = get_with_cookie(addr, "/ui/table?ref=acme%3Amain.orders", &pair).await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("action=\"/ui/logout\""));
}

#[tokio::test]
async fn a_store_error_is_a_500_with_no_detail() {
    let store = Arc::new(Mutex::new(acme_store()));
    let poisoned = store.clone();
    let _ = std::thread::spawn(move || {
        let _guard = poisoned.lock().unwrap();
        panic!("poison the store lock");
    })
    .join();
    let addr = serve_shared(store, None).await;
    for path in ["/ui", "/ui?source=acme", "/ui/table?ref=acme%3Amain.orders"] {
        let r = get(addr, path, "localhost", None).await;
        assert_eq!(r.status, 500, "{path}");
        assert_security_headers(&r);
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert!(!r.body.contains("poison"), "{path}: {}", r.body);
    }
}

const OWN_COLUMNS: [&str; 4] = [
    "col_plain",
    "col_blank",
    "col_dotted_name",
    "col_dotted_schema",
];

/// One source whose table names the reference resolver cannot tell apart:
/// a trailing blank, a dot inside a name, and the same dotted path read as
/// another schema and table. Each table has a column of its own.
fn awkward_store() -> Store {
    use schemacard::model::{ForeignKey, Snapshot};
    let mut store = Store::open_in_memory().unwrap();
    let id = store.add_source("odd", "sqlite", b"sealed").unwrap();
    let table = |schema: &str, name: &str, column: &str| {
        let mut table = shop_table(name, &["id", column]);
        table.schema = schema.into();
        table
    };
    let snapshot = Snapshot {
        tables: vec![
            table("main", "orders", OWN_COLUMNS[0]),
            table("main", "orders ", OWN_COLUMNS[1]),
            table("main", "a.b", OWN_COLUMNS[2]),
            table("main.a", "b", OWN_COLUMNS[3]),
        ],
        foreign_keys: vec![ForeignKey {
            name: "dotted_to_blank".into(),
            from_schema: "main".into(),
            from_table: "a.b".into(),
            from_columns: vec![OWN_COLUMNS[2].into()],
            to_schema: "main".into(),
            to_table: "orders ".into(),
            to_columns: vec!["id".into()],
        }],
    };
    store.apply_snapshot(id, 0, &snapshot).unwrap();
    store
}

/// The id and own column of each table of `awkward_store`, from the store.
fn awkward_ids(store: &Store) -> Vec<(i64, &'static str)> {
    let tables: Vec<_> = (1..100)
        .filter_map(|id| store.object_by_id(id).ok())
        .filter(|o| o.kind == "table")
        .collect();
    assert_eq!(tables.len(), 4);
    tables
        .iter()
        .map(|t| {
            let column = match (t.schema.as_str(), t.table.as_str()) {
                ("main", "orders") => 0,
                ("main", "orders ") => 1,
                ("main", "a.b") => 2,
                ("main.a", "b") => 3,
                other => panic!("{other:?}"),
            };
            (t.id, OWN_COLUMNS[column])
        })
        .collect()
}

#[tokio::test]
async fn a_table_link_opens_exactly_that_table_whatever_its_name() {
    let store = awkward_store();
    let tables = awkward_ids(&store);
    let addr = serve_store(store, None).await;
    let source = get(addr, "/ui?source=odd", "localhost", None).await;
    assert_eq!(source.status, 200);
    let nav = nav_of(&source.body);
    let pane = &source.body[source.body.find("<main").unwrap()..];
    for (id, own) in &tables {
        let href = format!("href=\"/ui/table?id={id}\"");
        assert!(nav.contains(&href), "{href} in {nav}");
        assert!(pane.contains(&href), "{href} in {pane}");
        let r = get(addr, &format!("/ui/table?id={id}"), "localhost", None).await;
        assert_eq!(r.status, 200, "{id}");
        let columns = section(&r.body, "columns");
        for column in OWN_COLUMNS {
            assert_eq!(columns.contains(column), column == *own, "{id} {column}");
        }
    }
    // Nothing else in the nav or the pane links a table.
    assert_eq!(nav.matches("/ui/table?").count(), 4, "{nav}");
    assert_eq!(pane.matches("/ui/table?").count(), 4, "{pane}");
    // The key out of "a.b" links the blank-named table by its id.
    let id_of = |own: &str| tables.iter().find(|(_, c)| *c == own).unwrap().0;
    let r = get(
        addr,
        &format!("/ui/table?id={}", id_of("col_dotted_name")),
        "localhost",
        None,
    )
    .await;
    let keys = section(&r.body, "foreign keys out");
    assert!(
        keys.contains(&format!("href=\"/ui/table?id={}\"", id_of("col_blank"))),
        "{keys}"
    );
    // And the key comes in to it from the dotted table.
    let r = get(
        addr,
        &format!("/ui/table?id={}", id_of("col_blank")),
        "localhost",
        None,
    )
    .await;
    let keys = section(&r.body, "foreign keys in");
    assert!(
        keys.contains(&format!(
            "href=\"/ui/table?id={}\"",
            id_of("col_dotted_name")
        )),
        "{keys}"
    );
}

#[tokio::test]
async fn a_table_page_shows_no_key_of_a_table_whose_name_joins_like_its_own() {
    let store = awkward_store();
    let tables = awkward_ids(&store);
    let addr = serve_store(store, None).await;
    let id = tables
        .iter()
        .find(|(_, c)| *c == "col_dotted_schema")
        .unwrap()
        .0;
    let r = get(addr, &format!("/ui/table?id={id}"), "localhost", None).await;
    assert_eq!(r.status, 200);
    assert!(!r.body.contains("<caption>foreign keys"), "{}", r.body);
    assert!(!r.body.contains("dotted_to_blank"), "{}", r.body);
}

#[tokio::test]
async fn the_table_page_takes_an_id_first_and_a_ref_for_a_typed_url() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let customers = table_id(&store, "acme:customers");
    let column = store
        .resolve_target(None, Some("acme:orders"), Some("id"))
        .unwrap()
        .id;
    let source = store.resolve(Some("acme"), "").unwrap().id;
    let addr = serve_store(store, None).await;
    // With both, the id wins.
    let r = get(
        addr,
        &format!("/ui/table?id={orders}&ref=acme%3Amain.customers"),
        "localhost",
        None,
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("<h1 class=\"ref\">acme:main.orders</h1>"));
    // A bad id is a 404 in the layout, even beside a good ref.
    for id in [
        "abc".to_string(),
        "".to_string(),
        "-1".to_string(),
        "999999".to_string(),
        "99999999999999999999".to_string(),
        column.to_string(),
        source.to_string(),
    ] {
        for path in [
            format!("/ui/table?id={id}"),
            format!("/ui/table?id={id}&ref=acme%3Amain.customers"),
        ] {
            let r = get(addr, &path, "localhost", None).await;
            assert_eq!(r.status, 404, "{path}");
            assert_security_headers(&r);
            assert_eq!(r.header("cache-control"), Some("no-store"), "{path}");
            assert!(r.body.contains("<nav"), "{path}");
        }
    }
    let r = get(
        addr,
        &format!("/ui/table?id={customers}"),
        "localhost",
        None,
    )
    .await;
    assert_eq!(r.status, 200);
}

#[tokio::test]
async fn the_new_routes_refuse_a_foreign_or_malformed_host() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let addr = serve_store(store, None).await;
    for path in [
        "/ui?source=acme".to_string(),
        format!("/ui/table?id={orders}"),
        "/ui/table?ref=acme%3Amain.orders".to_string(),
    ] {
        for host in ["evil.example", "evil.example:8080"] {
            let r = get(addr, &path, host, None).await;
            assert_eq!(r.status, 403, "{path} {host}");
            assert_security_headers(&r);
            assert!(!r.body.contains("orders"), "{path} {host}");
        }
        let r = get(addr, &path, "bad host", None).await;
        assert_eq!(r.status, 400, "{path}");
        assert_security_headers(&r);
        assert_eq!(get(addr, &path, "localhost", None).await.status, 200);
    }
}

#[tokio::test]
async fn an_unreadable_query_string_is_no_parameter_not_a_plain_error() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let addr = serve_store(store, None).await;
    for path in ["/ui?source=acme&source=ledger".to_string()] {
        let r = get(addr, &path, "localhost", None).await;
        assert_eq!(r.status, 200, "{path}");
        assert_security_headers(&r);
        assert_eq!(r.header("cache-control"), Some("no-store"), "{path}");
        assert!(r.body.contains("pick a source"), "{path}: {}", r.body);
        assert!(r.body.contains("<nav"), "{path}");
    }
    for path in [
        "/ui/table?ref=acme%3Amain.orders&ref=acme%3Amain.customers".to_string(),
        format!("/ui/table?id={orders}&id={orders}"),
    ] {
        let r = get(addr, &path, "localhost", None).await;
        assert_eq!(r.status, 404, "{path}");
        assert_security_headers(&r);
        assert_eq!(r.header("cache-control"), Some("no-store"), "{path}");
        assert!(r.header("content-type").unwrap().starts_with("text/html"));
        assert!(r.body.contains("<nav"), "{path}: {}", r.body);
        assert!(!r.body.contains("duplicate"), "{path}: {}", r.body);
    }
}

// ----- search (U2b) -----

/// The `<tr>` of a results table that holds `needle`.
fn row_with<'a>(body: &'a str, needle: &str) -> &'a str {
    let at = body
        .find(needle)
        .unwrap_or_else(|| panic!("no {needle:?} in {body}"));
    let start = body[..at].rfind("<tr>").expect("a row start");
    let end = at + body[at..].find("</tr>").expect("a row end");
    &body[start..end]
}

#[tokio::test]
async fn search_results_link_tables_and_columns_by_id_and_terms_to_their_page() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let addr = serve_store(store, None).await;
    let r = get(addr, "/ui/search?q=total+cents", "localhost", None).await;
    assert_eq!(r.status, 200);
    assert_security_headers(&r);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert!(r.header("content-type").unwrap().starts_with("text/html"));
    assert!(r.body.contains("<nav"));
    let main = &r.body[r.body.find("<main").unwrap()..];
    let table = row_with(main, ">acme:main.orders<");
    assert!(
        table.contains(&format!("href=\"/ui/table?id={orders}\"")),
        "{table}"
    );
    assert!(table.contains(">table<"), "{table}");
    let column = row_with(main, ">acme:main.orders.total_cents<");
    assert!(
        column.contains(&format!("href=\"/ui/table?id={orders}\"")),
        "{column}"
    );
    assert!(column.contains(">column<"), "{column}");
    assert!(column.contains("<mark>"), "{column}");

    let r = get(addr, "/ui/search?q=purchase", "localhost", None).await;
    assert_eq!(r.status, 200);
    let term = row_with(&r.body, ">glossary:order<");
    assert!(term.contains(">term<"), "{term}");
    assert!(
        term.contains("href=\"/ui/glossary/term?term=order\""),
        "{term}"
    );
    assert!(term.contains("<mark>purchase</mark>"), "{term}");
}

#[tokio::test]
async fn search_can_be_limited_to_a_source() {
    let addr = serve_store(acme_store(), None).await;
    let r = get(addr, "/ui/search?q=entries", "localhost", None).await;
    assert!(r.body.contains("ledger:main.entries"));
    let r = get(addr, "/ui/search?q=entries&source=acme", "localhost", None).await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("nothing matches"), "{}", r.body);
    assert!(!r.body.contains("ledger:main.entries"));
}

#[tokio::test]
async fn search_shows_catalog_text_escaped_with_no_stray_mark() {
    let mut store = acme_store();
    let email = store
        .resolve_target(None, Some("acme:customers"), Some("email"))
        .unwrap();
    store
        .set_description(
            email.id,
            "Receipts go to [x] and see [receipts] <b>now</b>",
            "owner",
        )
        .unwrap();
    let addr = serve_store(store, None).await;

    let r = get(addr, "/ui/search?q=receipts", "localhost", None).await;
    assert_eq!(r.status, 200);
    let row = row_with(&r.body, ">acme:main.customers.email<");
    assert!(row.contains("<mark>Receipts</mark> go to [x] and"), "{row}");
    assert!(row.contains("[<mark>receipts</mark>]"), "{row}");
    assert!(row.contains("&#60;b…"), "{row}");
    assert!(!row.contains("<b>"), "{row}");
    assert_eq!(row.matches("<mark>").count(), 2, "{row}");

    // Markup in a description, a name and a reference, matched by "script".
    let r = get(addr, "/ui/search?q=script", "localhost", None).await;
    assert_eq!(r.status, 200);
    assert!(
        !r.body.to_ascii_lowercase().contains("<script"),
        "{}",
        r.body
    );
    assert!(
        r.body.contains("&#60;<mark>script</mark>&#62;"),
        "{}",
        r.body
    );
    assert!(r.body.contains("acme:main.&#60;script&#62;"), "{}", r.body);
    assert!(!r.body.contains("[<mark>"), "{}", r.body);
}

#[tokio::test]
async fn search_without_a_usable_query_shows_the_error_in_the_layout() {
    let addr = serve_store(acme_store(), None).await;
    for (path, message) in [
        ("/ui/search", "give at least one word"),
        ("/ui/search?q=", "give at least one word"),
        ("/ui/search?q=%22*%29+-", "give at least one word"),
        (
            "/ui/search?q=orders&source=elsewhere",
            "no source named elsewhere",
        ),
        // A repeated key is no query, not axum's plain-text rejection.
        ("/ui/search?q=orders&q=customers", "give at least one word"),
    ] {
        let r = get(addr, path, "localhost", None).await;
        assert_eq!(r.status, 400, "{path}");
        assert_security_headers(&r);
        assert_eq!(r.header("cache-control"), Some("no-store"), "{path}");
        assert!(r.header("content-type").unwrap().starts_with("text/html"));
        assert!(r.body.contains("<nav"), "{path}: {}", r.body);
        assert!(r.body.contains("role=\"alert\""), "{path}");
        assert!(r.body.contains(message), "{path}: {}", r.body);
        assert!(!r.body.contains("duplicate"), "{path}: {}", r.body);
    }
}

#[tokio::test]
async fn the_search_field_submits_to_search_and_keeps_the_query_escaped() {
    let addr = serve_store(acme_store(), None).await;
    let r = get(addr, "/ui", "localhost", None).await;
    assert!(r.body.contains("action=\"/ui/search\""), "{}", r.body);
    let r = get(
        addr,
        "/ui/search?q=orders%22%3E%3Cscript%3E",
        "localhost",
        None,
    )
    .await;
    assert!(
        r.body
            .contains("value=\"orders&#34;&#62;&#60;script&#62;\""),
        "{}",
        r.body
    );
    assert!(
        !r.body.to_ascii_lowercase().contains("<script"),
        "{}",
        r.body
    );
    let r = get(addr, "/ui/search?q=orders", "localhost", None).await;
    assert!(r.body.contains("value=\"orders\""), "{}", r.body);
}

#[tokio::test]
async fn search_has_the_same_auth_and_host_checks_as_the_other_pages() {
    let addr = serve_store(acme_store(), None).await;
    for host in ["evil.example", "evil.example:8080"] {
        let r = get(addr, "/ui/search?q=orders", host, None).await;
        assert_eq!(r.status, 403, "{host}");
        assert_security_headers(&r);
        assert!(!r.body.contains("orders"));
    }
    assert_eq!(
        get(addr, "/ui/search?q=orders", "bad host", None)
            .await
            .status,
        400
    );
    let addr = serve_store(acme_store(), Some(TOKEN)).await;
    let r = get(addr, "/ui/search?q=orders", "localhost", None).await;
    assert_eq!(r.status, 303);
    assert_eq!(r.header("location"), Some("/ui/login"));
    let pair = login(addr).await;
    let r = get_with_cookie(addr, "/ui/search?q=orders", &pair).await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("acme:main.orders"));
}

#[tokio::test]
async fn search_shows_at_most_fifty_hits() {
    let mut store = Store::open_in_memory().unwrap();
    let id = store.add_source("big", "sqlite", b"sealed").unwrap();
    let names: Vec<String> = (0..60).map(|i| format!("widget_{i}")).collect();
    let snapshot = schemacard::model::Snapshot {
        tables: names.iter().map(|n| shop_table(n, &["id"])).collect(),
        foreign_keys: vec![],
    };
    store.apply_snapshot(id, 0, &snapshot).unwrap();
    let addr = serve_store(store, None).await;
    let r = get(addr, "/ui/search?q=widget", "localhost", None).await;
    assert_eq!(r.status, 200);
    let main = &r.body[r.body.find("<main").unwrap()..];
    assert_eq!(main.matches("<tr><td class=\"dim\">").count(), 50);
}

/// The ids a results page links with `/ui/table?id=`, one per linked row.
fn table_links(main: &str) -> Vec<String> {
    main.split("<tr>")
        .filter_map(|row| {
            let at = row.find("href=\"/ui/table?id=")?;
            Some(row[at..].split('"').nth(1)?.to_string())
        })
        .collect()
}

#[tokio::test]
async fn a_search_hit_links_its_own_table_whatever_the_dots_and_blanks() {
    let store = awkward_store();
    let tables = awkward_ids(&store);
    let id_of = |own: &str| tables.iter().find(|(_, c)| *c == own).unwrap().0;
    let addr = serve_store(store, None).await;
    // A column hit links the table that holds it, not the one its text names.
    for own in ["col_dotted_name", "col_dotted_schema", "col_blank"] {
        let r = get(addr, &format!("/ui/search?q={own}"), "localhost", None).await;
        assert_eq!(r.status, 200, "{own}");
        let main = &r.body[r.body.find("<main").unwrap()..];
        assert_eq!(
            table_links(main),
            [format!("/ui/table?id={}", id_of(own))],
            "{own}: {main}"
        );
    }
    // A table hit links its own id: "main.a.b" names both dotted tables.
    let r = get(addr, "/ui/search?q=b", "localhost", None).await;
    let main = &r.body[r.body.find("<main").unwrap()..];
    let table_rows: Vec<&str> = main
        .split("<tr>")
        .filter(|row| row.contains(">table<"))
        .collect();
    let mut got: Vec<String> = table_rows.iter().flat_map(|row| table_links(row)).collect();
    got.sort();
    let mut want = vec![
        format!("/ui/table?id={}", id_of("col_dotted_name")),
        format!("/ui/table?id={}", id_of("col_dotted_schema")),
    ];
    want.sort();
    assert_eq!(got, want, "{main}");
}

#[tokio::test]
async fn a_source_filter_given_with_blanks_is_trimmed_before_it_is_used() {
    let addr = serve_store(acme_store(), None).await;
    let r = get(
        addr,
        "/ui/search?q=orders&source=%20acme%20",
        "localhost",
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body.contains(" hits in acme</caption>"), "{}", r.body);
    assert!(
        nav_of(&r.body).contains("<tr class=\"source open\">"),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn the_search_field_keeps_the_source_filter_only_on_a_filtered_results_page() {
    let addr = serve_store(acme_store(), None).await;
    let hidden = "<input type=\"hidden\" name=\"source\" value=\"acme\">";
    for path in [
        "/ui/search?q=orders&source=acme",
        "/ui/search?q=orders&source=%20acme",
    ] {
        let r = get(addr, path, "localhost", None).await;
        assert!(r.body.contains(hidden), "{path}: {}", r.body);
    }
    for path in [
        "/ui/search?q=orders",
        "/ui/search?q=orders&source=%20",
        "/ui",
        "/ui?source=acme",
    ] {
        let r = get(addr, path, "localhost", None).await;
        assert!(!r.body.contains("name=\"source\""), "{path}: {}", r.body);
    }
}

#[tokio::test]
async fn an_unknown_source_error_page_carries_no_source_filter() {
    let addr = serve_store(acme_store(), None).await;
    let r = get(addr, "/ui/search?q=orders&source=nosuch", "localhost", None).await;
    assert!(r.body.contains("no source named nosuch"), "{}", r.body);
    assert!(!r.body.contains("name=\"source\""), "{}", r.body);
    let r = get(addr, "/ui/search?q=orders&source=acme", "localhost", None).await;
    assert!(r.body.contains("name=\"source\""), "{}", r.body);
}

#[tokio::test]
async fn a_known_source_error_page_keeps_the_source_filter() {
    let addr = serve_store(acme_store(), None).await;
    let hidden = "<input type=\"hidden\" name=\"source\" value=\"acme\">";
    for path in [
        "/ui/search?q=!!&source=acme",
        "/ui/search?q=&source=acme",
        "/ui/search?q=!!&source=%20acme%20",
    ] {
        let r = get(addr, path, "localhost", None).await;
        assert!(r.body.contains("class=\"error\""), "{path}: {}", r.body);
        assert!(r.body.contains(hidden), "{path}: {}", r.body);
    }
}

#[tokio::test]
async fn a_source_name_with_markup_never_appears_raw() {
    let addr = serve_store(acme_store(), None).await;
    let r = get(
        addr,
        "/ui/search?q=orders&source=a%22%3Cb%3E%26c",
        "localhost",
        None,
    )
    .await;
    assert!(!r.body.contains("a\"<b>&c"), "{}", r.body);
    assert!(!r.body.contains("<b>"), "{}", r.body);
    assert!(
        r.body.contains("no source named a&#34;&#60;b&#62;&#38;c"),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn a_source_hit_links_the_source_page() {
    let mut store = acme_store();
    let id = store.add_source("ship-ment", "sqlite", b"sealed").unwrap();
    let snapshot = schemacard::model::Snapshot {
        tables: vec![shop_table("parcels", &["id"])],
        foreign_keys: vec![],
    };
    store.apply_snapshot(id, 0, &snapshot).unwrap();
    let addr = serve_store(store, None).await;
    let r = get(addr, "/ui/search?q=database", "localhost", None).await;
    assert_eq!(r.status, 200);
    let main = &r.body[r.body.find("<main").unwrap()..];
    let acme = row_with(main, ">acme<");
    assert!(acme.contains(">database<"), "{acme}");
    assert!(acme.contains("href=\"/ui?source=acme\""), "{acme}");
    let shipment = row_with(main, ">ship-ment<");
    assert!(
        shipment.contains("href=\"/ui?source=ship-ment\""),
        "{shipment}"
    );
}

// ----- describe (U3a) -----

fn form(fields: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish()
}

/// The author `annotate` stores with no `--author`: `$USER`, else "human".
fn annotate_author() -> String {
    std::env::var("USER")
        .ok()
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| "human".into())
}

async fn post_describe(addr: std::net::SocketAddr, body: &str) -> Reply {
    send(addr, "POST", "/ui/describe", Some(ORIGIN), None, body).await
}

fn description_of(store: &Arc<Mutex<Store>>, id: i64) -> Option<(String, String)> {
    let store = store.lock().unwrap();
    store
        .current_description(id)
        .unwrap()
        .map(|d| (d.text, d.author))
}

/// The version an edit form for the object would carry now: the id of the
/// approved description, empty when there is none.
fn version_of(store: &Arc<Mutex<Store>>, id: i64) -> String {
    store
        .lock()
        .unwrap()
        .current_description(id)
        .unwrap()
        .map(|d| d.id.to_string())
        .unwrap_or_default()
}

fn column_id(store: &Store, table: &str, column: &str) -> i64 {
    store
        .resolve_target(None, Some(table), Some(column))
        .unwrap()
        .id
}

#[tokio::test]
async fn the_table_view_links_an_edit_page_for_the_table_and_each_column() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let total = column_id(&store, "acme:orders", "total_cents");
    let addr = serve_store(store, None).await;
    let r = get(addr, &format!("/ui/table?id={orders}"), "localhost", None).await;
    assert_eq!(r.status, 200);
    let main = &r.body[r.body.find("<main").unwrap()..];
    let table_edit = format!("href=\"/ui/describe?id={orders}\"");
    let column_edit = format!("href=\"/ui/describe?id={total}\"");
    assert!(
        row_with(main, ">description<").contains(&table_edit),
        "{main}"
    );
    assert!(
        row_with(main, ">total_cents<").contains(&column_edit),
        "{main}"
    );
    // One link per column and one for the table.
    assert_eq!(main.matches("/ui/describe?id=").count(), 4, "{main}");
    // A table with no description still offers the link.
    let customers = table_id(&acme_store(), "acme:customers");
    let r = get(
        addr,
        &format!("/ui/table?id={customers}"),
        "localhost",
        None,
    )
    .await;
    assert!(
        r.body
            .contains(&format!("href=\"/ui/describe?id={customers}\"")),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn the_edit_page_holds_the_current_description_escaped() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let customers = table_id(&store, "acme:customers");
    let evil = table_id(&store, &format!("acme:{SCRIPT}"));
    let total = column_id(&store, "acme:orders", "total_cents");
    let shared = Arc::new(Mutex::new(store));
    let addr = serve_shared(shared.clone(), None).await;

    let r = get(
        addr,
        &format!("/ui/describe?id={orders}"),
        "localhost",
        None,
    )
    .await;
    assert_eq!(r.status, 200);
    assert_security_headers(&r);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert!(r.body.contains("<nav"));
    let main = &r.body[r.body.find("<main").unwrap()..];
    assert!(main.contains("acme:main.orders"), "{main}");
    assert!(main.contains("method=\"post\""), "{main}");
    assert!(main.contains("action=\"/ui/describe\""), "{main}");
    assert!(
        main.contains(&format!(
            "<input type=\"hidden\" name=\"id\" value=\"{orders}\">"
        )),
        "{main}"
    );
    let version = version_of(&shared, orders);
    assert!(!version.is_empty());
    assert!(
        main.contains(&format!(
            "<input type=\"hidden\" name=\"version\" value=\"{version}\">"
        )),
        "{main}"
    );
    assert!(
        main.contains("name=\"text\"") && main.contains("One purchase by a customer.</textarea>"),
        "{main}"
    );
    assert!(
        main.contains(&format!("href=\"/ui/table?id={orders}\"")),
        "{main}"
    );
    assert!(!r.body.to_ascii_lowercase().contains("<script"));

    let r = get(addr, &format!("/ui/describe?id={total}"), "localhost", None).await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("acme:main.orders.total_cents"));
    assert!(r.body.contains("Order total in cents.</textarea>"));
    // The back link goes to the table of the column.
    assert!(r.body.contains(&format!("href=\"/ui/table?id={orders}\"")));

    // No description yet: an empty textarea.
    let r = get(
        addr,
        &format!("/ui/describe?id={customers}"),
        "localhost",
        None,
    )
    .await;
    assert!(r.body.contains("></textarea>"), "{}", r.body);
    // ... and an empty version.
    assert!(
        r.body
            .contains("<input type=\"hidden\" name=\"version\" value=\"\">"),
        "{}",
        r.body
    );

    // Markup in the text and the name is escaped.
    let r = get(addr, &format!("/ui/describe?id={evil}"), "localhost", None).await;
    assert_eq!(r.status, 200);
    assert!(
        !r.body.to_ascii_lowercase().contains("<script"),
        "{}",
        r.body
    );
    assert!(
        r.body.contains(&format!("{SCRIPT_ESCAPED}</textarea>")),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn a_posted_description_is_stored_as_annotate_stores_it() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let total = column_id(&store, "acme:orders", "total_cents");
    let shared = Arc::new(Mutex::new(store));
    let addr = serve_shared(shared.clone(), None).await;

    // What `annotate` would store, on a copy of the same catalog.
    let mut reference = acme_store();
    let want_table = "  A purchase <b>by</b> a customer.\n";
    let want_column = "Total, in cents";
    reference
        .set_description(orders, want_table, &annotate_author())
        .unwrap();
    reference
        .set_description(total, want_column, &annotate_author())
        .unwrap();

    for (id, text, back) in [(orders, want_table, orders), (total, want_column, orders)] {
        let version = version_of(&shared, id);
        let r = post_describe(
            addr,
            &form(&[
                ("id", &id.to_string()),
                ("version", &version),
                ("text", text),
            ]),
        )
        .await;
        assert_eq!(r.status, 303, "{id}");
        assert_eq!(
            r.header("location"),
            Some(format!("/ui/table?id={back}").as_str())
        );
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert_security_headers(&r);
        let want = reference.current_description(id).unwrap().unwrap();
        assert_eq!(
            description_of(&shared, id),
            Some((want.text, want.author.clone())),
            "{id}"
        );
        assert_eq!(want.author, annotate_author());
    }
    // The earlier approved text is gone from the table view; the new one is
    // shown escaped.
    let r = get(addr, &format!("/ui/table?id={orders}"), "localhost", None).await;
    assert!(!r.body.contains("One purchase by a customer."));
    assert!(!r.body.contains("Order total in cents."));
    assert!(
        r.body
            .contains("A purchase &#60;b&#62;by&#60;/b&#62; a customer.")
    );
    assert!(r.body.contains("Total, in cents"));
    assert!(!r.body.contains("<b>by"));
}

#[tokio::test]
async fn a_blank_description_is_a_400_with_the_edit_page_and_stores_nothing() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let shared = Arc::new(Mutex::new(store));
    let addr = serve_shared(shared.clone(), None).await;
    let before = description_of(&shared, orders);
    assert_eq!(before.as_ref().unwrap().0, "One purchase by a customer.");
    let id = orders.to_string();
    let v = version_of(&shared, orders);
    let v = v.as_str();
    for fields in [
        vec![("id", id.as_str()), ("version", v), ("text", "")],
        vec![("id", id.as_str()), ("version", v), ("text", " \t ")],
        vec![("id", id.as_str()), ("version", v)],
    ] {
        let r = post_describe(addr, &form(&fields)).await;
        assert_eq!(r.status, 400, "{fields:?}");
        assert_security_headers(&r);
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert!(r.header("content-type").unwrap().starts_with("text/html"));
        assert!(r.body.contains("<nav"), "{}", r.body);
        assert!(r.body.contains("role=\"alert\""), "{}", r.body);
        assert!(
            r.body.contains("description must not be empty"),
            "{}",
            r.body
        );
        assert!(r.body.contains("acme:main.orders"), "{}", r.body);
        assert_eq!(description_of(&shared, orders), before);
    }
    // The typed blanks stay in the textarea.
    let r = post_describe(
        addr,
        &form(&[("id", &id), ("version", v), ("text", " \t ")]),
    )
    .await;
    assert!(r.body.contains("> \t </textarea>"), "{}", r.body);
    // A repeated text is no text.
    let body = format!("id={orders}&version={v}&text=a&text=b");
    let r = post_describe(addr, &body).await;
    assert_eq!(r.status, 400);
    assert!(!r.body.contains("duplicate"), "{}", r.body);
    assert_eq!(description_of(&shared, orders), before);
}

#[tokio::test]
async fn an_unknown_or_undescribable_object_is_a_404_in_the_layout() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let source = store.resolve(Some("acme"), "").unwrap().id;
    let shared = Arc::new(Mutex::new(store));
    let addr = serve_shared(shared.clone(), None).await;
    let before = description_of(&shared, source);
    assert!(before.is_some());
    let source = source.to_string();
    for id in [
        "999999",
        "abc",
        "",
        "-1",
        "99999999999999999999",
        source.as_str(),
    ] {
        let r = get(addr, &format!("/ui/describe?id={id}"), "localhost", None).await;
        assert_eq!(r.status, 404, "get {id:?}");
        assert_security_headers(&r);
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert!(r.header("content-type").unwrap().starts_with("text/html"));
        assert!(r.body.contains("<nav"), "{id:?}");
        let r = post_describe(addr, &form(&[("id", id), ("text", "x")])).await;
        assert_eq!(r.status, 404, "post {id:?}");
        assert_security_headers(&r);
        assert!(r.body.contains("<nav"), "{id:?}");
    }
    // No id, or a repeated one: no object, not axum's plain-text rejection.
    let repeated = format!("/ui/describe?id={orders}&id={orders}");
    for path in ["/ui/describe", repeated.as_str()] {
        let r = get(addr, path, "localhost", None).await;
        assert_eq!(r.status, 404, "{path}");
        assert!(r.body.contains("<nav"), "{path}");
        assert!(!r.body.contains("duplicate"), "{path}");
    }
    for body in [
        "text=x".to_string(),
        format!("id={orders}&id={orders}&text=x"),
    ] {
        let r = post_describe(addr, &body).await;
        assert_eq!(r.status, 404, "{body}");
        assert!(r.body.contains("<nav"), "{body}");
        assert!(!r.body.contains("duplicate"), "{body}");
    }
    assert_eq!(description_of(&shared, source.parse().unwrap()), before);
    assert_eq!(
        description_of(&shared, orders).unwrap().0,
        "One purchase by a customer."
    );
}

#[tokio::test]
async fn a_description_write_needs_an_allowed_origin_and_a_session() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let shared = Arc::new(Mutex::new(store));
    let addr = serve_shared(shared.clone(), None).await;
    let before = description_of(&shared, orders);
    let version = version_of(&shared, orders);
    let body = form(&[
        ("id", &orders.to_string()),
        ("version", &version),
        ("text", "Changed"),
    ]);
    for origin in [None, Some("http://evil.example"), Some("null")] {
        let r = send(addr, "POST", "/ui/describe", origin, None, &body).await;
        assert_eq!(r.status, 403, "{origin:?}");
        assert_security_headers(&r);
        assert_eq!(description_of(&shared, orders), before);
    }

    let shared = Arc::new(Mutex::new(acme_store()));
    let addr = serve_shared(shared.clone(), Some(TOKEN)).await;
    let r = send(addr, "POST", "/ui/describe", Some(ORIGIN), None, &body).await;
    assert_eq!(r.status, 401);
    assert_security_headers(&r);
    let r = send(addr, "POST", "/ui/describe", None, None, &body).await;
    assert_eq!(r.status, 403);
    let r = get(
        addr,
        &format!("/ui/describe?id={orders}"),
        "localhost",
        None,
    )
    .await;
    assert_eq!(r.status, 303);
    assert_eq!(r.header("location"), Some("/ui/login"));
    assert_eq!(description_of(&shared, orders), before);
    // With a session the write goes through.
    let pair = login(addr).await;
    let r = send(
        addr,
        "POST",
        "/ui/describe",
        Some(ORIGIN),
        Some(&pair),
        &body,
    )
    .await;
    assert_eq!(r.status, 303);
    assert_eq!(description_of(&shared, orders).unwrap().0, "Changed");
}

#[tokio::test]
async fn a_browser_text_with_crlf_is_stored_as_annotate_stores_it_with_lf() {
    for (typed, plain) in [
        ("line one\r\nline two", "line one\nline two"),
        ("line one\rline two", "line one\nline two"),
        ("a\r\n\r\nb\rc\nd", "a\n\nb\nc\nd"),
    ] {
        let store = acme_store();
        let orders = table_id(&store, "acme:orders");
        let mut reference = acme_store();
        reference
            .set_description(orders, plain, &annotate_author())
            .unwrap();
        let want = reference.current_description(orders).unwrap().unwrap();
        let shared = Arc::new(Mutex::new(store));
        let addr = serve_shared(shared.clone(), None).await;
        let version = version_of(&shared, orders);
        let r = post_describe(
            addr,
            &form(&[
                ("id", &orders.to_string()),
                ("version", &version),
                ("text", typed),
            ]),
        )
        .await;
        assert_eq!(r.status, 303, "{typed:?}");
        assert_eq!(
            description_of(&shared, orders),
            Some((want.text, want.author)),
            "{typed:?}"
        );
    }
}

#[tokio::test]
async fn a_save_after_another_description_was_set_is_a_409_and_stores_nothing() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let shared = Arc::new(Mutex::new(store));
    let addr = serve_shared(shared.clone(), None).await;
    let opened = version_of(&shared, orders);
    // Someone else saves meanwhile.
    shared
        .lock()
        .unwrap()
        .set_description(orders, "Newer <i>text</i>", "someone")
        .unwrap();
    let newer = version_of(&shared, orders);
    assert_ne!(opened, newer);
    let id = orders.to_string();
    let r = post_describe(
        addr,
        &form(&[
            ("id", &id),
            ("version", &opened),
            ("text", "My <b>edit</b>"),
        ]),
    )
    .await;
    assert_eq!(r.status, 409);
    assert_security_headers(&r);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert!(r.header("content-type").unwrap().starts_with("text/html"));
    assert!(r.body.contains("<nav"), "{}", r.body);
    assert!(r.body.contains("role=\"alert\""), "{}", r.body);
    assert!(r.body.contains("changed since"), "{}", r.body);
    assert!(
        r.body.contains("Newer &#60;i&#62;text&#60;/i&#62;"),
        "{}",
        r.body
    );
    assert!(
        r.body.contains("My &#60;b&#62;edit&#60;/b&#62;</textarea>"),
        "{}",
        r.body
    );
    assert!(!r.body.contains("<b>edit"), "{}", r.body);
    assert!(
        r.body.contains(&format!(
            "<input type=\"hidden\" name=\"version\" value=\"{newer}\">"
        )),
        "{}",
        r.body
    );
    assert_eq!(
        description_of(&shared, orders),
        Some(("Newer <i>text</i>".into(), "someone".into()))
    );
    assert_eq!(version_of(&shared, orders), newer);
    // The second save, with the newer version, goes through on purpose.
    let r = post_describe(
        addr,
        &form(&[("id", &id), ("version", &newer), ("text", "My edit")]),
    )
    .await;
    assert_eq!(r.status, 303);
    assert_eq!(description_of(&shared, orders).unwrap().0, "My edit");

    // A form that showed no description, posted when one exists now, is a 409.
    let customers = table_id(&shared.lock().unwrap(), "acme:customers");
    assert_eq!(version_of(&shared, customers), "");
    shared
        .lock()
        .unwrap()
        .set_description(customers, "Added meanwhile", "someone")
        .unwrap();
    let r = post_describe(
        addr,
        &form(&[
            ("id", &customers.to_string()),
            ("version", ""),
            ("text", "Mine"),
        ]),
    )
    .await;
    assert_eq!(r.status, 409);
    assert_eq!(
        description_of(&shared, customers).unwrap().0,
        "Added meanwhile"
    );
    // And the reverse: a form that showed one, posted when none is current.
    let bare = column_id(&shared.lock().unwrap(), "acme:orders", "id");
    assert_eq!(version_of(&shared, bare), "");
    let r = post_describe(
        addr,
        &form(&[
            ("id", &bare.to_string()),
            ("version", "5"),
            ("text", "Mine"),
        ]),
    )
    .await;
    assert_eq!(r.status, 409);
    assert!(r.body.contains("changed since"), "{}", r.body);
    assert!(!r.body.contains("the description now saved"), "{}", r.body);
    assert_eq!(description_of(&shared, bare), None);
}

#[tokio::test]
async fn a_save_of_the_text_already_current_writes_nothing_and_redirects() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let shared = Arc::new(Mutex::new(store));
    let addr = serve_shared(shared.clone(), None).await;
    let version = version_of(&shared, orders);
    let id = orders.to_string();
    for text in [
        "One purchase by a customer.",
        "  One purchase by a customer.\r\n",
    ] {
        let r = post_describe(
            addr,
            &form(&[("id", &id), ("version", &version), ("text", text)]),
        )
        .await;
        assert_eq!(r.status, 303, "{text:?}");
        assert_eq!(
            r.header("location"),
            Some(format!("/ui/table?id={orders}").as_str())
        );
        assert_eq!(version_of(&shared, orders), version, "{text:?}");
    }
}

#[tokio::test]
async fn a_missing_or_repeated_version_is_a_409_and_stores_nothing() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let shared = Arc::new(Mutex::new(store));
    let addr = serve_shared(shared.clone(), None).await;
    let version = version_of(&shared, orders);
    let before = description_of(&shared, orders);
    for body in [
        format!("id={orders}&text=Changed"),
        format!("id={orders}&version={version}&version={version}&text=Changed"),
    ] {
        let r = post_describe(addr, &body).await;
        assert_eq!(r.status, 409, "{body}");
        assert!(r.body.contains("<nav"), "{body}");
        assert!(r.body.contains("role=\"alert\""), "{body}");
        assert!(!r.body.contains("duplicate"), "{body}");
        assert!(r.body.contains("Changed</textarea>"), "{body}");
        assert_eq!(description_of(&shared, orders), before, "{body}");
        assert_eq!(version_of(&shared, orders), version, "{body}");
    }
}

#[tokio::test]
async fn a_store_error_on_the_describe_routes_is_a_bare_500() {
    let store = Arc::new(Mutex::new(acme_store()));
    let poisoned = store.clone();
    let _ = std::thread::spawn(move || {
        let _guard = poisoned.lock().unwrap();
        panic!("poison the store lock");
    })
    .join();
    let addr = serve_shared(store, None).await;
    let r = get(addr, "/ui/describe?id=1", "localhost", None).await;
    assert_eq!(r.status, 500);
    assert_security_headers(&r);
    assert!(!r.body.contains("poison"), "{}", r.body);
    let r = post_describe(addr, "id=1&text=x").await;
    assert_eq!(r.status, 500);
    assert!(!r.body.contains("poison"), "{}", r.body);
}

// ----- note (U3b) -----

async fn post_note(addr: std::net::SocketAddr, body: &str) -> Reply {
    send(addr, "POST", "/ui/note", Some(ORIGIN), None, body).await
}

/// The notes the table view of `table` lists, as (reference, text, author).
fn notes_of(store: &Arc<Mutex<Store>>, table: i64) -> Vec<(String, String, String)> {
    let store = store.lock().unwrap();
    let object = store.object_by_id(table).unwrap();
    store
        .describe_table(&object)
        .unwrap()
        .notes
        .into_iter()
        .map(|n| (n.reference, n.text, n.author))
        .collect()
}

#[tokio::test]
async fn the_table_view_links_an_add_note_page_for_the_table_and_each_column() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let total = column_id(&store, "acme:orders", "total_cents");
    let addr = serve_store(store, None).await;
    let r = get(addr, &format!("/ui/table?id={orders}"), "localhost", None).await;
    assert_eq!(r.status, 200);
    let main = &r.body[r.body.find("<main").unwrap()..];
    let table_link = format!("href=\"/ui/note?id={orders}\"");
    let column_link = format!("href=\"/ui/note?id={total}\"");
    assert!(main.contains(&table_link), "{main}");
    assert!(
        row_with(main, ">total_cents<").contains(&column_link),
        "{main}"
    );
    // One link per column and one for the table.
    assert_eq!(main.matches("/ui/note?id=").count(), 4, "{main}");
    assert!(main.contains("add note"), "{main}");
}

#[tokio::test]
async fn the_note_page_is_an_empty_form_naming_the_object() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let total = column_id(&store, "acme:orders", "total_cents");
    let addr = serve_store(store, None).await;
    let r = get(addr, &format!("/ui/note?id={orders}"), "localhost", None).await;
    assert_eq!(r.status, 200);
    assert_security_headers(&r);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert!(r.body.contains("<nav"));
    let main = &r.body[r.body.find("<main").unwrap()..];
    assert!(main.contains("acme:main.orders"), "{main}");
    assert!(main.contains("method=\"post\""), "{main}");
    assert!(main.contains("action=\"/ui/note\""), "{main}");
    assert!(
        main.contains(&format!(
            "<input type=\"hidden\" name=\"id\" value=\"{orders}\">"
        )),
        "{main}"
    );
    assert!(
        main.contains("name=\"text\"") && main.contains("></textarea>"),
        "{main}"
    );
    assert!(
        main.contains(&format!("href=\"/ui/table?id={orders}\"")),
        "{main}"
    );
    let r = get(addr, &format!("/ui/note?id={total}"), "localhost", None).await;
    assert_eq!(r.status, 200);
    assert!(
        r.body.contains("acme:main.orders.total_cents"),
        "{}",
        r.body
    );
    assert!(r.body.contains("></textarea>"), "{}", r.body);
    assert!(r.body.contains(&format!("href=\"/ui/table?id={orders}\"")));
}

#[tokio::test]
async fn a_posted_note_is_stored_as_note_stores_it() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let customers = table_id(&store, "acme:customers");
    let total = column_id(&store, "acme:orders", "total_cents");
    let shared = Arc::new(Mutex::new(store));
    let addr = serve_shared(shared.clone(), None).await;

    // What `note` would store, on a copy of the same catalog.
    let reference = Arc::new(Mutex::new(acme_store()));
    let cases = [
        (orders, orders, "  Refunds are <i>negative</i>.\n"),
        (total, orders, "Cents, not dollars"),
        (customers, customers, "Emails are unique"),
    ];
    for (id, back, text) in cases {
        reference
            .lock()
            .unwrap()
            .add_note(id, text, &annotate_author())
            .unwrap();
        let r = post_note(addr, &form(&[("id", &id.to_string()), ("text", text)])).await;
        assert_eq!(r.status, 303, "{id}");
        assert_eq!(
            r.header("location"),
            Some(format!("/ui/table?id={back}").as_str())
        );
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert_security_headers(&r);
    }
    for table in [orders, customers] {
        assert_eq!(notes_of(&shared, table), notes_of(&reference, table));
    }
    assert_eq!(notes_of(&shared, orders).len(), 3);
    // The notes show on the table view, escaped.
    let r = get(addr, &format!("/ui/table?id={orders}"), "localhost", None).await;
    assert!(r.body.contains("Totals are in cents."));
    assert!(
        r.body
            .contains("Refunds are &#60;i&#62;negative&#60;/i&#62;.")
    );
    assert!(r.body.contains("Cents, not dollars"));
    assert!(!r.body.contains("<i>negative"));
}

#[tokio::test]
async fn a_blank_note_is_a_400_with_the_form_and_stores_nothing() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let shared = Arc::new(Mutex::new(store));
    let addr = serve_shared(shared.clone(), None).await;
    let before = notes_of(&shared, orders);
    let id = orders.to_string();
    for fields in [
        vec![("id", id.as_str()), ("text", "")],
        vec![("id", id.as_str()), ("text", " \t ")],
        vec![("id", id.as_str())],
    ] {
        let r = post_note(addr, &form(&fields)).await;
        assert_eq!(r.status, 400, "{fields:?}");
        assert_security_headers(&r);
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert!(r.header("content-type").unwrap().starts_with("text/html"));
        assert!(r.body.contains("<nav"), "{}", r.body);
        assert!(r.body.contains("role=\"alert\""), "{}", r.body);
        assert!(r.body.contains("note must not be empty"), "{}", r.body);
        assert!(r.body.contains("acme:main.orders"), "{}", r.body);
        assert_eq!(notes_of(&shared, orders), before);
    }
    // The typed blanks stay in the textarea.
    let r = post_note(addr, &form(&[("id", &id), ("text", " \t ")])).await;
    assert!(r.body.contains("> \t </textarea>"), "{}", r.body);
}

#[tokio::test]
async fn a_note_for_an_unknown_or_unnotable_object_is_a_404_and_stores_nothing() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let source = store.resolve(Some("acme"), "").unwrap().id;
    let shared = Arc::new(Mutex::new(store));
    let addr = serve_shared(shared.clone(), None).await;
    let before = notes_of(&shared, orders);
    let source = source.to_string();
    for id in [
        "999999",
        "abc",
        "",
        "-1",
        "99999999999999999999",
        source.as_str(),
    ] {
        let r = get(addr, &format!("/ui/note?id={id}"), "localhost", None).await;
        assert_eq!(r.status, 404, "get {id:?}");
        assert_security_headers(&r);
        assert!(r.header("content-type").unwrap().starts_with("text/html"));
        assert!(r.body.contains("<nav"), "{id:?}");
        let r = post_note(addr, &form(&[("id", id), ("text", "x")])).await;
        assert_eq!(r.status, 404, "post {id:?}");
        assert_security_headers(&r);
        assert!(r.body.contains("<nav"), "{id:?}");
    }
    for body in [
        "text=x".to_string(),
        format!("id={orders}&id={orders}&text=x"),
    ] {
        let r = post_note(addr, &body).await;
        assert_eq!(r.status, 404, "{body}");
        assert!(r.body.contains("<nav"), "{body}");
    }
    assert_eq!(notes_of(&shared, orders), before);
}

#[tokio::test]
async fn a_note_write_needs_an_allowed_origin_and_a_session() {
    let store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let shared = Arc::new(Mutex::new(store));
    let addr = serve_shared(shared.clone(), None).await;
    let before = notes_of(&shared, orders);
    let body = form(&[("id", &orders.to_string()), ("text", "Changed")]);
    for origin in [None, Some("http://evil.example"), Some("null")] {
        let r = send(addr, "POST", "/ui/note", origin, None, &body).await;
        assert_eq!(r.status, 403, "{origin:?}");
        assert_security_headers(&r);
        assert_eq!(notes_of(&shared, orders), before);
    }

    let shared = Arc::new(Mutex::new(acme_store()));
    let addr = serve_shared(shared.clone(), Some(TOKEN)).await;
    let r = send(addr, "POST", "/ui/note", Some(ORIGIN), None, &body).await;
    assert_eq!(r.status, 401);
    assert_security_headers(&r);
    let r = send(addr, "POST", "/ui/note", None, None, &body).await;
    assert_eq!(r.status, 403);
    let r = get(addr, &format!("/ui/note?id={orders}"), "localhost", None).await;
    assert_eq!(r.status, 303);
    assert_eq!(r.header("location"), Some("/ui/login"));
    assert_eq!(notes_of(&shared, orders), before);
    // With a session the write goes through.
    let pair = login(addr).await;
    let r = send(addr, "POST", "/ui/note", Some(ORIGIN), Some(&pair), &body).await;
    assert_eq!(r.status, 303);
    assert_eq!(notes_of(&shared, orders).len(), before.len() + 1);
}

#[tokio::test]
async fn a_note_holding_markup_is_shown_escaped_on_the_table_view_and_the_400_page() {
    let store = acme_store();
    let evil = table_id(&store, &format!("acme:{SCRIPT}"));
    let orders = table_id(&store, "acme:orders");
    let shared = Arc::new(Mutex::new(store));
    let addr = serve_shared(shared.clone(), None).await;
    let r = post_note(
        addr,
        &form(&[("id", &orders.to_string()), ("text", SCRIPT)]),
    )
    .await;
    assert_eq!(r.status, 303);
    let r = get(addr, &format!("/ui/table?id={orders}"), "localhost", None).await;
    assert!(r.body.contains(SCRIPT_ESCAPED), "{}", r.body);
    assert!(!r.body.to_ascii_lowercase().contains("<script"));
    // The 400 page names a table whose name holds markup, and keeps the
    // typed text, both escaped.
    let r = post_note(addr, &form(&[("id", &evil.to_string()), ("text", " ")])).await;
    assert_eq!(r.status, 400, "{}", r.body);
    assert!(r.body.contains(SCRIPT_ESCAPED), "{}", r.body);
    assert!(
        !r.body.to_ascii_lowercase().contains("<script"),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn a_store_error_on_the_note_routes_is_a_bare_500() {
    let store = Arc::new(Mutex::new(acme_store()));
    let poisoned = store.clone();
    let _ = std::thread::spawn(move || {
        let _guard = poisoned.lock().unwrap();
        panic!("poison the store lock");
    })
    .join();
    let addr = serve_shared(store, None).await;
    let r = get(addr, "/ui/note?id=1", "localhost", None).await;
    assert_eq!(r.status, 500);
    assert!(!r.body.contains("poison"), "{}", r.body);
    let r = post_note(addr, "id=1&text=x").await;
    assert_eq!(r.status, 500);
    assert!(!r.body.contains("poison"), "{}", r.body);
}

// ----- review (U4a) -----

async fn post_review(addr: std::net::SocketAddr, body: &str) -> Reply {
    send(addr, "POST", "/ui/review", Some(ORIGIN), None, body).await
}

/// The pending proposals, as (id, reference, text).
fn pending_of(store: &Arc<Mutex<Store>>) -> Vec<(i64, String, String)> {
    store
        .lock()
        .unwrap()
        .pending_proposals()
        .unwrap()
        .into_iter()
        .map(|p| (p.id, p.reference, p.text))
        .collect()
}

/// The acme shop with a column proposal carrying evidence added to the two
/// proposals it has; returns the store and the ids of the three proposals,
/// oldest first (orders, the table named like markup, the column).
fn store_with_proposals() -> (Arc<Mutex<Store>>, Vec<i64>) {
    let mut store = acme_store();
    let total = column_id(&store, "acme:orders", "total_cents");
    let note = schemacard::store::NewEvidence::Note {
        text: payload("evidence"),
    };
    store
        .propose_description_with_evidence(total, &payload("column"), "agent:z", &[note])
        .unwrap();
    let ids = store
        .pending_proposals()
        .unwrap()
        .into_iter()
        .map(|p| p.id)
        .collect();
    (Arc::new(Mutex::new(store)), ids)
}

fn review_form(id: i64, action: &str) -> String {
    form(&[("id", &id.to_string()), ("action", action)])
}

#[tokio::test]
async fn the_top_bar_links_the_review_queue() {
    let addr = serve_store(acme_store(), None).await;
    for path in ["/ui", "/ui/review"] {
        let r = get(addr, path, "localhost", None).await;
        assert_eq!(r.status, 200, "{path}");
        let bar = &r.body[..r.body.find("</header>").unwrap()];
        assert!(bar.contains("<a href=\"/ui/review\">review</a>"), "{bar}");
    }
}

#[tokio::test]
async fn the_review_queue_lists_the_pending_proposals_oldest_first_escaped() {
    let (shared, ids) = store_with_proposals();
    let (orders, evil) = {
        let s = shared.lock().unwrap();
        (
            table_id(&s, "acme:orders"),
            table_id(&s, &format!("acme:{SCRIPT}")),
        )
    };
    let addr = serve_shared(shared, None).await;
    let r = get(addr, "/ui/review", "localhost", None).await;
    assert_eq!(r.status, 200);
    assert_security_headers(&r);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert!(r.body.contains("<nav"));
    let main = &r.body[r.body.find("<main").unwrap()..];
    let first = main.find("A pending text.").expect("orders proposal");
    let second = main.find(&evil_escaped("proposal")).expect("evil proposal");
    let third = main.find(&evil_escaped("column")).expect("column proposal");
    assert!(first < second && second < third, "{main}");
    // The object links to its table by id; a column links to its table.
    let orders_row = row_with(main, "A pending text.");
    assert!(
        orders_row.contains(&format!("href=\"/ui/table?id={orders}\"")),
        "{orders_row}"
    );
    assert!(
        orders_row.contains(&format!(">{}<", ids[0])),
        "{orders_row}"
    );
    let evil_row = row_with(main, &evil_escaped("proposal"));
    assert!(
        evil_row.contains(&format!("href=\"/ui/table?id={evil}\"")),
        "{evil_row}"
    );
    let column_row = row_with(main, &evil_escaped("column"));
    assert!(
        column_row.contains(&format!("href=\"/ui/table?id={orders}\"")),
        "{column_row}"
    );
    assert!(
        column_row.contains("acme:main.orders.total_cents"),
        "{column_row}"
    );
    assert!(column_row.contains("agent:z"), "{column_row}");
    assert!(
        column_row.contains(&format!("note: {}", evil_escaped("evidence"))),
        "{column_row}"
    );
    // Two buttons per row, posting the id and the action.
    for id in &ids {
        let hidden = format!("<input type=\"hidden\" name=\"id\" value=\"{id}\">");
        assert_eq!(main.matches(&hidden).count(), 2, "{main}");
    }
    // The catalog's one pending link and one pending relation have their own
    // two buttons each, `L<n>` and `R<n>` ids.
    assert_eq!(main.matches("name=\"action\" value=\"approve\"").count(), 5);
    assert_eq!(main.matches("name=\"action\" value=\"reject\"").count(), 5);
    assert!(main.contains("method=\"post\""), "{main}");
    assert!(main.contains("action=\"/ui/review\""), "{main}");
    assert!(
        !r.body.to_ascii_lowercase().contains("<script"),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn an_empty_queue_says_nothing_to_review() {
    let addr = serve_store(Store::open_in_memory().unwrap(), None).await;
    let r = get(addr, "/ui/review", "localhost", None).await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("nothing to review"), "{}", r.body);
}

#[tokio::test]
async fn approving_a_proposal_supersedes_the_approved_description() {
    let (shared, ids) = store_with_proposals();
    let orders = table_id(&shared.lock().unwrap(), "acme:orders");
    // What `review approve` does, on a copy of the same catalog.
    let (reference, _) = store_with_proposals();
    reference.lock().unwrap().review(ids[0], true).unwrap();
    let addr = serve_shared(shared.clone(), None).await;
    let r = post_review(addr, &review_form(ids[0], "approve")).await;
    assert_eq!(r.status, 303);
    assert_eq!(r.header("location"), Some("/ui/review"));
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_security_headers(&r);
    assert_eq!(
        description_of(&shared, orders).unwrap().0,
        "A pending text."
    );
    assert_eq!(
        description_of(&shared, orders),
        description_of(&reference, orders)
    );
    assert_eq!(pending_of(&shared), pending_of(&reference));
    assert_eq!(pending_of(&shared).len(), 2);
}

#[tokio::test]
async fn rejecting_a_proposal_leaves_the_description_and_drops_it_from_the_queue() {
    let (shared, ids) = store_with_proposals();
    let orders = table_id(&shared.lock().unwrap(), "acme:orders");
    let before = description_of(&shared, orders);
    let addr = serve_shared(shared.clone(), None).await;
    let r = post_review(addr, &review_form(ids[0], "reject")).await;
    assert_eq!(r.status, 303);
    assert_eq!(r.header("location"), Some("/ui/review"));
    assert_eq!(description_of(&shared, orders), before);
    let left: Vec<i64> = pending_of(&shared).into_iter().map(|p| p.0).collect();
    assert_eq!(left, ids[1..]);
    // A rejected proposal cannot be reviewed again.
    let r = post_review(addr, &review_form(ids[0], "approve")).await;
    assert_eq!(r.status, 409);
    assert_eq!(description_of(&shared, orders), before);
}

#[tokio::test]
async fn an_unknown_proposal_is_a_404_and_one_already_reviewed_a_409_with_the_queue() {
    let (shared, ids) = store_with_proposals();
    shared.lock().unwrap().review(ids[0], true).unwrap();
    let before = pending_of(&shared);
    let addr = serve_shared(shared.clone(), None).await;
    for id in ["999999", "abc", "", "-1", "99999999999999999999"] {
        let r = post_review(addr, &form(&[("id", id), ("action", "approve")])).await;
        assert_eq!(r.status, 404, "{id:?}");
        assert_security_headers(&r);
        assert!(r.header("content-type").unwrap().starts_with("text/html"));
        assert!(r.body.contains("<nav"), "{id:?}");
        assert!(r.body.contains("role=\"alert\""), "{}", r.body);
        assert!(r.body.contains(&evil_escaped("proposal")), "{}", r.body);
        assert_eq!(pending_of(&shared), before);
    }
    let r = post_review(addr, &form(&[("action", "approve")])).await;
    assert_eq!(r.status, 404);
    let r = post_review(addr, &review_form(ids[0], "reject")).await;
    assert_eq!(r.status, 409);
    assert!(r.body.contains("<nav"), "{}", r.body);
    assert!(r.body.contains("role=\"alert\""), "{}", r.body);
    assert!(r.body.contains("already approved"), "{}", r.body);
    assert!(r.body.contains(&evil_escaped("proposal")), "{}", r.body);
    assert_eq!(pending_of(&shared), before);
}

#[tokio::test]
async fn an_action_other_than_approve_or_reject_is_a_400_with_the_queue() {
    let (shared, ids) = store_with_proposals();
    let before = pending_of(&shared);
    let addr = serve_shared(shared.clone(), None).await;
    let id = ids[0].to_string();
    for fields in [
        vec![("id", id.as_str()), ("action", "delete")],
        vec![("id", id.as_str()), ("action", "")],
        vec![("id", id.as_str()), ("action", "Approve")],
        vec![("id", id.as_str())],
    ] {
        let r = post_review(addr, &form(&fields)).await;
        assert_eq!(r.status, 400, "{fields:?}");
        assert!(r.body.contains("<nav"), "{}", r.body);
        assert!(r.body.contains("role=\"alert\""), "{}", r.body);
        assert!(r.body.contains(&evil_escaped("proposal")), "{}", r.body);
        assert_eq!(pending_of(&shared), before);
    }
}

#[tokio::test]
async fn a_review_write_needs_an_allowed_origin_and_a_session() {
    let (shared, ids) = store_with_proposals();
    let before = pending_of(&shared);
    let addr = serve_shared(shared.clone(), None).await;
    let body = review_form(ids[0], "approve");
    for origin in [None, Some("http://evil.example"), Some("null")] {
        let r = send(addr, "POST", "/ui/review", origin, None, &body).await;
        assert_eq!(r.status, 403, "{origin:?}");
        assert_security_headers(&r);
        assert_eq!(pending_of(&shared), before);
    }

    let (shared, ids) = store_with_proposals();
    let addr = serve_shared(shared.clone(), Some(TOKEN)).await;
    let body = review_form(ids[0], "approve");
    let r = send(addr, "POST", "/ui/review", Some(ORIGIN), None, &body).await;
    assert_eq!(r.status, 401);
    let r = get(addr, "/ui/review", "localhost", None).await;
    assert_eq!(r.status, 303);
    assert_eq!(r.header("location"), Some("/ui/login"));
    assert_eq!(pending_of(&shared).len(), 3);
    let pair = login(addr).await;
    let r = send(addr, "POST", "/ui/review", Some(ORIGIN), Some(&pair), &body).await;
    assert_eq!(r.status, 303);
    assert_eq!(pending_of(&shared).len(), 2);
}

#[tokio::test]
async fn a_store_error_on_the_review_routes_is_a_bare_500() {
    let store = Arc::new(Mutex::new(acme_store()));
    let poisoned = store.clone();
    let _ = std::thread::spawn(move || {
        let _guard = poisoned.lock().unwrap();
        panic!("poison the store lock");
    })
    .join();
    let addr = serve_shared(store, None).await;
    let r = get(addr, "/ui/review", "localhost", None).await;
    assert_eq!(r.status, 500);
    assert!(!r.body.contains("poison"), "{}", r.body);
    let r = post_review(addr, "id=1&action=approve").await;
    assert_eq!(r.status, 500);
    assert!(!r.body.contains("poison"), "{}", r.body);
}

// ----- review: code links (U4b) -----

/// The acme shop with an inferred link on `orders` added to the confirmed
/// link with a waiting proposal it already has: L1 is the confirmed one, L2
/// the inferred one.
fn store_with_links() -> Arc<Mutex<Store>> {
    let mut store = acme_store();
    let repo = store.require_repo("models").unwrap().id;
    let orders = table_id(&store, "acme:orders");
    let note = schemacard::store::NewEvidence::Note {
        text: payload("inferredevidence"),
    };
    let (id, _) = store
        .link_code(
            orders,
            repo,
            "models/orders.sql",
            &payload("inferred"),
            "agent:q",
            &[note],
        )
        .unwrap();
    assert_eq!(id, 2);
    Arc::new(Mutex::new(store))
}

type LinkState = (String, String, String, Option<String>, usize, usize);

/// The links the table views show now (discarded ones are not shown):
/// (id, status, text, proposal, evidence, proposal evidence).
fn links_state(store: &Arc<Mutex<Store>>) -> Vec<LinkState> {
    let store = store.lock().unwrap();
    let mut all = Vec::new();
    for table in ["acme:orders", &format!("acme:{SCRIPT}")] {
        let table = store.resolve_table(None, table).unwrap();
        for l in store.describe_table(&table).unwrap().code_links {
            all.push((
                l.id,
                l.status,
                l.explanation,
                l.pending_proposal,
                l.evidence.len(),
                l.proposal_evidence.len(),
            ));
        }
    }
    all.sort();
    all
}

fn pending_link_ids(store: &Arc<Mutex<Store>>) -> Vec<String> {
    let store = store.lock().unwrap();
    store
        .pending_links()
        .unwrap()
        .into_iter()
        .map(|l| l.id)
        .collect()
}

/// The hash the review forms of a link post: of its waiting proposal, else its text.
fn shown_hash(store: &Arc<Mutex<Store>>, id: &str) -> String {
    schemacard::store::text_hash(&shown_text(store, id))
}

/// The text the review forms of a link stand for: its waiting proposal, else its text.
fn shown_text(store: &Arc<Mutex<Store>>, id: &str) -> String {
    let store = store.lock().unwrap();
    let link = store
        .pending_links()
        .unwrap()
        .into_iter()
        .find(|l| l.id == id)
        .unwrap();
    link.pending_proposal.unwrap_or(link.explanation)
}

#[tokio::test]
async fn the_review_queue_lists_the_pending_links_escaped_below_the_proposals() {
    let shared = store_with_links();
    let (orders, evil) = {
        let s = shared.lock().unwrap();
        (
            table_id(&s, "acme:orders"),
            table_id(&s, &format!("acme:{SCRIPT}")),
        )
    };
    let addr = serve_shared(shared, None).await;
    let r = get(addr, "/ui/review", "localhost", None).await;
    assert_eq!(r.status, 200);
    let main = &r.body[r.body.find("<main").unwrap()..];
    assert!(!main.contains("nothing to review"), "{main}");
    assert!(main.contains("02 description proposals"), "{main}");
    assert!(main.contains("02 code links"), "{main}");
    // The links come after the proposals, the oldest first.
    let proposals = main.find("A pending text.").unwrap();
    let confirmed = main.find(&evil_escaped("explanation")).unwrap();
    let inferred = main.find(&evil_escaped("inferred")).unwrap();
    assert!(proposals < confirmed && confirmed < inferred, "{main}");

    let inferred_row = row_with(main, &evil_escaped("inferred"));
    assert!(inferred_row.contains(">L2<"), "{inferred_row}");
    assert!(
        inferred_row.contains(&format!("href=\"/ui/table?id={orders}\"")),
        "{inferred_row}"
    );
    assert!(inferred_row.contains("acme:main.orders"), "{inferred_row}");
    assert!(
        inferred_row.contains("models:models/orders.sql"),
        "{inferred_row}"
    );
    assert!(inferred_row.contains(">inferred<"), "{inferred_row}");
    assert!(inferred_row.contains("agent:q"), "{inferred_row}");
    assert!(
        inferred_row.contains(&format!("note: {}", evil_escaped("inferredevidence"))),
        "{inferred_row}"
    );

    // A confirmed link with a waiting proposal: both texts, both evidences.
    let confirmed_row = row_with(main, &evil_escaped("explanation"));
    assert!(confirmed_row.contains(">L1<"), "{confirmed_row}");
    assert!(
        confirmed_row.contains(&format!("href=\"/ui/table?id={evil}\"")),
        "{confirmed_row}"
    );
    assert!(
        confirmed_row.contains(&evil_escaped("path")),
        "{confirmed_row}"
    );
    assert!(confirmed_row.contains(">confirmed<"), "{confirmed_row}");
    assert!(
        confirmed_row.contains(&evil_escaped("linkproposal")),
        "{confirmed_row}"
    );
    assert!(confirmed_row.contains("agent:y"), "{confirmed_row}");
    assert!(confirmed_row.contains("note: a"), "{confirmed_row}");
    assert!(confirmed_row.contains("note: b"), "{confirmed_row}");

    // Confirm and discard post the `L<n>` id with the same action values.
    for id in ["L1", "L2"] {
        let hidden = format!("<input type=\"hidden\" name=\"id\" value=\"{id}\">");
        assert_eq!(main.matches(&hidden).count(), 2, "{main}");
    }
    // Both forms of a link post the hash of the text the row shows for review.
    for (id, shown) in [("L1", "linkproposal"), ("L2", "inferred")] {
        let hidden = format!(
            "<input type=\"hidden\" name=\"hash\" value=\"{}\">",
            schemacard::store::text_hash(&payload(shown))
        );
        let row = row_with(main, &format!(">{id}<"));
        assert_eq!(row.matches(&hidden).count(), 2, "{row}");
    }
    assert!(main.contains(">confirm</button>"), "{main}");
    assert!(main.contains(">discard</button>"), "{main}");
    assert!(
        !r.body.to_ascii_lowercase().contains("<script"),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn nothing_to_review_needs_both_lists_empty() {
    // Links only: no proposal is pending.
    let mut store = acme_store();
    for p in store.pending_proposals().unwrap() {
        store.review(p.id, false).unwrap();
    }
    let addr = serve_store(store, None).await;
    let r = get(addr, "/ui/review", "localhost", None).await;
    assert!(!r.body.contains("nothing to review"), "{}", r.body);
    assert!(r.body.contains("01 code links"), "{}", r.body);
    assert!(!r.body.contains("description proposals"), "{}", r.body);
}

#[tokio::test]
async fn confirming_or_discarding_an_inferred_link_does_what_the_cli_review_does() {
    for (action, approve) in [("approve", true), ("reject", false)] {
        let shared = store_with_links();
        let reference = store_with_links();
        reference.lock().unwrap().review_link(2, approve).unwrap();
        let addr = serve_shared(shared.clone(), None).await;
        let hash = shown_hash(&shared, "L2");
        let r = post_review(
            addr,
            &form(&[("id", "L2"), ("action", action), ("hash", &hash)]),
        )
        .await;
        assert_eq!(r.status, 303, "{action}");
        assert_eq!(r.header("location"), Some("/ui/review"));
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert_security_headers(&r);
        assert_eq!(links_state(&shared), links_state(&reference), "{action}");
        assert_eq!(pending_link_ids(&shared), ["L1"], "{action}");
        let state = links_state(&shared);
        let inferred: Vec<_> = state.iter().filter(|l| l.0 == "L2").collect();
        if approve {
            assert_eq!(inferred[0].1, "confirmed");
        } else {
            assert!(inferred.is_empty(), "discarded links are not listed");
            let err = shared.lock().unwrap().review_link(2, true).unwrap_err();
            assert!(err.to_string().contains("already discarded"), "{err}");
        }
    }
}

#[tokio::test]
async fn confirming_or_discarding_a_waiting_link_proposal_takes_or_rejects_it() {
    for (action, approve) in [("approve", true), ("reject", false)] {
        let shared = store_with_links();
        let reference = store_with_links();
        reference.lock().unwrap().review_link(1, approve).unwrap();
        let addr = serve_shared(shared.clone(), None).await;
        let hash = shown_hash(&shared, "L1");
        let r = post_review(
            addr,
            &form(&[("id", "L1"), ("action", action), ("hash", &hash)]),
        )
        .await;
        assert_eq!(r.status, 303, "{action}");
        assert_eq!(links_state(&shared), links_state(&reference), "{action}");
        assert_eq!(pending_link_ids(&shared), ["L2"], "{action}");
        let state = links_state(&shared);
        let link = state.iter().find(|l| l.0 == "L1").unwrap();
        assert_eq!(link.1, "confirmed");
        assert_eq!(link.3, None);
        let expected = if approve {
            "linkproposal"
        } else {
            "explanation"
        };
        assert_eq!(link.2, payload(expected), "{action}");
    }
}

#[tokio::test]
async fn an_unknown_link_is_a_404_and_one_with_nothing_waiting_a_409_with_the_queue() {
    let shared = store_with_links();
    shared.lock().unwrap().review_link(1, false).unwrap();
    shared.lock().unwrap().review_link(2, true).unwrap();
    let addr = serve_shared(shared.clone(), None).await;
    let state = links_state(&shared);
    let texts = std::collections::HashMap::from([
        ("L1", schemacard::store::text_hash(&payload("explanation"))),
        ("L2", schemacard::store::text_hash(&payload("inferred"))),
    ]);
    for id in ["L999", "l999", "L0", "L-1", "L", "Labc"] {
        let r = post_review(addr, &form(&[("id", id), ("action", "approve")])).await;
        assert_eq!(r.status, 404, "{id:?}");
        assert_security_headers(&r);
        assert!(r.body.contains("<nav"), "{id:?}");
        assert!(r.body.contains("role=\"alert\""), "{}", r.body);
        assert_eq!(links_state(&shared), state);
    }
    let r = post_review(addr, &form(&[("id", "L999"), ("action", "approve")])).await;
    assert!(r.body.contains("no link with id L999"), "{}", r.body);
    // A malformed id shows the CLI's message, not one about a proposal.
    let r = post_review(addr, &form(&[("id", "Labc"), ("action", "approve")])).await;
    assert!(r.body.contains("is not a review id"), "{}", r.body);
    assert!(r.body.contains("L3 for a link"), "{}", r.body);
    assert!(!r.body.contains("no proposal with id"), "{}", r.body);
    // Confirmed, nothing waiting.
    for id in ["L1", "L2"] {
        for action in ["approve", "reject"] {
            let r = post_review(
                addr,
                &form(&[("id", id), ("action", action), ("hash", &texts[id])]),
            )
            .await;
            assert_eq!(r.status, 409, "{id} {action}");
            assert!(r.body.contains("<nav"), "{}", r.body);
            assert!(r.body.contains("role=\"alert\""), "{}", r.body);
            assert!(r.body.contains("nothing waiting"), "{}", r.body);
            assert_eq!(links_state(&shared), state);
        }
    }
}

#[tokio::test]
async fn a_link_review_of_a_changed_or_unsent_text_is_a_409_and_writes_nothing() {
    for id in ["L1", "L2"] {
        for action in ["approve", "reject"] {
            let shared = store_with_links();
            let before = links_state(&shared);
            let addr = serve_shared(shared.clone(), None).await;
            let shown = shown_text(&shared, id);
            let stale = schemacard::store::text_hash(&format!("{shown} (older)"));
            let bodies = [
                form(&[("id", id), ("action", action), ("hash", &stale)]),
                form(&[("id", id), ("action", action), ("hash", "")]),
                form(&[("id", id), ("action", action), ("hash", &shown)]),
                form(&[("id", id), ("action", action)]),
            ];
            for body in bodies {
                let r = post_review(addr, &body).await;
                assert_eq!(r.status, 409, "{id} {action} {body}");
                assert_security_headers(&r);
                assert!(r.body.contains("<nav"), "{}", r.body);
                assert!(r.body.contains("role=\"alert\""), "{}", r.body);
                assert!(
                    r.body
                        .contains(&format!("{id} changed since the page was loaded")),
                    "{}",
                    r.body
                );
                assert_eq!(links_state(&shared), before);
                assert_eq!(pending_link_ids(&shared), ["L1", "L2"]);
            }
        }
    }
}

#[tokio::test]
async fn a_link_text_with_a_nul_a_crlf_and_a_quote_is_confirmed_by_its_hash() {
    let text = "first\r\nsecond \"q\" \0 end";
    let shared = store_with_links();
    let id = {
        let mut store = shared.lock().unwrap();
        let repo = store.require_repo("models").unwrap().id;
        let orders = table_id(&store, "acme:orders");
        let note = schemacard::store::NewEvidence::Note { text: "n".into() };
        let (id, _) = store
            .link_code(orders, repo, "models/other.sql", text, "agent:z", &[note])
            .unwrap();
        id
    };
    let addr = serve_shared(shared.clone(), None).await;
    let page = get(addr, "/ui/review", "localhost", None).await;
    let hash = schemacard::store::text_hash(text);
    let row = row_with(&page.body, &format!(">L{id}<"));
    let hidden = format!("<input type=\"hidden\" name=\"hash\" value=\"{hash}\">");
    assert_eq!(row.matches(&hidden).count(), 2, "{row}");
    let r = post_review(
        addr,
        &form(&[
            ("id", &format!("L{id}")),
            ("action", "approve"),
            ("hash", &hash),
        ]),
    )
    .await;
    assert_eq!(r.status, 303, "{}", r.body);
    assert!(!pending_link_ids(&shared).contains(&format!("L{id}")));
    let state = links_state(&shared);
    let link = state.iter().find(|l| l.0 == format!("L{id}")).unwrap();
    assert_eq!(link.1, "confirmed");
}

#[tokio::test]
async fn an_inferred_link_text_replaced_after_the_page_was_loaded_is_not_reviewed_blind() {
    let shared = store_with_links();
    let addr = serve_shared(shared.clone(), None).await;
    // A newer inferred text for L2 after the page: the old text is stale.
    let old = shown_hash(&shared, "L2");
    {
        let mut store = shared.lock().unwrap();
        let repo = store.require_repo("models").unwrap().id;
        let orders = table_id(&store, "acme:orders");
        let note = schemacard::store::NewEvidence::Note { text: "n".into() };
        store
            .link_code(
                orders,
                repo,
                "models/orders.sql",
                "newer text",
                "agent:z",
                &[note],
            )
            .unwrap();
    }
    let before = links_state(&shared);
    let r = post_review(
        addr,
        &form(&[("id", "L2"), ("action", "approve"), ("hash", &old)]),
    )
    .await;
    assert_eq!(r.status, 409);
    assert_eq!(links_state(&shared), before);
    let r = post_review(
        addr,
        &form(&[
            ("id", "L2"),
            ("action", "approve"),
            ("hash", &schemacard::store::text_hash("newer text")),
        ]),
    )
    .await;
    assert_eq!(r.status, 303);
}

#[tokio::test]
async fn a_link_write_with_a_foreign_origin_is_refused_and_changes_nothing() {
    let shared = store_with_links();
    let before = links_state(&shared);
    let addr = serve_shared(shared.clone(), None).await;
    let body = form(&[("id", "L2"), ("action", "approve")]);
    for origin in [None, Some("http://evil.example"), Some("null")] {
        let r = send(addr, "POST", "/ui/review", origin, None, &body).await;
        assert_eq!(r.status, 403, "{origin:?}");
        assert_eq!(links_state(&shared), before);
        assert_eq!(pending_link_ids(&shared), ["L1", "L2"]);
    }
}

// ----- review: inferred relations (U4c) -----

/// The acme shop with a second inferred relation, whose text fields hold
/// markup: R1 is the one `acme_store` has (the script column to
/// `customers.id`), R2 is `orders.customer_id` to `products.id`.
fn store_with_relations() -> Arc<Mutex<Store>> {
    let mut store = acme_store();
    let from = store
        .resolve_target(None, Some("acme:orders"), Some("customer_id"))
        .unwrap();
    let to = store
        .resolve_target(None, Some("acme:products"), Some("id"))
        .unwrap();
    store
        .add_relation(
            &from,
            &to,
            &payload("relauthor"),
            &payload("relpath"),
            &payload("relnode"),
        )
        .unwrap();
    Arc::new(Mutex::new(store))
}

/// The hash the review forms of a relation post: SHA-256 of its source, from,
/// to, author, evidence path and evidence node, joined by NUL bytes. Built here
/// from the fields, not with the library's hash function.
fn relation_hash_of(r: &schemacard::store::RelationView) -> String {
    let joined = [
        &r.source,
        &r.from,
        &r.to,
        &r.author,
        &r.evidence_path,
        &r.evidence_node,
    ]
    .map(String::as_str)
    .join("\0");
    schemacard::store::text_hash(&joined)
}

/// The hash of the pending relation `id`, as its page row shows it.
fn shown_relation_hash(store: &Arc<Mutex<Store>>, id: &str) -> String {
    let store = store.lock().unwrap();
    let r = store
        .pending_relations()
        .unwrap()
        .into_iter()
        .find(|r| r.id == id)
        .unwrap();
    relation_hash_of(&r)
}

type RelationState = (Vec<String>, Vec<(String, String)>);

/// The pending relation ids, and (id, status) of the relations the two tables
/// show (discarded ones are not shown).
fn relations_state(store: &Arc<Mutex<Store>>) -> RelationState {
    let store = store.lock().unwrap();
    let pending = store
        .pending_relations()
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    let mut shown = Vec::new();
    for table in ["acme:orders", &format!("acme:{SCRIPT}")] {
        let table = store.resolve_table(None, table).unwrap();
        for r in store.relations_of(&table).unwrap() {
            shown.push((r.id, r.status));
        }
    }
    shown.sort();
    shown.dedup();
    (pending, shown)
}

#[tokio::test]
async fn the_review_queue_lists_the_inferred_relations_escaped_below_the_links() {
    let shared = store_with_relations();
    let (customers, products, orders, evil) = {
        let s = shared.lock().unwrap();
        (
            table_id(&s, "acme:customers"),
            table_id(&s, "acme:products"),
            table_id(&s, "acme:orders"),
            table_id(&s, &format!("acme:{SCRIPT}")),
        )
    };
    let shared_for_hash = shared.clone();
    let addr = serve_shared(shared, None).await;
    let r = get(addr, "/ui/review", "localhost", None).await;
    assert_eq!(r.status, 200);
    let main = &r.body[r.body.find("<main").unwrap()..];
    assert!(!main.contains("nothing to review"), "{main}");
    assert!(main.contains("02 inferred relations"), "{main}");
    // After the code links, the oldest relation first.
    let links = main.find("01 code links").unwrap();
    let relations = main.find("02 inferred relations").unwrap();
    assert!(links < relations, "{main}");
    assert!(
        main.find(">R1<").unwrap() < main.find(">R2<").unwrap(),
        "{main}"
    );

    let r1 = row_with(main, ">R1<");
    let r2 = row_with(main, ">R2<");
    // R1: markup in the column names; both tables are linked.
    assert!(r1.contains(">acme<"), "{r1}");
    assert!(
        r1.contains(&format!(
            "<a href=\"/ui/table?id={evil}\">main.{SCRIPT_ESCAPED}.{SCRIPT_ESCAPED}</a>"
        )),
        "{r1}"
    );
    assert!(
        r1.contains(&format!(
            "<a href=\"/ui/table?id={customers}\">main.customers.id</a>"
        )),
        "{r1}"
    );
    assert!(r1.contains("agent:x"), "{r1}");
    assert!(r1.contains("models/x.yml"), "{r1}");
    // R2: markup in author, path and node.
    assert!(
        r2.contains(&format!(
            "<a href=\"/ui/table?id={orders}\">main.orders.customer_id</a>"
        )),
        "{r2}"
    );
    assert!(
        r2.contains(&format!(
            "<a href=\"/ui/table?id={products}\">main.products.id</a>"
        )),
        "{r2}"
    );
    for tag in ["relauthor", "relpath", "relnode"] {
        assert!(r2.contains(&evil_escaped(tag)), "{tag}: {r2}");
    }
    // Confirm and discard post the `R<n>` id with the same action values and
    // the hash of what the row shows.
    for id in ["R1", "R2"] {
        let row = row_with(main, &format!(">{id}<"));
        let hash = shown_relation_hash(&shared_for_hash, id);
        for action in ["approve", "reject"] {
            let form = format!(
                "<input type=\"hidden\" name=\"id\" value=\"{id}\"><input type=\"hidden\" name=\"action\" value=\"{action}\"><input type=\"hidden\" name=\"hash\" value=\"{hash}\">"
            );
            assert_eq!(row.matches(&form).count(), 1, "{row}");
        }
        assert!(row.contains(">confirm</button>"), "{row}");
        assert!(row.contains(">discard</button>"), "{row}");
    }
    assert!(
        !r.body.to_ascii_lowercase().contains("<script"),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn nothing_to_review_needs_proposals_links_and_relations_empty() {
    // Relations only.
    let mut store = acme_store();
    for p in store.pending_proposals().unwrap() {
        store.review(p.id, false).unwrap();
    }
    for l in store.pending_links().unwrap() {
        let n: i64 = l.id[1..].parse().unwrap();
        store.review_link(n, false).unwrap();
    }
    let shared = Arc::new(Mutex::new(store));
    let addr = serve_shared(shared.clone(), None).await;
    let r = get(addr, "/ui/review", "localhost", None).await;
    assert!(!r.body.contains("nothing to review"), "{}", r.body);
    assert!(r.body.contains("01 inferred relations"), "{}", r.body);
    assert!(!r.body.contains("description proposals"), "{}", r.body);
    assert!(!r.body.contains("code links"), "{}", r.body);
    // Nothing at all.
    shared.lock().unwrap().review_relation(1, false).unwrap();
    let r = get(addr, "/ui/review", "localhost", None).await;
    assert!(r.body.contains("nothing to review"), "{}", r.body);
    assert!(!r.body.contains("inferred relations"), "{}", r.body);
}

#[tokio::test]
async fn confirming_or_discarding_a_relation_does_what_the_cli_review_does() {
    for (action, approve) in [("approve", true), ("reject", false)] {
        let shared = store_with_relations();
        let reference = store_with_relations();
        reference
            .lock()
            .unwrap()
            .review_relation(2, approve)
            .unwrap();
        let addr = serve_shared(shared.clone(), None).await;
        let (h1, h2) = (
            shown_relation_hash(&shared, "R1"),
            shown_relation_hash(&shared, "R2"),
        );
        let r = post_review(
            addr,
            &form(&[("id", "R2"), ("action", action), ("hash", &h2)]),
        )
        .await;
        assert_eq!(r.status, 303, "{action}");
        assert_eq!(r.header("location"), Some("/ui/review"));
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert_security_headers(&r);
        assert_eq!(
            relations_state(&shared),
            relations_state(&reference),
            "{action}"
        );
        let (pending, shown) = relations_state(&shared);
        assert_eq!(pending, ["R1"], "{action}");
        let r2: Vec<_> = shown.iter().filter(|r| r.0 == "R2").collect();
        if approve {
            assert_eq!(r2[0].1, "confirmed");
        } else {
            assert!(r2.is_empty(), "discarded relations are not shown");
        }
        // A lower-case id is the same relation.
        let r = post_review(
            addr,
            &form(&[("id", "r1"), ("action", action), ("hash", &h1)]),
        )
        .await;
        assert_eq!(r.status, 303, "{action}");
        assert!(relations_state(&shared).0.is_empty());
    }
}

#[tokio::test]
async fn a_relation_form_with_a_wrong_or_no_hash_is_a_409_and_writes_nothing() {
    let shared = store_with_relations();
    let addr = serve_shared(shared.clone(), None).await;
    let state = relations_state(&shared);
    let good = shown_relation_hash(&shared, "R2");
    // The hash of R1's row, a one-character change and an empty one.
    let other = shown_relation_hash(&shared, "R1");
    let changed = format!("{}0", &good[..good.len() - 1]);
    for action in ["approve", "reject"] {
        for body in [
            form(&[("id", "R2"), ("action", action), ("hash", &other)]),
            form(&[("id", "R2"), ("action", action), ("hash", &changed)]),
            form(&[("id", "R2"), ("action", action), ("hash", "")]),
            form(&[("id", "R2"), ("action", action)]),
        ] {
            let r = post_review(addr, &body).await;
            assert_eq!(r.status, 409, "{body}");
            assert_security_headers(&r);
            assert!(r.body.contains("<nav"), "{}", r.body);
            assert!(
                r.body
                    .contains("R2 changed since the page was loaded; review it again"),
                "{}",
                r.body
            );
            assert_eq!(relations_state(&shared), state, "{body}");
        }
    }
}

#[tokio::test]
async fn a_relation_that_took_over_an_id_a_stale_page_showed_is_not_reviewed() {
    use schemacard::model::Snapshot;
    let shared = store_with_relations();
    let addr = serve_shared(shared.clone(), None).await;
    // The page shows R2; then its source is removed (the relations go with it)
    // and another relation takes the id R2.
    let stale = shown_relation_hash(&shared, "R2");
    {
        let mut store = shared.lock().unwrap();
        assert!(store.remove_source("acme").unwrap());
        let acme = store.add_source("acme", "sqlite", b"sealed").unwrap();
        let snapshot = Snapshot {
            tables: vec![
                shop_table("orders", &["id", "customer_id"]),
                shop_table("products", &["id"]),
            ],
            foreign_keys: vec![],
        };
        store.apply_snapshot(acme, 0, &snapshot).unwrap();
        for (column, author) in [("id", "agent:a"), ("customer_id", "agent:b")] {
            let from = store
                .resolve_target(None, Some("acme:orders"), Some(column))
                .unwrap();
            let to = store
                .resolve_target(None, Some("acme:products"), Some("id"))
                .unwrap();
            store
                .add_relation(&from, &to, author, "models/y.yml", "y")
                .unwrap();
        }
    }
    // The script table is gone with its source, so `relations_state` does not apply.
    let pending = |store: &Arc<Mutex<Store>>| {
        let s = store.lock().unwrap();
        let rows = s.pending_relations().unwrap();
        rows.into_iter().map(|r| r.id).collect::<Vec<_>>()
    };
    assert_eq!(pending(&shared), ["R1", "R2"]);
    for action in ["approve", "reject"] {
        let r = post_review(
            addr,
            &form(&[("id", "R2"), ("action", action), ("hash", &stale)]),
        )
        .await;
        assert_eq!(r.status, 409, "{action}");
        assert_eq!(pending(&shared), ["R1", "R2"], "{action}");
    }
    // The hash of the row it holds now reviews it.
    let now = shown_relation_hash(&shared, "R2");
    let r = post_review(
        addr,
        &form(&[("id", "R2"), ("action", "approve"), ("hash", &now)]),
    )
    .await;
    assert_eq!(r.status, 303);
    assert_eq!(pending(&shared), ["R1"]);
}

#[tokio::test]
async fn an_unknown_relation_is_a_404_and_one_already_reviewed_a_409_with_the_queue() {
    let shared = store_with_relations();
    let hashes = [
        ("R1", shown_relation_hash(&shared, "R1")),
        ("R2", shown_relation_hash(&shared, "R2")),
    ];
    shared.lock().unwrap().review_relation(1, true).unwrap();
    shared.lock().unwrap().review_relation(2, false).unwrap();
    let addr = serve_shared(shared.clone(), None).await;
    let state = relations_state(&shared);
    let r = post_review(
        addr,
        &form(&[
            ("id", "R999"),
            ("action", "approve"),
            ("hash", &hashes[0].1),
        ]),
    )
    .await;
    assert_eq!(r.status, 404);
    assert_security_headers(&r);
    assert!(r.body.contains("<nav"), "{}", r.body);
    assert!(r.body.contains("role=\"alert\""), "{}", r.body);
    assert!(r.body.contains("no relation with id R999"), "{}", r.body);
    assert_eq!(relations_state(&shared), state);
    for (id, was) in [("R1", "confirmed"), ("R2", "discarded")] {
        let hash = &hashes.iter().find(|h| h.0 == id).unwrap().1;
        for action in ["approve", "reject"] {
            let r = post_review(
                addr,
                &form(&[("id", id), ("action", action), ("hash", hash)]),
            )
            .await;
            assert_eq!(r.status, 409, "{id} {action}");
            assert_security_headers(&r);
            assert!(r.body.contains("<nav"), "{}", r.body);
            assert!(r.body.contains("role=\"alert\""), "{}", r.body);
            assert!(
                r.body.contains(&format!("relation {id} is already {was}")),
                "{}",
                r.body
            );
            assert_eq!(relations_state(&shared), state);
        }
    }
}

#[tokio::test]
async fn a_relation_write_with_a_foreign_origin_is_refused_and_changes_nothing() {
    let shared = store_with_relations();
    let before = relations_state(&shared);
    let addr = serve_shared(shared.clone(), None).await;
    let body = form(&[("id", "R1"), ("action", "approve")]);
    for origin in [None, Some("http://evil.example"), Some("null")] {
        let r = send(addr, "POST", "/ui/review", origin, None, &body).await;
        assert_eq!(r.status, 403, "{origin:?}");
        assert_eq!(relations_state(&shared), before);
        assert_eq!(before.0, ["R1", "R2"]);
    }
}

// ----- glossary (U5a) -----

fn encoded(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

#[tokio::test]
async fn the_glossary_lists_every_term_a_to_z_with_its_fields_and_a_link() {
    let mut store = acme_store();
    store
        .glossary_upsert("zeta", "Last one.", "ada", &[])
        .unwrap();
    store
        .glossary_upsert("Apple", "A fruit.", "bob", &[])
        .unwrap();
    let addr = serve_store(store, None).await;
    let r = get(addr, "/ui/glossary", "localhost", None).await;
    assert_eq!(r.status, 200);
    assert_security_headers(&r);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert!(r.body.contains("<nav"));
    assert!(
        r.body.contains("<a href=\"/ui/glossary\">glossary</a>"),
        "{}",
        r.body
    );
    let main = &r.body[r.body.find("<main").unwrap()..];
    let at = |needle: &str| {
        main.find(needle)
            .unwrap_or_else(|| panic!("{needle}: {main}"))
    };
    let (script, apple, order, zeta) = (
        at(&evil_escaped("term")),
        at(">Apple<"),
        at(">order<"),
        at(">zeta<"),
    );
    assert!(script < apple && apple < order && order < zeta, "{main}");
    let row = row_with(main, ">Apple<");
    assert!(
        row.contains("href=\"/ui/glossary/term?term=Apple\""),
        "{row}"
    );
    assert!(row.contains("A fruit."), "{row}");
    assert!(row.contains(">bob<"), "{row}");
}

#[tokio::test]
async fn an_empty_glossary_says_so() {
    let addr = serve_store(Store::open_in_memory().unwrap(), None).await;
    let r = get(addr, "/ui/glossary", "localhost", None).await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("no terms yet"), "{}", r.body);
}

#[tokio::test]
async fn a_term_page_shows_its_definition_author_and_links_tables_by_id() {
    let mut store = acme_store();
    let orders = table_id(&store, "acme:orders");
    let total = store
        .resolve_target(None, Some("acme:orders"), Some("total_cents"))
        .unwrap();
    let products = table_id(&store, "acme:products");
    store
        .glossary_upsert(
            "order",
            "A purchase.",
            "owner",
            &[orders, total.id, products],
        )
        .unwrap();
    let addr = serve_store(store, None).await;
    // Matched exactly, ignoring case.
    let r = get(addr, "/ui/glossary/term?term=ORDER", "localhost", None).await;
    assert_eq!(r.status, 200);
    assert_security_headers(&r);
    assert!(r.body.contains("<nav"));
    let main = &r.body[r.body.find("<main").unwrap()..];
    assert!(main.contains("A purchase."), "{main}");
    assert!(main.contains("owner"), "{main}");
    let table = row_with(main, ">acme:main.orders<");
    assert!(
        table.contains(&format!("href=\"/ui/table?id={orders}\"")),
        "{table}"
    );
    let column = row_with(main, ">acme:main.orders.total_cents<");
    assert!(
        column.contains(&format!("href=\"/ui/table?id={orders}\"")),
        "{column}"
    );
    let other = row_with(main, ">acme:main.products<");
    assert!(
        other.contains(&format!("href=\"/ui/table?id={products}\"")),
        "{other}"
    );
    // A fuzzy match is not a term.
    let r = get(addr, "/ui/glossary/term?term=ord", "localhost", None).await;
    assert_eq!(r.status, 404);
}

#[tokio::test]
async fn a_term_page_links_a_linked_source_to_its_page() {
    let mut store = acme_store();
    let source = store.resolve(Some("acme"), "").unwrap();
    assert_eq!(source.kind, "database");
    store
        .glossary_upsert("shop", "The whole shop.", "owner", &[source.id])
        .unwrap();
    let addr = serve_store(store, None).await;
    let r = get(addr, "/ui/glossary/term?term=shop", "localhost", None).await;
    assert_eq!(r.status, 200);
    let main = &r.body[r.body.find("<main").unwrap()..];
    assert!(main.contains("The whole shop."), "{main}");
    assert!(main.contains("href=\"/ui?source=acme\""), "{main}");
}

#[tokio::test]
async fn a_dropped_linked_object_is_marked_on_the_term_page() {
    let mut store = acme_store();
    let products = table_id(&store, "acme:products");
    store
        .glossary_upsert("catalog", "What we sell.", "owner", &[products])
        .unwrap();
    let source = store.source("acme").unwrap().unwrap();
    let snapshot = schemacard::model::Snapshot {
        tables: vec![shop_table("customers", &["id", "email"])],
        foreign_keys: vec![],
    };
    store
        .apply_snapshot(source.id, source.sync_generation, &snapshot)
        .unwrap();
    let addr = serve_store(store, None).await;
    let r = get(addr, "/ui/glossary/term?term=catalog", "localhost", None).await;
    assert_eq!(r.status, 200);
    let row = row_with(&r.body, ">acme:main.products<");
    assert!(row.contains("(dropped)"), "{row}");
    assert!(
        row.contains(&format!("href=\"/ui/table?id={products}\"")),
        "{row}"
    );
}

#[tokio::test]
async fn glossary_text_is_escaped_on_the_list_the_term_page_and_the_search_hit() {
    let mut store = acme_store();
    let evil = table_id(&store, &format!("acme:{SCRIPT}"));
    store
        .glossary_upsert(
            &payload("term"),
            &payload("definition"),
            &payload("author"),
            &[evil],
        )
        .unwrap();
    let addr = serve_store(store, None).await;
    let link = format!("term={}", encoded(&payload("term")));
    for path in [
        "/ui/glossary".to_string(),
        format!("/ui/glossary/term?{link}"),
        "/ui/search?q=definition".to_string(),
    ] {
        let r = get(addr, &path, "localhost", None).await;
        assert_eq!(r.status, 200, "{path}");
        assert!(!r.body.contains("<script>"), "{path}: {}", r.body);
        assert!(r.body.contains(&evil_escaped("term")), "{path}: {}", r.body);
        // The term page does not link to itself.
        if !path.starts_with("/ui/glossary/term") {
            assert!(r.body.contains(&link), "{path}: {}", r.body);
        }
    }
    let r = get(addr, "/ui/glossary", "localhost", None).await;
    assert!(r.body.contains(&evil_escaped("definition")));
    assert!(r.body.contains(&evil_escaped("author")));
    let r = get(
        addr,
        &format!("/ui/glossary/term?{link}"),
        "localhost",
        None,
    )
    .await;
    assert!(r.body.contains(&evil_escaped("definition")));
    assert!(r.body.contains(&evil_escaped("author")));
}

#[tokio::test]
async fn an_unknown_or_missing_term_is_a_404_in_the_layout() {
    let addr = serve_store(acme_store(), None).await;
    for path in [
        "/ui/glossary/term?term=nothing",
        "/ui/glossary/term?term=",
        "/ui/glossary/term?term=+++",
        "/ui/glossary/term",
        "/ui/glossary/term?term=a&term=b",
    ] {
        let r = get(addr, path, "localhost", None).await;
        assert_eq!(r.status, 404, "{path}");
        assert_security_headers(&r);
        assert!(r.body.contains("<nav"), "{path}: {}", r.body);
        assert!(r.body.contains("role=\"alert\""), "{path}: {}", r.body);
    }
}

#[tokio::test]
async fn a_term_with_a_space_an_ampersand_or_a_hash_opens_its_page() {
    let mut store = acme_store();
    let terms = ["net sales", "r&d", "issue #1", "100%", "a+b"];
    for term in terms {
        store
            .glossary_upsert(term, &format!("About {term}."), "owner", &[])
            .unwrap();
    }
    let addr = serve_store(store, None).await;
    let list = get(addr, "/ui/glossary", "localhost", None).await;
    for term in terms {
        let href = format!("/ui/glossary/term?term={}", encoded(term));
        assert!(list.body.contains(&format!("href=\"{href}\"")), "{href}");
        let r = get(addr, &href, "localhost", None).await;
        assert_eq!(r.status, 200, "{term}");
        assert!(r.body.contains("About "), "{term}: {}", r.body);
    }
    // The search hit links the same way.
    let r = get(addr, "/ui/search?q=sales", "localhost", None).await;
    let hit = row_with(&r.body, ">glossary:net sales<");
    assert!(
        hit.contains("href=\"/ui/glossary/term?term=net+sales\""),
        "{hit}"
    );
}

#[tokio::test]
async fn the_glossary_pages_need_a_session_when_there_is_a_token() {
    let addr = serve_store(acme_store(), Some(TOKEN)).await;
    for path in ["/ui/glossary", "/ui/glossary/term?term=order"] {
        let r = get(addr, path, "localhost", None).await;
        assert_eq!(r.status, 303, "{path}");
        assert_eq!(r.header("location"), Some("/ui/login"));
    }
    let cookie = login(addr).await;
    let r = get_with_cookie(addr, "/ui/glossary/term?term=order", &cookie).await;
    assert_eq!(r.status, 200);
}

// ----- add a glossary term (U5b) -----

async fn post_term(addr: std::net::SocketAddr, fields: &[(&str, &str)]) -> Reply {
    send(
        addr,
        "POST",
        "/ui/glossary/add",
        Some(ORIGIN),
        None,
        &form(fields),
    )
    .await
}

/// A term as stored: (term, definition, author, linked references).
fn term_of(store: &Arc<Mutex<Store>>, term: &str) -> Option<(String, String, String, Vec<String>)> {
    let store = store.lock().unwrap();
    let t = store.glossary_term(term).unwrap()?;
    let linked = store
        .glossary_linked(t.id)
        .unwrap()
        .iter()
        .map(|o| o.reference())
        .collect();
    Some((t.term, t.definition, t.author, linked))
}

#[tokio::test]
async fn the_add_term_page_is_a_form_and_the_glossary_links_to_it() {
    let addr = serve_store(acme_store(), None).await;
    let r = get(addr, "/ui/glossary", "localhost", None).await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("href=\"/ui/glossary/add\""), "{}", r.body);
    let r = get(addr, "/ui/glossary/add", "localhost", None).await;
    assert_eq!(r.status, 200);
    assert_security_headers(&r);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert!(r.body.contains("<nav"));
    let main = &r.body[r.body.find("<main").unwrap()..];
    assert!(main.contains("method=\"post\""), "{main}");
    assert!(main.contains("action=\"/ui/glossary/add\""), "{main}");
    for name in ["term", "definition", "links"] {
        assert!(main.contains(&format!("name=\"{name}\"")), "{name}: {main}");
    }
}

#[tokio::test]
async fn a_valid_term_is_stored_as_glossary_add_stores_it_and_redirects_to_its_page() {
    let shared = Arc::new(Mutex::new(acme_store()));
    let addr = serve_shared(shared.clone(), None).await;
    let r = post_term(
        addr,
        &[
            ("term", "  Net Sales "),
            ("definition", "Revenue after refunds."),
            ("links", "acme:orders\r\n\r\n  acme:customers  \r\n"),
        ],
    )
    .await;
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(
        r.header("location"),
        Some("/ui/glossary/term?term=Net+Sales")
    );
    // What the CLI path stores for the same input.
    let mut cli = acme_store();
    let ids: Vec<i64> = ["acme:orders", "acme:customers"]
        .iter()
        .map(|l| cli.resolve(None, l).unwrap().id)
        .collect();
    cli.glossary_upsert(
        "  Net Sales ",
        "Revenue after refunds.",
        &annotate_author(),
        &ids,
    )
    .unwrap();
    let cli = Arc::new(Mutex::new(cli));
    let got = term_of(&shared, "net sales").expect("stored");
    assert_eq!(got, term_of(&cli, "net sales").unwrap());
    assert_eq!(got.0, "Net Sales");
    assert_eq!(got.3.len(), 2);
    let page = get(addr, "/ui/glossary/term?term=Net+Sales", "localhost", None).await;
    assert_eq!(page.status, 200);
}

#[tokio::test]
async fn a_term_that_exists_in_another_case_is_a_409_and_nothing_is_overwritten() {
    let mut store = acme_store();
    let orders = store.resolve(None, "acme:orders").unwrap().id;
    store
        .glossary_upsert("GMV", "Gross value.", "ada", &[orders])
        .unwrap();
    let shared = Arc::new(Mutex::new(store));
    let addr = serve_shared(shared.clone(), None).await;
    let before = term_of(&shared, "GMV").unwrap();
    let r = post_term(
        addr,
        &[
            ("term", "gmv"),
            ("definition", "Typed over."),
            ("links", "acme:customers"),
        ],
    )
    .await;
    assert_eq!(r.status, 409);
    assert!(r.body.contains("<nav"));
    assert!(
        r.body.contains("href=\"/ui/glossary/term?term=GMV\""),
        "{}",
        r.body
    );
    assert!(r.body.contains("Typed over."), "{}", r.body);
    assert_eq!(term_of(&shared, "GMV").unwrap(), before);
    assert_eq!(before.2, "ada");
}

#[tokio::test]
async fn an_unresolvable_link_is_a_400_with_the_typed_text_kept_and_nothing_written() {
    let shared = Arc::new(Mutex::new(acme_store()));
    let addr = serve_shared(shared.clone(), None).await;
    let r = post_term(
        addr,
        &[
            ("term", "Churn"),
            ("definition", "Lost customers."),
            ("links", "acme:orders\nacme:nowhere"),
        ],
    )
    .await;
    assert_eq!(r.status, 400);
    assert!(r.body.contains("<nav"));
    assert!(r.body.contains("value=\"Churn\""), "{}", r.body);
    assert!(r.body.contains("Lost customers."), "{}", r.body);
    assert!(r.body.contains("acme:nowhere"), "{}", r.body);
    assert!(r.body.contains("role=\"alert\""), "{}", r.body);
    assert!(term_of(&shared, "Churn").is_none());
}

#[tokio::test]
async fn a_blank_term_or_definition_is_a_400_and_nothing_is_written() {
    let shared = Arc::new(Mutex::new(acme_store()));
    let addr = serve_shared(shared.clone(), None).await;
    let before = shared.lock().unwrap().glossary_terms().unwrap().len();
    for (term, definition) in [
        ("", "Def."),
        ("   ", "Def."),
        ("Churn", ""),
        ("Churn", " \r\n "),
    ] {
        let r = post_term(addr, &[("term", term), ("definition", definition)]).await;
        assert_eq!(r.status, 400, "{term:?} {definition:?}");
        assert!(r.body.contains("role=\"alert\""), "{}", r.body);
    }
    let r = post_term(addr, &[]).await;
    assert_eq!(r.status, 400);
    assert_eq!(
        shared.lock().unwrap().glossary_terms().unwrap().len(),
        before
    );
}

#[tokio::test]
async fn typed_text_on_the_add_term_error_page_is_escaped() {
    let addr = serve_store(acme_store(), None).await;
    let r = post_term(
        addr,
        &[
            ("term", "<script>t</script>"),
            ("definition", ""),
            ("links", "<script>l</script>"),
        ],
    )
    .await;
    assert_eq!(r.status, 400);
    assert!(!r.body.contains("<script>t"), "{}", r.body);
    assert!(!r.body.contains("<script>l"), "{}", r.body);
    assert!(r.body.contains("&#60;script&#62;t"), "{}", r.body);
    assert!(r.body.contains("&#60;script&#62;l"), "{}", r.body);
    let r = post_term(
        addr,
        &[
            ("term", "x"),
            ("definition", "<script>d</script>"),
            ("links", "<b>"),
        ],
    )
    .await;
    assert_eq!(r.status, 400);
    assert!(!r.body.contains("<script>d"), "{}", r.body);
    assert!(r.body.contains("&#60;script&#62;d"), "{}", r.body);
}

#[tokio::test]
async fn an_add_term_write_needs_an_allowed_origin_and_a_session() {
    let shared = Arc::new(Mutex::new(acme_store()));
    let addr = serve_shared(shared.clone(), None).await;
    let body = form(&[("term", "Churn"), ("definition", "Lost customers.")]);
    for origin in [None, Some("http://evil.example"), Some("null")] {
        let r = send(addr, "POST", "/ui/glossary/add", origin, None, &body).await;
        assert_eq!(r.status, 403, "{origin:?}");
        assert_security_headers(&r);
        assert!(term_of(&shared, "Churn").is_none());
    }

    let shared = Arc::new(Mutex::new(acme_store()));
    let addr = serve_shared(shared.clone(), Some(TOKEN)).await;
    let r = send(addr, "POST", "/ui/glossary/add", Some(ORIGIN), None, &body).await;
    assert_eq!(r.status, 401);
    let r = get(addr, "/ui/glossary/add", "localhost", None).await;
    assert_eq!(r.status, 303);
    assert_eq!(r.header("location"), Some("/ui/login"));
    assert!(term_of(&shared, "Churn").is_none());
    let pair = login(addr).await;
    let r = send(
        addr,
        "POST",
        "/ui/glossary/add",
        Some(ORIGIN),
        Some(&pair),
        &body,
    )
    .await;
    assert_eq!(r.status, 303);
    assert!(term_of(&shared, "Churn").is_some());
}
