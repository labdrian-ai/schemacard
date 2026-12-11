//! The TLS options of a PostgreSQL connection string.
//!
//! tokio-postgres understands only `sslmode` `disable`, `prefer` and
//! `require`, and rejects every other TLS option, so this module takes
//! `sslmode`, `sslrootcert`, `sslcert` and `sslkey` out of the connection
//! string (key=value or URL), keeps everything else as written, and decides
//! what the connection verifies. The rules follow libpq where it is explicit
//! and refuse where libpq would guess (see docs/playbook/works/postgres-tls).
//!
//! Errors never quote the connection string, a value or a path: the string
//! holds a password, and a path can say more than the user meant to share.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};

/// libpq TLS options schemacard does not support; each is refused by name
/// rather than reported as an invalid connection string.
const UNSUPPORTED: [&str; 9] = [
    "sslpassword",
    "sslcrl",
    "sslcrldir",
    "sslsni",
    "sslcertmode",
    "ssl_min_protocol_version",
    "ssl_max_protocol_version",
    "sslcompression",
    "requiressl",
];

/// What the user asked for with `sslmode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SslMode {
    Disable,
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

impl SslMode {
    fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "disable" => Self::Disable,
            "prefer" => Self::Prefer,
            "require" => Self::Require,
            "verify-ca" => Self::VerifyCa,
            "verify-full" => Self::VerifyFull,
            _ => bail!("sslmode must be one of disable, prefer, require, verify-ca, verify-full"),
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Disable => "disable",
            Self::Prefer => "prefer",
            Self::Require => "require",
            Self::VerifyCa => "verify-ca",
            Self::VerifyFull => "verify-full",
        }
    }
}

/// The certificates a server certificate is checked against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Roots {
    /// A PEM file of CA certificates (`sslrootcert=/path/ca.crt`).
    File(PathBuf),
    /// The operating system's trusted roots (`sslrootcert=system`).
    System,
}

/// How much of the server's certificate is checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verify {
    /// Nothing: the connection is encrypted but the server is not
    /// authenticated (`prefer`, and `require` without `sslrootcert`).
    Nothing,
    /// The certificate chains to a trusted root; its name is not checked.
    Chain(Roots),
    /// The certificate chains to a trusted root and names the host.
    ChainAndName(Roots),
}

/// Whether TLS is used at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    /// Never: plaintext.
    Never,
    /// When the server offers it; plaintext when it does not.
    IfOffered,
    /// Always: no connection without TLS.
    Always,
}

/// A client certificate and its private key, both PEM files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientCert {
    pub cert: PathBuf,
    pub key: PathBuf,
}

/// The TLS settings a connection string resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tls {
    /// The mode in effect, after the default and libpq's rules.
    pub mode: SslMode,
    pub use_tls: Use,
    pub verify: Verify,
    pub client: Option<ClientCert>,
}

impl Tls {
    /// The `sslmode` in effect, as libpq spells it.
    pub fn mode_name(&self) -> &'static str {
        self.mode.name()
    }
}

/// A connection string split into its TLS settings and the rest, which
/// tokio-postgres parses.
#[derive(Debug)]
pub struct Split {
    pub rest: String,
    pub tls: Tls,
}

/// Takes the TLS options out of `dsn` and resolves them.
pub fn split(dsn: &str) -> Result<Split> {
    let (rest, options) = if is_url(dsn) {
        split_url(dsn)?
    } else {
        split_key_value(dsn)?
    };
    Ok(Split {
        rest,
        tls: resolve(options)?,
    })
}

/// The URL prefixes tokio-postgres recognizes, exactly as it does: at the
/// very start and case-sensitive. Anything else is a key=value string.
const URL_PREFIXES: [&str; 2] = ["postgres://", "postgresql://"];

fn is_url(dsn: &str) -> bool {
    URL_PREFIXES.iter().any(|prefix| dsn.starts_with(prefix))
}

/// The TLS options as written, each at most once.
#[derive(Debug, Default)]
struct Options {
    sslmode: Option<String>,
    sslrootcert: Option<String>,
    sslcert: Option<String>,
    sslkey: Option<String>,
}

