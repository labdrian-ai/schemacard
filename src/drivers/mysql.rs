//! MySQL and MariaDB driver. Reads `information_schema` inside one read-only
//! transaction.
//!
//! The source is a URL, `mysql://USER:PASSWORD@HOST[:PORT][/DATABASE]?...`
//! (`mariadb://` is the same), whose only parameters are the TLS options of
//! the MySQL client: `ssl-mode`, `ssl-ca`, `ssl-cert` and `ssl-key`. The URL
//! is parsed here, never by mysql_async, so its own parameters (sockets,
//! TLS switches, init statements) cannot be set through a source.
//!
//! Everything the driver does lives in one `START TRANSACTION READ ONLY`
//! that ends with a rollback; no session variable is set. That transaction
//! is a guard against mistakes in this driver, not a security boundary: the
//! boundary is the user in the URL, which should only be granted read
//! access (see the README).

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use mysql_async::prelude::Queryable;
use mysql_async::{ClientIdentity, Conn, DriverError, OptsBuilder, Row, SslOpts};
use rustls::pki_types::PrivateKeyDer;
use rustls::pki_types::pem::PemObject;

use super::postgres_tls::{absolute, load_certificates, read_certificate_file, read_key_file};
use super::{BoxFuture, Driver};
use crate::model::{Column, ForeignKey, Properties, Snapshot, Table, TableKind};

pub struct MysqlDriver;

/// How long to wait for the server to accept a connection and log in.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest any one catalog query may run; the connection is dropped then.
const QUERY_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_PORT: u16 = 3306;
/// Schemas of the server itself, never catalogued.
const SYSTEM_SCHEMAS: [&str; 4] = ["mysql", "information_schema", "performance_schema", "sys"];

impl Driver for MysqlDriver {
    fn name(&self) -> &'static str {
        "mysql"
    }

    fn introspect<'a>(&'a self, dsn: &'a str) -> BoxFuture<'a, Result<Snapshot>> {
        Box::pin(async move {
            let target = parse(dsn)?;
            let mut conn = connect(&target).await?;
            let result = introspect(&mut conn, target.database.as_deref()).await;
            // After a clean read, a polite goodbye; after an error (a
            // timeout above all) the connection is just dropped, which
            // closes its socket without waiting for the server.
            if result.is_ok() {
                let _ = tokio::time::timeout(Duration::from_secs(5), conn.disconnect()).await;
            }
            result
        })
    }

    /// Checks the URL and reads its certificate and key files, so a mistake
    /// shows at `source add` rather than at the first sync.
    fn normalize_dsn(&self, dsn: &str) -> Result<String> {
        let target = parse(dsn)?;
        ssl_opts(&target.tls)?;
        Ok(dsn.to_string())
    }
}

/// The MySQL client's `--ssl-mode`, with its meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Plaintext.
    Disabled,
    /// TLS when the server offers it, verifying nothing; plaintext only when
    /// the server says it has no TLS. A failed handshake is an error.
    Preferred,
    /// TLS, verifying nothing.
    Required,
    /// TLS; the chain must lead to `ssl-ca`, whatever the host name.
    VerifyCa,
    /// TLS; the chain must lead to `ssl-ca` and name the host.
    VerifyIdentity,
}

impl Mode {
    fn parse(value: &str) -> Result<Mode> {
        Ok(
            match value.to_ascii_lowercase().replace('_', "-").as_str() {
                "disabled" => Mode::Disabled,
                "preferred" => Mode::Preferred,
                "required" => Mode::Required,
                "verify-ca" => Mode::VerifyCa,
                "verify-identity" => Mode::VerifyIdentity,
                _ => bail!(
                    "invalid ssl-mode: use disabled, preferred, required, verify-ca or verify-identity"
                ),
            },
        )
    }

    fn name(self) -> &'static str {
        match self {
            Mode::Disabled => "disabled",
            Mode::Preferred => "preferred",
            Mode::Required => "required",
            Mode::VerifyCa => "verify-ca",
            Mode::VerifyIdentity => "verify-identity",
        }
    }
}

