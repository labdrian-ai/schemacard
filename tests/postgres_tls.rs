//! Live TLS tests of the PostgreSQL driver, against the server that
//! `scripts/pg-tls.sh DIR PORT` starts. They run when
//! SCHEMACARD_TEST_PG_TLS_DIR and SCHEMACARD_TEST_PG_TLS_PORT are set, and
//! fail instead of skipping when SCHEMACARD_TEST_PG_TLS_REQUIRED is set
//! (as in CI). Over TCP the server accepts only TLS, so a connection that
//! succeeds was encrypted.

use schemacard::drivers::Driver;
use schemacard::drivers::postgres::PostgresDriver;

struct Server {
    dir: String,
    port: String,
}

fn server() -> Option<Server> {
    let dir = std::env::var("SCHEMACARD_TEST_PG_TLS_DIR").ok();
    let port = std::env::var("SCHEMACARD_TEST_PG_TLS_PORT").ok();
    match (dir, port) {
        (Some(dir), Some(port)) => Some(Server { dir, port }),
        _ if std::env::var_os("SCHEMACARD_TEST_PG_TLS_REQUIRED").is_some() => {
            panic!("SCHEMACARD_TEST_PG_TLS_DIR and SCHEMACARD_TEST_PG_TLS_PORT must be set")
        }
        _ => {
            eprintln!("skipped: SCHEMACARD_TEST_PG_TLS_DIR is not set");
            None
        }
    }
}

impl Server {
    /// A key=value connection string for `host` with `options` appended.
    fn dsn(&self, host: &str, options: &str) -> String {
        format!(
            "host={host} port={} user=postgres password=postgres dbname=postgres {options}",
            self.port
        )
    }

    fn file(&self, name: &str) -> String {
        format!("{}/{name}", self.dir)
    }

    /// Introspects; on failure returns the error text, after checking that
    /// it names neither the password nor a certificate path.
    async fn introspect(&self, dsn: &str) -> Result<(), String> {
        let result = async {
            PostgresDriver.normalize_dsn(dsn)?;
            PostgresDriver.introspect(dsn).await
        }
        .await;
        match result {
            Ok(_) => Ok(()),
            Err(e) => {
                let message = format!("{e:#}");
                assert!(!message.contains("password=postgres"), "{message}");
                assert!(!message.contains(&self.dir), "{message}");
                Err(message)
            }
        }
    }
}

#[tokio::test]
async fn require_and_prefer_encrypt_and_disable_does_not() {
    let Some(server) = server() else { return };
    for mode in ["require", "prefer"] {
        let dsn = server.dsn("localhost", &format!("sslmode={mode}"));
        server.introspect(&dsn).await.unwrap();
    }
    // The server refuses plaintext over TCP, so disable really is plaintext.
    let dsn = server.dsn("localhost", "sslmode=disable");
    let message = server.introspect(&dsn).await.unwrap_err();
    assert!(message.contains("sslmode=disable"), "{message}");
}

#[tokio::test]
async fn verify_full_checks_the_ca_and_the_host_name() {
    let Some(server) = server() else { return };
    let ca = server.file("ca.crt");
    // The default with a root certificate is verify-full.
    for options in [
        format!("sslmode=verify-full sslrootcert={ca}"),
        format!("sslrootcert={ca}"),
    ] {
        server
            .introspect(&server.dsn("localhost", &options))
            .await
            .unwrap();
    }
    // The certificate names only "localhost".
    let wrong_host = server.dsn(
        "127.0.0.1",
        &format!("sslmode=verify-full sslrootcert={ca}"),
    );
    let message = server.introspect(&wrong_host).await.unwrap_err();
    assert!(message.contains("not valid for name"), "{message}");
}

#[tokio::test]
async fn verify_ca_checks_the_ca_but_not_the_host_name() {
    let Some(server) = server() else { return };
    let ca = server.file("ca.crt");
    for mode in ["verify-ca", "require"] {
        let dsn = server.dsn("127.0.0.1", &format!("sslmode={mode} sslrootcert={ca}"));
        server.introspect(&dsn).await.unwrap();
    }
}

#[tokio::test]
async fn an_untrusted_ca_is_refused() {
    let Some(server) = server() else { return };
    let other = server.file("other-ca.crt");
    // require with sslrootcert is verify-ca, as in libpq.
    for mode in ["verify-full", "verify-ca", "require"] {
        let dsn = server.dsn("localhost", &format!("sslmode={mode} sslrootcert={other}"));
        let message = server.introspect(&dsn).await.unwrap_err();
        assert!(message.contains("UnknownIssuer"), "{mode}: {message}");
    }
}

#[tokio::test]
async fn a_client_certificate_authenticates_a_role() {
    let Some(server) = server() else { return };
    let dsn = |options: &str| {
        format!(
            "host=localhost port={} user=certuser dbname=postgres sslrootcert={} {options}",
            server.port,
            server.file("ca.crt")
        )
    };
    let with_cert = dsn(&format!(
        "sslcert={} sslkey={}",
        server.file("client.crt"),
        server.file("client.key")
    ));
    server.introspect(&with_cert).await.unwrap();
    assert!(server.introspect(&dsn("")).await.is_err());
}

#[tokio::test]
async fn a_url_with_percent_encoded_options_connects() {
    let Some(server) = server() else { return };
    let ca = server.file("ca.crt").replace('/', "%2F");
    let url = format!(
        "postgresql://postgres:postgres@localhost:{}/postgres?sslmode=verify%2Dfull&sslrootcert={ca}",
        server.port
    );
    server.introspect(&url).await.unwrap();
}
