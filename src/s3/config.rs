//! The S3 source URL: where the files are and how to reach them.
//!
//! ```text
//! s3://BUCKET[/PREFIX][?endpoint=URL&region=R&addressing=path|virtual
//!                       &access_key_id=ID&secret_access_key=SECRET
//!                       &session_token=T&anonymous=true&allow_http=true]
//! ```
//!
//! Values are percent-decoded; `+` stays `+`, so a secret key with `+` or
//! `/` needs no escaping beyond `%2B` being accepted too. A value holding
//! `&`, `=`, `#` or `%` must escape them (`%26`, `%3D`, `%23`, `%25`): the
//! query is split before it is decoded, so a raw `&` ends the value there.
//! Errors never repeat the URL or a value of it, since it holds the secret.

use anyhow::{Result, anyhow, bail};
use reqwest::Url;

use super::sigv4::Credentials;

/// How the bucket is named in requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Addressing {
    /// `https://endpoint/bucket/key`
    Path,
    /// `https://bucket.endpoint/key`
    Virtual,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Auth {
    Anonymous,
    Keys(Credentials),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Config {
    pub bucket: String,
    /// Empty, or ends with `/`.
    pub prefix: String,
    /// Scheme, host and port only.
    pub endpoint: Url,
    pub region: String,
    pub addressing: Addressing,
    pub auth: Auth,
    /// The endpoint is `http://`, which the URL allowed explicitly.
    pub plain_http: bool,
}

const PARAMS: &[&str] = &[
    "endpoint",
    "region",
    "addressing",
    "access_key_id",
    "secret_access_key",
    "session_token",
    "anonymous",
    "allow_http",
];

impl S3Config {
    pub fn parse(dsn: &str) -> Result<Self> {
        let dsn = dsn.trim();
        let rest = dsn
            .strip_prefix("s3://")
            .ok_or_else(|| anyhow!("an s3 source is a URL starting with s3://BUCKET"))?;
        if rest.contains('#') {
            bail!("the s3 URL cannot have a fragment (#)");
        }
        let (location, query) = rest.split_once('?').unwrap_or((rest, ""));
        let (bucket, prefix) = location.split_once('/').unwrap_or((location, ""));
        if bucket.contains('@') {
            bail!(
                "put the credentials in access_key_id and secret_access_key parameters, not before the bucket"
            );
        }
        validate_bucket(bucket)?;
        let mut prefix = decode(prefix, "the prefix")?;
        while let Some(p) = prefix.strip_prefix('/') {
            prefix = p.to_string();
        }
        if !prefix.is_empty() && !prefix.ends_with('/') {
            prefix.push('/');
        }
        if prefix.split('/').any(|s| s == "." || s == "..") {
            bail!("the prefix cannot hold '.' or '..' segments");
        }

        let mut values: Vec<(String, String)> = Vec::new();
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if !PARAMS.contains(&k) {
                // The name is not repeated: after a value holding a raw '&'
                // it is the tail of that value, perhaps of the secret.
                bail!(
                    "the s3 URL has an unknown parameter (known: {}); write '&' inside a value as %26",
                    PARAMS.join(", ")
                );
            }
            if values.iter().any(|(seen, _)| seen == k) {
                bail!("s3 URL parameter {k} is given twice");
            }
            values.push((k.to_string(), decode(v, k)?));
        }
        let get = |k: &str| {
            values
                .iter()
                .find(|(seen, _)| seen == k)
                .map(|(_, v)| v.as_str())
        };
        let flag = |k: &str| -> Result<bool> {
            match get(k) {
                None | Some("false") => Ok(false),
                Some("true") => Ok(true),
                Some(_) => bail!("s3 URL parameter {k} must be true or false"),
            }
        };

        let region = get("region").unwrap_or("us-east-1").to_string();
        if region.is_empty()
            || !region
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            bail!("the region must be letters, digits, '-' or '_' (such as us-east-1 or auto)");
        }
        let custom = get("endpoint").is_some();
        let endpoint_text = match get("endpoint") {
            Some(e) => e.to_string(),
            None => format!("https://s3.{region}.amazonaws.com"),
        };
        let allow_http = flag("allow_http")?;
        let endpoint = parse_endpoint(&endpoint_text, allow_http)?;
        let plain_http = endpoint.scheme() == "http";
        let addressing = match get("addressing") {
            Some("path") => Addressing::Path,
            Some("virtual") => Addressing::Virtual,
            // A bucket name with '.' makes a host that a wildcard TLS
            // certificate (*.s3.region.amazonaws.com) does not cover.
            None if custom || bucket.contains('.') => Addressing::Path,
            None => Addressing::Virtual,
            Some(_) => bail!("addressing must be path or virtual"),
        };
        if addressing == Addressing::Virtual && bucket.contains('.') && !custom {
            bail!(
                "a bucket name with '.' cannot be reached virtual-hosted on the AWS endpoint (its wildcard certificate does not cover the host); use addressing=path"
            );
        }
        if addressing == Addressing::Virtual && endpoint.host_str().is_some_and(is_ip) {
            bail!(
                "virtual-hosted addressing needs a host name, not an IP address; use addressing=path"
            );
        }

        let anonymous = flag("anonymous")?;
        let key_id = get("access_key_id").filter(|v| !v.is_empty());
        let secret = get("secret_access_key").filter(|v| !v.is_empty());
        let token = get("session_token").filter(|v| !v.is_empty());
        let auth = match (anonymous, key_id, secret) {
            (true, None, None) if token.is_none() => Auth::Anonymous,
            (true, ..) => bail!("anonymous=true cannot be given with credentials"),
            (false, Some(id), Some(secret)) => {
                for (name, v) in [
                    ("access_key_id", id),
                    ("secret_access_key", secret),
                    ("session_token", token.unwrap_or("")),
                ] {
                    if v.chars().any(char::is_control) {
                        bail!("{name} holds control characters");
                    }
                }
                Auth::Keys(Credentials {
                    access_key_id: id.to_string(),
                    secret_access_key: secret.to_string(),
                    session_token: token.map(String::from),
                })
            }
            (false, Some(_), None) => bail!("access_key_id needs secret_access_key"),
            (false, None, Some(_)) => bail!("secret_access_key needs access_key_id"),
            (false, None, None) => bail!(
                "give access_key_id and secret_access_key, or anonymous=true for a public bucket"
            ),
        };

        Ok(Self {
            bucket: bucket.to_string(),
            prefix,
            endpoint,
            region,
            addressing,
            auth,
            plain_http,
        })
    }

    /// The base URL of the bucket, without a trailing `/`:
    /// `https://endpoint/bucket` or `https://bucket.endpoint`.
    pub fn bucket_url(&self) -> Url {
        let mut url = self.endpoint.clone();
        match self.addressing {
            Addressing::Path => url.set_path(&format!("/{}", self.bucket)),
            Addressing::Virtual => {
                let host = format!("{}.{}", self.bucket, url.host_str().unwrap_or_default());
                // The bucket was validated as a DNS label sequence.
                let _ = url.set_host(Some(&host));
                url.set_path("");
            }
        }
        url
    }
}

