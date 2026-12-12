//! A read-only BigQuery client: `GET` requests to the REST API v2 with a
//! bearer token, and, for a service-account key, one `POST` of a signed JWT
//! to Google's token endpoint. There are no redirects, no proxies, a 30 s
//! limit per request, and a size limit on every answer.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use reqwest::{StatusCode, Url};
use serde::Deserialize;
use serde_json::Value;

use super::auth::{self, TOKEN_ENDPOINT};
use super::config::{Auth, BigQueryConfig};
use crate::s3::client::{ReadError, read_capped};

/// The largest answer read; a table with 10,000 columns is about 2 MiB.
pub const MAX_ANSWER_BYTES: usize = 8 << 20;
/// The most of an error answer read for its reason and message.
const MAX_ERROR_BYTES: usize = 64 << 10;
/// Items asked for per page of a list.
const PAGE_SIZE: usize = 1000;

pub struct BigQueryClient {
    http: reqwest::Client,
    cfg: BigQueryConfig,
    bearer: HeaderValue,
}

impl BigQueryClient {
    /// Builds the client and, for a key, gets its access token.
    pub async fn connect(cfg: BigQueryConfig) -> Result<Self> {
        Self::connect_with(cfg, TOKEN_ENDPOINT).await
    }

    /// As [`connect`](Self::connect), with another token endpoint (tests).
    pub(crate) async fn connect_with(cfg: BigQueryConfig, token_url: &str) -> Result<Self> {
        let token_url =
            Url::parse(token_url).map_err(|_| anyhow!("the token endpoint is not a URL"))?;
        let http = reqwest::Client::builder()
            .https_only(!cfg.plain_http && token_url.scheme() == "https")
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("schemacard/", env!("CARGO_PKG_VERSION")))
            // No proxy from the environment: the token goes only to Google
            // or the endpoint the URL names.
            .no_proxy()
            .build()
            .map_err(|_| anyhow!("the HTTPS client for BigQuery cannot be set up"))?;
        let token = match &cfg.auth {
            Auth::Token(t) => t.clone(),
            Auth::Key(key) => {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|_| anyhow!("the system clock is before 1970"))?
                    .as_secs();
                exchange(&http, token_url, &auth::jwt(key, now)?).await?
            }
        };
        let mut bearer = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| anyhow!("the access token holds characters a header cannot carry"))?;
        bearer.set_sensitive(true);
        Ok(Self { http, cfg, bearer })
    }

    pub fn config(&self) -> &BigQueryConfig {
        &self.cfg
    }

    /// `GET` of `/bigquery/v2/projects/PROJECT/<segments>`; `what` names
    /// the object in errors, such as "dataset shop".
    pub async fn get(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
        what: &str,
    ) -> Result<Value> {
        let mut url = self.cfg.endpoint.clone();
        url.path_segments_mut()
            .map_err(|_| anyhow!("the endpoint cannot carry a path"))?
            .clear()
            .extend(["bigquery", "v2", "projects", self.cfg.project.as_str()])
            .extend(segments);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut resp = self
            .http
            .get(url)
            .header(AUTHORIZATION, self.bearer.clone())
            .send()
            .await
            .map_err(|e| self.network_error(&e))?;
        let status = resp.status();
        if !status.is_success() {
            let body = read_capped(&mut resp, MAX_ERROR_BYTES, true)
                .await
                .unwrap_or_default();
            return Err(self.status_error(status, &body, what));
        }
        let body = read_capped(&mut resp, MAX_ANSWER_BYTES, false)
            .await
            .map_err(|e| match e {
                ReadError::TooLarge => {
                    anyhow!("BigQuery's answer for {what} is larger than {MAX_ANSWER_BYTES} bytes")
                }
                ReadError::Network(e) => self.network_error(&e),
            })?;
        serde_json::from_slice(&body)
            .map_err(|_| anyhow!("BigQuery's answer for {what} is not the JSON expected"))
    }

    /// Every item of a paged list, from the array `items` of each page.
    /// More than `max` items is an error, never a shortened list.
    pub async fn list(
        &self,
        segments: &[&str],
        items: &str,
        max: usize,
        what: &str,
    ) -> Result<Vec<Value>> {
        let page_size = PAGE_SIZE.to_string();
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..max / PAGE_SIZE + 100 {
            let mut query = vec![("maxResults", page_size.as_str())];
            if let Some(t) = &token {
                query.push(("pageToken", t.as_str()));
            }
            let mut page = self.get(segments, &query, what).await?;
            // BigQuery leaves the array out of an empty page; any other
            // shape is not a list, and is not read as an empty one.
            match page.get_mut(items).map(Value::take) {
                None => {}
                Some(Value::Array(found)) => {
                    if out.len() + found.len() > max {
                        return Err(anyhow::Error::new(TooMany(format!(
                            "{what} holds more than {max} {items}"
                        ))));
                    }
                    out.extend(found);
                }
                Some(_) => bail!("BigQuery's list of {items} in {what} is not the JSON expected"),
            }
            match page.get("nextPageToken").and_then(Value::as_str) {
                None | Some("") => return Ok(out),
                Some(next) if token.as_deref() == Some(next) => {
                    bail!("BigQuery's list of {items} in {what} repeats its page token")
                }
                Some(next) => token = Some(next.to_string()),
            }
        }
        bail!("BigQuery's list of {items} in {what} did not end")
    }

    fn network_error(&self, e: &reqwest::Error) -> anyhow::Error {
        network_error(
            e,
            &format!("the BigQuery API at {}", host(&self.cfg.endpoint)),
        )
    }

    fn status_error(&self, status: StatusCode, body: &[u8], what: &str) -> anyhow::Error {
        let parsed: Option<ApiError> = serde_json::from_slice::<ErrorBody>(body)
            .ok()
            .map(|b| b.error);
        let reason = parsed
            .as_ref()
            .and_then(|e| e.errors.first())
            .and_then(|e| e.reason.clone())
            .map(|r| clean(&r))
            .unwrap_or_default();
        let message = parsed
            .and_then(|e| e.message)
            .map(|m| clean(&m))
            .unwrap_or_default();
        let detail = if message.is_empty() {
            String::new()
        } else {
            format!(": {message}")
        };
        let code = if reason.is_empty() {
            format!("HTTP {}", status.as_u16())
        } else {
            format!("HTTP {}, {reason}", status.as_u16())
        };
        match (status.as_u16(), reason.as_str()) {
            (401, _) => match self.cfg.auth {
                Auth::Token(_) => anyhow!(
                    "BigQuery refused the access token ({code}){detail}; it may have expired: remove the source and add it with a new token, or with a service-account key"
                ),
                Auth::Key(_) => anyhow!("BigQuery refused the credentials ({code}){detail}"),
            },
            (429, _) | (403, "rateLimitExceeded" | "quotaExceeded") => {
                anyhow!("BigQuery asks to slow down ({code}){detail}; sync again later")
            }
            (403, _) => anyhow!(
                "access denied to {what} ({code}){detail}: the credentials need the BigQuery Metadata Viewer role (bigquery.datasets.get, bigquery.tables.list, bigquery.tables.get)"
            ),
            (404, _) => {
                anyhow!("{what} does not exist or these credentials cannot see it ({code}){detail}")
            }
            (300..=399, _) => anyhow!(
                "BigQuery answered with a redirect (HTTP {}), which is not followed: check the endpoint",
                status.as_u16()
            ),
            _ => anyhow!("BigQuery refused the request for {what} ({code}){detail}"),
        }
    }
}

