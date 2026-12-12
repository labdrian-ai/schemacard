//! Parsing, refusals and the TLS fallback rules, against a fake server;
//! then the live tests against MySQL and MariaDB, at the end of this file.

use super::*;

fn target(dsn: &str) -> Target {
    parse(dsn).unwrap()
}

fn refused(dsn: &str) -> String {
    format!("{:#}", MysqlDriver.normalize_dsn(dsn).unwrap_err())
}

#[test]
fn a_plain_url_defaults_to_preferred_and_every_schema() {
    let t = target("mysql://reader:pw@db.internal/");
    assert_eq!(t.host, "db.internal");
    assert_eq!(t.port, 3306);
    assert_eq!(t.user, "reader");
    assert_eq!(t.password.as_deref(), Some("pw"));
    assert_eq!(t.database, None);
    assert_eq!(t.tls.mode, Mode::Preferred);
    assert_eq!(target("mariadb://reader@10.0.0.5:3307").port, 3307);
    assert_eq!(target("mariadb://reader@10.0.0.5:3307").password, None);
}

#[test]
fn values_are_percent_decoded_and_plus_stays_plus() {
    let t = target("mysql://re%40der:p%2Fw+x%26y@[::1]:3306/acme%20shop?ssl_mode=REQUIRED");
    assert_eq!(t.user, "re@der");
    assert_eq!(t.password.as_deref(), Some("p/w+x&y"));
    assert_eq!(t.host, "::1");
    assert_eq!(t.database.as_deref(), Some("acme shop"));
    assert_eq!(t.tls.mode, Mode::Required);
}

#[test]
fn a_ca_makes_verify_identity_the_default() {
    let t = target("mysql://u@db/?ssl-ca=system");
    assert_eq!(t.tls.mode, Mode::VerifyIdentity);
    assert_eq!(t.tls.ca, Some(Ca::System));
    let t = target("mysql://u@db/?ssl-mode=verify_ca&ssl-ca=%2Fetc%2Fca.pem");
    assert_eq!(t.tls.mode, Mode::VerifyCa);
    assert_eq!(t.tls.ca, Some(Ca::File("/etc/ca.pem".into())));
    let t = target("mysql://u@db/?ssl-mode=disabled");
    assert_eq!(t.tls.mode, Mode::Disabled);
}

#[test]
fn mistakes_are_refused_without_echoing_the_url() {
    let cases = [
        ("postgres://u:SECRET@db/", "invalid mysql connection string"),
        ("mysql://:SECRET@db/", "needs a user name"),
        ("mysql://u:SECRET@/shop", "invalid mysql connection string"),
        ("mysql://u:SECRET@db/a/b", "invalid mysql connection string"),
        ("mysql://u:SECRET@db/#x", "invalid mysql connection string"),
        (
            "mysql://u:SECRET@db:99999/",
            "invalid mysql connection string",
        ),
        ("mysql://u:SECRET@db/?socket=/tmp/x", "unknown parameter"),
        ("mysql://u:SECRET@db/?require_ssl=true", "unknown parameter"),
        (
            "mysql://u:SECRET@db/?ssl-mode",
            "invalid mysql connection string",
        ),
        ("mysql://u:SECRET@db/?ssl-mode=strict", "invalid ssl-mode"),
        (
            "mysql://u:SECRET@db/?ssl-mode=required&ssl_mode=disabled",
            "given twice",
        ),
        ("mysql://u:SECRET@db/?ssl-mode=", "ssl-mode is empty"),
        ("mysql://u:SECRET@db/?ssl-mode=verify-ca", "needs ssl-ca"),
        (
            "mysql://u:SECRET@db/?ssl-mode=verify-identity",
            "needs ssl-ca",
        ),
        (
            "mysql://u:SECRET@db/?ssl-mode=required&ssl-ca=system",
            "ssl-ca would be ignored",
        ),
        (
            "mysql://u:SECRET@db/?ssl-mode=preferred&ssl-ca=system",
            "ssl-ca would be ignored",
        ),
        (
            "mysql://u:SECRET@db/?ssl-mode=verify-ca&ssl-ca=system",
            "allows only ssl-mode=verify-identity",
        ),
        (
            "mysql://u:SECRET@db/?ssl-mode=disabled&ssl-cert=%2Fc&ssl-key=%2Fk",
            "uses no TLS",
        ),
        ("mysql://u:SECRET@db/?ssl-cert=%2Fc", "together"),
        (
            "mysql://u:SECRET@db/?ssl-ca=ca.pem",
            "must be an absolute path",
        ),
        (
            "mysql://u:SECRET@db/?ssl-mode=%ff",
            "invalid mysql connection string",
        ),
    ];
    for (dsn, expected) in cases {
        let message = refused(dsn);
        assert!(message.contains(expected), "{dsn}: {message}");
        assert!(!message.contains("SECRET"), "{dsn}: {message}");
    }
}

