//! A read-only client of Snowflake's SQL API v2: one statement per
//! `POST /api/v2/statements`, each checked by [`read_only`] first, and `GET`
//! of a statement's status and result partitions. There are no redirects,
//! no proxies, a 30 s limit per request, and a size limit on every answer.

use std::io::Read as _;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_ENCODING, HeaderName, HeaderValue};
use reqwest::{StatusCode, Url};
use serde::Deserialize;
use serde_json::{Value, json};

use super::auth;
use super::config::{Auth, SnowflakeConfig};
use crate::s3::client::{ReadError, read_capped};

/// The largest answer or result partition read, after gzip.
pub const MAX_ANSWER_BYTES: usize = 32 << 20;
/// The most of an error answer read for its code and message.
const MAX_ERROR_BYTES: usize = 64 << 10;
/// Snowflake's limit on each statement, in seconds.
pub const STATEMENT_TIMEOUT_SECS: u64 = 60;
/// How long a statement still running is polled for.
const POLL_FOR: Duration = Duration::from_secs(90);
/// The most result partitions read for one statement.
const MAX_PARTITIONS: usize = 1_000;

const TOKEN_TYPE: HeaderName = HeaderName::from_static("x-snowflake-authorization-token-type");

/// Allows only one plain `SELECT`, `SHOW` or `DESCRIBE` statement: the first
/// word must be one of them and, outside quoted identifiers and string
/// literals, the text holds no `;` (a second statement), no parenthesis (so
/// no function call, such as a `SYSTEM$` function, and no subquery), no `$`,
/// no comment and no `->>` (Snowflake's flow operator, which chains
/// statements). Every quote must be closed. The driver's statements need
/// nothing more.
pub fn read_only(statement: &str) -> Result<()> {
    let refused =
        || anyhow!("refused to send a statement that is not one plain SELECT, SHOW or DESCRIBE");
    let first = statement
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if !matches!(first.as_str(), "SELECT" | "SHOW" | "DESCRIBE") {
        return Err(refused());
    }
    let mut chars = statement.chars().peekable();
    let mut inside: Option<char> = None;
    while let Some(c) = chars.next() {
        match inside {
            Some(q) if c == q => {
                // A doubled quote stays inside.
                if chars.peek() == Some(&q) {
                    chars.next();
                } else {
                    inside = None;
                }
            }
            // A backslash escapes the next character in a string literal.
            Some('\'') if c == '\\' => {
                chars.next();
            }
            Some(_) => {}
            None => match c {
                '"' | '\'' => inside = Some(c),
                ';' | '(' | ')' | '$' => return Err(refused()),
                '-' if matches!(chars.peek(), Some('-' | '>')) => return Err(refused()),
                // Both '/*' and Snowflake's '//' line comment.
                '/' if matches!(chars.peek(), Some('*' | '/')) => return Err(refused()),
                _ => {}
            },
        }
    }
    if inside.is_some() {
        return Err(refused());
    }
    Ok(())
}

/// A name as a quoted Snowflake identifier: `"` doubled, case kept.
pub fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The error under a result with more rows than the caller allows, so the
/// caller can tell it from other failures.
#[derive(Debug)]
pub struct TooManyRows;

impl std::fmt::Display for TooManyRows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("more rows than allowed")
    }
}

impl std::error::Error for TooManyRows {}

/// A statement's result: lower-case column names and rows of text values
/// (`None` for SQL `NULL`).
#[derive(Debug, Default, PartialEq)]
pub struct Rows {
    pub columns: Vec<String>,
    pub data: Vec<Vec<Option<String>>>,
}

impl Rows {
    /// The position of a column, by name in any case.
    pub fn index(&self, name: &str) -> Option<usize> {
        self.columns
            .iter()
            .position(|c| c.eq_ignore_ascii_case(name))
    }
}

pub struct SnowflakeClient {
    http: reqwest::Client,
    cfg: SnowflakeConfig,
    token_type: HeaderValue,
}

