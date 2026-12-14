//! The web GUI under `/ui`: server-rendered pages and one embedded
//! stylesheet. No JavaScript, no external resource.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use askama::Template;
use axum::{
    Router,
    body::Bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};

const STYLE: &str = include_str!("ui/style.css");

/// No `script-src`: with `default-src 'none'` no script can run at all.
const CSP: &str = "default-src 'none'; style-src 'self'; img-src 'self'; form-action 'self'; \
                   frame-ancestors 'none'; base-uri 'none'";

/// The base layout: top bar, sources column, main pane.
#[derive(Template)]
#[template(path = "base.html")]
struct BasePage {
    /// Whether to show the logout button (only when a token is set).
    logout: bool,
}

/// A host (lowercase, no brackets) and an optional port, as rmcp compares them.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Authority {
    host: String,
    port: Option<u16>,
}

impl Authority {
    fn new(host: &str, port: Option<u16>) -> Self {
        Self {
            host: host
                .trim_matches('[')
                .trim_matches(']')
                .to_ascii_lowercase(),
            port,
        }
    }

    fn parse(value: &str) -> Option<Self> {
        // No trim: rmcp refuses a Host with surrounding blanks, so /ui does too.
        let a = axum::http::uri::Authority::try_from(value).ok()?;
        Some(Self::new(a.host(), a.port_u16()))
    }

    /// An allowed entry with a port matches only that port; one without
    /// matches any port.
    fn allows(&self, request: &Authority) -> bool {
        self.host == request.host && self.port.is_none_or(|p| request.port == Some(p))
    }
}

/// The authority of a request: the `Host` header, else the URI's own
/// authority. `None` when there is neither or the header is malformed.
fn authority_of(uri: &axum::http::Uri, headers: &axum::http::HeaderMap) -> Option<Authority> {
    match headers.get(header::HOST) {
        Some(value) => Authority::parse(value.to_str().ok()?),
        None => uri
            .authority()
            .map(|a| Authority::new(a.host(), a.port_u16())),
    }
}

/// Whether a request path belongs to the GUI.
pub(crate) fn is_ui_path(path: &str) -> bool {
    path == "/ui" || path.starts_with("/ui/")
}

/// The allowed entries as authorities. Entries are trimmed, as rmcp does
/// (the Host header is not); a bare IPv6 address is no valid authority, so
/// it is kept whole with no port.
fn allowed(entries: &[String]) -> Vec<Authority> {
    entries
        .iter()
        .map(|h| {
            let h = h.trim();
            Authority::parse(h).unwrap_or_else(|| Authority::new(h, None))
        })
        .collect()
}

/// The authority of an `Origin` header: `http://` or `https://` plus an
/// authority and nothing else (no path, userinfo or blank). `null`, a bare
/// host or any other scheme is no authority.
fn origin_authority(value: &str) -> Option<Authority> {
    let rest = ["http://", "https://"].iter().find_map(|scheme| {
        let head = value.get(..scheme.len())?;
        head.eq_ignore_ascii_case(scheme)
            .then(|| &value[scheme.len()..])
    })?;
    if rest.is_empty() || rest.contains(['/', '?', '#', '@']) || rest.contains(char::is_whitespace)
    {
        return None;
    }
    // An empty port is no authority, not "any port".
    if rest.ends_with(':') {
        return None;
    }
    let a = axum::http::uri::Authority::try_from(rest).ok()?;
    // A port that is no number is no authority, not "any port".
    let (_, tail) = rest.rsplit_once(':').unwrap_or(("", ""));
    if !tail.is_empty() && !tail.contains(']') && a.port_u16().is_none() {
        return None;
    }
    Some(Authority::new(a.host(), a.port_u16()))
}

/// The name of the session cookie.
const COOKIE: &str = "schemacard_session";

/// What the `/ui` handlers and guards share.
#[derive(Clone)]
struct Gui {
    hosts: Arc<Vec<Authority>>,
    /// The configured token, trimmed; `None` opens the GUI with no login.
    token: Option<Arc<String>>,
    /// The ids of the live sessions; gone on logout or restart.
    sessions: Arc<Mutex<HashSet<String>>>,
}