#[test]
fn certificate_files_are_read_at_source_add() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing-ca.pem");
    let dsn = format!(
        "mysql://u:pw@db/?ssl-mode=verify-ca&ssl-ca={}",
        missing.display()
    );
    let message = refused(&dsn);
    assert!(message.contains("cannot read ssl-ca"), "{message}");
    assert!(!message.contains("missing-ca"), "{message}");

    let not_pem = dir.path().join("ca.pem");
    std::fs::write(&not_pem, "not a certificate").unwrap();
    let dsn = format!("mysql://u:pw@db/?ssl-ca={}", not_pem.display());
    assert!(refused(&dsn).contains("cannot read ssl-ca"));

    let ca = rcgen::generate_simple_self_signed(vec!["db".into()]).unwrap();
    let ca_file = dir.path().join("good-ca.pem");
    std::fs::write(&ca_file, ca.cert.pem()).unwrap();
    let dsn = format!("mysql://u:pw@db/?ssl-ca={}", ca_file.display());
    MysqlDriver.normalize_dsn(&dsn).unwrap();

    // A client key that others can read is refused, as for PostgreSQL.
    let key_file = dir.path().join("client.key");
    std::fs::write(&key_file, ca.signing_key.serialize_pem()).unwrap();
    let with_key = format!(
        "{dsn}&ssl-cert={}&ssl-key={}",
        ca_file.display(),
        key_file.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(refused(&with_key).contains("ssl-key can be read by other users"));
        std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    MysqlDriver.normalize_dsn(&with_key).unwrap();

    // A key that does not belong to the certificate is refused at source add.
    let other = rcgen::generate_simple_self_signed(vec!["other".into()]).unwrap();
    let other_key = dir.path().join("other.key");
    std::fs::write(&other_key, other.signing_key.serialize_pem()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&other_key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mismatched = format!(
        "{dsn}&ssl-cert={}&ssl-key={}",
        ca_file.display(),
        other_key.display()
    );
    let message = refused(&mismatched);
    assert!(
        message.contains("do not form a usable client certificate"),
        "{message}"
    );
}

#[test]
fn tls_needs_a_server_name() {
    assert!(refused("mysql://u@db..x/?ssl-mode=required").contains("valid server name"));
    target("mysql://u@db..x/?ssl-mode=disabled");
}

#[test]
fn defaults_read_the_same_on_mysql_and_mariadb() {
    let d = |default: Option<&str>, extra: &str, generation: Option<&str>, mariadb| {
        column_default(
            default.map(String::from),
            extra,
            generation.map(String::from),
            mariadb,
        )
    };
    assert_eq!(d(None, "", None, false), None);
    assert_eq!(d(Some("NULL"), "", None, true), None);
    assert_eq!(d(Some("NULL"), "", None, false).as_deref(), Some("NULL"));
    assert_eq!(d(Some("'new'"), "", None, true).as_deref(), Some("new"));
    assert_eq!(d(Some("'it''s'"), "", None, true).as_deref(), Some("it's"));
    assert_eq!(d(Some("new"), "", None, false).as_deref(), Some("new"));
    assert_eq!(
        d(Some("current_timestamp()"), "", None, true).as_deref(),
        Some("current_timestamp()")
    );
    assert_eq!(
        d(None, "auto_increment", None, false).as_deref(),
        Some("AUTO_INCREMENT")
    );
    assert_eq!(
        d(None, "STORED GENERATED", Some("`a` * 100"), false).as_deref(),
        Some("GENERATED ALWAYS AS (`a` * 100) STORED")
    );
    assert_eq!(
        d(None, "VIRTUAL GENERATED", Some("`a` + 1"), true).as_deref(),
        Some("GENERATED ALWAYS AS (`a` + 1) VIRTUAL")
    );
    // An empty expression is not a generated column (MySQL fills the
    // column with '' for ordinary ones).
    assert_eq!(d(Some("0"), "", Some(""), false).as_deref(), Some("0"));
}

#[tokio::test]
async fn a_command_past_its_limit_is_a_timeout_that_skips_the_rollback() {
    let pending = std::future::pending::<Result<(), mysql_async::Error>>();
    let err = timed_within(Duration::from_millis(10), pending)
        .await
        .unwrap_err();
    assert!(err.is::<TimedOut>(), "{err:#}");
    assert!(format!("{err}").contains("within 60s"), "{err}");
    let failed = std::future::ready(Err::<(), _>(mysql_async::Error::Driver(
        DriverError::ConnectionClosed,
    )));
    let err = timed_within(Duration::from_secs(1), failed)
        .await
        .unwrap_err();
    assert!(!err.is::<TimedOut>(), "{err:#}");
}

/// What the fake server answers.
#[derive(Clone, Copy)]
enum FakeTls {
    /// Offers TLS, then answers the TLS hello with garbage.
    Broken,
    /// Does not offer TLS.
    Absent,
}

/// What the fake server saw.
#[derive(Debug)]
struct Seen {
    connections: usize,
    /// Logins sent without TLS.
    plaintext_logins: usize,
}

/// A protocol 10 greeting, with or without the CLIENT_SSL capability.
fn greeting(tls: bool) -> Vec<u8> {
    const LONG_PASSWORD: u32 = 0x1;
    const CONNECT_WITH_DB: u32 = 0x8;
    const PROTOCOL_41: u32 = 0x200;
    const SSL: u32 = 0x800;
    const TRANSACTIONS: u32 = 0x2000;
    const SECURE_CONNECTION: u32 = 0x8000;
    const PLUGIN_AUTH: u32 = 0x80000;
    let mut caps = LONG_PASSWORD
        | CONNECT_WITH_DB
        | PROTOCOL_41
        | TRANSACTIONS
        | SECURE_CONNECTION
        | PLUGIN_AUTH;
    if tls {
        caps |= SSL;
    }
    let mut payload = vec![10];
    payload.extend_from_slice(b"8.4.0-fake\0");
    payload.extend_from_slice(&7u32.to_le_bytes());
    payload.extend_from_slice(b"abcdefgh\0");
    payload.extend_from_slice(&(caps as u16).to_le_bytes());
    payload.push(0xff);
    payload.extend_from_slice(&2u16.to_le_bytes());
    payload.extend_from_slice(&((caps >> 16) as u16).to_le_bytes());
    payload.push(21);
    payload.extend_from_slice(&[0; 10]);
    payload.extend_from_slice(b"ijklmnopqrst\0");
    payload.extend_from_slice(b"mysql_native_password\0");
    let mut packet = (payload.len() as u32).to_le_bytes()[..3].to_vec();
    packet.push(0);
    packet.extend_from_slice(&payload);
    packet
}

/// Connects to a fake server that never lets a login finish, and returns
/// the error and what the server saw.
async fn connect_to_fake(tls: FakeTls, options: &str) -> (String, Seen) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let mut seen = Seen {
            connections: 0,
            plaintext_logins: 0,
        };
        loop {
            let mut socket = tokio::select! {
                accepted = listener.accept() => accepted.unwrap().0,
                _ = &mut stopped => break,
            };
            seen.connections += 1;
            if socket
                .write_all(&greeting(matches!(tls, FakeTls::Broken)))
                .await
                .is_err()
            {
                continue;
            }
            let mut header = [0u8; 4];
            if socket.read_exact(&mut header).await.is_err() {
                continue;
            }
            let length = u32::from_le_bytes([header[0], header[1], header[2], 0]) as usize;
            let mut payload = vec![0u8; length];
            if socket.read_exact(&mut payload).await.is_err() {
                continue;
            }
            // An SSL request is the 32-byte start of a login, nothing more.
            if length == 32 {
                let _ = socket.write_all(&[0xff; 64]).await;
            } else {
                seen.plaintext_logins += 1;
            }
        }
        seen
    });
    let dsn = format!("mysql://u:pw-marker@127.0.0.1:{port}/{options}");
    let target = parse(&dsn).unwrap();
    let message = format!("{:#}", connect(&target).await.err().unwrap());
    stop.send(()).unwrap();
    (message, server.await.unwrap())
}