fn parse_endpoint(text: &str, allow_http: bool) -> Result<Url> {
    let url = Url::parse(text).map_err(|_| anyhow!("the endpoint is not a URL"))?;
    match url.scheme() {
        "https" => {}
        "http" if allow_http => {}
        "http" => bail!(
            "the endpoint is plain http: add allow_http=true to send requests (and their signatures) unencrypted, such as to a local MinIO"
        ),
        _ => bail!("the endpoint must be an https:// URL"),
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("the endpoint cannot hold credentials");
    }
    if url.query().is_some() || url.fragment().is_some() {
        bail!("the endpoint cannot have a query or a fragment");
    }
    if !matches!(url.path(), "" | "/") {
        bail!("the endpoint is a host and port only, with no path");
    }
    if url.host_str().is_none_or(str::is_empty) {
        bail!("the endpoint has no host");
    }
    let mut url = url;
    url.set_path("");
    Ok(url)
}

/// S3 bucket naming: 3 to 63 lowercase letters, digits, '.' and '-',
/// starting and ending with a letter or digit.
fn validate_bucket(bucket: &str) -> Result<()> {
    let ok = (3..=63).contains(&bucket.len())
        && bucket
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        && bucket
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && bucket
            .bytes()
            .last()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && !bucket.contains("..");
    if !ok {
        bail!(
            "the bucket name must be 3 to 63 lowercase letters, digits, '.' or '-', starting and ending with a letter or digit"
        );
    }
    Ok(())
}

fn is_ip(host: &str) -> bool {
    host.parse::<std::net::IpAddr>().is_ok() || host.starts_with('[')
}