impl Gui {
    fn sessions(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the request's `Origin` is an allowed authority.
    fn origin_allowed(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .and_then(origin_authority)
            .is_some_and(|got| self.hosts.iter().any(|a| a.allows(&got)))
    }

    /// The session id the request's cookies carry, if it is a live one.
    fn session_of(&self, headers: &HeaderMap) -> Option<String> {
        let sessions = self.sessions();
        headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .find(|(name, id)| *name == COOKIE && sessions.contains(*id))
            .map(|(_, id)| id.to_string())
    }
}

/// The `/ui` routes. `allowed_hosts` is the list already normalised by the
/// caller (never empty); `token` is the trimmed `serve` token, if any. A
/// request whose authority is not allowed gets a 403, one with no usable
/// authority a 400, as `/mcp` does. The layers also wrap this router's
/// fallback, which the merged app keeps (axum 0.8): every path that matches
/// no route, under `/ui` or not, gets its 404 through the Host check and the
/// headers; the Origin and session checks skip paths outside `/ui`. Inside
/// the Host check, a write needs an allowed `Origin`, and with a token every
/// page but the login form and the stylesheet needs a session cookie from
/// that form.
pub(crate) fn router(allowed_hosts: &[String], token: Option<String>) -> Router {
    let gui = Gui {
        hosts: Arc::new(allowed(allowed_hosts)),
        token: token.map(Arc::new),
        sessions: Arc::default(),
    };
    let hosts = gui.hosts.clone();
    Router::new()
        .route("/ui", get(index))
        .route("/ui/style.css", get(style))
        .route("/ui/login", get(login_page).post(login))
        .route("/ui/logout", post(logout))
        .with_state(gui.clone())
        .layer(middleware::from_fn_with_state(gui, guard))
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let hosts = hosts.clone();
            async move {
                let mut response = match authority_of(request.uri(), request.headers()) {
                    None => StatusCode::BAD_REQUEST.into_response(),
                    Some(got) if hosts.iter().any(|a| a.allows(&got)) => next.run(request).await,
                    Some(_) => StatusCode::FORBIDDEN.into_response(),
                };
                security_headers(&mut response);
                response
            }
        }))
}

/// The Origin check on writes, then the session check when a token is set.
async fn guard(State(gui): State<Gui>, request: Request, next: Next) -> Response {
    // The merged app's fallback runs this layer too: paths outside the GUI
    // are not ours to check.
    if !is_ui_path(request.uri().path()) {
        return next.run(request).await;
    }
    let read = matches!(*request.method(), Method::GET | Method::HEAD);
    if !read && !gui.origin_allowed(request.headers()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if gui.token.is_some() {
        let path = request.uri().path();
        let open = path == "/ui/login" || path == "/ui/style.css";
        if !open && gui.session_of(request.headers()).is_none() {
            return if read {
                see_other("/ui/login")
            } else {
                StatusCode::UNAUTHORIZED.into_response()
            };
        }
    }
    next.run(request).await
}

/// A 303 to a path of the GUI.
fn see_other(to: &'static str) -> Response {
    (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, HeaderValue::from_static(to)),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
    )
        .into_response()
}

/// The login form.
#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage {
    wrong: bool,
}

