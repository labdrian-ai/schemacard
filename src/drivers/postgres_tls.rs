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
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error as TlsError, RootCertStore,
    SignatureScheme,
};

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
    // Where tokio-postgres's grammar and libpq's part ways (a URL whose
    // first '@' is in the query reads the query as user information), a TLS
    // option stays in the rest unread. It is refused rather than left to the
    // default, which could be weaker than what was written. Keys can be
    // percent-encoded in a URL, so the decoded rest is searched too; bytes
    // that are not UTF-8 (a password may hold them) must not hide a key.
    let decoded = String::from_utf8_lossy(&percent_decode_bytes(&rest)?).into_owned();
    let leftover = ["sslmode", "sslrootcert", "sslcert", "sslkey"]
        .iter()
        .chain(UNSUPPORTED.iter())
        .find(|key| {
            [rest.as_str(), decoded.as_str()]
                .iter()
                .any(|text| text.contains(&format!("{key}=")) || text.contains(&format!("{key} ")))
        });
    if let Some(key) = leftover {
        bail!("{key} appears where it cannot be read; check the connection string's syntax");
    }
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
    String::from_utf8(percent_decode_bytes(s)?).map_err(|_| invalid())
}

/// The bytes `percent_decode` would read, before the UTF-8 check.
fn percent_decode_bytes(s: &str) -> Result<Vec<u8>> {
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
    Ok(out)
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
            // tokio-postgres stops quietly here and ignores the rest; libpq
            // refuses it. Refusing keeps a TLS option from being dropped.
            if at(&mut chars) < dsn.len() {
                return Err(invalid());
            }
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
pub(crate) fn absolute(option: &str, path: &str) -> Result<PathBuf> {
    let path = Path::new(path);
    if !path.is_absolute() {
        bail!("{option} must be an absolute path");
    }
    Ok(path.to_path_buf())
}

/// The rustls configuration for `tls`, or None when TLS is never used.
/// Reads the certificate and key files; their errors name the option, never
/// the path or what the file holds.
pub fn client_config(tls: &Tls) -> Result<Option<ClientConfig>> {
    if tls.use_tls == Use::Never {
        return Ok(None);
    }
    // Chosen per connection, never installed for the whole process.
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let verifier = server_verifier(&tls.verify, &provider)?;
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| anyhow!("cannot set up TLS"))?
        .dangerous()
        .with_custom_certificate_verifier(verifier);
    let config = match &tls.client {
        None => builder.with_no_client_auth(),
        Some(client) => builder
            .with_client_auth_cert(
                load_certificates("sslcert", &client.cert)?,
                load_key("sslkey", &client.key)?,
            )
            .map_err(|_| anyhow!("sslcert and sslkey do not form a usable client certificate"))?,
    };
    Ok(Some(config))
}

/// What checks the server's certificate, for each level of verification.
fn server_verifier(
    verify: &Verify,
    provider: &Arc<CryptoProvider>,
) -> Result<Arc<dyn ServerCertVerifier>> {
    Ok(match verify {
        Verify::Nothing => Arc::new(NoVerification(provider.clone())),
        Verify::Chain(roots) => Arc::new(ChainOnly(webpki(roots, provider)?)),
        Verify::ChainAndName(roots) => webpki(roots, provider)?,
    })
}

/// rustls's standard verifier: the chain to `roots`, the validity dates
/// and the host name.
fn webpki(roots: &Roots, provider: &Arc<CryptoProvider>) -> Result<Arc<WebPkiServerVerifier>> {
    let mut store = RootCertStore::empty();
    let added = match roots {
        Roots::File(path) => {
            store
                .add_parsable_certificates(load_certificates("sslrootcert", path)?)
                .0
        }
        Roots::System => {
            store
                .add_parsable_certificates(rustls_native_certs::load_native_certs().certs)
                .0
        }
    };
    if added == 0 {
        bail!("sslrootcert holds no usable CA certificate");
    }
    WebPkiServerVerifier::builder_with_provider(Arc::new(store), provider.clone())
        .build()
        .map_err(|_| anyhow!("cannot set up certificate verification"))
}

pub(crate) fn load_certificates(option: &str, path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let unreadable = || anyhow!("cannot read {option}: not a readable PEM certificate file");
    let certificates = CertificateDer::pem_file_iter(path)
        .map_err(|_| unreadable())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| unreadable())?;
    if certificates.is_empty() {
        return Err(unreadable());
    }
    Ok(certificates)
}

