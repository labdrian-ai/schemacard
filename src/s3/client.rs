//! A read-only S3 client: ListObjectsV2 and ranged GETs, nothing else.
//!
//! Every request is a GET with an empty body, signed with SigV4 (or sent
//! unsigned for anonymous access). There are no redirects, no proxies, a
//! 30 s limit per request, and a size limit on every body read.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use reqwest::{StatusCode, Url};
use serde::Deserialize;

use super::config::{Auth, S3Config};
use super::sigv4::{self, EMPTY_SHA256, Request};

/// One object of a listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectInfo {
    pub key: String,
    pub size: u64,
    pub last_modified: String,
    pub etag: String,
}

/// The largest listing page read; S3 pages of 1000 keys are far smaller.
const MAX_PAGE_BYTES: usize = 8 << 20;
/// The most of an error body read for its code and message.
const MAX_ERROR_BYTES: usize = 64 << 10;
const KEYS_PER_PAGE: usize = 1000;

pub struct S3Client {
    http: reqwest::Client,
    cfg: S3Config,
}

impl S3Client {
    pub fn new(cfg: S3Config) -> Result<Self> {
        Self::build(cfg, None)
    }

    fn build(cfg: S3Config, resolve: Option<(&str, std::net::SocketAddr)>) -> Result<Self> {
        let mut builder = reqwest::Client::builder()
            .https_only(!cfg.plain_http)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("schemacard/", env!("CARGO_PKG_VERSION")))
            // No proxy from the environment: requests go straight to the
            // endpoint.
            .no_proxy();
        if let Some((host, addr)) = resolve {
            builder = builder.resolve(host, addr);
        }
        let http = builder
            .build()
            .map_err(|_| anyhow!("the HTTPS client for S3 cannot be set up"))?;
        Ok(Self { http, cfg })
    }

    pub fn config(&self) -> &S3Config {
        &self.cfg
    }

    /// Lists every object under the prefix, page by page. More than
    /// `max_objects` is an error, never a shortened list.
    pub async fn list(&self, max_objects: usize) -> Result<Vec<ObjectInfo>> {
        let mut objects = Vec::new();
        let mut token: Option<String> = None;
        let max_pages = max_objects / KEYS_PER_PAGE + 100;
        for _ in 0..max_pages {
            let mut query = vec![
                ("list-type".to_string(), "2".to_string()),
                ("max-keys".to_string(), KEYS_PER_PAGE.to_string()),
                ("prefix".to_string(), self.cfg.prefix.clone()),
            ];
            if let Some(t) = &token {
                query.push(("continuation-token".to_string(), t.clone()));
            }
            let path = self.bucket_path("");
            let body = self.get(&path, &query, None, MAX_PAGE_BYTES, None).await?;
            let body = String::from_utf8(body)
                .map_err(|_| anyhow!("the bucket listing is not UTF-8 text"))?;
            let page: ListResult = quick_xml::de::from_str(&body)
                .map_err(|e| anyhow!("the bucket listing cannot be read: {e}"))?;
            for entry in page.contents {
                if objects.len() == max_objects {
                    bail!(
                        "{} holds more than {max_objects} objects; register a narrower prefix",
                        self.location()
                    );
                }
                objects.push(ObjectInfo {
                    key: entry.key,
                    size: entry.size,
                    last_modified: entry.last_modified.unwrap_or_default(),
                    etag: entry.etag.unwrap_or_default().trim_matches('"').to_string(),
                });
            }
            if !page.is_truncated {
                return Ok(objects);
            }
            match page.next_continuation_token {
                Some(next) if !next.is_empty() && token.as_deref() != Some(next.as_str()) => {
                    token = Some(next)
                }
                _ => bail!(
                    "the bucket listing says it continues but gives no new continuation token"
                ),
            }
        }
        bail!(
            "the listing of {} did not end after {max_pages} pages",
            self.location()
        )
    }

    /// Reads bytes `start..start + len` of `key` with a Range request, or
    /// fewer when the object is shorter.
    pub async fn get_range(&self, key: &str, start: u64, len: usize) -> Result<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        // An HTTP client resolves dot segments, so such a key would name
        // another object.
        if key.split('/').any(|s| s == "." || s == "..") {
            bail!(
                "object key {key:?} has '.' or '..' segments, which cannot be requested as written"
            );
        }
        let end = start
            .checked_add(len as u64 - 1)
            .ok_or_else(|| anyhow!("the byte range of {key:?} is out of bounds"))?;
        let range = format!("bytes={start}-{end}");
        let path = self.bucket_path(key);
        self.get(&path, &[], Some(&range), len, Some(key)).await
    }

    /// `s3://bucket/prefix`, for messages.
    pub fn location(&self) -> String {
        format!("s3://{}/{}", self.cfg.bucket, self.cfg.prefix)
    }

    /// The request path of the bucket root (`key` empty) or of an object.
    fn bucket_path(&self, key: &str) -> String {
        let base = self.cfg.bucket_url();
        let root = base.path().trim_end_matches('/');
        format!("{root}/{}", sigv4::uri_encode(key, false))
    }

    async fn get(
        &self,
        path: &str,
        query: &[(String, String)],
        range: Option<&str>,
        cap: usize,
        key: Option<&str>,
    ) -> Result<Vec<u8>> {
        let mut url: Url = self.cfg.bucket_url();
        url.set_path(path);
        let mut sorted: Vec<(String, String)> = query
            .iter()
            .map(|(k, v)| (sigv4::uri_encode(k, true), sigv4::uri_encode(v, true)))
            .collect();
        sorted.sort();
        let query_text = sorted
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        url.set_query((!query_text.is_empty()).then_some(query_text.as_str()));
        if url.path() != path {
            bail!("the object key cannot be requested as written");
        }

        let host = match url.port() {
            Some(port) => format!("{}:{port}", url.host_str().unwrap_or_default()),
            None => url.host_str().unwrap_or_default().to_string(),
        };
        let mut headers = vec![("x-amz-content-sha256".to_string(), EMPTY_SHA256.to_string())];
        if let Some(r) = range {
            headers.push(("range".to_string(), r.to_string()));
        }
        if let Auth::Keys(creds) = &self.cfg.auth {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or_default();
            let mut signed = headers.clone();
            signed.push(("host".to_string(), host));
            let added = sigv4::sign(
                Request {
                    method: "GET",
                    canonical_uri: url.path(),
                    query,
                    headers: signed,
                    payload_hash: EMPTY_SHA256,
                },
                creds,
                &self.cfg.region,
                "s3",
                &sigv4::amz_date(now),
            );
            headers.extend(added);
        }

        let mut req = self.http.get(url);
        for (k, v) in &headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let mut resp = req.send().await.map_err(|e| self.network_error(&e))?;
        let status = resp.status();
        if !(status == StatusCode::OK || status == StatusCode::PARTIAL_CONTENT) {
            let region = resp
                .headers()
                .get("x-amz-bucket-region")
                .and_then(|v| v.to_str().ok())
                .map(String::from);
            let body = read_capped(&mut resp, MAX_ERROR_BYTES, true)
                .await
                .unwrap_or_default();
            return Err(self.status_error(status, region, &body, key));
        }
        // A 200 to a range request is the whole object: usable only when the
        // range starts at 0, by keeping its first bytes.
        if status == StatusCode::OK && range.is_some_and(|r| !r.starts_with("bytes=0-")) {
            bail!("the endpoint ignored the Range header and sent the whole object");
        }
        // A partial answer must start where it was asked to.
        if status == StatusCode::PARTIAL_CONTENT
            && let Some(r) = range
        {
            let asked = r.trim_start_matches("bytes=").split('-').next();
            let got = resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("bytes "))
                .and_then(|v| v.split('-').next());
            if got.is_none() || got != asked {
                bail!("the endpoint answered with another byte range than the one asked for");
            }
        }
        read_capped(&mut resp, cap, range.is_some())
            .await
            .map_err(|e| match e {
                ReadError::TooLarge => anyhow!(
                    "the answer from {} is larger than {cap} bytes",
                    self.location()
                ),
                ReadError::Network(e) => self.network_error(&e),
            })
    }

    fn network_error(&self, e: &reqwest::Error) -> anyhow::Error {
        let what = if e.is_timeout() {
            "did not answer within 30 s"
        } else if e.is_connect() {
            "cannot be reached"
        } else {
            "failed during the request"
        };
        anyhow!(
            "the S3 endpoint {} {what}",
            self.cfg.endpoint.as_str().trim_end_matches('/')
        )
    }

    fn status_error(
        &self,
        status: StatusCode,
        region: Option<String>,
        body: &[u8],
        key: Option<&str>,
    ) -> anyhow::Error {
        let body = String::from_utf8_lossy(body);
        let parsed: Option<ErrorBody> = quick_xml::de::from_str(&body).ok();
        let code = parsed
            .as_ref()
            .and_then(|e| e.code.clone())
            .unwrap_or_default();
        let message: String = parsed
            .and_then(|e| e.message)
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .take(300)
            .collect();
        let bucket = &self.cfg.bucket;
        let target = match key {
            Some(k) => format!("object {k:?} in bucket {bucket}"),
            None => format!("bucket {bucket}"),
        };
        let detail = if message.is_empty() {
            String::new()
        } else {
            format!(": {message}")
        };
        match (status.as_u16(), code.as_str()) {
            (
                _,
                "InvalidAccessKeyId" | "SignatureDoesNotMatch" | "InvalidToken" | "ExpiredToken",
            ) => {
                anyhow!("the endpoint rejected the credentials ({code}){detail}")
            }
            (_, "RequestTimeTooSkewed") => anyhow!(
                "the endpoint says this machine's clock is too far off ({code}); correct the system time"
            ),
            (_, "AuthorizationHeaderMalformed" | "PermanentRedirect" | "IncorrectEndpoint")
            | (301, _) => match region {
                Some(r) => anyhow!(
                    "bucket {bucket} is in region {r}, not {}: set region={r} in the source URL",
                    self.cfg.region
                ),
                None => anyhow!(
                    "the endpoint sent {target} elsewhere (HTTP {status}{}): check the region and the endpoint",
                    if code.is_empty() {
                        String::new()
                    } else {
                        format!(", {code}")
                    }
                ),
            },
            (_, "NoSuchBucket") => anyhow!("bucket {bucket} does not exist at this endpoint"),
            (_, "NoSuchKey") | (404, _) if key.is_some() => {
                anyhow!("{target} no longer exists; sync again")
            }
            (403, _) | (_, "AccessDenied") => anyhow!(
                "access denied to {target}{detail}: the credentials need s3:ListBucket on the prefix and s3:GetObject on its objects"
            ),
            (429 | 503, _) | (_, "SlowDown") => {
                anyhow!("the endpoint asks to slow down (HTTP {status}); sync again later")
            }
            (300..=399, _) => anyhow!(
                "the endpoint answered with a redirect (HTTP {status}), which is not followed: check the endpoint and addressing"
            ),
            _ => anyhow!(
                "the endpoint refused the request for {target} (HTTP {status}{}){detail}",
                if code.is_empty() {
                    String::new()
                } else {
                    format!(", {code}")
                }
            ),
        }
    }
}