#[tokio::test]
async fn a_failed_handshake_is_never_retried_in_plaintext() {
    for options in ["", "?ssl-mode=preferred", "?ssl-mode=required"] {
        let (message, seen) = connect_to_fake(FakeTls::Broken, options).await;
        assert_eq!(seen.connections, 1, "{options}: {message}");
        assert_eq!(seen.plaintext_logins, 0, "{options}: {message}");
        assert!(!message.contains("pw-marker"), "{message}");
        // Only preferred, which may use plaintext, says how to choose it.
        let hint = message.contains("set ssl-mode=disabled");
        assert_eq!(
            hint,
            options != "?ssl-mode=required",
            "{options}: {message}"
        );
    }
}

#[tokio::test]
async fn preferred_is_plaintext_only_when_the_server_has_no_tls() {
    let (message, seen) = connect_to_fake(FakeTls::Absent, "").await;
    assert_eq!(seen.plaintext_logins, 1, "{message}: {seen:?}");
    assert!(!message.contains("set ssl-mode=disabled"), "{message}");
    // required refuses a server without TLS, before any login.
    let (message, seen) = connect_to_fake(FakeTls::Absent, "?ssl-mode=required").await;
    assert_eq!(seen.connections, 1, "{message}");
    assert_eq!(seen.plaintext_logins, 0, "{message}");
    assert!(
        message.contains("server does not have this capability"),
        "{message}"
    );
}