fn login_form(status: StatusCode, wrong: bool) -> Response {
    match (LoginPage { wrong }).render() {
        Ok(body) => (
            status,
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            Html(body),
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn login_page(State(gui): State<Gui>) -> Response {
    if gui.token.is_none() {
        return see_other("/ui");
    }
    login_form(StatusCode::OK, false)
}

/// A new session id: 32 random bytes in hex.
fn new_session_id() -> String {
    use rand::Rng;
    use std::fmt::Write;
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes);
    bytes.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

async fn login(State(gui): State<Gui>, body: Bytes) -> Response {
    let Some(expected) = &gui.token else {
        return see_other("/ui");
    };
    let given = url::form_urlencoded::parse(&body)
        .find(|(name, _)| name == "token")
        .map(|(_, value)| value.trim().to_string())
        .unwrap_or_default();
    if !crate::mcp::constant_time_eq(given.as_bytes(), expected.as_bytes()) {
        return login_form(StatusCode::UNAUTHORIZED, true);
    }
    let id = new_session_id();
    gui.sessions().insert(id.clone());
    let mut response = see_other("/ui");
    if let Ok(cookie) = HeaderValue::from_str(&format!(
        "{COOKIE}={id}; Path=/ui; HttpOnly; SameSite=Strict"
    )) {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    response
}

async fn logout(State(gui): State<Gui>, headers: HeaderMap) -> Response {
    if gui.token.is_none() {
        return see_other("/ui");
    }
    if let Some(id) = gui.session_of(&headers) {
        gui.sessions().remove(&id);
    }
    let mut response = see_other("/ui/login");
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static(
            "schemacard_session=; Path=/ui; HttpOnly; SameSite=Strict; Max-Age=0",
        ),
    );
    response
}

/// The headers every `/ui` response carries, errors included.
pub(crate) fn security_headers(response: &mut Response) {
    let headers = response.headers_mut();
    for (name, value) in [
        ("content-security-policy", CSP),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("x-frame-options", "DENY"),
    ] {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
}

async fn index(State(gui): State<Gui>) -> Response {
    let page = BasePage {
        logout: gui.token.is_some(),
    };
    match page.render() {
        Ok(body) => (
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            Html(body),
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn style() -> Response {
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/css; charset=utf-8"),
        )],
        STYLE,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::{Authority, allowed, authority_of, origin_authority};

    #[test]
    fn an_origin_is_a_scheme_and_an_authority() {
        assert_eq!(
            origin_authority("http://Catalog.Example:8443"),
            Some(Authority::new("catalog.example", Some(8443)))
        );
        assert_eq!(
            origin_authority("https://localhost"),
            Some(Authority::new("localhost", None))
        );
        assert_eq!(
            origin_authority("http://[::1]:80"),
            Some(Authority::new("::1", Some(80)))
        );
    }

    #[test]
    fn anything_else_is_no_origin() {
        for value in [
            "",
            "null",
            "localhost",
            "//localhost",
            "ftp://localhost",
            "http://",
            "https://",
            "http://local host",
            "http://localhost/",
            "http://localhost/x",
            "http://user@localhost",
            "http://localhost?x",
            "http://localhost:notaport",
            "http://localhost:",
            "http://[::1]:",
            " http://localhost",
        ] {
            assert_eq!(origin_authority(value), None, "{value:?}");
        }
    }

    #[test]
    fn allowed_entries_are_trimmed_and_keep_their_port() {
        let entries = [" catalog.example:8443 ".to_string(), " ::1 ".to_string()];
        assert_eq!(
            allowed(&entries),
            [
                Authority::new("catalog.example", Some(8443)),
                Authority::new("::1", None)
            ]
        );
    }
    use axum::http::{HeaderMap, HeaderValue, Uri, header};

    fn host(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_str(value).unwrap());
        h
    }

    #[test]
    fn the_host_header_is_normalised() {
        let uri = Uri::from_static("/ui");
        let got = authority_of(&uri, &host("LocalHost:80")).unwrap();
        assert_eq!(got, Authority::new("localhost", Some(80)));
        let got = authority_of(&uri, &host("[::1]:8080")).unwrap();
        assert_eq!(got, Authority::new("::1", Some(8080)));
    }

    #[test]
    fn without_a_host_the_uri_authority_is_used() {
        let uri = Uri::from_static("http://Catalog.Example:8443/ui");
        let got = authority_of(&uri, &HeaderMap::new()).unwrap();
        assert_eq!(got, Authority::new("catalog.example", Some(8443)));
    }

    #[test]
    fn with_neither_there_is_no_authority() {
        let uri = Uri::from_static("/ui");
        assert!(authority_of(&uri, &HeaderMap::new()).is_none());
    }

    #[test]
    fn a_malformed_host_is_no_authority() {
        let uri = Uri::from_static("http://localhost/ui");
        assert!(authority_of(&uri, &host("bad host")).is_none());
    }
}