/// Posts the JWT and returns the access token.
async fn exchange(http: &reqwest::Client, token_url: Url, jwt: &str) -> Result<String> {
    // The JWT is base64url and dots: nothing to escape.
    let body =
        format!("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={jwt}");
    let what = "Google's token endpoint";
    let mut resp = http
        .post(token_url)
        .header(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        )
        .body(body)
        .send()
        .await
        .map_err(|e| network_error(&e, what))?;
    let status = resp.status();
    let body = read_capped(&mut resp, MAX_ERROR_BYTES, false)
        .await
        .map_err(|e| match e {
            ReadError::TooLarge => {
                anyhow!("{what} answered with more than {MAX_ERROR_BYTES} bytes")
            }
            ReadError::Network(e) => network_error(&e, what),
        })?;
    if !status.is_success() {
        let parsed: Option<TokenError> = serde_json::from_slice(&body).ok();
        let error = parsed
            .as_ref()
            .and_then(|e| e.error.as_deref())
            .map(clean)
            .unwrap_or_default();
        let description = parsed
            .and_then(|e| e.error_description)
            .map(|d| clean(&d))
            .unwrap_or_default();
        let detail = match (error.is_empty(), description.is_empty()) {
            (true, _) => String::new(),
            (false, true) => format!(", {error}"),
            (false, false) => format!(", {error}: {description}"),
        };
        bail!(
            "{what} refused the service-account key (HTTP {}{detail})",
            status.as_u16()
        );
    }
    let token: TokenAnswer = serde_json::from_slice(&body)
        .map_err(|_| anyhow!("{what} answered without an access token"))?;
    if token.access_token.is_empty() || !token.access_token.bytes().all(|b| b.is_ascii_graphic()) {
        bail!("{what} answered with an access token that is empty or not plain text");
    }
    Ok(token.access_token)
}