impl SnowflakeClient {
    /// Builds the client and checks that its credentials make a header (no
    /// request is sent).
    pub fn new(cfg: SnowflakeConfig) -> Result<Self> {
        let http = reqwest::Client::builder()
            .https_only(!cfg.plain_http)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("schemacard/", env!("CARGO_PKG_VERSION")))
            // No proxy from the environment: the token goes only to the
            // account's host.
            .no_proxy()
            .build()
            .map_err(|_| anyhow!("the HTTPS client for Snowflake cannot be set up"))?;
        let kind = match &cfg.auth {
            Auth::Token(_) => "PROGRAMMATIC_ACCESS_TOKEN",
            Auth::Key(_) => "KEYPAIR_JWT",
        };
        let client = Self {
            http,
            cfg,
            token_type: HeaderValue::from_static(kind),
        };
        client.bearer()?;
        Ok(client)
    }

    /// The `Authorization` value: the token, or a JWT signed now, so a long
    /// sync never sends an expired one.
    fn bearer(&self) -> Result<HeaderValue> {
        let token = match &self.cfg.auth {
            Auth::Token(t) => t.clone(),
            Auth::Key(key) => {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|_| anyhow!("the system clock is before 1970"))?
                    .as_secs();
                auth::jwt(&self.cfg, key, now)?
            }
        };
        let mut bearer = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| anyhow!("the token holds characters a header cannot carry"))?;
        bearer.set_sensitive(true);
        Ok(bearer)
    }

    pub fn config(&self) -> &SnowflakeConfig {
        &self.cfg
    }

    fn url(&self, segments: &[&str]) -> Result<Url> {
        let mut url = self.cfg.endpoint.clone();
        url.path_segments_mut()
            .map_err(|_| anyhow!("the endpoint cannot carry a path"))?
            .clear()
            .extend(["api", "v2", "statements"])
            .extend(segments);
        Ok(url)
    }

    /// Runs one read-only statement and returns all its rows; more than
    /// `max_rows` is an error. `what` names it in errors, such as
    /// "the tables of database SHOP".
    pub async fn query(&self, statement: &str, what: &str, max_rows: usize) -> Result<Rows> {
        read_only(statement)?;
        let mut body = json!({
            "statement": statement,
            "timeout": STATEMENT_TIMEOUT_SECS,
            "parameters": {"MULTI_STATEMENT_COUNT": "1"},
        });
        if let Some(w) = &self.cfg.warehouse {
            body["warehouse"] = json!(w);
        }
        if let Some(r) = &self.cfg.role {
            body["role"] = json!(r);
        }
        // Asynchronous: Snowflake answers 202 at once, so a statement of any
        // length is polled within POLL_FOR rather than outlasting the 30 s
        // request timeout.
        let mut url = self.url(&[])?;
        url.query_pairs_mut().append_pair("async", "true");
        let request = self
            .http
            .post(url)
            .json(&body)
            .header(ACCEPT, HeaderValue::from_static("application/json"));
        let (mut status, mut answer) = self.send(request, what).await?;
        let started = Instant::now();
        let mut wait = Duration::from_millis(250);
        while status == StatusCode::ACCEPTED {
            let handle = handle_of(&answer, what)?;
            if started.elapsed() > POLL_FOR {
                bail!(
                    "Snowflake was still running the statement for {what} after {} s",
                    POLL_FOR.as_secs()
                );
            }
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(2));
            let request = self.http.get(self.url(&[&handle])?);
            (status, answer) = self.send(request, what).await?;
        }

        let columns: Vec<String> = match answer.pointer("/resultSetMetaData/rowType") {
            Some(Value::Array(types)) => types
                .iter()
                .map(|t| {
                    t.get("name")
                        .and_then(Value::as_str)
                        .map(str::to_ascii_lowercase)
                        .ok_or_else(|| anyhow!("Snowflake's result for {what} names no column"))
                })
                .collect::<Result<_>>()?,
            _ => bail!("Snowflake's result for {what} has no columns"),
        };
        let partitions = match answer.pointer("/resultSetMetaData/partitionInfo") {
            Some(Value::Array(p)) => p.len().max(1),
            _ => 1,
        };
        if partitions > MAX_PARTITIONS {
            bail!("Snowflake's result for {what} has more than {MAX_PARTITIONS} partitions");
        }
        let mut rows = Rows {
            columns,
            data: Vec::new(),
        };
        add_rows(
            &mut rows,
            answer.get_mut("data").map(Value::take),
            max_rows,
            what,
        )?;
        if partitions > 1 {
            let handle = handle_of(&answer, what)?;
            for partition in 1..partitions {
                let mut url = self.url(&[&handle])?;
                url.query_pairs_mut()
                    .append_pair("partition", &partition.to_string());
                let (status, mut part) = self.send(self.http.get(url), what).await?;
                if status != StatusCode::OK {
                    bail!("Snowflake answered partition {partition} of {what} with HTTP {status}");
                }
                add_rows(
                    &mut rows,
                    part.get_mut("data").map(Value::take),
                    max_rows,
                    what,
                )?;
            }
        }
        Ok(rows)
    }

    /// Sends a request with the credentials and returns a success status
    /// (200 or 202) and its JSON; any other status is an error.
    async fn send(
        &self,
        request: reqwest::RequestBuilder,
        what: &str,
    ) -> Result<(StatusCode, Value)> {
        let mut resp = request
            .header(AUTHORIZATION, self.bearer()?)
            .header(TOKEN_TYPE, self.token_type.clone())
            .send()
            .await
            .map_err(|e| self.network_error(&e))?;
        let status = resp.status();
        if status != StatusCode::OK && status != StatusCode::ACCEPTED {
            let body = read_capped(&mut resp, MAX_ERROR_BYTES, true)
                .await
                .unwrap_or_default();
            return Err(status_error(status, &body, what));
        }
        let gzip = resp
            .headers()
            .get(CONTENT_ENCODING)
            .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"gzip"));
        let body = read_capped(&mut resp, MAX_ANSWER_BYTES, false)
            .await
            .map_err(|e| match e {
                ReadError::TooLarge => {
                    anyhow!("Snowflake's answer for {what} is larger than {MAX_ANSWER_BYTES} bytes")
                }
                ReadError::Network(e) => self.network_error(&e),
            })?;
        let body = if gzip || body.starts_with(&[0x1f, 0x8b]) {
            let mut out = Vec::new();
            flate2::read::MultiGzDecoder::new(body.as_slice())
                .take(MAX_ANSWER_BYTES as u64 + 1)
                .read_to_end(&mut out)
                .map_err(|_| anyhow!("Snowflake's compressed answer for {what} cannot be read"))?;
            if out.len() > MAX_ANSWER_BYTES {
                bail!("Snowflake's answer for {what} is larger than {MAX_ANSWER_BYTES} bytes");
            }
            out
        } else {
            body
        };
        let json = serde_json::from_slice(&body)
            .map_err(|_| anyhow!("Snowflake's answer for {what} is not the JSON expected"))?;
        Ok((status, json))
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
            "Snowflake at {} {what}",
            self.cfg.endpoint.as_str().trim_end_matches('/')
        )
    }
}

