//! The Snowflake source URL: which account and databases, and the
//! credentials.
//!
//! ```text
//! snowflake://ACCOUNT?user=USER[&databases=A,B&warehouse=W&role=R]
//!     &(private_key=BASE64|private_key_file=PATH|token=TOKEN)
//!     [&endpoint=URL&allow_http=true]
//! ```
//!
//! Values are percent-decoded like the S3 and BigQuery URLs'. `private_key`
//! is an unencrypted PKCS#8 RSA private key PEM in base64;
//! `private_key_file` is read once, at `source add`, and replaced by
//! `private_key` ([`normalize`]). Errors never repeat the URL or a value of
//! it, since it holds the secret.

use std::fmt;
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD_INDIFFERENT};
use reqwest::Url;
use rustls::SignatureScheme;
use rustls::sign::SigningKey;
use rustls_pki_types::PrivateKeyDer;
use rustls_pki_types::pem::PemObject;
use sha2::{Digest, Sha256};

use crate::bigquery::config::{key_json, parse_endpoint, read_key_file};
use crate::s3::config::decode;

const PARAMS: &[&str] = &[
    "user",
    "databases",
    "warehouse",
    "role",
    "private_key",
    "private_key_file",
    "token",
    "endpoint",
    "allow_http",
];
const CREDENTIALS: &[&str] = &["private_key", "private_key_file", "token"];

#[derive(Clone)]
pub enum Auth {
    /// An RSA key: each sync signs a JWT with it.
    Key(PrivateKey),
    /// A programmatic access token, sent as it is.
    Token(String),
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Auth::Key(k) => write!(f, "Key({})", k.fingerprint),
            Auth::Token(_) => f.write_str("Token(..)"),
        }
    }
}

#[derive(Clone)]
pub struct PrivateKey {
    pub signer: Arc<dyn SigningKey>,
    /// `SHA256:` and the base64 SHA-256 of the public key's
    /// SubjectPublicKeyInfo DER, as Snowflake shows it.
    pub fingerprint: String,
}

#[derive(Debug, Clone)]
pub struct SnowflakeConfig {
    /// The account identifier as written, such as `myorg-myaccount` or
    /// `xy12345.us-east-1`.
    pub account: String,
    pub user: String,
    /// Empty: every database `SHOW DATABASES` lists.
    pub databases: Vec<String>,
    pub warehouse: Option<String>,
    pub role: Option<String>,
    /// Scheme, host and port only.
    pub endpoint: Url,
    /// The endpoint is `http://`, which the URL allowed explicitly.
    pub plain_http: bool,
    pub auth: Auth,
}

struct Raw<'a> {
    account: &'a str,
    pairs: Vec<(&'a str, &'a str)>,
}

fn split(dsn: &str) -> Result<Raw<'_>> {
    let rest = dsn
        .strip_prefix("snowflake://")
        .ok_or_else(|| anyhow!("a snowflake source is a URL starting with snowflake://ACCOUNT"))?;
    if rest.contains('#') {
        bail!("the snowflake URL cannot have a fragment (#)");
    }
    let (account, query) = rest.split_once('?').unwrap_or((rest, ""));
    if account.contains('@') || account.contains(':') {
        bail!(
            "put the user in the user parameter and the credentials in private_key or token, not before the account"
        );
    }
    if account.contains('/') {
        bail!("the snowflake URL names an account only; list databases with databases=A,B");
    }
    validate_account(account)?;
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if !PARAMS.contains(&k) {
            // The name is not repeated: after a value holding a raw '&' it
            // is the tail of that value, perhaps of the secret.
            bail!(
                "the snowflake URL has an unknown parameter (known: {}); write '&' inside a value as %26",
                PARAMS.join(", ")
            );
        }
        if pairs.iter().any(|(seen, _)| *seen == k) {
            bail!("snowflake URL parameter {k} is given twice");
        }
        pairs.push((k, v));
    }
    Ok(Raw { account, pairs })
}