/// A list longer than the bound it was read with; it shows as its text.
#[derive(Debug)]
pub struct TooMany(String);

impl std::fmt::Display for TooMany {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TooMany {}

fn network_error(e: &reqwest::Error, who: &str) -> anyhow::Error {
    let what = if e.is_timeout() {
        "did not answer within 30 s"
    } else if e.is_connect() {
        "cannot be reached"
    } else {
        "failed during the request"
    };
    anyhow!("{who} {what}")
}

fn host(url: &Url) -> String {
    url.as_str().trim_end_matches('/').to_string()
}

/// Text from an answer, without control characters and at most 300
/// characters.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(300).collect()
}

#[derive(Deserialize)]
struct ErrorBody {
    error: ApiError,
}

#[derive(Deserialize)]
struct ApiError {
    message: Option<String>,
    #[serde(default)]
    errors: Vec<ErrorItem>,
}

#[derive(Deserialize)]
struct ErrorItem {
    reason: Option<String>,
}

#[derive(Deserialize)]
struct TokenError {
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
}

#[cfg(test)]
pub mod tests {
    use std::sync::{Arc, Mutex};

    use axum::http::{HeaderMap, Method, StatusCode, Uri};
    use axum::response::{IntoResponse, Response};
    use base64::Engine as _;

    use super::*;
    use crate::bigquery::config::tests::test_key;

    /// One request the mock saw: method, path and query, the
    /// Authorization header and the body.
    pub type Hit = (Method, String, String, String);

    /// What the mock answers: a function of the method and the path and
    /// query.
    pub type Answer = Arc<dyn Fn(&Method, &str) -> Response + Send + Sync>;

    #[derive(Clone)]
    pub struct Mock {
        pub hits: Arc<Mutex<Vec<Hit>>>,
        pub base: String,
    }