/// Reads the client's private key. Like libpq, it must be a regular file
/// that no other user can read: no group or other permission bits (so 0600
/// or 0700), except group read when root owns it (0640).
pub(crate) fn load_key(option: &str, path: &Path) -> Result<PrivateKeyDer<'static>> {
    let pem = read_key_file(option, path)?;
    PrivateKeyDer::from_pem_slice(&pem)
        .map_err(|_| anyhow!("cannot read {option}: not a readable PEM private key file"))
}

/// The bytes of a private key file, under the rules of [`load_key`]. The
/// permissions are checked on the open file the bytes are read from, so a
/// file swapped after the check is not read; the path is checked first
/// only so that a FIFO or device is never opened.
pub(crate) fn read_key_file(option: &str, path: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    let unreadable = || anyhow!("cannot read {option}: not a readable file");
    let check = |meta: &std::fs::Metadata| -> Result<()> {
        if !meta.is_file() {
            bail!("cannot read {option}: not a regular file");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let allowed = if meta.uid() == 0 { 0o740 } else { 0o700 };
            if meta.mode() & 0o777 & !allowed != 0 {
                bail!("{option} can be read by other users; make it 0600 (or 0640 owned by root)");
            }
        }
        Ok(())
    };
    check(&std::fs::metadata(path).map_err(|_| unreadable())?)?;
    let mut file = std::fs::File::open(path).map_err(|_| unreadable())?;
    check(&file.metadata().map_err(|_| unreadable())?)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|_| unreadable())?;
    Ok(bytes)
}

/// Reads a PEM certificate file once: the bytes and the certificates they
/// hold.
pub(crate) fn read_certificate_file(
    option: &str,
    path: &Path,
) -> Result<(Vec<u8>, Vec<CertificateDer<'static>>)> {
    let unreadable = || anyhow!("cannot read {option}: not a readable PEM certificate file");
    let bytes = std::fs::read(path).map_err(|_| unreadable())?;
    let certificates = CertificateDer::pem_slice_iter(&bytes)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| unreadable())?;
    if certificates.is_empty() {
        return Err(unreadable());
    }
    Ok((bytes, certificates))
}

/// `prefer`, and `require` without `sslrootcert`: the connection is
/// encrypted, but any certificate is accepted, so the server is not
/// authenticated. The handshake signature is still checked, so the
/// session keys belong to whoever holds the certificate's key.
#[derive(Debug)]
struct NoVerification(Arc<CryptoProvider>);

impl ServerCertVerifier for NoVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// `verify-ca`: rustls's full check, except that a certificate for another
/// host name is accepted. webpki checks the chain before the name, so a
/// name error means the chain, dates and usage already passed.
#[derive(Debug)]
struct ChainOnly(Arc<WebPkiServerVerifier>);