/// Where the trusted CA certificates come from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ca {
    File(PathBuf),
    /// The operating system's trusted roots.
    System,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Tls {
    mode: Mode,
    ca: Option<Ca>,
    /// Client certificate and key files.
    client: Option<(PathBuf, PathBuf)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    host: String,
    port: u16,
    user: String,
    password: Option<String>,
    /// The one schema to catalog; every user schema when None.
    database: Option<String>,
    tls: Tls,
}

/// The only error a malformed URL gets: parse errors could quote it.
fn invalid() -> anyhow::Error {
    anyhow!(
        "invalid mysql connection string: expected \
         mysql://USER:PASSWORD@HOST[:PORT][/DATABASE][?ssl-mode=...]"
    )
}

fn decode(raw: &str) -> Result<String> {
    percent_encoding::percent_decode_str(raw)
        .decode_utf8()
        .map(Cow::into_owned)
        .map_err(|_| invalid())
}

/// Parses a source URL. Values are percent-decoded; `+` stays `+`. Errors
/// name the option at fault, never its value or the URL.
fn parse(dsn: &str) -> Result<Target> {
    let dsn = dsn.trim();
    if !(dsn.starts_with("mysql://") || dsn.starts_with("mariadb://")) {
        bail!(invalid());
    }
    let url = url::Url::parse(dsn).map_err(|_| invalid())?;
    if url.fragment().is_some() {
        bail!(invalid());
    }
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(invalid)?;
    // An IPv6 address comes in brackets; the TLS server name has none.
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let user = decode(url.username())?;
    if user.is_empty() {
        bail!("the mysql connection string needs a user name");
    }
    let password = url.password().map(decode).transpose()?;
    let database = match url.path() {
        "" | "/" => None,
        path => {
            let name = decode(&path[1..])?;
            if name.contains('/') {
                bail!(invalid());
            }
            Some(name)
        }
    };

    let mut mode = None;
    let mut ca = None;
    let mut cert = None;
    let mut key = None;
    for pair in url
        .query()
        .unwrap_or("")
        .split('&')
        .filter(|p| !p.is_empty())
    {
        let (raw_key, raw_value) = pair.split_once('=').ok_or_else(invalid)?;
        let name = decode(raw_key)?.replace('_', "-");
        let value = decode(raw_value)?;
        let slot = match name.as_str() {
            "ssl-mode" => &mut mode,
            "ssl-ca" => &mut ca,
            "ssl-cert" => &mut cert,
            "ssl-key" => &mut key,
            _ => bail!(
                "unknown parameter in the mysql connection string: only ssl-mode, ssl-ca, \
                 ssl-cert and ssl-key are accepted"
            ),
        };
        if slot.is_some() {
            bail!("{name} is given twice");
        }
        if value.trim().is_empty() {
            bail!("{name} is empty");
        }
        *slot = Some(value);
    }

    let ca = match ca {
        None => None,
        Some(value) if value == "system" => Some(Ca::System),
        Some(path) => Some(Ca::File(absolute("ssl-ca", &path)?)),
    };
    let mode = match mode {
        Some(value) => Mode::parse(&value)?,
        None if ca.is_some() => Mode::VerifyIdentity,
        None => Mode::Preferred,
    };
    let client = match (cert, key) {
        (None, None) => None,
        (Some(cert), Some(key)) => Some((absolute("ssl-cert", &cert)?, absolute("ssl-key", &key)?)),
        _ => bail!("ssl-cert and ssl-key must be given together"),
    };
    match mode {
        Mode::Disabled if ca.is_some() || client.is_some() => {
            bail!("ssl-mode=disabled uses no TLS: remove ssl-ca, ssl-cert and ssl-key")
        }
        // Refused rather than ignored, so a CA never looks checked when it is not.
        Mode::Preferred | Mode::Required if ca.is_some() => bail!(
            "ssl-mode={} verifies no certificate, so ssl-ca would be ignored: \
             use ssl-mode=verify-ca or verify-identity",
            mode.name()
        ),
        Mode::VerifyCa | Mode::VerifyIdentity if ca.is_none() => bail!(
            "ssl-mode={} needs ssl-ca: a PEM file of CA certificates, or system",
            mode.name()
        ),
        // Any public CA signs certificates for anyone's names: without the
        // host-name check, the system roots would let any of them through.
        Mode::VerifyCa if ca == Some(Ca::System) => {
            bail!("ssl-ca=system allows only ssl-mode=verify-identity")
        }
        _ => {}
    }
    if mode != Mode::Disabled && rustls::pki_types::ServerName::try_from(host.as_str()).is_err() {
        bail!("TLS needs a host with a valid server name, or set ssl-mode=disabled");
    }

    Ok(Target {
        host,
        port: url.port().unwrap_or(DEFAULT_PORT),
        user,
        password,
        database,
        tls: Tls { mode, ca, client },
    })
}

