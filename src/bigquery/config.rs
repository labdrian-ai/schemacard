//! The BigQuery source URL: which project and datasets, and the credentials.
//!
//! ```text
//! bigquery://PROJECT[?datasets=A,B&credentials=BASE64|credentials_file=PATH
//!                     |access_token=TOKEN&endpoint=URL&allow_http=true]
//! ```
//!
//! Values are percent-decoded like the S3 URL's: `+` stays `+`, and a value
//! holding `&`, `#` or `%` must escape them. `credentials` is the
//! service-account key JSON in base64 (standard or URL-safe, padding
//! optional). `credentials_file` is read once, at `source add`, and replaced
//! by `credentials` ([`normalize`]). Errors never repeat the URL or a value of
//! it, since it holds the secret.

use std::fmt;
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD_NO_PAD_INDIFFERENT, URL_SAFE_NO_PAD_INDIFFERENT};
use reqwest::Url;
use rustls::SignatureScheme;
use rustls::sign::SigningKey;
use rustls_pki_types::PrivateKeyDer;
use rustls_pki_types::pem::PemObject;

use crate::s3::config::decode;

/// Google's API, used unless the URL names another endpoint.
pub const API_ENDPOINT: &str = "https://bigquery.googleapis.com";
/// The largest key file read; Google's keys are about 2.3 KB.
const MAX_KEY_BYTES: u64 = 64 << 10;

const PARAMS: &[&str] = &[
    "datasets",
    "credentials",
    "credentials_file",
    "access_token",
    "endpoint",
    "allow_http",
];

#[derive(Clone)]
pub enum Auth {
    /// A service-account key: each sync signs a JWT and exchanges it.
    Key(ServiceAccountKey),
    /// An OAuth access token, sent as it is.
    Token(String),
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Auth::Key(k) => write!(f, "Key({})", k.client_email),
            Auth::Token(_) => f.write_str("Token(..)"),
        }
    }
}

/// The parts of a service-account key the JWT needs.
#[derive(Clone)]
pub struct ServiceAccountKey {
    pub client_email: String,
    pub signer: Arc<dyn SigningKey>,
}

#[derive(Debug, Clone)]
pub struct BigQueryConfig {
    pub project: String,
    /// Empty: every dataset the credentials can list.
    pub datasets: Vec<String>,
    /// Scheme, host and port only, no trailing `/`.
    pub endpoint: Url,
    /// The endpoint is `http://`, which the URL allowed explicitly.
    pub plain_http: bool,
    pub auth: Auth,
}

/// The URL split into its project and its raw `key=value` pairs, still
/// percent-encoded.
struct Raw<'a> {
    project: &'a str,
    pairs: Vec<(&'a str, &'a str)>,
}

fn split(dsn: &str) -> Result<Raw<'_>> {
    let rest = dsn
        .strip_prefix("bigquery://")
        .ok_or_else(|| anyhow!("a bigquery source is a URL starting with bigquery://PROJECT"))?;
    if rest.contains('#') {
        bail!("the bigquery URL cannot have a fragment (#)");
    }
    let (project, query) = rest.split_once('?').unwrap_or((rest, ""));
    if project.contains('@') {
        bail!(
            "put the credentials in the credentials or access_token parameter, not before the project"
        );
    }
    if project.contains('/') {
        bail!("the bigquery URL names a project only; list datasets with datasets=A,B");
    }
    validate_project(project)?;
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if !PARAMS.contains(&k) {
            // The name is not repeated: after a value holding a raw '&' it
            // is the tail of that value, perhaps of the secret.
            bail!(
                "the bigquery URL has an unknown parameter (known: {}); write '&' inside a value as %26",
                PARAMS.join(", ")
            );
        }
        if pairs.iter().any(|(seen, _)| *seen == k) {
            bail!("bigquery URL parameter {k} is given twice");
        }
        pairs.push((k, v));
    }
    Ok(Raw { project, pairs })
}

