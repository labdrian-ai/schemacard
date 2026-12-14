//! PostgreSQL driver. Reads `pg_catalog` inside one read-only transaction.
//!
//! Everything the driver sets lives in that transaction (`READ ONLY`,
//! `SET LOCAL statement_timeout`); nothing is set on the session. Behind a
//! transaction-mode pooler such as PgBouncer, a session setting would stay
//! on a server connection that other clients reuse.
//!
//! The read-only transaction is a guard against mistakes in this driver, not
//! a security boundary. The boundary is the database role in the connection
//! string, which should only be granted read access (see the README).
//! PostgreSQL 12 or later is required.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use tokio_postgres::config::{Host, SslMode, SslNegotiation};
use tokio_postgres::{Client, Config, NoTls};
use tokio_postgres_rustls::MakeRustlsConnect;

use super::postgres_tls::{self, Split, Tls, Use};
use super::{BoxFuture, Driver};
use crate::model::{Column, ForeignKey, Snapshot, Table, TableKind};

pub struct PostgresDriver;

/// How long to wait for the server to accept a connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest any one catalog query may run.
const STATEMENT_TIMEOUT: &str = "60s";

impl Driver for PostgresDriver {
    fn name(&self) -> &'static str {
        "postgres"
    }

    fn introspect<'a>(&'a self, dsn: &'a str) -> BoxFuture<'a, Result<Snapshot>> {
        Box::pin(async move {
            let client = connect(dsn).await?;
            introspect(&client).await
        })
    }

    /// Checks the connection string and reads its certificate and key files,
    /// so a mistake shows at `source add` rather than at the first sync.
    fn normalize_dsn(&self, dsn: &str) -> Result<String> {
        let (_, tls) = parse(dsn)?;
        postgres_tls::client_config(&tls)?;
        Ok(dsn.to_string())
    }
}

/// Parses a connection string: its TLS options (see `postgres_tls`) and the
/// rest. The parse error of tokio-postgres can quote the input, so it is
/// replaced, never shown.
fn parse(dsn: &str) -> Result<(Config, Tls)> {
    if dsn.trim().is_empty() {
        return Err(anyhow!("empty postgres connection string"));
    }
    let Split { rest, tls } = postgres_tls::split(dsn)?;
    let mut config: Config = rest
        .parse()
        .map_err(|_| anyhow!("invalid postgres connection string"))?;
    // A second guard: had the split missed an sslmode that tokio-postgres
    // still reads in the rest, overwriting it below could weaken the
    // connection, so it is refused instead (tokio-postgres's default is
    // prefer, so only a missed disable or require shows here).
    if config.get_ssl_mode() != SslMode::Prefer {
        bail!("sslmode could not be read from the connection string");
    }
    config.ssl_mode(match tls.use_tls {
        Use::Never => SslMode::Disable,
        Use::IfOffered => SslMode::Prefer,
        Use::Always => SslMode::Require,
    });
    // Refusals made here, at source add, for what would fail at every sync
    // (postgres-tls-14). prefer is left as it was: it still connects to a
    // server without TLS, as v0.1 sources did.
    // tokio-postgres refuses direct TLS negotiation with prefer, as libpq does.
    if config.get_ssl_negotiation() == SslNegotiation::Direct && tls.use_tls == Use::IfOffered {
        bail!("sslnegotiation=direct needs sslmode=require, verify-ca or verify-full");
    }
    // A mode that always uses TLS can connect only to a target with a
    // server name rustls accepts: tokio-postgres pairs host[i] with
    // hostaddr[i], has no name for a socket directory (where libpq would
    // connect without TLS), and moves on to the next target after a failure.
    // A string with no such target would fail at every sync.
    if tls.use_tls == Use::Always && !has_tls_target(&config) {
        bail!(
            "TLS needs a host with a valid server name: name the server in host \
             (at the same position as its hostaddr), or set sslmode=disable"
        );
    }
    Ok((config, tls))
}

/// Whether at least one target has a host name rustls accepts as a server
/// name, so a TLS connection to it can be tried.
fn has_tls_target(config: &Config) -> bool {
    let valid = |host: Option<&Host>| match host {
        Some(Host::Tcp(name)) => rustls::pki_types::ServerName::try_from(name.as_str()).is_ok(),
        _ => false,
    };
    let hosts = config.get_hosts();
    match config.get_hostaddrs().len() {
        0 => hosts.iter().any(|host| valid(Some(host))),
        n => (0..n).any(|i| valid(hosts.get(i))),
    }
}