impl Options {
    /// Records `key` when it is a TLS option. Returns whether it was one.
    /// `value` is decoded only for a TLS option, so every other parameter
    /// reaches tokio-postgres untouched, to be judged by its own rules.
    fn take(&mut self, key: &str, value: impl FnOnce() -> Result<String>) -> Result<bool> {
        if UNSUPPORTED.contains(&key) {
            bail!("the TLS option {key} is not supported");
        }
        let slot = match key {
            "sslmode" => &mut self.sslmode,
            "sslrootcert" => &mut self.sslrootcert,
            "sslcert" => &mut self.sslcert,
            "sslkey" => &mut self.sslkey,
            _ => return Ok(false),
        };
        if slot.is_some() {
            bail!("{key} is given more than once");
        }
        let value = value()?;
        if value.trim().is_empty() {
            bail!("{key} is empty");
        }
        *slot = Some(value);
        Ok(true)
    }
}

fn invalid() -> anyhow::Error {
    anyhow!("invalid postgres connection string")
}

/// Splits `postgres://...?...`. The query is found the way tokio-postgres
/// 0.7 finds it, step by step, so a `?`, `/` or `&` inside the user
/// information cannot hide a TLS parameter: the credentials end at the
/// first `@` of the string, the host at the next `/` or `?`, the path at
/// the next `?`; then each parameter runs to its `=` and its value to the
/// next `&`. The TLS parameters leave the query; the others stay as written.
fn split_url(dsn: &str) -> Result<(String, Options)> {
    let mut options = Options::default();
    let prefix_len = URL_PREFIXES
        .iter()
        .find(|prefix| dsn.starts_with(*prefix))
        .map_or(0, |prefix| prefix.len());
    let body = &dsn[prefix_len..];
    let after_credentials = body.find('@').map_or(0, |at| at + 1);
    let rest = &body[after_credentials..];
    let query_mark = match rest.find(['/', '?']) {
        Some(i) if rest[i..].starts_with('?') => Some(i),
        Some(i) => rest[i..].find('?').map(|j| i + j),
        None => None,
    };
    let Some(mark) = query_mark else {
        return Ok((dsn.to_string(), options));
    };
    let query_start = prefix_len + after_credentials + mark;
    let base = &dsn[..query_start];
    let mut params = &dsn[query_start + 1..];
    let mut kept = Vec::new();
    while !params.is_empty() {
        // tokio-postgres: a parameter without '=' is "unterminated".
        let equals = params.find('=').ok_or_else(invalid)?;
        let raw_key = &params[..equals];
        let after = &params[equals + 1..];
        let (raw_value, next) = match after.find('&') {
            Some(amp) => (&after[..amp], &after[amp + 1..]),
            None => (after, ""),
        };
        let key = percent_decode(raw_key)?;
        if !options.take(&key, || percent_decode(raw_value))? {
            kept.push(&params[..equals + 1 + raw_value.len()]);
        }
        params = next;
    }
    let rest = if kept.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{}", kept.join("&"))
    };
    Ok((rest, options))
}

/// Decodes `%XX` escapes as the `percent-encoding` crate does for
/// tokio-postgres: an escape that is not `%` and two hex digits stays as
/// written; a result that is not UTF-8 is an error, as it is there.
fn percent_decode(s: &str) -> Result<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escape = bytes
            .get(i + 1..i + 3)
            .filter(|hex| bytes[i] == b'%' && hex.iter().all(u8::is_ascii_hexdigit));
        match escape {
            Some(hex) => {
                let hex = std::str::from_utf8(hex).map_err(|_| invalid())?;
                out.push(u8::from_str_radix(hex, 16).map_err(|_| invalid())?);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| invalid())
}

