//! The web GUI under `/ui`: server-rendered pages and one embedded
//! stylesheet. No JavaScript, no external resource.

use std::sync::Arc;

use askama::Template;
use axum::{
    Router,
    extract::Request,
    http::{HeaderName, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
};

const STYLE: &str = include_str!("ui/style.css");

/// No `script-src`: with `default-src 'none'` no script can run at all.
const CSP: &str = "default-src 'none'; style-src 'self'; img-src 'self'; form-action 'self'; \
                   frame-ancestors 'none'; base-uri 'none'";

/// The base layout: top bar, sources column, main pane.
#[derive(Template)]
#[template(path = "base.html")]
struct BasePage;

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

/// The `/ui` routes. `allowed_hosts` is the list already normalised by the
/// caller (never empty). A request whose authority is not allowed gets a
/// 403, one with no usable authority a 400, as `/mcp` does. The layer also
/// wraps this router's fallback, which the merged app keeps (axum 0.8):
/// every path that matches no route, under `/ui` or not, gets its 404
/// through the same check and headers.
pub(crate) fn router(allowed_hosts: &[String]) -> Router {
    let hosts = Arc::new(allowed(allowed_hosts));
    Router::new()
        .route("/ui", get(index))
        .route("/ui/style.css", get(style))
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

async fn index() -> Response {
    match BasePage.render() {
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
    use super::{Authority, allowed, authority_of};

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