impl ServerCertVerifier for ChainOnly {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        match self
            .0
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
        {
            Err(TlsError::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            other => other,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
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
    fn verifiers_check_what_each_mode_promises() {
        let pki = TestPki::new();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let roots = Roots::File(pki.path("ca.crt"));
        let check = |verify: Verify, cert: &CertificateDer<'static>, host: &str| {
            server_verifier(&verify, &provider)
                .unwrap()
                .verify_server_cert(
                    cert,
                    &[],
                    &ServerName::try_from(host.to_string()).unwrap(),
                    &[],
                    UnixTime::now(),
                )
                .is_ok()
        };
        let full = || Verify::ChainAndName(roots.clone());
        let chain = || Verify::Chain(roots.clone());
        // verify-full: the right CA and the right name.
        assert!(check(full(), &pki.server, "localhost"));
        assert!(!check(full(), &pki.server, "db.example"));
        assert!(!check(full(), &pki.server, "127.0.0.1"));
        assert!(!check(full(), &pki.untrusted_server, "localhost"));
        // verify-ca (and require with sslrootcert): the right CA, any name.
        assert!(check(chain(), &pki.server, "db.example"));
        assert!(!check(chain(), &pki.untrusted_server, "localhost"));
        assert!(!check(chain(), &pki.ca, "localhost"), "a CA is no server");
        // A name error must never hide a chain or date failure: verify-ca
        // accepts any name, so these would pass if it did.
        assert!(!check(chain(), &pki.untrusted_server, "db.example"));
        assert!(!check(chain(), &pki.expired_server, "db.example"));
        assert!(!check(chain(), &pki.expired_server, "localhost"));
        assert!(!check(full(), &pki.expired_server, "localhost"));
        // prefer, and require without sslrootcert: nothing is verified.
        assert!(check(Verify::Nothing, &pki.untrusted_server, "db.example"));
    }

    #[test]
    fn client_configs_are_built_for_each_mode() {
        let pki = TestPki::new();
        let dsn = |options: &str| format!("host=localhost {options}");
        let config = |options: &str| client_config(&tls(&dsn(options)));
        assert!(config("sslmode=disable").unwrap().is_none());
        for options in [
            "sslmode=prefer".to_string(),
            "sslmode=require".to_string(),
            format!("sslrootcert={}", pki.path("ca.crt").display()),
            format!(
                "sslmode=verify-ca sslrootcert={}",
                pki.path("ca.crt").display()
            ),
            format!(
                "sslmode=require sslcert={} sslkey={}",
                pki.path("client.crt").display(),
                pki.path("client.key").display()
            ),
        ] {
            assert!(config(&options).unwrap().is_some(), "{options}");
        }
    }

    #[test]
    fn unreadable_files_are_errors_that_name_no_path() {
        let pki = TestPki::new();
        let secret_dir = pki.dir.path().display().to_string();
        let cases = [
            (
                format!("sslrootcert={}/missing.crt", secret_dir),
                "cannot read sslrootcert",
            ),
            (
                format!("sslrootcert={}", pki.path("client.key").display()),
                "cannot read sslrootcert",
            ),
            (
                format!(
                    "sslmode=require sslcert={} sslkey={}/missing.key",
                    pki.path("client.crt").display(),
                    secret_dir
                ),
                "cannot read sslkey",
            ),
            (
                format!(
                    "sslmode=require sslcert={} sslkey={}",
                    pki.path("client.crt").display(),
                    pki.path("ca.crt").display()
                ),
                "cannot read sslkey",
            ),
            (
                format!(
                    "sslmode=require sslcert={} sslkey={}",
                    pki.path("client.crt").display(),
                    pki.path("other.key").display()
                ),
                "do not form a usable client certificate",
            ),
        ];
        for (options, expected) in cases {
            let message = client_config(&tls(&options)).unwrap_err().to_string();
            assert!(message.contains(expected), "{options}: {message}");
            assert!(!message.contains(&secret_dir), "{message}");
            assert!(!message.contains("PRIVATE KEY"), "{message}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_key_other_users_can_read_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let pki = TestPki::new();
        let key = pki.path("client.key");
        let options = format!(
            "sslmode=require sslcert={} sslkey={}",
            pki.path("client.crt").display(),
            key.display()
        );
        // Group read is allowed only when root owns the key (as when the
        // tests run as root in a container).
        use std::os::unix::fs::MetadataExt;
        let root = std::fs::metadata(&key).unwrap().uid() == 0;
        let group_read = if root { vec![0o640] } else { vec![] };
        let refused: Vec<u32> = [0o644, 0o604, 0o640, 0o610, 0o660, 0o601]
            .into_iter()
            .filter(|mode| !group_read.contains(mode))
            .collect();
        for mode in refused {
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(mode)).unwrap();
            let message = client_config(&tls(&options)).unwrap_err().to_string();
            assert!(message.contains("other users"), "{mode:o}: {message}");
        }
        for mode in [0o600, 0o400, 0o700].into_iter().chain(group_read) {
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(client_config(&tls(&options)).is_ok(), "{mode:o}");
        }
    }

    #[test]
    fn a_key_that_is_not_a_file_is_refused() {
        let pki = TestPki::new();
        let options = format!(
            "sslmode=require sslcert={} sslkey={}",
            pki.path("client.crt").display(),
            pki.dir.path().display()
        );
        let message = client_config(&tls(&options)).unwrap_err().to_string();
        assert!(message.contains("not a regular file"), "{message}");
    }

    /// A throwaway PKI in a temporary directory: a CA, a server certificate
    /// for "localhost" it signed, a client certificate and key, and a server
    /// certificate from another CA.
    struct TestPki {
        dir: tempfile::TempDir,
        ca: CertificateDer<'static>,
        server: CertificateDer<'static>,
        untrusted_server: CertificateDer<'static>,
        expired_server: CertificateDer<'static>,
    }

    impl TestPki {
        fn new() -> Self {
            use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
            let dir = tempfile::tempdir().unwrap();
            let ca_issuer = |name: &str| {
                let key = KeyPair::generate().unwrap();
                let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
                params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
                params
                    .distinguished_name
                    .push(rcgen::DnType::CommonName, name);
                let cert = params.self_signed(&key).unwrap();
                (cert, Issuer::new(params, key))
            };
            let leaf = |names: &[&str], issuer: &Issuer<'_, KeyPair>| {
                let key = KeyPair::generate().unwrap();
                let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
                let cert = CertificateParams::new(names)
                    .unwrap()
                    .signed_by(&key, issuer)
                    .unwrap();
                (cert, key)
            };
            let (ca, issuer) = ca_issuer("test CA");
            let (_, other_issuer) = ca_issuer("other CA");
            let (server, _) = leaf(&["localhost"], &issuer);
            let (untrusted, _) = leaf(&["localhost"], &other_issuer);
            let expired = {
                let key = KeyPair::generate().unwrap();
                let mut params = CertificateParams::new(vec!["localhost".to_string()]).unwrap();
                params.not_before = rcgen::date_time_ymd(2000, 1, 1);
                params.not_after = rcgen::date_time_ymd(2001, 1, 1);
                params.signed_by(&key, &issuer).unwrap()
            };
            let (client, client_key) = leaf(&["certuser"], &issuer);
            let (_, other_key) = leaf(&["other"], &issuer);
            let write = |name: &str, pem: String| {
                let path = dir.path().join(name);
                std::fs::write(&path, pem).unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                        .unwrap();
                }
            };
            write("ca.crt", ca.pem());
            write("client.crt", client.pem());
            write("client.key", client_key.serialize_pem());
            write("other.key", other_key.serialize_pem());
            Self {
                ca: ca.der().clone(),
                server: server.der().clone(),
                untrusted_server: untrusted.der().clone(),
                expired_server: expired.der().clone(),
                dir,
            }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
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
            "postgres://db?sslmode=require",
            "postgres://ro:pw@db:6432,db2/shop?options=-c%20search_path%3Dacme&connect_timeout=5&sslmode=require",
            "postgres://u@db/shop?sslmode=require&application_name=100%",
            "postgres://u@db/shop?application_name=100%25&sslmode=disable",
            "postgres://u@db/shop?ssl%6dode=require",
            "postgres://u@db/shop?sslmode=req%75ire",
            "postgres://u@db/shop?application_name=x%zz&sslmode=require",
            // Unicode whitespace separates key=value pairs.
            "host=db\u{00A0}sslmode=require",
            "host=db\u{2028}sslmode\u{3000}=\u{0085}require",
            "host=db\u{000B}sslmode=require",
            "password='a b\\' c' user=ro dbname=shop port=6432 sslmode=require",
            "password=abc\\",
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
            assert_eq!(rest.get_ports(), tokio.get_ports(), "{dsn}");
            assert_eq!(rest.get_user(), tokio.get_user(), "{dsn}");
            assert_eq!(rest.get_password(), tokio.get_password(), "{dsn}");
            assert_eq!(rest.get_dbname(), tokio.get_dbname(), "{dsn}");
            assert_eq!(rest.get_options(), tokio.get_options(), "{dsn}");
            assert_eq!(
                rest.get_connect_timeout(),
                tokio.get_connect_timeout(),
                "{dsn}"
            );
            assert_eq!(
                rest.get_application_name(),
                tokio.get_application_name(),
                "{dsn}"
            );
        }
    }