// The live tests run against a real server only when
// SCHEMACARD_TEST_MYSQL_DSN names one, as a user that may create databases
// and users (CI uses root on throwaway MySQL and MariaDB containers). With
// SCHEMACARD_TEST_MYSQL_REQUIRED set, a missing DSN fails instead of skipping.
// SCHEMACARD_TEST_MYSQL_CA, the server's CA certificate, adds the TLS checks.

fn live(var: &str) -> Option<String> {
    let value = std::env::var(var).ok().filter(|v| !v.is_empty());
    if value.is_none() && var == "SCHEMACARD_TEST_MYSQL_DSN" {
        assert!(
            std::env::var_os("SCHEMACARD_TEST_MYSQL_REQUIRED").is_none(),
            "SCHEMACARD_TEST_MYSQL_REQUIRED is set but SCHEMACARD_TEST_MYSQL_DSN is not"
        );
        eprintln!("skipped: SCHEMACARD_TEST_MYSQL_DSN is not set");
    }
    value
}

/// A name no other test run uses at the same time.
fn unique(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    format!("{prefix}_{}_{nanos}", std::process::id())
}

/// A database and a user that may only read it, dropped by `drop_shop`.
struct Shop {
    admin: Conn,
    database: String,
    user: String,
    host: String,
    port: u16,
}