impl BigQueryConfig {
    pub fn parse(dsn: &str) -> Result<Self> {
        let raw = split(dsn.trim())?;
        let mut values: Vec<(&str, String)> = Vec::new();
        for (k, v) in &raw.pairs {
            values.push((k, decode(v, k)?));
        }
        let get = |k: &str| {
            values
                .iter()
                .find(|(seen, _)| *seen == k)
                .map(|(_, v)| v.as_str())
        };

        let datasets = match get("datasets") {
            None => Vec::new(),
            Some(list) => {
                let names: Vec<String> = list.split(',').map(|d| d.trim().to_string()).collect();
                for (i, name) in names.iter().enumerate() {
                    validate_dataset(name)?;
                    if names[..i].contains(name) {
                        bail!("dataset {name} is listed twice in datasets=");
                    }
                }
                names
            }
        };

        let allow_http = match get("allow_http") {
            None | Some("false") => false,
            Some("true") => true,
            Some(_) => bail!("bigquery URL parameter allow_http must be true or false"),
        };
        let endpoint = parse_endpoint(get("endpoint").unwrap_or(API_ENDPOINT), allow_http)?;
        let plain_http = endpoint.scheme() == "http";

        let given = ["credentials", "credentials_file", "access_token"]
            .into_iter()
            .filter(|k| get(k).is_some_and(|v| !v.is_empty()))
            .count();
        if given != 1 {
            bail!(
                "give exactly one of credentials (the service-account key JSON in base64), credentials_file (its path) or access_token"
            );
        }
        let auth = if let Some(b64) = get("credentials").filter(|v| !v.is_empty()) {
            Auth::Key(ServiceAccountKey::from_json(&key_json(b64)?)?)
        } else if let Some(path) = get("credentials_file").filter(|v| !v.is_empty()) {
            Auth::Key(ServiceAccountKey::from_json(&read_key_file(path)?)?)
        } else {
            let token = get("access_token").unwrap_or_default();
            if token.chars().any(|c| c.is_control() || c.is_whitespace()) {
                bail!("access_token holds spaces or control characters");
            }
            Auth::Token(token.to_string())
        };

        Ok(Self {
            project: raw.project.to_string(),
            datasets,
            endpoint,
            plain_http,
            auth,
        })
    }
}

/// Checks the URL and, when it names a `credentials_file`, reads the key and
/// puts it in the URL as `credentials`, so the store seals the key itself
/// and the file is no longer needed. Everything else is kept as written.
pub fn normalize(dsn: &str) -> Result<String> {
    let dsn = dsn.trim();
    let raw = split(dsn)?;
    let file = raw
        .pairs
        .iter()
        .find(|(k, v)| *k == "credentials_file" && !v.is_empty());
    let Some((_, path)) = file else {
        BigQueryConfig::parse(dsn)?;
        return Ok(dsn.to_string());
    };
    // The file is read once, and what is sealed is what was checked: the
    // URL built from it is parsed below, key included.
    let path = decode(path, "credentials_file")?;
    // URL-safe base64 without padding holds no '&', '=', '#' or '%'.
    let inline = URL_SAFE_NO_PAD_INDIFFERENT.encode(read_key_file(&path)?);
    let query: Vec<String> = raw
        .pairs
        .iter()
        // Empty credentials count as absent in parse(); dropped here so the
        // inline key does not make `credentials` appear twice.
        .filter(|(k, v)| {
            !(v.is_empty() && ["credentials", "credentials_file", "access_token"].contains(k))
        })
        .map(|(k, v)| {
            if *k == "credentials_file" {
                format!("credentials={inline}")
            } else {
                format!("{k}={v}")
            }
        })
        .collect();
    let stored = format!("bigquery://{}?{}", raw.project, query.join("&"));
    BigQueryConfig::parse(&stored)?;
    Ok(stored)
}

pub(crate) fn key_json(b64: &str) -> Result<Vec<u8>> {
    let b64: String = b64.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let engine = if b64.contains(['-', '_']) {
        URL_SAFE_NO_PAD_INDIFFERENT
    } else {
        STANDARD_NO_PAD_INDIFFERENT
    };
    engine
        .decode(b64.as_bytes())
        .map_err(|_| anyhow!("credentials is not base64; encode the key file with `base64 -w0`"))
}

pub(crate) fn read_key_file(path: &str) -> Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path)
        .map_err(|e| anyhow!("the credentials_file cannot be opened: {}", e.kind()))?;
    let mut bytes = Vec::new();
    file.take(MAX_KEY_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| anyhow!("the credentials_file cannot be read: {}", e.kind()))?;
    if bytes.len() as u64 > MAX_KEY_BYTES {
        bail!("the credentials_file is larger than {MAX_KEY_BYTES} bytes: it is not a key file");
    }
    Ok(bytes)
}

impl ServiceAccountKey {
    /// Reads a key file's JSON. Errors name the field that is wrong, never
    /// a value.
    pub fn from_json(json: &[u8]) -> Result<Self> {
        #[derive(serde::Deserialize)]
        struct KeyFile {
            #[serde(rename = "type")]
            kind: Option<String>,
            client_email: Option<String>,
            private_key: Option<String>,
        }
        let file: KeyFile = serde_json::from_slice(json)
            .map_err(|_| anyhow!("the service-account key is not a JSON object"))?;
        if file.kind.as_deref() != Some("service_account") {
            bail!("the key is not a service-account key (its \"type\" is not \"service_account\")");
        }
        let client_email = file
            .client_email
            .filter(|e| e.contains('@') && !e.chars().any(char::is_control))
            .ok_or_else(|| anyhow!("the service-account key has no valid client_email"))?;
        let pem = file
            .private_key
            .ok_or_else(|| anyhow!("the service-account key has no private_key"))?;
        let der = PrivateKeyDer::from_pem_slice(pem.as_bytes()).map_err(|_| {
            anyhow!("the service-account key's private_key is not a PEM private key")
        })?;
        let signer = rustls::crypto::aws_lc_rs::sign::any_supported_type(&der)
            .map_err(|_| anyhow!("the service-account key's private_key cannot be loaded"))?;
        if signer
            .choose_scheme(&[SignatureScheme::RSA_PKCS1_SHA256])
            .is_none()
        {
            bail!("the service-account key's private_key is not an RSA key");
        }
        Ok(Self {
            client_email,
            signer,
        })
    }
}