/// Percent-decodes `s`; `+` is kept. `what` names the part in errors.
pub(crate) fn decode(s: &str, what: &str) -> Result<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes
                .get(i + 1..i + 3)
                .and_then(|h| std::str::from_utf8(h).ok())
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or_else(|| anyhow!("{what} has a bad percent escape"))?;
            out.push(hex);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| anyhow!("{what} is not UTF-8 once decoded"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYS: &str = "access_key_id=AKID&secret_access_key=wJal%2Fr+X";

    #[test]
    fn aws_defaults_to_virtual_hosted_https() {
        let c =
            S3Config::parse(&format!("s3://acme-lake/raw/sales?region=eu-west-1&{KEYS}")).unwrap();
        assert_eq!(c.bucket, "acme-lake");
        assert_eq!(c.prefix, "raw/sales/");
        assert_eq!(c.region, "eu-west-1");
        assert_eq!(c.addressing, Addressing::Virtual);
        assert!(!c.plain_http);
        assert_eq!(
            c.bucket_url().as_str(),
            "https://acme-lake.s3.eu-west-1.amazonaws.com/"
        );
        match c.auth {
            Auth::Keys(k) => {
                assert_eq!(k.access_key_id, "AKID");
                assert_eq!(k.secret_access_key, "wJal/r+X");
                assert_eq!(k.session_token, None);
            }
            Auth::Anonymous => panic!("keys expected"),
        }
    }

    #[test]
    fn a_custom_endpoint_defaults_to_path_style() {
        let c = S3Config::parse(&format!(
            "s3://lake?endpoint=http://127.0.0.1:9000&allow_http=true&{KEYS}"
        ))
        .unwrap();
        assert_eq!(c.prefix, "");
        assert_eq!(c.region, "us-east-1");
        assert_eq!(c.addressing, Addressing::Path);
        assert!(c.plain_http);
        assert_eq!(c.bucket_url().as_str(), "http://127.0.0.1:9000/lake");

        let r2 = S3Config::parse(
            "s3://lake/p/?endpoint=https%3A%2F%2Facct.r2.cloudflarestorage.com&region=auto&addressing=virtual&anonymous=true",
        )
        .unwrap();
        assert_eq!(r2.auth, Auth::Anonymous);
        assert_eq!(r2.prefix, "p/");
        assert_eq!(
            r2.bucket_url().as_str(),
            "https://lake.acct.r2.cloudflarestorage.com/"
        );
    }

    #[test]
    fn a_bucket_with_dots_defaults_to_path_style() {
        let c = S3Config::parse("s3://acme.lake?anonymous=true").unwrap();
        assert_eq!(c.addressing, Addressing::Path);
        assert_eq!(
            c.bucket_url().as_str(),
            "https://s3.us-east-1.amazonaws.com/acme.lake"
        );
        // A custom endpoint may serve its own certificate for the host.
        let c = S3Config::parse(
            "s3://acme.lake?anonymous=true&endpoint=https://store.example&addressing=virtual",
        )
        .unwrap();
        assert_eq!(c.bucket_url().as_str(), "https://acme.lake.store.example/");
    }

    #[test]
    fn plain_http_needs_the_flag() {
        let err = S3Config::parse(&format!("s3://lake?endpoint=http://minio:9000&{KEYS}"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("allow_http=true"), "{err}");
    }

    #[test]
    fn session_tokens_are_kept() {
        let c = S3Config::parse(&format!("s3://lake?{KEYS}&session_token=T%2B1")).unwrap();
        assert!(
            matches!(c.auth, Auth::Keys(Credentials { session_token: Some(ref t), .. }) if t == "T+1")
        );
    }

    #[test]
    fn refusals_never_repeat_the_secret() {
        let cases = [
            ("http://lake", "s3://"),
            ("s3://Lake?anonymous=true", "bucket name"),
            ("s3://ab?anonymous=true", "bucket name"),
            ("s3://lake", "anonymous=true"),
            ("s3://lake?access_key_id=A", "needs secret_access_key"),
            ("s3://lake?secret_access_key=SEKRIT", "needs access_key_id"),
            (
                "s3://lake?anonymous=true&secret_access_key=SEKRIT&access_key_id=A",
                "cannot be given",
            ),
            ("s3://lake?anonymous=yes", "true or false"),
            ("s3://lake?anonymous=true&anonymous=true", "twice"),
            ("s3://lake?anonymous=true&color=red", "unknown"),
            (
                "s3://lake?access_key_id=A&secret_access_key=abc&SEKRITTAIL",
                "%26",
            ),
            (
                "s3://my.lake?anonymous=true&addressing=virtual",
                "addressing=path",
            ),
            (
                "s3://my.lake?anonymous=true&addressing=virtual&region=eu-west-1",
                "addressing=path",
            ),
            ("s3://lake?anonymous=true&addressing=dns", "path or virtual"),
            ("s3://lake?anonymous=true&region=us east", "region"),
            ("s3://lake?anonymous=true&endpoint=ftp://h", "https://"),
            (
                "s3://lake?anonymous=true&endpoint=https://u:SEKRIT@h",
                "credentials",
            ),
            (
                "s3://lake?anonymous=true&endpoint=https://h/path",
                "no path",
            ),
            (
                "s3://lake?anonymous=true&endpoint=https://10.0.0.1&addressing=virtual",
                "IP address",
            ),
            ("s3://lake/a/../b?anonymous=true", "'..'"),
            ("s3://lake/%zz?anonymous=true", "percent"),
            ("s3://AKID:SEKRIT@lake", "parameters"),
            ("s3://lake?anonymous=true#x", "fragment"),
            (
                "s3://lake?access_key_id=A&secret_access_key=SEK%0ARIT",
                "control",
            ),
        ];
        for (dsn, expected) in cases {
            let err = S3Config::parse(dsn).unwrap_err().to_string();
            assert!(err.contains(expected), "{dsn}: {err}");
            assert!(
                !err.contains("SEKRIT") && !err.contains("SEK"),
                "{dsn}: {err}"
            );
        }
    }
}