fn handle_of(answer: &Value, what: &str) -> Result<String> {
    answer
        .get("statementHandle")
        .and_then(Value::as_str)
        .filter(|h| !h.is_empty() && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .map(String::from)
        .ok_or_else(|| anyhow!("Snowflake's answer for {what} has no statement handle"))
}

fn add_rows(rows: &mut Rows, data: Option<Value>, max_rows: usize, what: &str) -> Result<()> {
    let data = match data {
        None | Some(Value::Null) => return Ok(()),
        Some(Value::Array(d)) => d,
        Some(_) => bail!("Snowflake's rows for {what} are not the JSON expected"),
    };
    if rows.data.len() + data.len() > max_rows {
        return Err(anyhow::Error::new(TooManyRows)
            .context(format!("{what} has more than {max_rows} rows")));
    }
    for row in data {
        let Value::Array(cells) = row else {
            bail!("Snowflake's rows for {what} are not the JSON expected");
        };
        if cells.len() != rows.columns.len() {
            bail!("a row of {what} has another number of values than columns");
        }
        rows.data.push(
            cells
                .into_iter()
                .map(|c| match c {
                    Value::Null => None,
                    Value::String(s) => Some(s),
                    other => Some(other.to_string()),
                })
                .collect(),
        );
    }
    Ok(())
}

/// Text from an answer, without control characters and at most 300
/// characters.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(300).collect()
}