/// Splits `key=value key='quoted value'` with tokio-postgres 0.7's own
/// grammar: Unicode whitespace separates, a backslash escapes the next
/// character (a lone one at the end is dropped), an empty unquoted value
/// is an error, and parsing stops quietly where no keyword starts. The TLS
/// pairs leave the string; the other pairs stay as written, quoting
/// included, so tokio-postgres reads them as it would have.
fn split_key_value(dsn: &str) -> Result<(String, Options)> {
    let mut options = Options::default();
    let mut kept: Vec<&str> = Vec::new();
    let mut chars = dsn.char_indices().peekable();
    let at = |chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>| {
        chars.peek().map_or(dsn.len(), |&(i, _)| i)
    };
    loop {
        while chars.next_if(|&(_, c)| c.is_whitespace()).is_some() {}
        let start = at(&mut chars);
        while chars
            .next_if(|&(_, c)| !c.is_whitespace() && c != '=')
            .is_some()
        {}
        let key = &dsn[start..at(&mut chars)];
        if key.is_empty() {
            break;
        }
        while chars.next_if(|&(_, c)| c.is_whitespace()).is_some() {}
        if chars.next_if(|&(_, c)| c == '=').is_none() {
            return Err(invalid());
        }
        while chars.next_if(|&(_, c)| c.is_whitespace()).is_some() {}
        let mut value = String::new();
        if chars.next_if(|&(_, c)| c == '\'').is_some() {
            loop {
                match chars.next() {
                    None => return Err(invalid()),
                    Some((_, '\'')) => break,
                    Some((_, '\\')) => match chars.next() {
                        Some((_, escaped)) => value.push(escaped),
                        None => return Err(invalid()),
                    },
                    Some((_, c)) => value.push(c),
                }
            }
        } else {
            while let Some((_, c)) = chars.next_if(|&(_, c)| !c.is_whitespace()) {
                if c == '\\' {
                    if let Some((_, escaped)) = chars.next() {
                        value.push(escaped);
                    }
                } else {
                    value.push(c);
                }
            }
            if value.is_empty() {
                return Err(invalid());
            }
        }
        if !options.take(key, || Ok(value))? {
            kept.push(&dsn[start..at(&mut chars)]);
        }
    }
    Ok((kept.join(" "), options))
}

/// Applies the default and libpq's rules to the options as written.
fn resolve(options: Options) -> Result<Tls> {
    let roots = match options.sslrootcert.as_deref() {
        None => None,
        Some("system") => Some(Roots::System),
        Some(path) => Some(Roots::File(absolute("sslrootcert", path)?)),
    };
    let client = match (options.sslcert.as_deref(), options.sslkey.as_deref()) {
        (None, None) => None,
        (Some(cert), Some(key)) => Some(ClientCert {
            cert: absolute("sslcert", cert)?,
            key: absolute("sslkey", key)?,
        }),
        _ => bail!("sslcert and sslkey must be given together"),
    };
    let mode = match options.sslmode.as_deref() {
        Some(value) => SslMode::parse(value)?,
        // A CA to check against means the server should be checked.
        None if roots.is_some() => SslMode::VerifyFull,
        // v0.1's behaviour, now encrypted when the server offers TLS.
        None => SslMode::Prefer,
    };
    if roots == Some(Roots::System) && mode != SslMode::VerifyFull {
        bail!("sslrootcert=system needs sslmode=verify-full");
    }
    let (use_tls, verify) = match (mode, roots) {
        (SslMode::Disable, None) => (Use::Never, Verify::Nothing),
        (SslMode::Prefer, None) => (Use::IfOffered, Verify::Nothing),
        (SslMode::Disable | SslMode::Prefer, Some(_)) => bail!(
            "sslrootcert needs sslmode require, verify-ca or verify-full, not {}",
            mode.name()
        ),
        (SslMode::Require, None) => (Use::Always, Verify::Nothing),
        // libpq: with a root certificate, require behaves as verify-ca.
        (SslMode::Require | SslMode::VerifyCa, Some(roots)) => (Use::Always, Verify::Chain(roots)),
        (SslMode::VerifyFull, Some(roots)) => (Use::Always, Verify::ChainAndName(roots)),
        (SslMode::VerifyCa | SslMode::VerifyFull, None) => bail!(
            "sslmode={} needs sslrootcert: a CA certificate file, or system",
            mode.name()
        ),
    };
    if use_tls == Use::Never && client.is_some() {
        bail!("sslcert and sslkey need TLS, but sslmode is disable");
    }
    Ok(Tls {
        mode,
        use_tls,
        verify,
        client,
    })
}