/// Connects without changing any session setting; see the module comment.
async fn connect(dsn: &str) -> Result<Client> {
    let (mut config, tls) = parse(dsn)?;
    if config.get_application_name().is_none() {
        config.application_name("schemacard");
    }
    if config.get_connect_timeout().is_none() {
        config.connect_timeout(CONNECT_TIMEOUT);
    }
    let refused = |e: tokio_postgres::Error| {
        // Only for a TLS error is the cause added: it says why (an
        // untrusted certificate, a name mismatch) and names the host and
        // certificate fields. Other causes, such as the server's own errors,
        // can quote the user, database or options, so they stay out.
        let cause = std::error::Error::source(&e)
            .filter(|_| is_tls_error(&e))
            .map(|cause| format!(": {cause}"))
            .unwrap_or_default();
        anyhow!(
            "cannot connect to postgres (sslmode={}): {e}{cause}",
            tls.mode_name()
        )
    };
    let Some(rustls) = postgres_tls::client_config(&tls)? else {
        let (client, connection) = config.connect(NoTls).await.map_err(refused)?;
        drive(connection);
        return Ok(client);
    };
    // prefer connects in plaintext only when the server answers that it has
    // no TLS (tokio-postgres does that itself). Unlike libpq, a TLS handshake
    // that fails is an error, never a plaintext retry: the error says how
    // to choose plaintext on purpose (postgres-tls-13).
    let (client, connection) = config
        .connect(MakeRustlsConnect::new(rustls))
        .await
        .map_err(|e| {
            let prefer_failed = tls.use_tls == Use::IfOffered && is_handshake_failure(&e);
            let error = refused(e);
            if prefer_failed {
                anyhow!(
                    "{error:#}; schemacard does not fall back to plaintext after a failed \
                     handshake: fix the server's TLS, or set sslmode=disable to connect \
                     without TLS"
                )
            } else {
                error
            }
        })?;
    drive(connection);
    Ok(client)
}

/// Whether tokio-postgres reports its TLS kind: a failed handshake, but also
/// a server without TLS under require. Its error kinds are private; this is
/// the fixed text of the TLS kind.
fn is_tls_error(e: &tokio_postgres::Error) -> bool {
    e.to_string() == "error performing TLS handshake"
}

/// Whether the TLS handshake itself failed: the server accepted TLS and the
/// rustls connector failed, which it reports as an I/O error. tokio-postgres's
/// own TLS refusals carry plain text instead.
fn is_handshake_failure(e: &tokio_postgres::Error) -> bool {
    // The connector reports a host it cannot use as a TLS name as
    // InvalidInput: a client-side mistake, not the server's TLS.
    is_tls_error(e)
        && std::error::Error::source(e)
            .and_then(|cause| cause.downcast_ref::<std::io::Error>())
            .is_some_and(|io| io.kind() != std::io::ErrorKind::InvalidInput)
}

/// Runs the connection in the background until the client is dropped.
fn drive<F>(connection: F)
where
    F: std::future::Future<Output = Result<(), tokio_postgres::Error>> + Send + 'static,
{
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            tracing::warn!("postgres connection closed: {e}");
        }
    });
}

/// Opens the read-only transaction every catalog read runs in. Its
/// settings end with it.
async fn begin_read_only(client: &Client) -> Result<()> {
    client
        .batch_execute(&format!(
            "BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY;
             SET LOCAL statement_timeout = '{STATEMENT_TIMEOUT}'"
        ))
        .await
        .context("cannot open a read-only transaction")
}

const USER_SCHEMAS: &str = "n.nspname NOT IN ('pg_catalog', 'information_schema') \
     AND n.nspname NOT LIKE 'pg_toast%' AND n.nspname NOT LIKE 'pg_temp%'";

/// Oldest server the catalog queries work on (pg_partition_root,
/// attgenerated).
const MIN_SERVER_VERSION: i32 = 120000;

/// Reads the structure of every user schema. When reading fails, that error
/// is the one returned; a failed rollback after it is only logged.
async fn introspect(client: &Client) -> Result<Snapshot> {
    begin_read_only(client).await?;
    let result = read_catalog(client).await;
    let rollback = client.batch_execute("ROLLBACK").await;
    match (result, rollback) {
        (Ok(snapshot), Ok(())) => Ok(snapshot),
        (Ok(_), Err(e)) => Err(e).context("ending the catalog transaction"),
        (Err(e), Ok(())) => Err(e),
        (Err(e), Err(rollback_error)) => {
            tracing::warn!("rollback after a failed catalog read also failed: {rollback_error}");
            Err(e)
        }
    }
}

/// Row estimate from `pg_class`: none for views, and none when the table was
/// never analyzed. On PostgreSQL 14+ that is reltuples -1, so 0 means an
/// analyzed empty table; before 14 a never-analyzed table shows 0 tuples on
/// 0 pages.
fn row_estimate(
    kind: TableKind,
    reltuples: i64,
    relpages: i64,
    server_version: i32,
) -> Option<i64> {
    let never_analyzed =
        reltuples < 0 || (server_version < 140000 && reltuples == 0 && relpages == 0);
    (kind == TableKind::Table && !never_analyzed).then_some(reltuples)
}

/// Shows a generated column's expression for what it is, not as a default.
/// `attgenerated` is 's' (stored) or, from PostgreSQL 18, 'v' (virtual).
fn column_default(expression: Option<String>, generated: &str) -> Option<String> {
    let expression = expression?;
    Some(match generated {
        "" => expression,
        "s" => format!("GENERATED ALWAYS AS ({expression}) STORED"),
        "v" => format!("GENERATED ALWAYS AS ({expression}) VIRTUAL"),
        other => format!("GENERATED ({other}) AS ({expression})"),
    })
}