/// mysql_async's TLS settings for `tls`, or None for plaintext. Reads the
/// certificate and key files here, with schemacard's checks; their errors
/// name the option, never the path or what the file holds.
fn ssl_opts(tls: &Tls) -> Result<Option<SslOpts>> {
    let mut opts = match tls.mode {
        Mode::Disabled => return Ok(None),
        Mode::Preferred | Mode::Required => {
            SslOpts::default().with_danger_accept_invalid_certs(true)
        }
        Mode::VerifyCa | Mode::VerifyIdentity => {
            let roots: Vec<Vec<u8>> = match &tls.ca {
                Some(Ca::File(path)) => load_certificates("ssl-ca", path)?
                    .into_iter()
                    .map(|cert| cert.to_vec())
                    .collect(),
                Some(Ca::System) => rustls_native_certs::load_native_certs()
                    .certs
                    .into_iter()
                    .map(|cert| cert.to_vec())
                    .collect(),
                None => bail!("ssl-mode={} needs ssl-ca", tls.mode.name()),
            };
            if roots.is_empty() {
                bail!("ssl-ca holds no usable CA certificate");
            }
            // Only these roots: never mysql_async's built-in web roots.
            SslOpts::default()
                .with_disable_built_in_roots(true)
                .with_root_certs(roots.into_iter().map(Into::into).collect())
                .with_danger_skip_domain_validation(tls.mode == Mode::VerifyCa)
        }
    };
    if let Some((cert, key)) = &tls.client {
        // Each file is read once; the bytes checked are the bytes sent.
        let (cert_pem, chain) = read_certificate_file("ssl-cert", cert)?;
        let key_pem = read_key_file("ssl-key", key)?;
        let private_key = PrivateKeyDer::from_pem_slice(&key_pem)
            .map_err(|_| anyhow!("cannot read ssl-key: not a readable PEM private key file"))?;
        check_client_pair(chain, private_key)?;
        opts =
            opts.with_client_identity(Some(ClientIdentity::new(cert_pem.into(), key_pem.into())));
    }
    Ok(Some(opts))
}

/// Refuses a certificate and key that do not belong together or that
/// rustls cannot use, as the PostgreSQL driver does at `source add`.
fn check_client_pair(
    chain: Vec<rustls::pki_types::CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<()> {
    let unusable = || anyhow!("ssl-cert and ssl-key do not form a usable client certificate");
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| unusable())?
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_client_auth_cert(chain, key)
        .map_err(|_| unusable())?;
    Ok(())
}

/// mysql_async's rustls connector builds its configuration with the
/// process's default crypto provider; aws-lc-rs is the only one compiled
/// in, and installing it does not change what other connections use.
fn ensure_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }
}

fn opts(target: &Target, ssl: Option<SslOpts>) -> OptsBuilder {
    OptsBuilder::default()
        .ip_or_hostname(target.host.clone())
        .tcp_port(target.port)
        .user(Some(target.user.clone()))
        .pass(target.password.clone())
        // mysql_async would otherwise move a local connection to the
        // server's Unix socket, where it does not use TLS.
        .prefer_socket(false)
        .ssl_opts(ssl)
}