pub(crate) fn parse_endpoint(text: &str, allow_http: bool) -> Result<Url> {
    let url = Url::parse(text).map_err(|_| anyhow!("the endpoint is not a URL"))?;
    match url.scheme() {
        "https" => {}
        "http" if allow_http => {}
        "http" => bail!(
            "the endpoint is plain http: add allow_http=true to send requests (and the access token) unencrypted, such as to a local emulator"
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

/// Project IDs are lowercase letters, digits and '-', with an optional
/// `domain.com:` prefix for older projects.
fn validate_project(project: &str) -> Result<()> {
    let ok = !project.is_empty()
        && project.len() <= 100
        && project
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-.:".contains(&b))
        && project
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase());
    if !ok {
        bail!(
            "the project ID must start with a lowercase letter and hold only lowercase letters, digits, '-' (and a 'domain:' prefix)"
        );
    }
    Ok(())
}

/// Dataset IDs are letters, digits and '_', at most 1024 of them.
fn validate_dataset(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 1024
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        bail!("each dataset in datasets= must be letters, digits or '_'");
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use aws_lc_rs::encoding::AsDer;
    use aws_lc_rs::rsa::{KeyPair, KeySize};

    use super::*;

    /// A fresh RSA key as a service-account key file, and the key pair to
    /// check signatures with.
    pub fn test_key() -> (Vec<u8>, KeyPair) {
        let pair = KeyPair::generate(KeySize::Rsa2048).unwrap();
        let der = AsDer::<aws_lc_rs::encoding::Pkcs8V1Der>::as_der(&pair).unwrap();
        let body = base64::engine::general_purpose::STANDARD.encode(der.as_ref());
        let lines: Vec<&str> = body
            .as_bytes()
            .chunks(64)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect();
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            lines.join("\n")
        );
        let json = serde_json::json!({
            "type": "service_account",
            "project_id": "acme-shop",
            "private_key_id": "k1",
            "private_key": pem,
            "client_email": "catalog@acme-shop.iam.gserviceaccount.com",
            "token_uri": "https://elsewhere.test/token",
        });
        (serde_json::to_vec(&json).unwrap(), pair)
    }

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn a_key_in_base64_is_read_in_either_alphabet() {
        let (json, _) = test_key();
        for encoded in [
            b64(&json),
            b64(&json).trim_end_matches('=').to_string(),
            URL_SAFE_NO_PAD_INDIFFERENT.encode(&json),
        ] {
            let c = BigQueryConfig::parse(&format!(
                "bigquery://acme-shop?datasets=shop,staging&credentials={encoded}"
            ))
            .unwrap();
            assert_eq!(c.project, "acme-shop");
            assert_eq!(c.datasets, ["shop", "staging"]);
            assert_eq!(c.endpoint.as_str(), "https://bigquery.googleapis.com/");
            assert!(!c.plain_http);
            let Auth::Key(key) = c.auth else {
                panic!("not a key")
            };
            assert_eq!(
                key.client_email,
                "catalog@acme-shop.iam.gserviceaccount.com"
            );
        }
    }

    #[test]
    fn an_access_token_and_an_endpoint() {
        let c = BigQueryConfig::parse(
            " bigquery://example.com:acme?access_token=ya29.a0%2Bb&endpoint=http://127.0.0.1:9050&allow_http=true ",
        )
        .unwrap();
        assert_eq!(c.project, "example.com:acme");
        assert!(c.datasets.is_empty());
        assert!(c.plain_http);
        assert!(matches!(&c.auth, Auth::Token(t) if t == "ya29.a0+b"));
        assert_eq!(format!("{:?}", c.auth), "Token(..)");
    }

    #[test]
    fn refusals_never_repeat_a_secret() {
        let (json, _) = test_key();
        let not_sa = b64(br#"{"type":"authorized_user","refresh_token":"SECRET"}"#);
        let mut no_key: serde_json::Value = serde_json::from_slice(&json).unwrap();
        no_key["private_key"] = "SECRET-not-pem".into();
        let no_key = b64(&serde_json::to_vec(&no_key).unwrap());
        let ec = rcgen::KeyPair::generate().unwrap().serialize_pem();
        let mut ec_key: serde_json::Value = serde_json::from_slice(&json).unwrap();
        ec_key["private_key"] = ec.into();
        let ec_key = b64(&serde_json::to_vec(&ec_key).unwrap());
        let cases = [
            ("postgres://x", "bigquery://PROJECT"),
            ("bigquery://acme-shop", "exactly one"),
            (
                "bigquery://acme-shop?access_token=SECRET&credentials=SECRET",
                "exactly one",
            ),
            ("bigquery://Acme?access_token=SECRET", "project ID"),
            (
                "bigquery://acme-shop/shop?access_token=SECRET",
                "datasets=A,B",
            ),
            ("bigquery://u:SECRET@acme-shop", "not before the project"),
            ("bigquery://acme-shop?access_token=SECRET#x", "fragment"),
            (
                "bigquery://acme-shop?access_token=SE&CRET",
                "unknown parameter",
            ),
            (
                "bigquery://acme-shop?access_token=SECRET&access_token=SECRET",
                "twice",
            ),
            (
                "bigquery://acme-shop?access_token=SECRET&datasets=shop,a-b",
                "datasets=",
            ),
            (
                "bigquery://acme-shop?access_token=SECRET&datasets=shop,shop",
                "listed twice",
            ),
            (
                "bigquery://acme-shop?access_token=SECRET&endpoint=http://x",
                "allow_http=true",
            ),
            (
                "bigquery://acme-shop?access_token=SECRET&endpoint=https://x/v2",
                "no path",
            ),
            ("bigquery://acme-shop?access_token=SECRET%0A", "control"),
            ("bigquery://acme-shop?credentials=SECRET!!", "not base64"),
            (
                &format!("bigquery://acme-shop?credentials={not_sa}"),
                "service_account",
            ),
            (
                &format!("bigquery://acme-shop?credentials={no_key}"),
                "not a PEM",
            ),
            (
                &format!("bigquery://acme-shop?credentials={ec_key}"),
                "not an RSA key",
            ),
            (
                "bigquery://acme-shop?credentials_file=/nonexistent/SECRET.json",
                "cannot be opened",
            ),
        ];
        for (dsn, expected) in cases {
            let err = BigQueryConfig::parse(dsn).unwrap_err().to_string();
            assert!(err.contains(expected), "{dsn}: {err}");
            assert!(!err.contains("SECRET") && !err.contains("CRET"), "{err}");
        }
    }

    #[test]
    fn a_key_file_is_sealed_into_the_url_at_add() {
        let (json, _) = test_key();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("acme key.json");
        std::fs::write(&path, &json).unwrap();
        let encoded = path.to_str().unwrap().replace(' ', "%20");
        let dsn = format!(
            "bigquery://acme-shop?datasets=shop&credentials_file={encoded}&endpoint=https://bq.acme.test"
        );
        let stored = normalize(&dsn).unwrap();
        assert!(!stored.contains("credentials_file") && !stored.contains("acme key"));
        assert!(stored.starts_with("bigquery://acme-shop?datasets=shop&credentials="));
        assert!(stored.ends_with("&endpoint=https://bq.acme.test"));
        // Empty credentials beside the file are dropped, and an empty file
        // parameter beside a key is ignored, as parse() does.
        let with_empty = normalize(&format!(
            "bigquery://acme-shop?credentials=&credentials_file={encoded}&access_token="
        ))
        .unwrap();
        assert_eq!(
            with_empty.matches("credentials=").count(),
            1,
            "{with_empty}"
        );
        BigQueryConfig::parse(&with_empty).unwrap();
        let inline = format!(
            "bigquery://acme-shop?{}&credentials_file=",
            &stored[stored.find("credentials=").unwrap()..stored.find("&endpoint").unwrap()]
        );
        assert_eq!(normalize(&inline).unwrap(), inline);
        // What is sealed is checked: a file that is not a key is refused.
        std::fs::write(&path, br#"{"type":"authorized_user"}"#).unwrap();
        let err = normalize(&dsn).unwrap_err().to_string();
        assert!(err.contains("not a service-account key"), "{err}");
        std::fs::remove_file(&path).unwrap();
        let c = BigQueryConfig::parse(&stored).unwrap();
        assert!(matches!(c.auth, Auth::Key(_)));
        assert_eq!(c.endpoint.as_str(), "https://bq.acme.test/");
        // Without a file the URL is kept as written.
        assert_eq!(
            normalize(" bigquery://acme-shop?access_token=t ").unwrap(),
            "bigquery://acme-shop?access_token=t"
        );
        // A file that is too large is not a key.
        std::fs::write(&path, vec![b' '; (MAX_KEY_BYTES + 1) as usize]).unwrap();
        let err = normalize(&dsn).unwrap_err().to_string();
        assert!(err.contains("larger"), "{err}");
    }
}