/// Certificate and key paths are absolute, so a sync run from another
/// directory reads the same file.
fn absolute(option: &str, path: &str) -> Result<PathBuf> {
    let path = Path::new(path);
    if !path.is_absolute() {
        bail!("{option} must be an absolute path");
    }
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tls(dsn: &str) -> Tls {
        split(dsn).unwrap().tls
    }

    fn error(dsn: &str) -> String {
        split(dsn).unwrap_err().to_string()
    }

    #[test]
    fn the_default_is_prefer_and_verify_full_with_a_root_certificate() {
        let plain = tls("host=db user=catalog_ro");
        assert_eq!(plain.mode, SslMode::Prefer);
        assert_eq!(plain.use_tls, Use::IfOffered);
        assert_eq!(plain.verify, Verify::Nothing);

        let with_ca = tls("host=db sslrootcert=/etc/ca.crt");
        assert_eq!(with_ca.mode, SslMode::VerifyFull);
        assert_eq!(
            with_ca.verify,
            Verify::ChainAndName(Roots::File("/etc/ca.crt".into()))
        );
        assert_eq!(tls("host=db sslrootcert=system").mode, SslMode::VerifyFull);
    }

    #[test]
    fn each_mode_says_what_it_verifies() {
        let ca = || Roots::File("/etc/ca.crt".into());
        assert_eq!(tls("sslmode=disable").use_tls, Use::Never);
        assert_eq!(tls("sslmode=require").verify, Verify::Nothing);
        assert_eq!(tls("sslmode=require").use_tls, Use::Always);
        // libpq: require with a root certificate is verify-ca.
        assert_eq!(
            tls("sslmode=require sslrootcert=/etc/ca.crt").verify,
            Verify::Chain(ca())
        );
        assert_eq!(
            tls("sslmode=verify-ca sslrootcert=/etc/ca.crt").verify,
            Verify::Chain(ca())
        );
        assert_eq!(
            tls("sslmode=verify-full sslrootcert=/etc/ca.crt").verify,
            Verify::ChainAndName(ca())
        );
    }

    #[test]
    fn the_tls_options_leave_the_rest_as_written() {
        let split = super::split(
            "host=db sslmode = require password='a b\\'c' sslrootcert='/etc/my ca.crt' dbname=shop",
        )
        .unwrap();
        assert_eq!(split.rest, "host=db password='a b\\'c' dbname=shop");
        assert_eq!(
            split.tls.verify,
            Verify::Chain(Roots::File("/etc/my ca.crt".into()))
        );
    }

    #[test]
    fn url_parameters_are_percent_decoded_and_the_rest_kept() {
        let split = split(
            "postgresql://catalog_ro:p%40ss@db:5432/shop?application_name=x&sslmode=verify-full&sslrootcert=%2Fetc%2Fmy%20ca.crt&connect_timeout=5",
        )
        .unwrap();
        assert_eq!(
            split.rest,
            "postgresql://catalog_ro:p%40ss@db:5432/shop?application_name=x&connect_timeout=5"
        );
        assert_eq!(
            split.tls.verify,
            Verify::ChainAndName(Roots::File("/etc/my ca.crt".into()))
        );
        assert_eq!(split.tls.mode, SslMode::VerifyFull);

        let only_tls = super::split("postgres://db/shop?sslmode=require").unwrap();
        assert_eq!(only_tls.rest, "postgres://db/shop");
        let encoded_key = super::split("postgres://db/shop?ssl%6dode=disable").unwrap();
        assert_eq!(encoded_key.tls.mode, SslMode::Disable);
        assert_eq!(tls("postgres://db/shop").mode, SslMode::Prefer);
    }

    #[test]
    fn client_certificates_come_in_pairs_with_absolute_paths() {
        let client = tls("sslmode=require sslcert=/k/c.crt sslkey=/k/c.key").client;
        assert_eq!(
            client,
            Some(ClientCert {
                cert: "/k/c.crt".into(),
                key: "/k/c.key".into()
            })
        );
        assert!(error("sslmode=require sslcert=/k/c.crt").contains("together"));
        assert!(error("sslmode=require sslkey=/k/c.key").contains("together"));
        assert!(error("sslmode=require sslcert=c.crt sslkey=/k/c.key").contains("absolute"));
        assert!(error("sslmode=disable sslcert=/k/c.crt sslkey=/k/c.key").contains("disable"));
    }

    #[test]
    fn what_libpq_would_guess_is_refused() {
        let cases = [
            ("sslmode=verify-full", "needs sslrootcert"),
            ("sslmode=verify-ca", "needs sslrootcert"),
            ("sslmode=prefer sslrootcert=/etc/ca.crt", "not prefer"),
            ("sslmode=disable sslrootcert=/etc/ca.crt", "not disable"),
            ("sslmode=require sslrootcert=system", "verify-full"),
            ("sslrootcert=ca.crt", "absolute"),
            ("sslrootcert=~/ca.crt", "absolute"),
            ("sslmode=require sslmode=disable", "more than once"),
            ("sslmode=", "invalid"),
            ("sslmode=''", "empty"),
            ("sslmode=Require", "must be one of"),
            ("sslmode=allow", "must be one of"),
            ("sslcrl=/etc/crl.pem", "sslcrl is not supported"),
            ("sslpassword=secret", "sslpassword is not supported"),
            ("postgres://db/x?sslmode=verify", "must be one of"),
            ("postgres://db/x?sslrootcert=%zz", "absolute"),
            ("postgres://db/x?sslrootcert=%ff", "invalid"),
            (
                "postgres://db/x?sslmode=require&sslmode=require",
                "more than once",
            ),
        ];
        for (dsn, expected) in cases {
            let message = error(dsn);
            assert!(message.contains(expected), "{dsn}: {message}");
        }
    }

    #[test]
    fn errors_never_quote_the_input() {
        let secret = "hunter2-secret";
        for dsn in [
            format!("password={secret} sslmode={secret}"),
            format!("password={secret} sslrootcert=relative/{secret}"),
            format!("password='{secret}"),
            format!("postgres://u:{secret}@db/x?sslmode={secret}"),
            format!("postgres://u:{secret}@db/x?sslkey=/{secret}%zz"),
        ] {
            let message = error(&dsn);
            assert!(!message.contains(secret), "{message}");
        }
    }

    #[test]
    fn only_the_four_tls_options_are_taken() {
        let split = split("host=db sslnegotiation=postgres").unwrap();
        assert_eq!(split.rest, "host=db sslnegotiation=postgres");
    }

    /// Every tricky string must resolve to the mode tokio-postgres itself
    /// reads from it, and leave a rest it reads the same way otherwise.
    #[test]
    fn the_split_agrees_with_tokio_postgres() {
        let cases = [
            // A '?', '/', '&' or '=' inside the user information.
            "postgres://u:pa?ss@db/shop?sslmode=require",
            "postgres://u:p/a&ss=x@db/shop?sslmode=require",
            "postgresql://u:pa?sslmode=disable@db?sslmode=require",
            "postgres://db?sslmode=require",
            "postgres://db/shop?application_name=a@b&sslmode=require",
            "postgres://u@db/shop?sslmode=require&application_name=100%",
            "postgres://u@db/shop?application_name=100%25&sslmode=disable",
            "postgres://u@db/shop?ssl%6dode=require",
            "postgres://u@db/shop?sslmode=req%75ire",
            "postgres://u@db/shop?application_name=x%zz&sslmode=require",
            // Unicode whitespace separates key=value pairs.
            "host=db\u{00A0}sslmode=require",
            "host=db\u{2028}sslmode\u{3000}=\u{0085}require",
            "host=db\u{000B}sslmode=require",
            "password='a b\\' sslmode=disable' sslmode=require",
            "password=abc\\ sslmode=require",
            "password=x\\\\ sslmode=require",
            "sslmode = require host=db",
            "host='db'sslmode=require",
            "host=db sslmode=disable",
            "host=db",
        ];
        for dsn in cases {
            let tokio: tokio_postgres::Config =
                dsn.parse().unwrap_or_else(|e| panic!("{dsn}: {e}"));
            let split = split(dsn).unwrap_or_else(|e| panic!("{dsn}: {e}"));
            let ours = match split.tls.use_tls {
                Use::Never => tokio_postgres::config::SslMode::Disable,
                Use::IfOffered => tokio_postgres::config::SslMode::Prefer,
                Use::Always => tokio_postgres::config::SslMode::Require,
            };
            assert_eq!(ours, tokio.get_ssl_mode(), "{dsn}");
            let rest: tokio_postgres::Config =
                split.rest.parse().unwrap_or_else(|e| panic!("{dsn}: {e}"));
            assert_eq!(
                rest.get_ssl_mode(),
                tokio_postgres::config::SslMode::Prefer,
                "{dsn}: rest kept an sslmode"
            );
            assert_eq!(rest.get_hosts(), tokio.get_hosts(), "{dsn}");
            assert_eq!(rest.get_password(), tokio.get_password(), "{dsn}");
            assert_eq!(
                rest.get_application_name(),
                tokio.get_application_name(),
                "{dsn}"
            );
        }
    }

    #[test]
    fn what_tokio_postgres_refuses_is_refused() {
        for dsn in [
            "postgres://db/shop?sslmode",
            "postgres://db/shop?a=1&b",
            "host=db sslmode",
            "host=db sslmode=",
            "host='db",
            "host=db sslmode='require",
        ] {
            assert!(
                dsn.parse::<tokio_postgres::Config>().is_err(),
                "tokio accepts {dsn}"
            );
            let message = error(dsn);
            assert!(
                message.contains("invalid") || message.contains("empty"),
                "{dsn}: {message}"
            );
        }
    }
}