    /// Starts a mock of the token endpoint (`POST /token`) and the API.
    pub async fn start(answer: Answer) -> Mock {
        let hits: Arc<Mutex<Vec<Hit>>> = Arc::default();
        let seen = hits.clone();
        let app = axum::Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: String| {
                let seen = seen.clone();
                let answer = answer.clone();
                async move {
                    let target = uri
                        .path_and_query()
                        .map(|p| p.as_str().to_string())
                        .unwrap_or_default();
                    let auth = headers
                        .get("authorization")
                        .map(|v| v.to_str().unwrap().to_string())
                        .unwrap_or_default();
                    seen.lock()
                        .unwrap()
                        .push((method.clone(), target.clone(), auth, body));
                    answer(&method, &target)
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Mock {
            hits,
            base: format!("http://127.0.0.1:{}", addr.port()),
        }
    }

    pub fn json(status: StatusCode, body: Value) -> Response {
        (status, axum::Json(body)).into_response()
    }

    /// The token endpoint's answer for any POST, else `api`.
    pub fn with_token(api: impl Fn(&str) -> Response + Send + Sync + 'static) -> Answer {
        Arc::new(move |method, target| {
            if method == Method::POST {
                json(
                    StatusCode::OK,
                    serde_json::json!({"access_token": "ya29.mock", "expires_in": 3599, "token_type": "Bearer"}),
                )
            } else {
                api(target)
            }
        })
    }

    pub fn key_dsn(base: &str, rest: &str) -> String {
        let (json, _) = test_key();
        let b64 = base64::engine::general_purpose::STANDARD.encode(json);
        format!("bigquery://acme-shop?credentials={b64}&endpoint={base}&allow_http=true{rest}")
    }

    pub async fn client(mock: &Mock, dsn: &str) -> Result<BigQueryClient> {
        let cfg = BigQueryConfig::parse(dsn).unwrap();
        BigQueryClient::connect_with(cfg, &format!("{}/token", mock.base)).await
    }

    #[tokio::test]
    async fn a_key_is_exchanged_once_and_its_token_sent_as_bearer() {
        let mock = start(with_token(|target| {
            if target.contains("pageToken=p2") {
                json(
                    StatusCode::OK,
                    serde_json::json!({"datasets": [{"id": "b"}]}),
                )
            } else {
                json(
                    StatusCode::OK,
                    serde_json::json!({"datasets": [{"id": "a"}], "nextPageToken": "p2"}),
                )
            }
        }))
        .await;
        let c = client(&mock, &key_dsn(&mock.base, "")).await.unwrap();
        let items = c
            .list(&["datasets"], "datasets", 10, "project acme-shop")
            .await
            .unwrap();
        assert_eq!(items.len(), 2);
        let hits = mock.hits.lock().unwrap().clone();
        assert_eq!(hits.len(), 3);
        let (method, target, auth, body) = &hits[0];
        assert_eq!(
            (method, target.as_str(), auth.as_str()),
            (&Method::POST, "/token", "")
        );
        let (grant, assertion) = body.split_once("&assertion=").unwrap();
        assert_eq!(
            grant,
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer"
        );
        assert_eq!(assertion.split('.').count(), 3);
        for (method, target, auth, _) in &hits[1..] {
            assert_eq!(method, Method::GET);
            assert!(
                target.starts_with("/bigquery/v2/projects/acme-shop/datasets?maxResults=1000"),
                "{target}"
            );
            assert_eq!(auth, "Bearer ya29.mock");
        }
        assert!(hits[2].1.ends_with("&pageToken=p2"));
    }

    #[tokio::test]
    async fn a_token_is_sent_as_it_is_and_segments_are_escaped() {
        let mock = start(Arc::new(|_, _| {
            json(StatusCode::OK, serde_json::json!({"id": "x"}))
        }))
        .await;
        let dsn = format!(
            "bigquery://acme-shop?access_token=tok.en&endpoint={}&allow_http=true",
            mock.base
        );
        let c = client(&mock, &dsn).await.unwrap();
        c.get(
            &["datasets", "shop", "tables", "a/b c"],
            &[],
            "table shop.a/b c",
        )
        .await
        .unwrap();
        let hits = mock.hits.lock().unwrap().clone();
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].1,
            "/bigquery/v2/projects/acme-shop/datasets/shop/tables/a%2Fb%20c"
        );
        assert_eq!(hits[0].2, "Bearer tok.en");
    }