const READER_PASSWORD: &str = "reader-pw-marker";

impl Shop {
    async fn new(dsn: &str) -> Shop {
        let admin_target = target(dsn);
        let mut admin = connect(&admin_target).await.unwrap();
        let database = unique("sc_shop");
        let user = unique("sc_r");
        let d = &database;
        admin
            .query_drop(format!(
                "CREATE DATABASE {d};
                 CREATE TABLE {d}.customers (
                     id BIGINT AUTO_INCREMENT PRIMARY KEY,
                     email VARCHAR(200) NOT NULL COMMENT 'Login email',
                     status VARCHAR(20) DEFAULT 'new'
                 ) COMMENT 'People who buy';
                 INSERT INTO {d}.customers (email) VALUES ('a@example.com'), ('b@example.com'),
                     ('c@example.com');
                 ANALYZE TABLE {d}.customers;
                 CREATE TABLE {d}.orders (
                     id BIGINT PRIMARY KEY,
                     customer_id BIGINT NOT NULL,
                     total DECIMAL(12,2) NOT NULL DEFAULT 0,
                     total_cents BIGINT AS (total * 100) STORED,
                     CONSTRAINT orders_customer FOREIGN KEY (customer_id) REFERENCES {d}.customers(id)
                 );
                 CREATE TABLE {d}.order_items (
                     order_id BIGINT NOT NULL,
                     line_no INT NOT NULL,
                     product VARCHAR(100),
                     PRIMARY KEY (order_id, line_no),
                     CONSTRAINT items_order FOREIGN KEY (order_id) REFERENCES {d}.orders(id)
                 );
                 CREATE TABLE {d}.shipments (
                     order_id BIGINT NOT NULL,
                     line_no INT NOT NULL,
                     CONSTRAINT shipment_item FOREIGN KEY (order_id, line_no)
                         REFERENCES {d}.order_items(order_id, line_no)
                 );
                 CREATE VIEW {d}.big_orders AS SELECT * FROM {d}.orders WHERE total > 100;
                 CREATE USER '{user}'@'%' IDENTIFIED BY '{READER_PASSWORD}';
                 GRANT SELECT ON {d}.* TO '{user}'@'%';"
            ))
            .await
            .unwrap();
        Shop {
            admin,
            database,
            user,
            host: admin_target.host,
            port: admin_target.port,
        }
    }

    /// The reader's source URL, for this database or every one it sees.
    fn dsn(&self, password: &str, database: bool, query: &str) -> String {
        let path = if database { self.database.as_str() } else { "" };
        format!(
            "mysql://{}:{password}@{}:{}/{path}{query}",
            self.user, self.host, self.port
        )
    }

    async fn drop_shop(mut self) {
        self.admin
            .query_drop(format!(
                "DROP DATABASE {}; DROP USER '{}'@'%';",
                self.database, self.user
            ))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn introspects_a_shop_database_read_only() {
    let Some(dsn) = live("SCHEMACARD_TEST_MYSQL_DSN") else {
        return;
    };
    let shop = Shop::new(&dsn).await;
    let one = MysqlDriver
        .introspect(&shop.dsn(READER_PASSWORD, true, ""))
        .await;
    let all = MysqlDriver
        .introspect(&shop.dsn(READER_PASSWORD, false, ""))
        .await;
    let database = shop.database.clone();
    shop.drop_shop().await;
    let (one, all) = (one.unwrap(), all.unwrap());

    let names: Vec<_> = one.tables.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "big_orders",
            "customers",
            "order_items",
            "orders",
            "shipments"
        ]
    );
    assert!(one.tables.iter().all(|t| t.schema == database));
    // Without a database: every schema the reader sees, not the server's.
    assert!(all.tables.iter().any(|t| t.schema == database));
    assert!(
        all.tables
            .iter()
            .all(|t| !SYSTEM_SCHEMAS.contains(&t.schema.as_str()))
    );