    /// Where tokio-postgres would read a TLS option as something else, or
    /// stop before it, the string is refused rather than left to the
    /// default mode.
    #[test]
    fn a_tls_option_that_cannot_be_read_is_refused() {
        for dsn in [
            // The first '@' is in the query: tokio-postgres reads the query
            // as user information.
            "postgres://db/shop?sslmode=verify-full&sslrootcert=/etc/ca.crt&application_name=ops@db",
            "postgres://db/shop?application_name=a@b&sslmode=require",
            "postgres://db/shop?ssl%6dode=verify-full&application_name=a@b",
            "postgres://db/shop?%73slkey=x&application_name=a@b",
            "postgres://db/shop?ssl%6dode=verify-full&x=y:%ff@db2",
            "postgresql://u:pa?sslmode=disable@db?sslmode=require",
            // A TLS option inside another value.
            "password='a b sslmode=disable' sslmode=require",
            // An escaped space: the password runs on over "sslmode=require".
            "password=abc\\ sslmode=require",
            // Parsing stops at an empty keyword: libpq refuses the string.
            "host=db user=ro password=pw =x sslmode=verify-full sslrootcert=/etc/ca.crt",
            "host=db =",
        ] {
            let message = error(dsn);
            assert!(
                message.contains("cannot be read") || message.contains("invalid"),
                "{dsn}: {message}"
            );
            assert!(!message.contains("/etc/ca.crt"), "{message}");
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