async fn read_catalog(client: &Client) -> Result<Snapshot> {
    let version: i32 = client
        .query_one("SELECT current_setting('server_version_num')::int", &[])
        .await?
        .get(0);
    if version < MIN_SERVER_VERSION {
        bail!("PostgreSQL 12 or later is required (server_version_num {version})");
    }

    // Partitions are left out: their root table stands for them. A
    // partitioned table holds no rows itself, so its estimate is the sum of
    // its leaf partitions, on every server version; it is unknown while any
    // leaf is unknown (by the same test as `row_estimate`, leaf by leaf),
    // never a partial sum. With no partitions it holds 0 rows.
    //
    // The partition tree is walked through pg_inherits rather than with
    // pg_partition_tree, which takes a share lock on every partition until
    // the read ends: that blocks the owner's DDL on those tables and can
    // deadlock with it. A leaf is any partition that is not partitioned. On
    // 14+ a partition being detached (DETACH ... CONCURRENTLY) is left out,
    // as pg_partition_tree leaves it out. The leaves are summed once per
    // root, so the cost grows with the number of partitions, not with roots
    // times partitions.
    let leaf_known = if version < 140000 {
        "l.reltuples > 0 OR l.relpages > 0"
    } else {
        "l.reltuples >= 0"
    };
    let attached = if version < 140000 {
        ""
    } else {
        " AND NOT i.inhdetachpending"
    };
    let tables_sql = format!(
        "WITH RECURSIVE tree(root, relid) AS (
             SELECT c.oid, c.oid FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE c.relkind = 'p' AND NOT c.relispartition AND {USER_SCHEMAS}
             UNION ALL
             SELECT t.root, i.inhrelid FROM tree t
             JOIN pg_inherits i ON i.inhparent = t.relid{attached}
         ),
         sums AS (
             SELECT t.root, bool_and({leaf_known}) AS known,
                    sum(l.reltuples) AS tuples, sum(l.relpages) AS pages
             FROM tree t JOIN pg_class l ON l.oid = t.relid
             WHERE l.relkind <> 'p'
             GROUP BY t.root
         )
         SELECT n.nspname::text, c.relname::text, c.relkind::text,
                CASE WHEN c.relkind = 'p' THEN
                     CASE WHEN coalesce(s.known, true) THEN coalesce(s.tuples, 0)::bigint END
                     ELSE c.reltuples::bigint END,
                CASE WHEN c.relkind = 'p' THEN coalesce(s.pages, 0)::bigint
                     ELSE c.relpages::bigint END
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         LEFT JOIN sums s ON s.root = c.oid
         WHERE c.relkind IN ('r', 'p', 'v', 'm') AND NOT c.relispartition AND {USER_SCHEMAS}
         ORDER BY 1, 2"
    );
    let mut tables: Vec<Table> = Vec::new();
    for row in client.query(&tables_sql, &[]).await? {
        let relkind: String = row.get(2);
        let kind = if relkind == "v" || relkind == "m" {
            TableKind::View
        } else {
            TableKind::Table
        };
        let reltuples: Option<i64> = row.get(3);
        tables.push(Table {
            schema: row.get(0),
            name: row.get(1),
            kind,
            columns: Vec::new(),
            primary_key: Vec::new(),
            row_estimate: reltuples
                .and_then(|tuples| row_estimate(kind, tuples, row.get(4), version)),
            properties: Default::default(),
        });
    }
    let index: HashMap<(String, String), usize> = tables
        .iter()
        .enumerate()
        .map(|(i, t)| ((t.schema.clone(), t.name.clone()), i))
        .collect();
    let position = |schema: String, table: String| index.get(&(schema, table)).copied();

    // A generated column's expression lives in pg_attrdef too.
    let columns_sql = format!(
        "SELECT n.nspname::text, c.relname::text, a.attname::text,
                format_type(a.atttypid, a.atttypmod), NOT a.attnotnull,
                pg_get_expr(d.adbin, d.adrelid), a.attnum::bigint, a.attgenerated::text
         FROM pg_attribute a
         JOIN pg_class c ON c.oid = a.attrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace
         LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
         WHERE a.attnum > 0 AND NOT a.attisdropped
           AND c.relkind IN ('r', 'p', 'v', 'm') AND NOT c.relispartition AND {USER_SCHEMAS}
         ORDER BY 1, 2, a.attnum"
    );
    for row in client.query(&columns_sql, &[]).await? {
        if let Some(i) = position(row.get(0), row.get(1)) {
            tables[i].columns.push(Column {
                name: row.get(2),
                data_type: row.get(3),
                nullable: row.get(4),
                default: column_default(row.get(5), row.get(7)),
                ordinal: row.get(6),
                properties: Default::default(),
            });
        }
    }

    // conparentid = 0 drops the copies of a constraint that PostgreSQL makes
    // on each partition. A foreign key declared on a partition, or pointing
    // at one, is shown on the partition's root table, since partitions are
    // not in the catalog. Primary keys come only from tables in the catalog.
    let constraints_sql = format!(
        "SELECT n.nspname::text, c.relname::text, con.conname::text, con.contype::text,
                ARRAY(SELECT a.attname::text FROM unnest(con.conkey) WITH ORDINALITY k(num, ord)
                      JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.num
                      ORDER BY k.ord),
                fn.nspname::text, fc.relname::text,
                ARRAY(SELECT a.attname::text FROM unnest(con.confkey) WITH ORDINALITY k(num, ord)
                      JOIN pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k.num
                      ORDER BY k.ord)
         FROM pg_constraint con
         JOIN pg_class c0 ON c0.oid = con.conrelid
         JOIN pg_class c ON c.oid = COALESCE(pg_partition_root(c0.oid), c0.oid)
         JOIN pg_namespace n ON n.oid = c.relnamespace
         LEFT JOIN pg_class fc ON fc.oid = COALESCE(pg_partition_root(con.confrelid), con.confrelid)
         LEFT JOIN pg_namespace fn ON fn.oid = fc.relnamespace
         WHERE con.conparentid = 0 AND {USER_SCHEMAS}
           AND (con.contype = 'f' OR (con.contype = 'p' AND NOT c0.relispartition))
         ORDER BY 1, 2, 3"
    );
    let mut foreign_keys = Vec::new();
    for row in client.query(&constraints_sql, &[]).await? {
        let schema: String = row.get(0);
        let table: String = row.get(1);
        let contype: String = row.get(3);
        let columns: Vec<String> = row.get(4);
        if contype == "p" {
            if let Some(i) = position(schema, table) {
                tables[i].primary_key = columns;
            }
        } else {
            let to_schema: Option<String> = row.get(5);
            let to_table: Option<String> = row.get(6);
            if let (Some(to_schema), Some(to_table)) = (to_schema, to_table) {
                foreign_keys.push(ForeignKey {
                    name: row.get(2),
                    from_schema: schema,
                    from_table: table,
                    from_columns: columns,
                    to_schema,
                    to_table,
                    to_columns: row.get(7),
                });
            }
        }
    }

    Ok(Snapshot {
        tables,
        foreign_keys,
    })
}