impl SnowflakeConfig {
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
                .filter(|v| !v.is_empty())
        };
        let name = |k: &str| -> Result<Option<String>> {
            match get(k) {
                None => Ok(None),
                Some(v) if v.chars().any(char::is_control) => {
                    bail!("{k} holds control characters")
                }
                Some(v) => Ok(Some(v.to_string())),
            }
        };

        let user =
            name("user")?.ok_or_else(|| anyhow!("give the Snowflake user with user=NAME"))?;
        let warehouse = name("warehouse")?;
        let role = name("role")?;
        let databases = match get("databases") {
            None => Vec::new(),
            Some(list) => {
                let names: Vec<String> = list.split(',').map(|d| d.trim().to_string()).collect();
                for (i, n) in names.iter().enumerate() {
                    if n.is_empty() || n.chars().any(char::is_control) {
                        bail!(
                            "each database in databases= must be a name without control characters"
                        );
                    }
                    if names[..i].contains(n) {
                        bail!("database {n} is listed twice in databases=");
                    }
                }
                names
            }
        };

        let allow_http = match get("allow_http") {
            None | Some("false") => false,
            Some("true") => true,
            Some(_) => bail!("snowflake URL parameter allow_http must be true or false"),
        };
        let default_host = format!(
            "https://{}.snowflakecomputing.com",
            raw.account.to_ascii_lowercase()
        );
        let endpoint = parse_endpoint(get("endpoint").unwrap_or(&default_host), allow_http)?;
        let plain_http = endpoint.scheme() == "http";

        let given = CREDENTIALS.iter().filter(|k| get(k).is_some()).count();
        if given != 1 {
            bail!(
                "give exactly one of private_key (the key PEM in base64), private_key_file (its path) or token (a programmatic access token)"
            );
        }
        let auth = if let Some(b64) = get("private_key") {
            Auth::Key(PrivateKey::from_pem(&key_json(b64).map_err(|_| {
                anyhow!("private_key is not base64; encode the key file with `base64 -w0`")
            })?)?)
        } else if let Some(path) = get("private_key_file") {
            Auth::Key(PrivateKey::from_pem(&read_key_file(path).map_err(
                |e| anyhow!("{}", e.to_string().replace("credentials_file", "private_key_file")),
            )?)?)
        } else {
            let token = get("token").unwrap_or_default();
            if token.chars().any(|c| c.is_control() || c.is_whitespace()) {
                bail!("token holds spaces or control characters");
            }
            Auth::Token(token.to_string())
        };

        Ok(Self {
            account: raw.account.to_string(),
            user,
            databases,
            warehouse,
            role,
            endpoint,
            plain_http,
            auth,
        })
    }

    /// The account as the JWT names it: upper case, without a locator's
    /// region: cut at the first '.', or, for a `.global` identifier (account
    /// replication), at the first '-', as Snowflake's JWT sample does.
    pub fn jwt_account(&self) -> String {
        let account = self.account.to_ascii_uppercase();
        let cut = if account.contains(".GLOBAL") {
            '-'
        } else {
            '.'
        };
        match account.find(cut) {
            Some(i) if i > 0 => account[..i].to_string(),
            _ => account,
        }
    }
}

/// Checks the URL and, when it names a `private_key_file`, reads the key
/// once and puts it in the URL as `private_key`, so the store seals the key
/// itself and the file is no longer needed. Everything else is kept as
/// written.
pub fn normalize(dsn: &str) -> Result<String> {
    let dsn = dsn.trim();
    let raw = split(dsn)?;
    let file = raw
        .pairs
        .iter()
        .find(|(k, v)| *k == "private_key_file" && !v.is_empty());
    let Some((_, path)) = file else {
        SnowflakeConfig::parse(dsn)?;
        return Ok(dsn.to_string());
    };
    let path = decode(path, "private_key_file")?;
    let pem = read_key_file(&path).map_err(|e| {
        anyhow!(
            "{}",
            e.to_string()
                .replace("credentials_file", "private_key_file")
        )
    })?;
    // URL-safe base64 without padding holds no '&', '=', '#' or '%'.
    let inline = URL_SAFE_NO_PAD_INDIFFERENT.encode(pem);
    let query: Vec<String> = raw
        .pairs
        .iter()
        // Empty credentials count as absent in parse(); dropped here so the
        // inline key does not make `private_key` appear twice.
        .filter(|(k, v)| !(v.is_empty() && CREDENTIALS.contains(k)))
        .map(|(k, v)| {
            if *k == "private_key_file" {
                format!("private_key={inline}")
            } else {
                format!("{k}={v}")
            }
        })
        .collect();
    let stored = format!("snowflake://{}?{}", raw.account, query.join("&"));
    SnowflakeConfig::parse(&stored)?;
    Ok(stored)
}