async fn connect_with(target: &Target, ssl: Option<SslOpts>) -> Result<Conn, mysql_async::Error> {
    match tokio::time::timeout(CONNECT_TIMEOUT, Conn::new(opts(target, ssl))).await {
        Ok(result) => result,
        Err(_) => Err(mysql_async::Error::Io(mysql_async::IoError::Io(
            std::io::Error::new(std::io::ErrorKind::TimedOut, "no answer in time"),
        ))),
    }
}

/// Connects; see [`Mode`] for what each mode checks. Under `preferred`,
/// plaintext is used only when the server announces no TLS; a TLS
/// handshake that fails is an error, never a plaintext retry.
async fn connect(target: &Target) -> Result<Conn> {
    let ssl = ssl_opts(&target.tls)?;
    if ssl.is_some() {
        ensure_crypto_provider();
    }
    let mode = target.tls.mode;
    let refused = |e: mysql_async::Error| {
        let hint = if mode == Mode::Preferred && is_tls_failure(&e) {
            "; schemacard does not fall back to plaintext after a failed handshake: \
             fix the server's TLS, or set ssl-mode=disabled to connect without TLS"
        } else {
            ""
        };
        anyhow!(
            "cannot connect to mysql (ssl-mode={}): {e}{hint}",
            mode.name()
        )
    };
    match connect_with(target, ssl).await {
        Err(mysql_async::Error::Driver(DriverError::NoClientSslFlagFromServer))
            if mode == Mode::Preferred =>
        {
            connect_with(target, None).await.map_err(refused)
        }
        result => result.map_err(refused),
    }
}

/// Whether the error comes from the TLS layer: a handshake or certificate
/// failure.
fn is_tls_failure(e: &mysql_async::Error) -> bool {
    match e {
        mysql_async::Error::Io(mysql_async::IoError::Tls(_)) => true,
        mysql_async::Error::Io(mysql_async::IoError::Io(io)) => io
            .get_ref()
            .is_some_and(|inner| inner.is::<rustls::Error>()),
        _ => false,
    }
}

/// A command that passed [`QUERY_TIMEOUT`]. Its answer may still be on the
/// way, so the connection is unusable: it is dropped, which closes it.
#[derive(Debug)]
struct TimedOut;

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the server did not answer a catalog query within {}s",
            QUERY_TIMEOUT.as_secs()
        )
    }
}

impl std::error::Error for TimedOut {}

/// Runs one command with the time limit.
async fn timed<T>(
    command: impl std::future::Future<Output = Result<T, mysql_async::Error>>,
) -> Result<T> {
    timed_within(QUERY_TIMEOUT, command).await
}

async fn timed_within<T>(
    limit: Duration,
    command: impl std::future::Future<Output = Result<T, mysql_async::Error>>,
) -> Result<T> {
    match tokio::time::timeout(limit, command).await {
        Ok(result) => result.map_err(|e| anyhow!("reading information_schema: {e}")),
        Err(_) => Err(anyhow::Error::new(TimedOut)),
    }
}

/// Runs one catalog query with the time limit.
async fn rows(conn: &mut Conn, sql: &str, schema: Option<&str>) -> Result<Vec<Row>> {
    match schema {
        Some(schema) => timed(conn.exec(sql, (schema,))).await,
        None => timed(conn.query(sql)).await,
    }
}

/// Reads the structure inside one read-only transaction. When reading
/// fails, that error is the one returned; a failed rollback after it is
/// only logged. After a timeout nothing more is sent: the caller drops the
/// connection, and the server ends the transaction when it sees it closed.
async fn introspect(conn: &mut Conn, database: Option<&str>) -> Result<Snapshot> {
    timed(conn.query_drop("START TRANSACTION READ ONLY"))
        .await
        .context("cannot open a read-only transaction")?;
    let result = read_catalog(conn, database).await;
    if let Err(e) = &result
        && e.is::<TimedOut>()
    {
        return result;
    }
    let rollback = timed(conn.query_drop("ROLLBACK")).await;
    match (result, rollback) {
        (Ok(snapshot), Ok(())) => Ok(snapshot),
        (Ok(_), Err(e)) => Err(anyhow!("ending the catalog transaction: {e}")),
        (Err(e), Ok(())) => Err(e),
        (Err(e), Err(rollback_error)) => {
            tracing::warn!("rollback after a failed catalog read also failed: {rollback_error}");
            Err(e)
        }
    }
}