#[derive(Deserialize)]
struct Failure {
    code: Option<String>,
    message: Option<String>,
    #[serde(rename = "sqlState")]
    sql_state: Option<String>,
}

fn status_error(status: StatusCode, body: &[u8], what: &str) -> anyhow::Error {
    let failure: Option<Failure> = serde_json::from_slice(body).ok();
    let code = failure
        .as_ref()
        .and_then(|f| f.code.as_deref())
        .map(clean)
        .unwrap_or_default();
    let state = failure
        .as_ref()
        .and_then(|f| f.sql_state.as_deref())
        .map(clean)
        .unwrap_or_default();
    let message = failure
        .and_then(|f| f.message)
        .map(|m| clean(&m))
        .unwrap_or_default();
    let mut tag = format!("HTTP {}", status.as_u16());
    if !code.is_empty() {
        tag.push_str(&format!(", code {code}"));
    }
    if !state.is_empty() {
        tag.push_str(&format!(", SQLSTATE {state}"));
    }
    let detail = if message.is_empty() {
        String::new()
    } else {
        format!(": {message}")
    };
    match status.as_u16() {
        401 => anyhow!(
            "Snowflake refused the credentials ({tag}){detail}; check the user, the key registered for it (its fingerprint) or the token"
        ),
        403 => anyhow!("Snowflake refused access for {what} ({tag}){detail}"),
        408 => anyhow!(
            "the statement for {what} ran past Snowflake's {STATEMENT_TIMEOUT_SECS} s limit ({tag})"
        ),
        422 => anyhow!("Snowflake could not run the statement for {what} ({tag}){detail}"),
        429 | 503 => anyhow!("Snowflake asks to slow down ({tag}){detail}; sync again later"),
        300..=399 => anyhow!(
            "Snowflake answered with a redirect (HTTP {}), which is not followed: check the account and the endpoint",
            status.as_u16()
        ),
        _ => anyhow!("Snowflake refused the request for {what} ({tag}){detail}"),
    }
}

#[cfg(test)]
pub mod tests {
    use std::io::Write as _;
    use std::sync::{Arc, Mutex};

    use axum::http::{HeaderMap, Method, StatusCode};
    use axum::response::{IntoResponse, Response};

    use super::*;
    use crate::snowflake::config::tests::{b64, test_key};

    /// One request the mock saw: method, path and query, the headers and
    /// the JSON body (`Null` for a GET).
    pub type Hit = (Method, String, HeaderMap, Value);

    /// What the mock answers: a function of the method, the path and query
    /// and the statement (empty for a GET).
    pub type Answer = Arc<dyn Fn(&Method, &str, &str) -> Response + Send + Sync>;

    pub struct Mock {
        pub hits: Arc<Mutex<Vec<Hit>>>,
        pub base: String,
    }