impl PrivateKey {
    /// Reads an unencrypted PKCS#8 (or PKCS#1) RSA private key PEM.
    pub fn from_pem(pem: &[u8]) -> Result<Self> {
        let marker: &[u8] = b"-----BEGIN ENCRYPTED";
        if pem.windows(marker.len()).any(|w| w == marker) {
            bail!(
                "the private key is encrypted; give an unencrypted key (openssl pkcs8 -topk8 -nocrypt)"
            );
        }
        let der = PrivateKeyDer::from_pem_slice(pem)
            .map_err(|_| anyhow!("the private key is not a PEM private key"))?;
        let signer = rustls::crypto::aws_lc_rs::sign::any_supported_type(&der)
            .map_err(|_| anyhow!("the private key cannot be loaded"))?;
        if signer
            .choose_scheme(&[SignatureScheme::RSA_PKCS1_SHA256])
            .is_none()
        {
            bail!("the private key is not an RSA key");
        }
        let spki = signer
            .public_key()
            .ok_or_else(|| anyhow!("the private key's public half cannot be read"))?;
        let fingerprint = format!("SHA256:{}", STANDARD.encode(Sha256::digest(spki.as_ref())));
        Ok(Self {
            signer,
            fingerprint,
        })
    }
}

/// Account identifiers are letters, digits, '-', '_' and '.'.
fn validate_account(account: &str) -> Result<()> {
    let ok = !account.is_empty()
        && account.len() <= 255
        && account
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && account
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric());
    if !ok {
        bail!(
            "the account identifier must be letters, digits, '-', '_' or '.' (such as myorg-myaccount or xy12345.us-east-1)"
        );
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use aws_lc_rs::encoding::{AsDer, Pkcs8V1Der, PublicKeyX509Der};
    use aws_lc_rs::rsa::{KeyPair, KeySize};
    use aws_lc_rs::signature::KeyPair as _;

    use super::*;

    /// A fresh RSA key as PEM, its key pair, and its fingerprint computed
    /// from aws-lc-rs's own SubjectPublicKeyInfo.
    pub fn test_key() -> (Vec<u8>, KeyPair, String) {
        let pair = KeyPair::generate(KeySize::Rsa2048).unwrap();
        let der = AsDer::<Pkcs8V1Der>::as_der(&pair).unwrap();
        let body = STANDARD.encode(der.as_ref());
        let lines: Vec<&str> = body
            .as_bytes()
            .chunks(64)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect();
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            lines.join("\n")
        );
        let spki = AsDer::<PublicKeyX509Der>::as_der(pair.public_key()).unwrap();
        let fingerprint = format!("SHA256:{}", STANDARD.encode(Sha256::digest(spki.as_ref())));
        (pem.into_bytes(), pair, fingerprint)
    }

    pub fn b64(bytes: &[u8]) -> String {
        STANDARD.encode(bytes)
    }

    #[test]
    fn a_key_its_fingerprint_and_the_jwt_account() {
        let (pem, _, fingerprint) = test_key();
        let c = SnowflakeConfig::parse(&format!(
            "snowflake://xy12345.us-east-1?user=catalog_ro&databases=SHOP,Staging%20Area&warehouse=CATALOG_WH&role=CATALOG_READER&private_key={}",
            b64(&pem)
        ))
        .unwrap();
        assert_eq!(c.account, "xy12345.us-east-1");
        assert_eq!(c.jwt_account(), "XY12345");
        assert_eq!(c.user, "catalog_ro");
        assert_eq!(c.databases, ["SHOP", "Staging Area"]);
        assert_eq!(c.warehouse.as_deref(), Some("CATALOG_WH"));
        assert_eq!(c.role.as_deref(), Some("CATALOG_READER"));
        assert_eq!(
            c.endpoint.as_str(),
            "https://xy12345.us-east-1.snowflakecomputing.com/"
        );
        let Auth::Key(key) = &c.auth else {
            panic!("not a key")
        };
        assert_eq!(key.fingerprint, fingerprint);
        assert_eq!(format!("{:?}", c.auth), format!("Key({fingerprint})"));

        let org = SnowflakeConfig::parse("snowflake://Acme-Shop?user=u&token=t").unwrap();
        assert_eq!(org.jwt_account(), "ACME-SHOP");
        let global =
            SnowflakeConfig::parse("snowflake://xy12345-abcdef.global?user=u&token=t").unwrap();
        assert_eq!(global.jwt_account(), "XY12345");
    }

    #[test]
    fn a_token_and_an_endpoint() {
        let c = SnowflakeConfig::parse(
            " snowflake://acme-shop?user=u&token=pat%2Babc&endpoint=http://127.0.0.1:9&allow_http=true ",
        )
        .unwrap();
        assert!(c.plain_http);
        assert!(c.databases.is_empty() && c.warehouse.is_none() && c.role.is_none());
        assert!(matches!(&c.auth, Auth::Token(t) if t == "pat+abc"));
        assert_eq!(format!("{:?}", c.auth), "Token(..)");
    }

    #[test]
    fn refusals_never_repeat_a_secret() {
        let (pem, _, _) = test_key();
        let encrypted = b64(
            b"-----BEGIN ENCRYPTED PRIVATE KEY-----\nSECRET\n-----END ENCRYPTED PRIVATE KEY-----\n",
        );
        let ec = b64(rcgen::KeyPair::generate()
            .unwrap()
            .serialize_pem()
            .as_bytes());
        let cases = [
            ("postgres://x", "snowflake://ACCOUNT"),
            ("snowflake://acme?token=SECRET", "user=NAME"),
            ("snowflake://acme?user=u", "exactly one"),
            (
                "snowflake://acme?user=u&token=SECRET&private_key=SECRET",
                "exactly one",
            ),
            (
                "snowflake://u:SECRET@acme?token=SECRET",
                "not before the account",
            ),
            ("snowflake://acme/SHOP?user=u&token=SECRET", "databases=A,B"),
            (
                "snowflake://-acme?user=u&token=SECRET",
                "account identifier",
            ),
            ("snowflake://acme?user=u&token=SECRET#x", "fragment"),
            ("snowflake://acme?user=u&token=SE&CRET", "unknown parameter"),
            ("snowflake://acme?user=u&user=v&token=SECRET", "twice"),
            (
                "snowflake://acme?user=u&token=SECRET&databases=SHOP,SHOP",
                "listed twice",
            ),
            (
                "snowflake://acme?user=u&token=SECRET&databases=SHOP,",
                "databases=",
            ),
            ("snowflake://acme?user=u%0A&token=SECRET", "control"),
            ("snowflake://acme?user=u&token=SECRET%20X", "spaces"),
            (
                "snowflake://acme?user=u&token=SECRET&endpoint=http://x",
                "allow_http=true",
            ),
            ("snowflake://acme?user=u&private_key=SECRET!!", "not base64"),
            (
                &format!("snowflake://acme?user=u&private_key={encrypted}"),
                "encrypted",
            ),
            (
                &format!("snowflake://acme?user=u&private_key={}", b64(b"SECRET")),
                "not a PEM",
            ),
            (
                &format!("snowflake://acme?user=u&private_key={ec}"),
                "not an RSA key",
            ),
            (
                "snowflake://acme?user=u&private_key_file=/nonexistent/SECRET.pem",
                "private_key_file cannot be opened",
            ),
        ];
        for (dsn, expected) in cases {
            let err = SnowflakeConfig::parse(dsn).unwrap_err().to_string();
            assert!(err.contains(expected), "{dsn}: {err}");
            assert!(!err.contains("SECRET") && !err.contains("CRET"), "{err}");
        }
        // The key itself parses.
        SnowflakeConfig::parse(&format!(
            "snowflake://acme?user=u&private_key={}",
            b64(&pem)
        ))
        .unwrap();
    }

    #[test]
    fn a_key_file_is_sealed_into_the_url_at_add() {
        let (pem, _, _) = test_key();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rsa key.p8");
        std::fs::write(&path, &pem).unwrap();
        let encoded = path.to_str().unwrap().replace(' ', "%20");
        let dsn = format!(
            "snowflake://acme-shop?user=catalog_ro&token=&private_key_file={encoded}&warehouse=WH"
        );
        let stored = normalize(&dsn).unwrap();
        assert!(!stored.contains("private_key_file") && !stored.contains("rsa key"));
        assert!(!stored.contains("token="), "{stored}");
        assert!(stored.starts_with("snowflake://acme-shop?user=catalog_ro&private_key="));
        assert!(stored.ends_with("&warehouse=WH"));
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(
            SnowflakeConfig::parse(&stored).unwrap().auth,
            Auth::Key(_)
        ));
        // What is sealed is checked.
        std::fs::write(&path, b"not a key").unwrap();
        assert!(
            normalize(&dsn)
                .unwrap_err()
                .to_string()
                .contains("not a PEM")
        );
        // Without a file the URL is kept as written.
        assert_eq!(
            normalize(" snowflake://acme?user=u&token=t ").unwrap(),
            "snowflake://acme?user=u&token=t"
        );
    }
}