/// The condition on `column` that picks the schemas to catalog: `?` for
/// one database, or every schema but the server's own.
fn schema_filter(column: &str, database: Option<&str>) -> String {
    match database {
        Some(_) => format!("{column} = ?"),
        None => {
            let system = SYSTEM_SCHEMAS.map(|s| format!("'{s}'")).join(", ");
            format!("{column} NOT IN ({system})")
        }
    }
}

fn text(row: &Row, i: usize) -> Option<String> {
    row.get_opt::<Option<String>, _>(i)
        .and_then(Result::ok)
        .flatten()
}

fn number(row: &Row, i: usize) -> Option<i64> {
    row.get_opt::<Option<i64>, _>(i)
        .and_then(Result::ok)
        .flatten()
}

fn comment_property(comment: Option<String>) -> Properties {
    let mut properties = Properties::new();
    if let Some(comment) = comment.filter(|c| !c.trim().is_empty()) {
        properties.insert("comment".into(), comment.into());
    }
    properties
}

/// What a column shows as its default. A generated column shows its
/// expression; MariaDB writes a literal default in quotes and a missing one
/// as `NULL`, MySQL neither; an auto-increment column with no default shows
/// `AUTO_INCREMENT`.
fn column_default(
    default: Option<String>,
    extra: &str,
    generation: Option<String>,
    mariadb: bool,
) -> Option<String> {
    let extra = extra.to_ascii_uppercase();
    // MySQL 8 marks an expression default DEFAULT_GENERATED; that is not a
    // generated column, and its expression is empty.
    let virtual_column = extra.contains("VIRTUAL GENERATED");
    let stored_column = ["STORED GENERATED", "PERSISTENT GENERATED"]
        .iter()
        .any(|e| extra.contains(e));
    if let Some(expression) = generation.filter(|g| !g.is_empty())
        && (virtual_column || stored_column)
    {
        let kind = if virtual_column { "VIRTUAL" } else { "STORED" };
        return Some(format!("GENERATED ALWAYS AS ({expression}) {kind}"));
    }
    let default = match default {
        Some(d) if mariadb && d == "NULL" => None,
        Some(d) if mariadb && d.len() >= 2 && d.starts_with('\'') && d.ends_with('\'') => {
            Some(d[1..d.len() - 1].replace("''", "'"))
        }
        other => other,
    };
    match default {
        None if extra.contains("AUTO_INCREMENT") => Some("AUTO_INCREMENT".into()),
        other => other,
    }
}

