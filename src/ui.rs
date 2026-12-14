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

/// The `/ui` routes. `allowed_hosts` is the list already normalised by the
/// caller (never empty); a request whose `Host` is not in it gets a 403.
pub fn router(allowed_hosts: &[String]) -> Router {
    let hosts: Arc<Vec<String>> = Arc::new(allowed_hosts.iter().map(|h| host_only(h)).collect());
    Router::new()
        .route("/ui", get(index))
        .route("/ui/style.css", get(style))
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let hosts = hosts.clone();
            async move {
                let allowed = request
                    .headers()
                    .get(header::HOST)
                    .and_then(|v| v.to_str().ok())
                    .map(host_only)
                    .is_some_and(|h| hosts.iter().any(|a| a.eq_ignore_ascii_case(&h)));
                let mut response = if allowed {
                    next.run(request).await
                } else {
                    StatusCode::FORBIDDEN.into_response()
                };
                security_headers(&mut response);
                response
            }
        }))
}

/// The host of a `Host` header value without its port: `localhost:80`,
/// `[::1]:8080` and `::1` give `localhost`, `::1` and `::1`.
fn host_only(value: &str) -> String {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest).to_string();
    }
    match value.split_once(':') {
        // More than one colon is a bare IPv6 address, not host:port.
        Some((host, port)) if !port.contains(':') => host.to_string(),
        _ => value.to_string(),
    }
}

fn security_headers(response: &mut Response) {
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
    use super::host_only;

    #[test]
    fn the_port_is_stripped() {
        assert_eq!(host_only("localhost:8080"), "localhost");
        assert_eq!(host_only("[::1]:8080"), "::1");
        assert_eq!(host_only("[::1]"), "::1");
        assert_eq!(host_only("::1"), "::1");
        assert_eq!(host_only(" 127.0.0.1 "), "127.0.0.1");
    }
}