    let named = |name: &str| one.tables.iter().find(|t| t.name == name).unwrap();
    let view = named("big_orders");
    assert_eq!(view.kind, TableKind::View);
    assert_eq!(view.row_estimate, None);
    assert!(view.properties.get("comment").is_none());

    let customers = named("customers");
    assert_eq!(customers.kind, TableKind::Table);
    assert_eq!(customers.primary_key, ["id"]);
    assert_eq!(customers.row_estimate, Some(3));
    assert_eq!(customers.properties["comment"], "People who buy");
    let column = |table: &Table, name: &str| -> Column {
        table
            .columns
            .iter()
            .find(|c| c.name == name)
            .unwrap()
            .clone()
    };
    let id = column(customers, "id");
    assert!(id.data_type.starts_with("bigint"), "{id:?}"); // MariaDB: bigint(20)
    assert_eq!(id.default.as_deref(), Some("AUTO_INCREMENT"));
    assert!(!id.nullable);
    let email = column(customers, "email");
    assert_eq!(email.data_type, "varchar(200)");
    assert_eq!(email.properties["comment"], "Login email");
    assert_eq!(email.ordinal, 2);
    let status = column(customers, "status");
    assert!(status.nullable);
    assert_eq!(status.default.as_deref(), Some("new"));

    let orders = named("orders");
    let total = column(orders, "total");
    assert_eq!(total.data_type, "decimal(12,2)");
    assert!(
        total.default.as_deref().unwrap().starts_with('0'),
        "{total:?}"
    );
    let cents = column(orders, "total_cents").default.unwrap();
    assert!(cents.starts_with("GENERATED ALWAYS AS ("), "{cents}");
    assert!(cents.ends_with(" STORED"), "{cents}");
    assert_eq!(column(orders, "customer_id").default, None);

    assert_eq!(named("order_items").primary_key, ["order_id", "line_no"]);
    assert!(named("shipments").primary_key.is_empty());

    let mut fks: Vec<_> = one
        .foreign_keys
        .iter()
        .map(|fk| {
            (
                fk.name.as_str(),
                fk.from_table.as_str(),
                fk.from_columns.join(","),
                fk.to_table.as_str(),
                fk.to_columns.join(","),
            )
        })
        .collect();
    fks.sort();
    assert_eq!(
        fks,
        [
            (
                "items_order",
                "order_items",
                "order_id".into(),
                "orders",
                "id".into()
            ),
            (
                "orders_customer",
                "orders",
                "customer_id".into(),
                "customers",
                "id".into()
            ),
            (
                "shipment_item",
                "shipments",
                "order_id,line_no".into(),
                "order_items",
                "order_id,line_no".into()
            ),
        ]
    );
}

#[tokio::test]
async fn the_read_transaction_refuses_writes_and_leaves_the_session_alone() {
    let Some(dsn) = live("SCHEMACARD_TEST_MYSQL_DSN") else {
        return;
    };
    let shop = Shop::new(&dsn).await;
    // The admin may write, so only the transaction stops it.
    let admin = target(&dsn);
    let mut conn = connect(&admin).await.unwrap();
    conn.query_drop("START TRANSACTION READ ONLY")
        .await
        .unwrap();
    let err = conn
        .query_drop(format!(
            "INSERT INTO {}.customers (email) VALUES ('x@example.com')",
            shop.database
        ))
        .await
        .unwrap_err();
    // 1792: ER_CANT_EXECUTE_IN_READ_ONLY_TRANSACTION
    match err {
        mysql_async::Error::Server(e) => assert_eq!(e.code, 1792, "{e}"),
        other => panic!("{other}"),
    }
    conn.query_drop("ROLLBACK").await.unwrap();

    // Nothing outlives the catalog read on the connection.
    introspect(&mut conn, Some(&shop.database)).await.unwrap();
    let read_only: Option<i64> = conn
        .query_first("SELECT @@session.transaction_read_only")
        .await
        .unwrap();
    assert_eq!(read_only, Some(0));
    let count: Option<i64> = conn
        .query_first(format!("SELECT COUNT(*) FROM {}.customers", shop.database))
        .await
        .unwrap();
    assert_eq!(count, Some(3));
    drop(conn);
    shop.drop_shop().await;
}