#[cfg(test)]
mod tests {
    //! The live tests run only when SCHEMACARD_TEST_PG_DSN names a database
    //! the test may create a schema in (CI uses a service container).

    use super::*;

    #[test]
    fn invalid_dsn_error_does_not_echo_input() {
        let err = PostgresDriver
            .normalize_dsn("host=db password='s3cret")
            .unwrap_err();
        assert!(!err.to_string().contains("s3cret"));
        assert!(PostgresDriver.normalize_dsn("  ").is_err());
    }

    /// What the fake server answers to a TLS request.
    #[derive(Clone, Copy)]
    enum FakeTls {
        /// 'S', then garbage: every handshake fails.
        Broken,
        /// 'N': the server has no TLS.
        Absent,
    }

    /// What the fake server saw.
    struct Seen {
        connections: usize,
        plaintext_startups: usize,
    }

    /// Connects to a fake server that never completes a connection and
    /// returns the error and what the server saw.
    async fn connect_to_fake(tls: FakeTls, options: &str) -> (String, Seen) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        const SSL_REQUEST: [u8; 4] = [0x04, 0xd2, 0x16, 0x2f];
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            let mut seen = Seen {
                connections: 0,
                plaintext_startups: 0,
            };
            loop {
                let mut socket = tokio::select! {
                    accepted = listener.accept() => accepted.unwrap().0,
                    _ = &mut stopped => break,
                };
                seen.connections += 1;
                let mut message = [0u8; 8];
                if socket.read_exact(&mut message).await.is_err() || message[4..] != SSL_REQUEST {
                    seen.plaintext_startups += 1;
                    continue;
                }
                match tls {
                    FakeTls::Broken => {
                        let _ = socket.write_all(b"S").await;
                        let _ = socket.write_all(&[0xff; 64]).await;
                    }
                    FakeTls::Absent => {
                        let _ = socket.write_all(b"N").await;
                        // The startup that follows on the same socket.
                        if socket.read_exact(&mut message).await.is_ok() {
                            seen.plaintext_startups += 1;
                        }
                    }
                }
            }
            seen
        });
        let host = if options.contains("host") {
            ""
        } else {
            "host=127.0.0.1"
        };
        let dsn = format!("{host} port={port} user=u password=pw dbname=d {options}");
        let message = format!("{:#}", connect(&dsn).await.err().unwrap());
        stop.send(()).unwrap();
        (message, server.await.unwrap())
    }

    #[tokio::test]
    async fn a_failed_handshake_is_never_retried_in_plaintext() {
        for options in ["", "sslmode=prefer", "sslmode=require"] {
            let (message, seen) = connect_to_fake(FakeTls::Broken, options).await;
            assert_eq!(seen.connections, 1, "{options}: {message}");
            assert_eq!(seen.plaintext_startups, 0, "{options}: {message}");
            assert!(message.contains("TLS handshake"), "{options}: {message}");
            assert!(!message.contains("pw"), "{message}");
            // Only prefer, which would fall back in libpq, says how to
            // choose plaintext on purpose.
            let hint = message.contains("set sslmode=disable");
            assert_eq!(hint, options != "sslmode=require", "{options}: {message}");
        }
        // A host rustls cannot use as a server name is a client mistake: the
        // TLS error stands, without the hint about the server's TLS.
        let (message, seen) = connect_to_fake(FakeTls::Broken, "host='' hostaddr=127.0.0.1").await;
        assert_eq!(seen.connections, 1, "{message}");
        assert!(message.contains("TLS handshake"), "{message}");
        assert!(!message.contains("sslmode=disable"), "{message}");
    }

    #[tokio::test]
    async fn prefer_is_plaintext_only_when_the_server_has_no_tls() {
        let (message, seen) = connect_to_fake(FakeTls::Absent, "").await;
        assert_eq!(seen.connections, 1, "{message}");
        assert_eq!(seen.plaintext_startups, 1, "{message}");
        assert!(!message.contains("sslmode=disable"), "{message}");
        // require refuses a server without TLS.
        let (message, seen) = connect_to_fake(FakeTls::Absent, "sslmode=require").await;
        assert_eq!(seen.connections, 1, "{message}");
        assert_eq!(seen.plaintext_startups, 0, "{message}");
        assert!(message.contains("server does not support TLS"), "{message}");
        assert!(!message.contains("sslmode=disable"), "{message}");
    }

    #[test]
    fn tls_settings_tokio_postgres_cannot_honour_are_refused_at_source_add() {
        let refused = |dsn: &str| PostgresDriver.normalize_dsn(dsn).unwrap_err().to_string();
        for dsn in [
            "host=db sslnegotiation=direct",
            "host=db sslmode=prefer sslnegotiation=direct",
        ] {
            assert!(refused(dsn).contains("needs sslmode=require"), "{dsn}");
        }
        for dsn in [
            "hostaddr=10.0.0.5 sslmode=require",
            "host=/var/run/postgresql hostaddr=10.0.0.5 sslmode=require",
            "host='' hostaddr=10.0.0.5 sslmode=require",
            "host=/var/run/postgresql sslmode=require",
            "host=10.0.0 sslmode=require",
            "postgres://u@/shop?hostaddr=10.0.0.5&sslmode=require",
            "postgres:///shop?host=&hostaddr=10.0.0.5&sslmode=require",
        ] {
            assert!(refused(dsn).contains("valid server name"), "{dsn}");
        }
        for dsn in [
            "host=db sslmode=require sslnegotiation=direct",
            "host=db sslmode=disable sslnegotiation=direct",
            "host=db.internal hostaddr=10.0.0.5 sslmode=require",
            "host=db,db2 hostaddr=10.0.0.5,10.0.0.6 sslmode=require",
            "host=10.0.0.5 sslmode=require",
            // One usable target is enough: tokio-postgres moves on to it.
            "host=db,10.0.0 sslmode=require",
            "host=db,/var/run/postgresql hostaddr=10.0.0.5,10.0.0.6 sslmode=require",
            // prefer keeps working with a server without TLS, as in v0.1.
            "hostaddr=10.0.0.5",
            "hostaddr=10.0.0.5 sslmode=disable",
        ] {
            assert!(PostgresDriver.normalize_dsn(dsn).is_ok(), "{dsn}");
        }
    }

    #[test]
    fn estimates_are_unknown_until_analyzed() {
        let (pg13, pg17) = (130000, 170000);
        assert_eq!(row_estimate(TableKind::Table, -1, 0, pg17), None);
        assert_eq!(row_estimate(TableKind::Table, 0, 0, pg17), Some(0));
        assert_eq!(row_estimate(TableKind::Table, 0, 0, pg13), None);
        assert_eq!(row_estimate(TableKind::Table, 0, 3, pg13), Some(0));
        assert_eq!(row_estimate(TableKind::Table, 42, 1, pg17), Some(42));
        assert_eq!(row_estimate(TableKind::View, 42, 1, pg17), None);
    }

    #[test]
    fn generated_columns_are_not_shown_as_defaults() {
        assert_eq!(column_default(None, ""), None);
        assert_eq!(column_default(Some("0".into()), "").as_deref(), Some("0"));
        assert_eq!(
            column_default(Some("a + b".into()), "s").as_deref(),
            Some("GENERATED ALWAYS AS (a + b) STORED")
        );
        assert_eq!(
            column_default(Some("a + b".into()), "v").as_deref(),
            Some("GENERATED ALWAYS AS (a + b) VIRTUAL")
        );
        assert!(
            column_default(Some("x".into()), "z")
                .unwrap()
                .starts_with("GENERATED")
        );
    }

    fn dsn() -> Option<String> {
        std::env::var("SCHEMACARD_TEST_PG_DSN")
            .ok()
            .filter(|d| !d.is_empty())
    }

    async fn admin(dsn: &str) -> Client {
        let (client, conn) = tokio_postgres::connect(dsn, NoTls).await.unwrap();
        tokio::spawn(conn);
        client
    }

    /// A schema name no other test run uses at the same time.
    fn unique_schema(prefix: &str) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        format!("{prefix}_{}_{nanos}", std::process::id())
    }

    #[tokio::test]
    async fn introspects_a_shop_schema_read_only() {
        let Some(dsn) = dsn() else {
            eprintln!("skipped: SCHEMACARD_TEST_PG_DSN is not set");
            return;
        };
        let s = unique_schema("sc_shop");
        let setup = admin(&dsn).await;
        let version: i32 = setup
            .query_one("SELECT current_setting('server_version_num')::int", &[])
            .await
            .unwrap()
            .get(0);
        setup
            .batch_execute(&format!(
                "CREATE SCHEMA {s};
                 CREATE TABLE {s}.customers (id bigint PRIMARY KEY, email text NOT NULL);
                 INSERT INTO {s}.customers SELECT g, 'c' || g || '@example.com'
                     FROM generate_series(1, 50) g;
                 CREATE TABLE {s}.orders (
                     id bigint PRIMARY KEY,
                     customer_id bigint NOT NULL REFERENCES {s}.customers(id),
                     total numeric(12,2) NOT NULL DEFAULT 0,
                     total_cents bigint GENERATED ALWAYS AS ((total * 100)::bigint) STORED
                 );
                 CREATE TABLE {s}.order_lines (
                     order_id bigint REFERENCES {s}.orders(id),
                     line_no int,
                     PRIMARY KEY (order_id, line_no)
                 );
                 CREATE TABLE {s}.events (id bigint, at date, PRIMARY KEY (id, at))
                     PARTITION BY RANGE (at);
                 CREATE TABLE {s}.events_2026 PARTITION OF {s}.events
                     FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
                 INSERT INTO {s}.events SELECT g, '2026-03-01' FROM generate_series(1, 30) g;
                 CREATE TABLE {s}.event_notes (id bigint, at date, note text,
                     FOREIGN KEY (id, at) REFERENCES {s}.events_2026 (id, at));
                 CREATE VIEW {s}.big_orders AS SELECT * FROM {s}.orders WHERE total > 100;
                 CREATE TABLE {s}.visits (id bigint, at date) PARTITION BY RANGE (at);
                 CREATE TABLE {s}.visits_2026 PARTITION OF {s}.visits
                     FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
                 CREATE TABLE {s}.visits_2027 PARTITION OF {s}.visits
                     FOR VALUES FROM ('2027-01-01') TO ('2028-01-01')
                     WITH (autovacuum_enabled = false);
                 INSERT INTO {s}.visits SELECT g, '2026-05-01' FROM generate_series(1, 20) g;
                 INSERT INTO {s}.visits SELECT g, '2027-05-01' FROM generate_series(1, 900) g;
                 CREATE TABLE {s}.empty_log (id bigint, at date) PARTITION BY RANGE (at);
                 ANALYZE {s}.customers;
                 ANALYZE {s}.events_2026;
                 ANALYZE {s}.visits_2026;"
            ))
            .await
            .unwrap();

        let snapshot = PostgresDriver.introspect(&dsn).await;
        setup
            .batch_execute(&format!("DROP SCHEMA {s} CASCADE"))
            .await
            .unwrap();
        let snapshot = snapshot.unwrap();

        let ours: Vec<_> = snapshot.tables.iter().filter(|t| t.schema == s).collect();
        let names: Vec<_> = ours.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "big_orders",
                "customers",
                "empty_log",
                "event_notes",
                "events",
                "order_lines",
                "orders",
                "visits"
            ]
        );
        let named = |name: &str| *ours.iter().find(|t| t.name == name).unwrap();
        assert_eq!(named("big_orders").kind, TableKind::View);
        assert_eq!(named("big_orders").row_estimate, None);
        assert_eq!(named("customers").row_estimate, Some(50));
        assert_eq!(named("events").primary_key, ["id", "at"]);
        assert_eq!(
            named("events").row_estimate,
            Some(30),
            "sum of the analyzed partitions"
        );
        assert_eq!(
            named("visits").row_estimate,
            None,
            "one partition never analyzed: unknown, not a partial sum"
        );
        if version >= 140000 {
            assert_eq!(named("empty_log").row_estimate, Some(0), "no partitions");
        }
        assert_eq!(named("order_lines").primary_key, ["order_id", "line_no"]);

        let orders = named("orders");
        assert_eq!(orders.primary_key, ["id"]);
        assert_eq!(orders.row_estimate, None);
        let total = orders.columns.iter().find(|c| c.name == "total").unwrap();
        assert_eq!(total.data_type, "numeric(12,2)");
        assert!(!total.nullable);
        assert_eq!(total.default.as_deref(), Some("0"));
        let cents = orders.columns.iter().find(|c| c.name == "total_cents");
        let generated = cents.unwrap().default.as_deref().unwrap();
        assert!(generated.starts_with("GENERATED ALWAYS AS"), "{generated}");

        let ours_fks: Vec<_> = snapshot
            .foreign_keys
            .iter()
            .filter(|fk| fk.from_schema == s)
            .collect();
        assert_eq!(ours_fks.len(), 3);
        let fk = ours_fks
            .iter()
            .find(|fk| fk.from_table == "orders")
            .unwrap();
        assert_eq!(
            (fk.to_table.as_str(), fk.to_columns.as_slice()),
            ("customers", &["id".to_string()][..])
        );
        let to_partition = ours_fks
            .iter()
            .find(|fk| fk.from_table == "event_notes")
            .unwrap();
        assert_eq!(
            to_partition.to_table, "events",
            "a partition shows as its root"
        );
    }

    /// A sync must hold no lock on the source's tables: a lock held until the
    /// read ends blocks the owner's DDL, and two syncs and a DROP can
    /// deadlock. `orders` is left unlocked (a lock on a view also locks the
    /// tables it reads, so the view reads `customers`): pg_get_expr takes a share lock
    /// on a table with a default or generated column and releases it at
    /// once, so the read waits while DDL holds that table but holds nothing.
    #[tokio::test]
    async fn reading_the_catalog_waits_on_no_table_lock() {
        let Some(dsn) = dsn() else {
            eprintln!("skipped: SCHEMACARD_TEST_PG_DSN is not set");
            return;
        };
        let s = unique_schema("sc_lock");
        let setup = admin(&dsn).await;
        setup
            .batch_execute(&format!(
                "CREATE SCHEMA {s};
                 CREATE TABLE {s}.customers (id bigint PRIMARY KEY);
                 CREATE TABLE {s}.orders (
                     id bigint PRIMARY KEY,
                     customer_id bigint REFERENCES {s}.customers(id),
                     total numeric(12,2) NOT NULL DEFAULT 0,
                     total_cents bigint GENERATED ALWAYS AS ((total * 100)::bigint) STORED
                 );
                 CREATE VIEW {s}.recent_customers AS SELECT * FROM {s}.customers WHERE id > 100;
                 CREATE TABLE {s}.payments (id bigint, at date, region text)
                     PARTITION BY RANGE (at);
                 CREATE TABLE {s}.payments_2026 PARTITION OF {s}.payments
                     FOR VALUES FROM ('2026-01-01') TO ('2027-01-01')
                     PARTITION BY LIST (region);
                 CREATE TABLE {s}.payments_2026_eu PARTITION OF {s}.payments_2026
                     FOR VALUES IN ('eu');"
            ))
            .await
            .unwrap();
        let holder = admin(&dsn).await;
        holder
            .batch_execute(&format!(
                "BEGIN; LOCK TABLE {s}.customers, {s}.recent_customers,
                     {s}.payments, {s}.payments_2026, {s}.payments_2026_eu
                     IN ACCESS EXCLUSIVE MODE"
            ))
            .await
            .unwrap();

        let read =
            tokio::time::timeout(Duration::from_secs(10), PostgresDriver.introspect(&dsn)).await;
        holder.batch_execute("ROLLBACK").await.unwrap();
        setup
            .batch_execute(&format!("DROP SCHEMA {s} CASCADE"))
            .await
            .unwrap();

        let snapshot = read
            .expect("the catalog read waited on a lock held on a table")
            .unwrap();
        let ours: Vec<_> = snapshot.tables.iter().filter(|t| t.schema == s).collect();
        let names: Vec<_> = ours.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            ["customers", "orders", "payments", "recent_customers"]
        );
        let orders = ours.iter().find(|t| t.name == "orders").unwrap();
        let total = orders.columns.iter().find(|c| c.name == "total").unwrap();
        assert_eq!(total.default.as_deref(), Some("0"));
        assert!(snapshot.foreign_keys.iter().any(|fk| fk.from_schema == s));
        let payments = snapshot
            .tables
            .iter()
            .find(|t| t.schema == s && t.name == "payments")
            .expect("the partitioned table is catalogued");
        assert_eq!(
            payments.row_estimate, None,
            "its partition was never analyzed"
        );
    }

    /// A partition whose `DETACH ... CONCURRENTLY` was interrupted stays in
    /// pg_inherits as pending; it no longer counts toward its root.
    #[tokio::test]
    async fn a_partition_being_detached_is_not_summed() {
        let Some(dsn) = dsn() else {
            eprintln!("skipped: SCHEMACARD_TEST_PG_DSN is not set");
            return;
        };
        let s = unique_schema("sc_detach");
        let setup = admin(&dsn).await;
        let version: i32 = setup
            .query_one("SELECT current_setting('server_version_num')::int", &[])
            .await
            .unwrap()
            .get(0);
        if version < 140000 {
            eprintln!("skipped: DETACH CONCURRENTLY needs PostgreSQL 14");
            return;
        }
        setup
            .batch_execute(&format!(
                "CREATE SCHEMA {s};
                 CREATE TABLE {s}.visits (id bigint, at date) PARTITION BY RANGE (at);
                 CREATE TABLE {s}.visits_2026 PARTITION OF {s}.visits
                     FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
                 CREATE TABLE {s}.visits_2027 PARTITION OF {s}.visits
                     FOR VALUES FROM ('2027-01-01') TO ('2028-01-01')
                     WITH (autovacuum_enabled = false);
                 INSERT INTO {s}.visits SELECT g, '2026-05-01' FROM generate_series(1, 20) g;
                 ANALYZE {s}.visits_2026;"
            ))
            .await
            .unwrap();

        // An older transaction on the root makes the detach wait in its
        // second phase, after the pending mark is committed; cancelling it
        // there leaves the partition pending.
        let holder = admin(&dsn).await;
        holder
            .batch_execute(&format!(
                "BEGIN; LOCK TABLE {s}.visits IN ACCESS SHARE MODE"
            ))
            .await
            .unwrap();
        let detacher = admin(&dsn).await;
        let pid: i32 = detacher
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0);
        let detach_sql =
            format!("ALTER TABLE {s}.visits DETACH PARTITION {s}.visits_2027 CONCURRENTLY");
        let detach = tokio::spawn(async move { detacher.batch_execute(&detach_sql).await });
        let pending = format!(
            "SELECT count(*) FROM pg_inherits WHERE inhdetachpending
                 AND inhrelid = '{s}.visits_2027'::regclass"
        );
        let mut waited = 0;
        while setup
            .query_one(&pending, &[])
            .await
            .unwrap()
            .get::<_, i64>(0)
            == 0
        {
            waited += 1;
            assert!(waited < 200, "the detach never reached its pending state");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        setup
            .query_one("SELECT pg_cancel_backend($1)", &[&pid])
            .await
            .unwrap();
        assert!(detach.await.unwrap().is_err(), "the detach was cancelled");
        holder.batch_execute("ROLLBACK").await.unwrap();

        let snapshot = PostgresDriver.introspect(&dsn).await;
        setup
            .batch_execute(&format!("DROP SCHEMA {s} CASCADE"))
            .await
            .unwrap();
        let snapshot = snapshot.unwrap();
        let visits = snapshot
            .tables
            .iter()
            .find(|t| t.schema == s && t.name == "visits")
            .unwrap();
        assert_eq!(
            visits.row_estimate,
            Some(20),
            "the never-analyzed partition being detached is not summed"
        );
    }

    #[tokio::test]
    async fn the_read_transaction_refuses_writes_and_leaves_the_session_alone() {
        let Some(dsn) = dsn() else {
            eprintln!("skipped: SCHEMACARD_TEST_PG_DSN is not set");
            return;
        };
        let s = unique_schema("sc_ro");
        let client = connect(&dsn).await.unwrap();
        for statement in [
            format!("CREATE SCHEMA {s}"),
            "CREATE TEMP TABLE nope (id int)".to_string(),
        ] {
            begin_read_only(&client).await.unwrap();
            let err = client.batch_execute(&statement).await.unwrap_err();
            // 25006: read_only_sql_transaction
            assert_eq!(err.code().map(|c| c.code()), Some("25006"), "{statement}");
            client.batch_execute("ROLLBACK").await.unwrap();
        }
        // Nothing outlives the transaction on the server connection, which a
        // transaction-mode pooler would hand to other clients.
        PostgresDriver.introspect(&dsn).await.unwrap();
        let row = client
            .query_one(
                "SELECT current_setting('transaction_read_only'),
                        current_setting('default_transaction_read_only'),
                        current_setting('statement_timeout')",
                &[],
            )
            .await
            .unwrap();
        let settings: (String, String, String) = (row.get(0), row.get(1), row.get(2));
        assert_eq!(settings, ("off".into(), "off".into(), "0".into()));
    }

    #[tokio::test]
    async fn bad_credentials_do_not_leak_the_password() {
        let Some(dsn) = dsn() else {
            eprintln!("skipped: SCHEMACARD_TEST_PG_DSN is not set");
            return;
        };
        let mut config: Config = dsn.parse().unwrap();
        config.user("no_such_user_marker");
        config.password("wrong-password-marker");
        let host = match config.get_hosts().first() {
            Some(tokio_postgres::config::Host::Tcp(h)) => h.clone(),
            _ => "localhost".to_string(),
        };
        let port = config.get_ports().first().copied().unwrap_or(5432);
        let bad = format!(
            "host={host} port={port} user=no_such_user_marker password=wrong-password-marker dbname=postgres"
        );
        let err = PostgresDriver.introspect(&bad).await.unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("cannot connect"), "{text}");
        assert!(!text.contains("wrong-password-marker"), "{text}");
    }
}