pub(crate) enum ReadError {
    TooLarge,
    Network(reqwest::Error),
}

/// Reads at most `cap` bytes of the body: the rest is an error, or with
/// `truncate` dropped unread.
pub(crate) async fn read_capped(
    resp: &mut reqwest::Response,
    cap: usize,
    truncate: bool,
) -> std::result::Result<Vec<u8>, ReadError> {
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(ReadError::Network)? {
        let room = cap - out.len();
        if chunk.len() > room {
            if truncate {
                out.extend_from_slice(&chunk[..room]);
                return Ok(out);
            }
            return Err(ReadError::TooLarge);
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ListResult {
    #[serde(default)]
    is_truncated: bool,
    next_continuation_token: Option<String>,
    #[serde(default)]
    contents: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Entry {
    key: String,
    size: u64,
    last_modified: Option<String>,
    #[serde(rename = "ETag")]
    etag: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ErrorBody {
    code: Option<String>,
    message: Option<String>,
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::body::Body;
    use axum::http::{HeaderMap, Method, StatusCode, Uri};
    use axum::response::{IntoResponse, Response};

    use super::*;

    #[derive(Clone, Default)]
    struct Seen(Arc<Mutex<Vec<Hit>>>);

    /// Method, URI, Host header and all headers of a request.
    type Hit = (Method, String, String, HeaderMap);

    fn page(keys: &[(&str, u64)], next: Option<&str>) -> String {
        let contents: String = keys
            .iter()
            .map(|(k, s)| {
                format!(
                    "<Contents><Key>{k}</Key><LastModified>2026-12-01T10:00:00.000Z</LastModified><ETag>&quot;abc{s}&quot;</ETag><Size>{s}</Size></Contents>"
                )
            })
            .collect();
        let tail = match next {
            Some(t) => format!(
                "<IsTruncated>true</IsTruncated><NextContinuationToken>{t}</NextContinuationToken>"
            ),
            None => "<IsTruncated>false</IsTruncated>".to_string(),
        };
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Name>lake</Name>{contents}{tail}</ListBucketResult>"#
        )
    }

    fn error(status: StatusCode, code: &str, extra: &[(&'static str, &str)]) -> Response {
        let mut r = (
            status,
            format!("<Error><Code>{code}</Code><Message>{code} happened</Message></Error>"),
        )
            .into_response();
        for (k, v) in extra {
            r.headers_mut().insert(*k, v.parse().unwrap());
        }
        r
    }

    async fn handler(seen: Seen, method: Method, uri: Uri, headers: HeaderMap) -> Response {
        let host = headers
            .get("host")
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        seen.0
            .lock()
            .unwrap()
            .push((method, uri.to_string(), host.clone(), headers.clone()));
        let path = uri.path().to_string();
        let query = uri.query().unwrap_or_default().to_string();
        // Path-style requests name the bucket in the path; virtual-hosted
        // ones in the host.
        let (bucket, key) =
            if host.starts_with("lake.") || host.starts_with("other.") || host.starts_with("deny.")
            {
                (
                    host.split('.').next().unwrap().to_string(),
                    path.trim_start_matches('/').to_string(),
                )
            } else {
                let rest = path.trim_start_matches('/');
                let (b, k) = rest.split_once('/').unwrap_or((rest, ""));
                (b.to_string(), k.to_string())
            };
        match (bucket.as_str(), key.as_str()) {
            ("missing", _) => error(StatusCode::NOT_FOUND, "NoSuchBucket", &[]),
            ("deny", _) => error(StatusCode::FORBIDDEN, "AccessDenied", &[]),
            ("badkey", _) => error(StatusCode::FORBIDDEN, "SignatureDoesNotMatch", &[]),
            ("moved", _) => error(
                StatusCode::MOVED_PERMANENTLY,
                "PermanentRedirect",
                &[("x-amz-bucket-region", "eu-west-1")],
            ),
            ("slow", _) => error(StatusCode::SERVICE_UNAVAILABLE, "SlowDown", &[]),
            ("skew", _) => error(StatusCode::FORBIDDEN, "RequestTimeTooSkewed", &[]),
            ("loop", "") => page(&[], Some("same")).into_response(),
            ("big", "") => {
                let keys: Vec<(String, u64)> = (0..5).map(|i| (format!("f{i}.csv"), 1)).collect();
                let refs: Vec<(&str, u64)> = keys.iter().map(|(k, s)| (k.as_str(), *s)).collect();
                page(&refs, None).into_response()
            }
            (_, "") if query.contains("continuation-token=t%2F2") => {
                page(&[("raw/b%20c.parquet", 20)], None).into_response()
            }
            (_, "") => page(&[("raw/a.csv", 10), ("raw/", 0)], Some("t/2")).into_response(),
            (_, "raw/gone.csv") => error(StatusCode::NOT_FOUND, "NoSuchKey", &[]),
            (_, "raw/whole.csv") => Body::from("0123456789abcdef").into_response(),
            (_, _) => {
                let range = headers
                    .get("range")
                    .and_then(|h| h.to_str().ok())
                    .unwrap_or_default();
                let data = b"0123456789abcdef";
                let (a, b) = range
                    .trim_start_matches("bytes=")
                    .split_once('-')
                    .map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()))
                    .unwrap();
                let b = b.min(data.len() - 1);
                // raw/shifted.csv answers from another offset than asked.
                let shown = if key == "raw/shifted.csv" { a + 1 } else { a };
                let mut r = (StatusCode::PARTIAL_CONTENT, data[a..=b].to_vec()).into_response();
                r.headers_mut().insert(
                    "content-range",
                    format!("bytes {shown}-{b}/{}", data.len()).parse().unwrap(),
                );
                r
            }
        }
    }

    async fn server() -> (std::net::SocketAddr, Seen) {
        let seen = Seen::default();
        let s = seen.clone();
        let app = axum::Router::new().fallback(move |m: Method, u: Uri, h: HeaderMap| {
            let s = s.clone();
            async move { handler(s, m, u, h).await }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (addr, seen)
    }

    fn client(addr: std::net::SocketAddr, bucket: &str, extra: &str) -> S3Client {
        let dsn = format!(
            "s3://{bucket}/raw?endpoint=http://s3.test:{}&allow_http=true&access_key_id=AKID&secret_access_key=SECRET{extra}",
            addr.port()
        );
        let cfg = S3Config::parse(&dsn).unwrap();
        let host = match cfg.addressing {
            super::super::config::Addressing::Path => "s3.test".to_string(),
            super::super::config::Addressing::Virtual => format!("{bucket}.s3.test"),
        };
        S3Client::build(cfg, Some((&host, addr))).unwrap()
    }

    #[tokio::test]
    async fn lists_every_page_path_style_and_signs_with_get_only() {
        let (addr, seen) = server().await;
        let c = client(addr, "lake", "");
        let objects = c.list(100).await.unwrap();
        let keys: Vec<&str> = objects.iter().map(|o| o.key.as_str()).collect();
        assert_eq!(keys, ["raw/a.csv", "raw/", "raw/b%20c.parquet"]);
        assert_eq!(objects[0].etag, "abc10");
        assert_eq!(objects[0].last_modified, "2026-12-01T10:00:00.000Z");
        let seen = seen.0.lock().unwrap();
        assert_eq!(seen.len(), 2);
        for (method, uri, host, headers) in seen.iter() {
            assert_eq!(method, Method::GET);
            assert!(
                uri.starts_with("/lake/?") && uri.contains("list-type=2"),
                "{uri}"
            );
            assert_eq!(host, &format!("s3.test:{}", addr.port()));
            let auth = headers["authorization"].to_str().unwrap();
            assert!(
                auth.starts_with("AWS4-HMAC-SHA256 Credential=AKID/"),
                "{auth}"
            );
            assert!(auth.contains("/us-east-1/s3/aws4_request"));
            assert!(auth.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date,"));
            assert!(!auth.contains("SECRET"));
        }
        assert!(seen[0].1.contains("prefix=raw%2F"));
        assert!(seen[1].1.contains("continuation-token=t%2F2"));
    }

    #[tokio::test]
    async fn virtual_hosted_requests_name_the_bucket_in_the_host() {
        let (addr, seen) = server().await;
        let c = client(addr, "lake", "&addressing=virtual");
        assert_eq!(c.list(100).await.unwrap().len(), 3);
        assert_eq!(c.get_range("raw/x.csv", 2, 4).await.unwrap(), b"2345");
        let seen = seen.0.lock().unwrap();
        assert_eq!(seen[0].2, format!("lake.s3.test:{}", addr.port()));
        assert!(seen[0].1.starts_with("/?list-type=2"));
        assert_eq!(seen[2].1, "/raw/x.csv");
        assert_eq!(seen[2].3["range"], "bytes=2-5");
    }

    #[tokio::test]
    async fn ranges_are_bounded_and_keys_encoded() {
        let (addr, seen) = server().await;
        let c = client(addr, "lake", "");
        assert_eq!(
            c.get_range("raw/a b.csv", 10, 100).await.unwrap(),
            b"abcdef"
        );
        assert_eq!(c.get_range("raw/whole.csv", 0, 4).await.unwrap(), b"0123");
        let err = c
            .get_range("raw/whole.csv", 3, 4)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("ignored the Range"), "{err}");
        let err = c.get_range("raw/../x", 0, 4).await.unwrap_err().to_string();
        assert!(err.contains("'..'"), "{err}");
        let err = c
            .get_range("raw/shifted.csv", 2, 4)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("another byte range"), "{err}");
        let err = c
            .get_range("raw/x.csv", u64::MAX, 2)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("out of bounds"), "{err}");
        assert_eq!(seen.0.lock().unwrap()[0].1, "/lake/raw/a%20b.csv");
    }

    #[tokio::test]
    async fn caps_and_broken_paging_are_errors_not_short_lists() {
        let (addr, _) = server().await;
        let err = client(addr, "big", "")
            .list(4)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("more than 4 objects") && err.contains("narrower prefix"),
            "{err}"
        );
        assert_eq!(client(addr, "big", "").list(5).await.unwrap().len(), 5);
        let err = client(addr, "loop", "")
            .list(100)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("continuation token"), "{err}");
    }

    #[tokio::test]
    async fn errors_are_mapped_and_never_hold_the_secret() {
        let (addr, _) = server().await;
        let cases = [
            ("missing", "does not exist"),
            ("deny", "s3:ListBucket"),
            ("badkey", "rejected the credentials"),
            ("moved", "region eu-west-1"),
            ("slow", "slow down"),
            ("skew", "clock"),
        ];
        for (bucket, expected) in cases {
            let err = client(addr, bucket, "")
                .list(10)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains(expected), "{bucket}: {err}");
            assert!(!err.contains("SECRET"), "{err}");
        }
        let err = client(addr, "lake", "")
            .get_range("raw/gone.csv", 0, 4)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("no longer exists"), "{err}");
    }

    #[tokio::test]
    async fn anonymous_requests_are_unsigned_and_unreachable_endpoints_say_so() {
        let (addr, seen) = server().await;
        let cfg = S3Config::parse(&format!(
            "s3://lake?endpoint=http://127.0.0.1:{}&allow_http=true&anonymous=true",
            addr.port()
        ))
        .unwrap();
        S3Client::new(cfg).unwrap().list(100).await.unwrap();
        assert!(seen.0.lock().unwrap()[0].3.get("authorization").is_none());

        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let cfg = S3Config::parse(&format!(
            "s3://lake?endpoint=http://127.0.0.1:{port}&allow_http=true&anonymous=true"
        ))
        .unwrap();
        let err = S3Client::new(cfg)
            .unwrap()
            .list(1)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("cannot be reached"), "{err}");
    }

    #[tokio::test]
    async fn an_https_endpoint_never_falls_back_to_plain_http() {
        // https_only(true) refuses an http:// URL before any connection.
        let cfg = S3Config::parse("s3://lake?anonymous=true").unwrap();
        let mut c = S3Client::new(cfg).unwrap();
        c.cfg.endpoint = Url::parse("http://127.0.0.1:9").unwrap();
        c.cfg.addressing = super::super::config::Addressing::Path;
        // Refused by the client, not by a closed port ("cannot be reached").
        let err = c.list(1).await.unwrap_err().to_string();
        assert!(err.contains("failed during the request"), "{err}");
    }
}