async fn read_catalog(conn: &mut Conn, database: Option<&str>) -> Result<Snapshot> {
    let version = rows(conn, "SELECT VERSION()", None).await?;
    let mariadb = version
        .first()
        .and_then(|row| text(row, 0))
        .is_some_and(|v| v.to_ascii_lowercase().contains("mariadb"));

    // MariaDB sequences are left out; a system-versioned table is a table.
    let tables_sql = format!(
        "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE, CAST(TABLE_ROWS AS SIGNED), TABLE_COMMENT
         FROM information_schema.TABLES
         WHERE {} AND TABLE_TYPE IN ('BASE TABLE', 'SYSTEM VERSIONED', 'VIEW')
         ORDER BY TABLE_SCHEMA, TABLE_NAME",
        schema_filter("TABLE_SCHEMA", database)
    );
    let mut tables: Vec<Table> = Vec::new();
    for row in rows(conn, &tables_sql, database).await? {
        let (Some(schema), Some(name)) = (text(&row, 0), text(&row, 1)) else {
            continue;
        };
        let view = text(&row, 2).as_deref() == Some("VIEW");
        let kind = if view {
            TableKind::View
        } else {
            TableKind::Table
        };
        // MySQL gives every view the comment "VIEW".
        let comment = text(&row, 4).filter(|c| !(view && c == "VIEW"));
        tables.push(Table {
            schema,
            name,
            kind,
            columns: Vec::new(),
            primary_key: Vec::new(),
            row_estimate: if view { None } else { number(&row, 3) },
            properties: comment_property(comment),
        });
    }
    // The same order on every server, whatever its collation.
    tables.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
    let index: HashMap<(String, String), usize> = tables
        .iter()
        .enumerate()
        .map(|(i, t)| ((t.schema.clone(), t.name.clone()), i))
        .collect();
    let position =
        |schema: &str, table: &str| index.get(&(schema.to_string(), table.to_string())).copied();

    let columns_sql = format!(
        "SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE,
                COLUMN_DEFAULT, CAST(ORDINAL_POSITION AS SIGNED), EXTRA,
                GENERATION_EXPRESSION, COLUMN_COMMENT
         FROM information_schema.COLUMNS
         WHERE {}
         ORDER BY TABLE_SCHEMA, TABLE_NAME, ORDINAL_POSITION",
        schema_filter("TABLE_SCHEMA", database)
    );
    for row in rows(conn, &columns_sql, database).await? {
        let (Some(schema), Some(table), Some(name)) = (text(&row, 0), text(&row, 1), text(&row, 2))
        else {
            continue;
        };
        let Some(i) = position(&schema, &table) else {
            continue;
        };
        tables[i].columns.push(Column {
            name,
            data_type: text(&row, 3).unwrap_or_default(),
            nullable: text(&row, 4).as_deref() == Some("YES"),
            default: column_default(
                text(&row, 5),
                &text(&row, 7).unwrap_or_default(),
                text(&row, 8),
                mariadb,
            ),
            ordinal: number(&row, 6).unwrap_or_default(),
            properties: comment_property(text(&row, 9)),
        });
    }

    // One row per key column, in key order; a foreign key's referenced
    // column is on the same row as the column that refers to it. Only
    // KEY_COLUMN_USAGE is read: MariaDB shows a user with only SELECT no
    // rows in TABLE_CONSTRAINTS. A primary key is always named PRIMARY, and
    // only a foreign key has a referenced table; unique keys are left out.
    let keys_sql = format!(
        "SELECT TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, COLUMN_NAME,
                REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME
         FROM information_schema.KEY_COLUMN_USAGE
         WHERE {} AND (CONSTRAINT_NAME = 'PRIMARY' OR REFERENCED_TABLE_NAME IS NOT NULL)
         ORDER BY TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION",
        schema_filter("TABLE_SCHEMA", database)
    );
    let mut foreign_keys: Vec<ForeignKey> = Vec::new();
    for row in rows(conn, &keys_sql, database).await? {
        let (Some(schema), Some(table), Some(name), Some(column)) =
            (text(&row, 0), text(&row, 1), text(&row, 2), text(&row, 3))
        else {
            continue;
        };
        let (to_schema, to_table, to_column) = (text(&row, 4), text(&row, 5), text(&row, 6));
        if to_table.is_none() {
            if let Some(i) = position(&schema, &table) {
                tables[i].primary_key.push(column);
            }
            continue;
        }
        let (Some(to_schema), Some(to_table), Some(to_column)) = (to_schema, to_table, to_column)
        else {
            continue;
        };
        match foreign_keys.last_mut() {
            Some(fk) if fk.from_schema == schema && fk.from_table == table && fk.name == name => {
                fk.from_columns.push(column);
                fk.to_columns.push(to_column);
            }
            _ => foreign_keys.push(ForeignKey {
                name,
                from_schema: schema,
                from_table: table,
                from_columns: vec![column],
                to_schema,
                to_table,
                to_columns: vec![to_column],
            }),
        }
    }

    Ok(Snapshot {
        tables,
        foreign_keys,
    })
}

#[cfg(test)]
mod tests;