#[tokio::test]
async fn bad_credentials_do_not_leak_the_password() {
    let Some(dsn) = live("SCHEMACARD_TEST_MYSQL_DSN") else {
        return;
    };
    let shop = Shop::new(&dsn).await;
    let result = MysqlDriver
        .introspect(&shop.dsn("wrong-password-marker", true, ""))
        .await;
    shop.drop_shop().await;
    let text = format!("{:#}", result.unwrap_err());
    assert!(text.contains("cannot connect"), "{text}");
    assert!(!text.contains("wrong-password-marker"), "{text}");
}

/// The TLS modes against MySQL's certificates, made at its first start:
/// signed by its own CA, with no name the host could match.
#[tokio::test]
async fn tls_modes_check_what_they_say() {
    let Some(dsn) = live("SCHEMACARD_TEST_MYSQL_DSN") else {
        return;
    };
    let Some(ca) = live("SCHEMACARD_TEST_MYSQL_CA") else {
        eprintln!("skipped: SCHEMACARD_TEST_MYSQL_CA is not set");
        return;
    };
    let shop = Shop::new(&dsn).await;
    let wrong_ca_dir = tempfile::tempdir().unwrap();
    let wrong_ca = wrong_ca_dir.path().join("wrong-ca.pem");
    let other = rcgen::generate_simple_self_signed(vec!["db.example".into()]).unwrap();
    std::fs::write(&wrong_ca, other.cert.pem()).unwrap();

    let cipher = |query: &str| {
        let target = target(&shop.dsn(READER_PASSWORD, true, query));
        async move {
            let mut conn = connect(&target).await?;
            let row: Option<(String, String)> = conn
                .query_first("SHOW SESSION STATUS LIKE 'Ssl_cipher'")
                .await?;
            Ok::<String, anyhow::Error>(row.map(|(_, cipher)| cipher).unwrap_or_default())
        }
    };
    let results = [
        cipher("").await,
        cipher("?ssl-mode=required").await,
        cipher(&format!("?ssl-mode=verify-ca&ssl-ca={ca}")).await,
        cipher(&format!("?ssl-mode=verify-identity&ssl-ca={ca}")).await,
        cipher(&format!(
            "?ssl-mode=verify-ca&ssl-ca={}",
            wrong_ca.display()
        ))
        .await,
        cipher("?ssl-mode=disabled").await,
    ];
    shop.drop_shop().await;
    let [
        preferred,
        required,
        verify_ca,
        verify_identity,
        wrong,
        disabled,
    ] = results;
    for (mode, result) in [
        ("preferred", preferred),
        ("required", required),
        ("verify-ca", verify_ca),
    ] {
        let cipher = result.unwrap_or_else(|e| panic!("{mode}: {e:#}"));
        assert!(!cipher.is_empty(), "{mode} did not use TLS");
    }
    let message = format!("{:#}", verify_identity.unwrap_err());
    assert!(message.contains("not valid for"), "{message}");
    let message = format!("{:#}", wrong.unwrap_err());
    assert!(message.contains("cannot connect"), "{message}");
    assert!(!message.contains("wrong-ca"), "{message}");
    assert_eq!(disabled.unwrap(), "", "disabled used TLS");
}