    #[tokio::test]
    async fn api_errors_keep_googles_reason_and_never_the_secrets() {
        let answer: Answer = Arc::new(|method, target| {
            if method == Method::POST {
                return json(
                    StatusCode::OK,
                    serde_json::json!({"access_token": "ya29.SECRET"}),
                );
            }
            let (status, reason, message) = match target.rsplit('/').next().unwrap() {
                "denied" => (
                    403,
                    "accessDenied",
                    "Access Denied: Table acme-shop:shop.denied",
                ),
                "gone" => (404, "notFound", "Not found: Table acme-shop:shop.gone"),
                "busy" => (403, "rateLimitExceeded", "Exceeded rate limits"),
                "many" => (429, "", ""),
                "expired" => (401, "", "Request had invalid authentication credentials.\n"),
                "moved" => {
                    let mut r = (StatusCode::MOVED_PERMANENTLY, "").into_response();
                    r.headers_mut()
                        .insert("location", "http://elsewhere.test/".parse().unwrap());
                    return r;
                }
                "huge" => {
                    return (StatusCode::OK, vec![b' '; MAX_ANSWER_BYTES + 1]).into_response();
                }
                "garbled" => return (StatusCode::OK, "<html>").into_response(),
                _ => (500, "backendError", "Backend error"),
            };
            json(
                StatusCode::from_u16(status).unwrap(),
                serde_json::json!({"error": {"code": status, "message": message, "errors": [{"reason": reason, "message": message}]}}),
            )
        });
        let mock = start(answer).await;
        let key = client(&mock, &key_dsn(&mock.base, "")).await.unwrap();
        let token_dsn = format!(
            "bigquery://acme-shop?access_token=SECRET-token&endpoint={}&allow_http=true",
            mock.base
        );
        let token = client(&mock, &token_dsn).await.unwrap();
        let cases = [
            (
                &key,
                "denied",
                "access denied to table shop.denied (HTTP 403, accessDenied): Access Denied: Table acme-shop:shop.denied: the credentials need the BigQuery Metadata Viewer role",
            ),
            (
                &key,
                "gone",
                "table shop.gone does not exist or these credentials cannot see it (HTTP 404, notFound)",
            ),
            (
                &key,
                "busy",
                "BigQuery asks to slow down (HTTP 403, rateLimitExceeded)",
            ),
            (&key, "many", "BigQuery asks to slow down (HTTP 429)"),
            (
                &key,
                "expired",
                "BigQuery refused the credentials (HTTP 401): Request had invalid authentication credentials.",
            ),
            (
                &token,
                "expired",
                "BigQuery refused the access token (HTTP 401): Request had invalid authentication credentials.; it may have expired",
            ),
            (&key, "moved", "redirect (HTTP 301), which is not followed"),
            (&key, "huge", "larger than 8388608 bytes"),
            (&key, "garbled", "not the JSON expected"),
            (
                &key,
                "other",
                "BigQuery refused the request for table shop.other (HTTP 500, backendError): Backend error",
            ),
        ];
        for (c, table, expected) in cases {
            let err = c
                .get(
                    &["datasets", "shop", "tables", table],
                    &[],
                    &format!("table shop.{table}"),
                )
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains(expected), "{table}: {err}");
            assert!(
                !err.contains("SECRET") && !err.contains("credentials="),
                "{err}"
            );
        }
    }

    #[tokio::test]
    async fn a_refused_key_says_why_without_the_jwt() {
        let mock = start(Arc::new(|_, _| {
            json(
                StatusCode::BAD_REQUEST,
                serde_json::json!({"error": "invalid_grant", "error_description": "Invalid JWT Signature."}),
            )
        }))
        .await;
        let err = client(&mock, &key_dsn(&mock.base, ""))
            .await
            .err()
            .unwrap()
            .to_string();
        assert_eq!(
            err,
            "Google's token endpoint refused the service-account key (HTTP 400, invalid_grant: Invalid JWT Signature.)"
        );

        let mock = start(Arc::new(|_, _| {
            json(
                StatusCode::OK,
                serde_json::json!({"access_token": "bad token"}),
            )
        }))
        .await;
        let err = client(&mock, &key_dsn(&mock.base, ""))
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("not plain text"), "{err}");

        // Nothing listens on the port any more.
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let cfg = BigQueryConfig::parse(&key_dsn("http://127.0.0.1:1", "")).unwrap();
        let err = BigQueryClient::connect_with(cfg, &format!("http://127.0.0.1:{closed}/token"))
            .await
            .err()
            .unwrap()
            .to_string();
        assert_eq!(err, "Google's token endpoint cannot be reached");
    }

    #[tokio::test]
    async fn a_list_longer_than_its_bound_or_repeating_is_refused() {
        let mock = start(with_token(|target| {
            if target.contains("loop") {
                json(
                    StatusCode::OK,
                    serde_json::json!({"tables": [{}], "nextPageToken": "same"}),
                )
            } else if target.contains("odd") {
                json(StatusCode::OK, serde_json::json!({"tables": "three"}))
            } else {
                json(StatusCode::OK, serde_json::json!({"tables": [{}, {}, {}]}))
            }
        }))
        .await;
        let c = client(&mock, &key_dsn(&mock.base, "")).await.unwrap();
        let err = c
            .list(&["datasets", "shop", "tables"], "tables", 2, "dataset shop")
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "dataset shop holds more than 2 tables");
        let err = c
            .list(
                &["datasets", "loop", "tables"],
                "tables",
                100,
                "dataset loop",
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("repeats its page token"), "{err}");
        // Items that are not an array are not an empty list.
        let err = c
            .list(&["datasets", "odd", "tables"], "tables", 10, "dataset odd")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not the JSON expected"), "{err}");
        // A page with no items is an empty list.
        assert!(
            c.list(&["datasets"], "datasets", 10, "project")
                .await
                .unwrap()
                .is_empty()
        );
    }
}