    pub async fn start(answer: Answer) -> Mock {
        let hits: Arc<Mutex<Vec<Hit>>> = Arc::default();
        let seen = hits.clone();
        let app = axum::Router::new().fallback(
            move |method: Method, uri: axum::http::Uri, headers: HeaderMap, body: String| {
                let seen = seen.clone();
                let answer = answer.clone();
                async move {
                    let target = uri
                        .path_and_query()
                        .map(|p| p.as_str().to_string())
                        .unwrap_or_default();
                    let json: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    let statement = json
                        .get("statement")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    seen.lock()
                        .unwrap()
                        .push((method.clone(), target.clone(), headers, json));
                    answer(&method, &target, &statement)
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

    pub fn json_answer(status: StatusCode, body: Value) -> Response {
        (status, axum::Json(body)).into_response()
    }

    /// A finished result with these columns and rows, in one partition.
    pub fn result(columns: &[&str], rows: Value) -> Response {
        let row_type: Vec<Value> = columns
            .iter()
            .map(|c| json!({"name": c, "type": "text"}))
            .collect();
        json_answer(
            StatusCode::OK,
            json!({
                "resultSetMetaData": {"format": "jsonv2", "rowType": row_type, "partitionInfo": [{"rowCount": 1}]},
                "data": rows,
                "statementHandle": "01b2-0001",
                "code": "090001",
            }),
        )
    }

    pub fn key_dsn(base: &str, rest: &str) -> String {
        let (pem, _, _) = test_key();
        format!(
            "snowflake://xy12345.us-east-1?user=catalog_ro&private_key={}&endpoint={base}&allow_http=true{rest}",
            b64(&pem)
        )
    }

    pub fn client(dsn: &str) -> SnowflakeClient {
        SnowflakeClient::new(SnowflakeConfig::parse(dsn).unwrap()).unwrap()
    }

    #[test]
    fn only_one_select_show_or_describe_is_sent() {
        for ok in [
            "SELECT 1",
            "  show primary keys in database \"SHOP\"",
            "DESCRIBE TABLE t",
            "SELECT 'a' FROM \"x\"\"y\".INFORMATION_SCHEMA.TABLES",
            // Inside quotes, any character is a name or a value.
            "SHOW PRIMARY KEYS IN DATABASE \"SALES;2025 (old) $x -- /*\"",
            "SELECT A FROM T WHERE B <> 'it''s; (x) ->> $y' AND C = 'a\\'; b'",
            "SELECT -1, 2-1",
        ] {
            read_only(ok).unwrap();
        }
        for refused in [
            "INSERT INTO t VALUES (1)",
            "SELECT 1; DROP TABLE t",
            "CALL p()",
            "WITH x AS (DELETE FROM t) SELECT 1",
            "",
            "DESC TABLE t",
            "SELECT SYSTEM$CANCEL_ALL_QUERIES(1)",
            "SELECT SYSTEM$ABORT_SESSION 1",
            "SELECT * FROM TABLE(f())",
            "SHOW TABLES ->> DELETE FROM t",
            "SELECT 1 -- x",
            "SELECT /* x */ 1",
            "SELECT 1 // x",
            // A quote inside a '//' comment would hide the second statement.
            "SELECT 1 // '\n; DROP TABLE t //'",
            "SELECT 'open",
            "SELECT \"open",
            "SELECT 'a\\' ; DROP TABLE t",
            "SELECT '' ; DROP TABLE t",
        ] {
            assert!(read_only(refused).is_err(), "{refused}");
        }
        assert_eq!(quote("Staging \"Area\""), "\"Staging \"\"Area\"\"\"");
    }

    #[tokio::test]
    async fn a_statement_is_posted_with_the_key_and_its_rows_read() {
        let mock = start(Arc::new(|_, _, _| {
            result(
                &["NAME", "KIND"],
                json!([["SHOP", "STANDARD"], ["LAKE", null]]),
            )
        }))
        .await;
        let c = client(&key_dsn(&mock.base, "&warehouse=WH&role=READER"));
        let rows = c
            .query("SHOW DATABASES", "the databases", 10)
            .await
            .unwrap();
        assert_eq!(rows.columns, ["name", "kind"]);
        assert_eq!(
            rows.data,
            [
                vec![Some("SHOP".into()), Some("STANDARD".into())],
                vec![Some("LAKE".into()), None]
            ]
        );
        assert_eq!(rows.index("Kind"), Some(1));

        let hits = mock.hits.lock().unwrap();
        let (method, target, headers, body) = &hits[0];
        assert_eq!(
            (method, target.as_str()),
            (&Method::POST, "/api/v2/statements?async=true")
        );
        assert!(
            headers["authorization"]
                .to_str()
                .unwrap()
                .starts_with("Bearer ey")
        );
        assert_eq!(
            headers["x-snowflake-authorization-token-type"],
            "KEYPAIR_JWT"
        );
        assert_eq!(headers["accept"], "application/json");
        assert_eq!(
            body,
            &json!({
                "statement": "SHOW DATABASES",
                "timeout": 60,
                "parameters": {"MULTI_STATEMENT_COUNT": "1"},
                "warehouse": "WH",
                "role": "READER",
            })
        );
    }

    #[tokio::test]
    async fn a_refused_statement_sends_nothing_and_a_token_is_typed() {
        let mock = start(Arc::new(|_, _, _| result(&["X"], json!([])))).await;
        let c = client(&format!(
            "snowflake://acme?user=u&token=pat-SECRET&endpoint={}&allow_http=true",
            mock.base
        ));
        assert!(c.query("DROP DATABASE SHOP", "x", 10).await.is_err());
        assert!(mock.hits.lock().unwrap().is_empty());
        c.query("SELECT 1", "x", 10).await.unwrap();
        let hits = mock.hits.lock().unwrap();
        assert_eq!(hits[0].2["authorization"], "Bearer pat-SECRET");
        assert_eq!(
            hits[0].2["x-snowflake-authorization-token-type"],
            "PROGRAMMATIC_ACCESS_TOKEN"
        );
    }

    #[tokio::test]
    async fn a_running_statement_is_polled_and_later_partitions_read_gzip_too() {
        let polls = Arc::new(Mutex::new(0));
        let seen = polls.clone();
        let mock = start(Arc::new(move |method, target, _| {
            if method == Method::POST {
                return json_answer(
                    StatusCode::ACCEPTED,
                    json!({"code": "333334", "statementHandle": "01b2-0002", "statementStatusUrl": "/api/v2/statements/01b2-0002"}),
                );
            }
            if target.ends_with("partition=1") {
                return json_answer(StatusCode::OK, json!({"data": [["b"]]}));
            }
            if target.ends_with("partition=2") {
                let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                gz.write_all(br#"{"data": [["c"], ["d"]]}"#).unwrap();
                let mut r = (StatusCode::OK, gz.finish().unwrap()).into_response();
                r.headers_mut().insert("content-encoding", "gzip".parse().unwrap());
                return r;
            }
            let mut n = seen.lock().unwrap();
            *n += 1;
            if *n < 2 {
                return json_answer(StatusCode::ACCEPTED, json!({"code": "333334", "statementHandle": "01b2-0002"}));
            }
            json_answer(
                StatusCode::OK,
                json!({
                    "resultSetMetaData": {"rowType": [{"name": "V"}], "partitionInfo": [{}, {}, {}]},
                    "data": [["a"]],
                    "statementHandle": "01b2-0002",
                }),
            )
        }))
        .await;
        let c = client(&key_dsn(&mock.base, ""));
        let rows = c.query("SELECT v FROM t", "the values", 10).await.unwrap();
        let values: Vec<&str> = rows.data.iter().map(|r| r[0].as_deref().unwrap()).collect();
        assert_eq!(values, ["a", "b", "c", "d"]);
        assert_eq!(*polls.lock().unwrap(), 2);
        let hits = mock.hits.lock().unwrap().clone();
        let targets: Vec<&str> = hits.iter().map(|h| h.1.as_str()).collect();
        assert_eq!(
            targets,
            [
                "/api/v2/statements?async=true",
                "/api/v2/statements/01b2-0002",
                "/api/v2/statements/01b2-0002",
                "/api/v2/statements/01b2-0002?partition=1",
                "/api/v2/statements/01b2-0002?partition=2",
            ]
        );
        assert!(hits[1..].iter().all(|h| h.0 == Method::GET));
        // The row bound counts every partition.
        *polls.lock().unwrap() = 5;
        let err = c
            .query("SELECT v FROM t", "the values", 3)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "the values has more than 3 rows");
    }

    #[tokio::test]
    async fn errors_keep_snowflakes_code_and_never_the_secrets() {
        let mock = start(Arc::new(|_, _, statement| {
            let (status, body) = match statement {
                "SELECT 401" => (401, json!({"code": "390144", "message": "JWT token is invalid."})),
                "SELECT 403" => (403, json!({"code": "390101", "message": "Role not granted"})),
                "SELECT 422" => (422, json!({"code": "002003", "sqlState": "02000", "message": "Database 'GONE' does not exist or not authorized.\n"})),
                "SELECT 429" => (429, json!({})),
                "SELECT 408" => (408, json!({"code": "000630"})),
                "SELECT 301" => {
                    let mut r = (StatusCode::MOVED_PERMANENTLY, "").into_response();
                    r.headers_mut().insert("location", "http://elsewhere.test/".parse().unwrap());
                    return r;
                }
                "SELECT huge" => return (StatusCode::OK, vec![b' '; MAX_ANSWER_BYTES + 1]).into_response(),
                "SELECT garbled" => return (StatusCode::OK, "<html>").into_response(),
                "SELECT nocolumns" => return json_answer(StatusCode::OK, json!({"data": []})),
                "SELECT short" => return result(&["A", "B"], json!([["only one"]])),
                "SELECT parts" => {
                    return json_answer(
                        StatusCode::OK,
                        json!({
                            "resultSetMetaData": {"rowType": [{"name": "A"}], "partitionInfo": vec![json!({}); 1001]},
                            "data": [],
                            "statementHandle": "01b2-0003",
                        }),
                    );
                }
                _ => (500, json!({"message": "Internal error"})),
            };
            json_answer(StatusCode::from_u16(status).unwrap(), body)
        }))
        .await;
        let c = client(&format!(
            "snowflake://acme?user=u&token=SECRET-token&endpoint={}&allow_http=true",
            mock.base
        ));
        let cases = [
            (
                "SELECT 401",
                "Snowflake refused the credentials (HTTP 401, code 390144): JWT token is invalid.; check the user",
            ),
            (
                "SELECT 403",
                "Snowflake refused access for the tables of database SHOP (HTTP 403, code 390101): Role not granted",
            ),
            (
                "SELECT 422",
                "Snowflake could not run the statement for the tables of database SHOP (HTTP 422, code 002003, SQLSTATE 02000): Database 'GONE' does not exist or not authorized.",
            ),
            ("SELECT 429", "Snowflake asks to slow down (HTTP 429)"),
            (
                "SELECT 408",
                "ran past Snowflake's 60 s limit (HTTP 408, code 000630)",
            ),
            ("SELECT 301", "redirect (HTTP 301), which is not followed"),
            ("SELECT huge", "larger than 33554432 bytes"),
            ("SELECT garbled", "not the JSON expected"),
            ("SELECT nocolumns", "has no columns"),
            ("SELECT short", "another number of values than columns"),
            ("SELECT parts", "has more than 1000 partitions"),
            (
                "SELECT other",
                "Snowflake refused the request for the tables of database SHOP (HTTP 500): Internal error",
            ),
        ];
        for (statement, expected) in cases {
            let err = c
                .query(statement, "the tables of database SHOP", 10)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains(expected), "{statement}: {err}");
            assert!(!err.contains("SECRET"), "{err}");
        }
        // Nothing listens on the port any more.
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let c = client(&format!(
            "snowflake://acme?user=u&token=t&endpoint=http://127.0.0.1:{closed}&allow_http=true"
        ));
        let err = c.query("SELECT 1", "x", 1).await.unwrap_err().to_string();
        assert_eq!(
            err,
            format!("Snowflake at http://127.0.0.1:{closed} cannot be reached")
        );
    }
}
