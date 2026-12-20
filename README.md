# schemacard

[![CI](https://github.com/labdrian-ai/schemacard/actions/workflows/ci.yml/badge.svg)](https://github.com/labdrian-ai/schemacard/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/labdrian-ai/schemacard)](https://github.com/labdrian-ai/schemacard/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A self-hosted knowledge service for your databases, served to AI agents over [MCP](https://modelcontextprotocol.io).

schemacard connects **read-only** to the databases (and Parquet or CSV files in S3-compatible storage) you register, records their structure (schemas, tables, views, columns, keys, relationships), and keeps what people and agents know about them: descriptions, a business glossary, notes and sample queries. Agents query that catalog through MCP tools, over stdio or streamable HTTP. They never get credentials and never run SQL through schemacard.

One binary, one SQLite file of its own, MIT licensed.

## Why

Agents that write SQL or answer data questions fail on the same things people do: which table holds what, how two tables join, what "active customer" means here, and which column is a trap. That knowledge usually lives in a few heads. schemacard keeps it next to the schema, lets agents read it, and lets them propose additions that a person approves.

## Install

**Prebuilt binary.** Each [release](https://github.com/labdrian-ai/schemacard/releases/latest) has an archive per platform, holding the binary, LICENSE and this README, and a `SHA256SUMS` file:

| Platform | Archive |
|----------|---------|
| Linux x86_64 (static, musl) | `schemacard-v0.5.0-x86_64-unknown-linux-musl.tar.gz` |
| Linux arm64 (static, musl) | `schemacard-v0.5.0-aarch64-unknown-linux-musl.tar.gz` |
| macOS Apple silicon | `schemacard-v0.5.0-aarch64-apple-darwin.tar.gz` |
| macOS Intel | `schemacard-v0.5.0-x86_64-apple-darwin.tar.gz` |
| Windows x86_64 | `schemacard-v0.5.0-x86_64-pc-windows-msvc.zip` |

```sh
v=v0.5.0 t=x86_64-unknown-linux-musl
curl -fsSLO "https://github.com/labdrian-ai/schemacard/releases/download/$v/schemacard-$v-$t.tar.gz"
curl -fsSLO "https://github.com/labdrian-ai/schemacard/releases/download/$v/SHA256SUMS"
sha256sum --ignore-missing -c SHA256SUMS          # macOS: shasum -a 256 --ignore-missing -c SHA256SUMS
tar -xzf "schemacard-$v-$t.tar.gz"
install "schemacard-$v-$t/schemacard" ~/.local/bin/
```

The binaries are not signed: on macOS, a binary downloaded with a browser needs `xattr -d com.apple.quarantine schemacard` (curl downloads are not quarantined).

**Homebrew** (macOS and Linux):

```sh
brew install labdrian-ai/tap/schemacard
```

**Docker** (`linux/amd64`, `linux/arm64`): the image runs as a non-root user and keeps the store and the key in the `/data` volume.

```sh
docker run --rm -v schemacard:/data ghcr.io/labdrian-ai/schemacard init
docker run --rm -v schemacard:/data -v "$PWD/examples:/examples:ro" \
  ghcr.io/labdrian-ai/schemacard source add shop --driver sqlite --dsn /examples/acme.db
docker run --rm -v schemacard:/data -v "$PWD/examples:/examples:ro" ghcr.io/labdrian-ai/schemacard sync
# The default command serves MCP over HTTP on port 8080 and refuses to start without a token:
export SCHEMACARD_HTTP_TOKEN=$(openssl rand -hex 32)
docker run --rm -p 127.0.0.1:8080:8080 -e SCHEMACARD_HTTP_TOKEN \
  -v schemacard:/data -v "$PWD/examples:/examples:ro" ghcr.io/labdrian-ai/schemacard
```

Mount each SQLite file at the same path for `source add`, `sync` and `serve`. The default command accepts the Host headers `localhost`, `127.0.0.1` and `::1`; arguments after the image name replace the whole command, so to serve other names pass all of it, for example `serve --http 0.0.0.0:8080 --allowed-host catalog.internal`. A token passed with `-e` shows in `docker inspect`; on a shared host, mount a file and pass `--token-file`. A bind mount instead of a named volume must be writable by uid `10001`. Back the volume up: without its key, stored connection strings cannot be read.

**From source** (Rust 1.89 or later):

```sh
cargo install --locked --git https://github.com/labdrian-ai/schemacard
```

## Quickstart in 2 minutes

The repository ships a small demo database, [`examples/acme.db`](examples/acme.db): a fictional acme shop with customers, products, orders and order items, built from [`examples/acme.sql`](examples/acme.sql).

![The quickstart in a terminal](docs/quickstart.gif)

The recording is also in asciinema format, [`docs/quickstart.cast`](docs/quickstart.cast) (`asciinema play docs/quickstart.cast`), made with [`scripts/demo-quickstart.sh`](scripts/demo-quickstart.sh).

**1. Catalog the demo database.**

```sh
git clone https://github.com/labdrian-ai/schemacard && cd schemacard   # or download examples/acme.db alone

schemacard init                                              # store + key file
schemacard source add shop --driver sqlite --dsn examples/acme.db
schemacard sync                                              # shop: 4 tables, 1 views, 21 columns, 3 foreign keys
schemacard search customer
schemacard describe shop:main.orders
schemacard join shop:main.customers shop:main.products       # the FK path, with its JOIN clauses
schemacard annotate shop:main.orders "One row per checkout; status moves pending -> paid -> shipped"
schemacard glossary add "Basket size" "Average items per order" --link shop:main.order_items
```

**2. Give it to your agent over stdio.**

Claude Code:

```sh
claude mcp add schemacard -- schemacard serve --stdio
```

Cursor, in `~/.cursor/mcp.json` (or `.cursor/mcp.json` in a project):

```json
{
  "mcpServers": {
    "schemacard": {
      "command": "schemacard",
      "args": ["serve", "--stdio"]
    }
  }
}
```

Then ask the agent: *"Using schemacard, how do I get each customer's total spend?"* The agent can search the catalog, describe `orders` with your description, and ask `find_join_path` how `customers` reaches `order_items`.

**3. Or serve it over HTTP** for several agents or a remote client:

```sh
SCHEMACARD_HTTP_TOKEN=change-me schemacard serve --http :8080   # endpoint: http://127.0.0.1:8080/mcp
claude mcp add --transport http schemacard http://127.0.0.1:8080/mcp --header "Authorization: Bearer change-me"
```

In Cursor, use `"url": "http://127.0.0.1:8080/mcp"` and `"headers": { "Authorization": "Bearer change-me" }` instead of `command` and `args`. The same server also has a browser GUI at `http://127.0.0.1:8080/ui` ([Web GUI](#web-gui)).

A PostgreSQL source is added the same way; pass its connection string on stdin so it stays out of shell history:

```sh
echo 'host=db.internal user=catalog_ro password=… dbname=shop' \
  | schemacard source add warehouse --driver postgres --dsn -
schemacard review list                                       # descriptions proposed by agents
```

Objects are referenced as `table`, `schema.table`, `table.column` or `schema.table.column`, optionally prefixed with `source:` (`shop:main.orders`). A name that exists in two sources needs the prefix or `--source`; a reference that could name a table or a column is reported as ambiguous. References have at most 8 dot-separated parts.

Defaults: the store is in the platform data directory (`~/.local/share/schemacard/schemacard.db` on Linux; `--db`, `SCHEMACARD_DB`) and the key is `~/.config/schemacard/key` (on Linux the platform config directory; `--key-file`, `SCHEMACARD_KEY_FILE`). Logs go to stderr; set `SCHEMACARD_LOG=debug` for more.

### Sources

- **SQLite**: a file path, or a `file:` URI naming an absolute path (`file:/data/shop.db?immutable=1`). The file must already be a database; in-memory databases, a `vfs` parameter, `%`-escapes in parameters and `#` fragments are refused.
- **PostgreSQL** 12 or later: a key-value (`host=… user=… dbname=…`) or URL connection string, with TLS set as below.
- **MySQL** and **MariaDB**: a `mysql://` URL with the MySQL client's TLS options ([below](#mysql-and-mariadb)).
- **DuckDB**: the path of a DuckDB file, in a binary built with the cargo feature `duckdb` ([below](#duckdb)).
- **BigQuery**: a `bigquery://PROJECT` URL with a service-account key or an access token, read through the REST API ([below](#bigquery)).
- **Snowflake**: a `snowflake://ACCOUNT` URL with a key-pair or a programmatic access token, read through the SQL API v2 ([below](#snowflake)).
- **S3** and compatible storage (AWS S3, MinIO, Cloudflare R2): Parquet and CSV files under a bucket and prefix, each file a table ([below](#s3-and-compatible-storage)).

### PostgreSQL TLS

TLS is set in the connection string with libpq's options: `sslmode`, `sslrootcert`, and `sslcert` with `sslkey` for a client certificate. They work in both forms (`sslmode=verify-full` or `?sslmode=verify-full`; percent-encode URL values). TLS is pure Rust (rustls); certificate files are read at `source add`, so a mistake shows then, and errors never print a path or what a file holds.

| `sslmode` | Encrypted | Server verified | Use it for |
|-----------|-----------|-----------------|------------|
| `disable` | no | no | a database on the same host or a trusted network only |
| `prefer` | when the server offers TLS (a failed handshake is an error); plaintext when the server has no TLS | no | compatibility only: anyone on the path can downgrade it to plaintext or impersonate the server |
| `require` | always | no, unless `sslrootcert` is given (then as `verify-ca`) | stopping passive eavesdropping only: an active attacker can impersonate the server |
| `verify-ca` | always | the certificate chains to `sslrootcert`; the host name is not checked | a private CA that issues certificates only to your database servers |
| `verify-full` | always | the chain and the host name | everything else: **recommended** |

**Default:** with no `sslmode`, the mode is `verify-full` when `sslrootcert` is given and `prefer` otherwise. `prefer` keeps connection strings that name no TLS option working as before, now encrypted when the server offers TLS, but it verifies nothing and uses plaintext with a server that has no TLS. Set `sslmode=verify-full` with `sslrootcert` for any database you reach over a network you do not control.

```sh
# Recommended: verify the server against your CA (sslmode defaults to verify-full).
echo 'host=db.internal user=catalog_ro password=… dbname=shop sslrootcert=/etc/schemacard/ca.crt' \
  | schemacard source add shop --driver postgres --dsn -

# A server with a certificate from a public CA: the operating system's trusted roots.
echo 'postgresql://catalog_ro:…@db.example.com/shop?sslmode=verify-full&sslrootcert=system' \
  | schemacard source add shop --driver postgres --dsn -

# A private CA whose certificates do not name the host you connect to.
echo 'host=10.0.0.5 user=catalog_ro password=… dbname=shop sslmode=verify-ca sslrootcert=/etc/schemacard/ca.crt' \
  | schemacard source add shop --driver postgres --dsn -

# Encrypted but unverified, or plaintext on a trusted network.
echo 'host=db.internal user=catalog_ro password=… dbname=shop sslmode=require' | …
echo 'host=localhost user=catalog_ro password=… dbname=shop sslmode=disable' | …

# A client certificate (PEM files; the key must be readable only by you).
echo 'host=db.internal user=catalog_ro dbname=shop sslrootcert=/etc/schemacard/ca.crt sslcert=/etc/schemacard/client.crt sslkey=/etc/schemacard/client.key' \
  | schemacard source add shop --driver postgres --dsn -
```

What differs from libpq, on purpose:

- No implicit files: there is no default `~/.postgresql/root.crt` or client certificate, so `verify-ca` and `verify-full` need `sslrootcert`, and `sslcert`/`sslkey` come together. Paths must be absolute, so `sync` reads the same file from any directory.
- `sslrootcert=system` (the operating system's roots) allows only `verify-full`, as in libpq 16; `sslrootcert` with `disable` or `prefer` is an error.
- `prefer` connects in plaintext only when the server answers that it has no TLS. Unlike libpq, a TLS handshake that fails (a server whose TLS rustls cannot speak, such as TLS 1.0 or an RSA key under 2048 bits) is an error, not a plaintext retry. To connect such a server without TLS, set `sslmode=disable` on purpose.
- With `require`, `verify-ca` or `verify-full`, TLS needs the server's name: a `hostaddr` needs a host name at the same position in `host`, and a socket directory alone is refused (libpq would connect to it without TLS). `sslnegotiation=direct` is refused with `prefer`.
- `verify-full` checks the host name against the certificate's subject alternative names only; a name only in the Common Name is not accepted.
- `PGSSLMODE` and the other libpq environment variables are not read, and `sslpassword`, `sslcrl`, `sslcrldir`, `sslsni`, `sslcertmode`, `ssl_min_protocol_version`, `ssl_max_protocol_version`, `sslcompression` and `requiressl` are refused.
- A client key must be a regular file that other users cannot read, as in libpq: no group or other permission bits, except group read when root owns it (`0600`, or `0640` owned by root). The mode is checked on Unix only; on Windows, keep the key in a folder only you can open.
- A failed connection names the mode and, for a TLS handshake failure, the reason (such as an unknown issuer or the names the certificate is valid for); it never prints the password, a certificate path or a key.

## MySQL and MariaDB

A source with the driver `mysql` catalogs a MySQL or MariaDB server (tested with MySQL 8.4 and MariaDB 11.4) from `information_schema`: tables, views, columns with their full type (`varchar(200)`, `int unsigned`, `enum('new','paid')`), nullability, defaults and generated expressions, primary keys, foreign keys, InnoDB's row estimates, and table and column comments (shown as the property `comment`).

```sh
# Recommended: verify the server against your CA (ssl-mode defaults to verify-identity).
echo 'mysql://catalog_ro:…@db.internal/shop?ssl-ca=%2Fetc%2Fschemacard%2Fca.pem' \
  | schemacard source add shop --driver mysql --dsn -

# A managed server with a certificate from a public CA: the operating system's roots.
echo 'mysql://catalog_ro:…@shop.example.com/shop?ssl-mode=verify-identity&ssl-ca=system' \
  | schemacard source add shop --driver mysql --dsn -

# Every database the user can see (leave the path out), encrypted but unverified.
echo 'mysql://catalog_ro:…@10.0.0.5:3306?ssl-mode=required' | schemacard source add shop --driver mysql --dsn -

# A client certificate (PEM files; the key must be readable only by you).
echo 'mysql://catalog_ro@db.internal/shop?ssl-mode=verify-ca&ssl-ca=%2Fetc%2Fschemacard%2Fca.pem&ssl-cert=%2Fetc%2Fschemacard%2Fclient.pem&ssl-key=%2Fetc%2Fschemacard%2Fclient.key' \
  | schemacard source add shop --driver mysql --dsn -
```

The URL is `mysql://USER[:PASSWORD]@HOST[:PORT][/DATABASE][?OPTIONS]` (`mariadb://` is the same). With a database in the path, only that schema is catalogued; without one, every schema the user can see except `mysql`, `information_schema`, `performance_schema` and `sys`. Values are percent-decoded and `+` stays `+`, so write `/` in a path as `%2F` and `@`, `:`, `&` or `%` in a password as `%40`, `%3A`, `%26` and `%25`. The only options are the TLS ones below; any other parameter is refused rather than ignored. The URL is sealed like any connection string and never printed or returned.

| `ssl-mode` | Encrypted | Server verified | Use it for |
|------------|-----------|-----------------|------------|
| `disabled` | no | no | a server on the same host or a trusted network only |
| `preferred` | when the server offers TLS (a failed handshake is an error); plaintext when the server has no TLS | no | compatibility only: anyone on the path can downgrade it or impersonate the server |
| `required` | always | no | stopping passive eavesdropping only |
| `verify-ca` | always | the certificate chains to `ssl-ca`; the host name is not checked | a private CA that issues certificates only to your database servers |
| `verify-identity` | always | the chain and the host name | everything else: **recommended** |

**Default:** `verify-identity` when `ssl-ca` is given, `preferred` otherwise, as for PostgreSQL. Option names also take `_` (`ssl_mode`) and modes are case-insensitive (`VERIFY_IDENTITY`).

- `ssl-ca` is an absolute path to a PEM file of CA certificates, or `system` for the operating system's roots, which allows only `verify-identity`; only those roots are trusted. It is needed by `verify-ca` and `verify-identity`, and refused with the other modes, which would ignore it.
- `ssl-cert` and `ssl-key` (absolute paths, PEM) come together; the key must not be readable by other users (`0600`, or `0640` owned by root), checked on Unix.
- `preferred` uses plaintext only when the server announces no TLS; a handshake that fails is an error, never a plaintext retry: set `ssl-mode=disabled` to connect without TLS on purpose. schemacard never moves a connection to the server's Unix socket.
- `verify-identity` checks the host against the certificate's subject alternative names only. The certificates MySQL makes for itself at first start name no host, so they pass `verify-ca` with their `ca.pem` but never `verify-identity`.
- Certificate and key files are read at `source add`, so a mistake shows then; errors never print the password, a path or a key.

**Read-only.** Every catalog query runs inside one `START TRANSACTION READ ONLY` that ends with a rollback, and no session variable is set. That transaction refuses row changes, but MySQL ends a transaction before any DDL statement, so it is a guard against schemacard's own mistakes, not a boundary: give schemacard a user with only `SELECT`, for example

```sql
CREATE USER 'catalog_ro'@'%' IDENTIFIED BY '…' REQUIRE SSL;
GRANT SELECT ON shop.* TO 'catalog_ro'@'%';
```

`information_schema` lists only the tables the user has some privilege on. Row estimates are InnoDB's, and MySQL may serve them from a cache (`information_schema_stats_expiry`); `ANALYZE TABLE` refreshes them. Each query has a 60 s limit, after which the connection is dropped.

## DuckDB

A source with the driver `duckdb` catalogs one DuckDB database file: every schema, its tables and views, columns with DuckDB's types (`DECIMAL(10,2)`, `VARCHAR[]`, `STRUCT(...)`, `ENUM(...)`), nullability, defaults and generated expressions, primary keys, foreign keys, DuckDB's row estimates, and table, view and column comments (shown as the property `comment`).

**Build it in.** DuckDB is compiled from its C++ sources into the binary, which makes the binary about three times larger (94 MB instead of 30 MB on Linux x86_64, 75 MB stripped) and a clean build take 344 s instead of 80 s on a 20-core machine, so it is a cargo feature, `duckdb`, off by default. The prebuilt binaries, the container image and the Homebrew formula do not have it; build schemacard with it:

```sh
cargo install --locked --features duckdb --git https://github.com/labdrian-ai/schemacard
# or, in a clone: cargo build --release --locked --features duckdb
```

It needs a C++ compiler to build and the C++ runtime (`libstdc++`) to run, and is tested on Linux x86_64 only. A static binary with it builds natively on Alpine (`apk add g++ musl-dev`), as the `Dockerfile` builds. A binary built without it knows the name and says how to get it.

```sh
schemacard source add lake --driver duckdb --dsn /data/lake.duckdb
schemacard sync lake
```

The source is the path of an existing DuckDB file, made absolute and checked at `source add`. In-memory databases, MotherDuck (`md:`), URLs and directories are refused.

**Read-only.** The file is opened in DuckDB's read-only access mode, with `enable_external_access` off (no other file, no network), extension loading and installing off, and the configuration locked, so no statement can change these; schemacard reads only DuckDB's catalog. Nothing is written to the file or beside it. DuckDB lets one process write a file or several read it, not both: while another process has the file open for writing, the sync fails with that reason; sync a copy, or when the writer is done.

## BigQuery

A source with the driver `bigquery` catalogs the datasets of one Google Cloud project through BigQuery's REST API: tables, views, materialized views, external tables and snapshots; columns with their GoogleSQL type (`INT64`, `NUMERIC(10, 2)`, `STRING(320)`, `ARRAY<STRUCT<sku STRING, qty INT64>>`), nullability (`REQUIRED`), default expression and description; table and column descriptions (shown as the property `comment`), the nested fields of a `RECORD` column (the property `fields`), partitioning, clustering, labels, size, a view's query, the row count, and the primary and foreign keys BigQuery holds (declared, not enforced). Each dataset is a schema. Add one source per project.

```sh
# A service-account key file: read once, sealed into the store, then no longer needed.
echo "bigquery://acme-shop?credentials_file=$HOME/keys/catalog.json" \
  | schemacard source add warehouse --driver bigquery --dsn -

# Only some datasets, with the key inline in base64.
echo "bigquery://acme-shop?datasets=shop,staging&credentials=$(base64 -w0 catalog.json)" \
  | schemacard source add warehouse --driver bigquery --dsn -

# An access token (it expires, usually within an hour: for a one-off sync).
echo "bigquery://acme-shop?access_token=$(gcloud auth print-access-token)" \
  | schemacard source add warehouse --driver bigquery --dsn -
```

Give exactly one of `credentials` (the key JSON in base64, standard or URL-safe), `credentials_file` or `access_token`. Without `datasets`, every dataset the credentials can list is read, hidden ones left out. `endpoint=URL` sends the API requests elsewhere (an emulator), and an `http://` endpoint needs `allow_http=true`; Google's token endpoint is always `https://oauth2.googleapis.com/token`. As in the S3 URL, a `&` inside a value is written `%26`.

**Read-only.** A key is turned into an access token that carries only the `bigquery.readonly` scope, so Google refuses writes with it. schemacard then sends only `GET` requests to list datasets, list tables and read each table's metadata: no query, no job, no table data, so a sync is not billed. Give the service account the BigQuery Metadata Viewer role (`roles/bigquery.metadataViewer`) on the project or the datasets, and nothing else.

## Snowflake

A source with the driver `snowflake` catalogs the databases of one Snowflake account through the SQL API v2, with no Snowflake driver: each database's schemas (named `DATABASE.SCHEMA`), tables of every type (the property `table_type`: `BASE TABLE`, `EXTERNAL TABLE`, …), views and materialized views; columns with their type (`NUMBER(10,2)`, `VARCHAR(320)`, `VARIANT`), nullability, default and comment, and identity columns; table and column comments (the property `comment`), row counts, bytes, clustering keys, transient tables, and the primary and foreign keys Snowflake holds (declared, not enforced).

```sh
# Key-pair authentication: the private key file is read once and sealed into the store.
echo "snowflake://myorg-acmeshop?user=CATALOG_RO&private_key_file=$HOME/keys/rsa_key.p8&warehouse=CATALOG_WH&role=CATALOG_READER" \
  | schemacard source add warehouse --driver snowflake --dsn -

# Some databases only, with the key inline (base64 of the PEM).
echo "snowflake://myorg-acmeshop?user=CATALOG_RO&databases=SHOP,STAGING&private_key=$(base64 -w0 rsa_key.p8)&warehouse=CATALOG_WH" \
  | schemacard source add warehouse --driver snowflake --dsn -

# A programmatic access token.
echo "snowflake://myorg-acmeshop?user=CATALOG_RO&token=$PAT&warehouse=CATALOG_WH" \
  | schemacard source add warehouse --driver snowflake --dsn -
```

`ACCOUNT` is the account identifier (`myorg-myaccount`, or a locator such as `xy12345.us-east-1`), and requests go to `https://ACCOUNT.snowflakecomputing.com`. Give exactly one of `private_key` (an unencrypted PKCS#8 RSA key PEM in base64; register its public half with `ALTER USER … SET RSA_PUBLIC_KEY`), `private_key_file` or `token` (a programmatic access token, which by default needs a network policy for the user). Without `databases`, every database `SHOW DATABASES` lists is read except Snowflake's own `SNOWFLAKE`. `warehouse` and `role` are sent with each statement; reading `INFORMATION_SCHEMA` needs a running warehouse, so give one unless the user has a default. `endpoint=URL` sends requests elsewhere (a test), and an `http://` endpoint needs `allow_http=true`. A `&` inside a value is written `%26`.

**Read-only.** Every statement passes one guard that allows only a single plain `SELECT`, `SHOW` or `DESCRIBE`: outside quoted names and strings it refuses `;`, parentheses (so no function call), `$`, comments and the `->>` flow operator, and each request sets `MULTI_STATEMENT_COUNT` to 1. schemacard sends only fixed statements on `INFORMATION_SCHEMA` and `SHOW PRIMARY KEYS` / `SHOW IMPORTED KEYS`, reads no table data, and follows no redirect. The SQL API has no read-only session, so give the user a role that can only see metadata: `USAGE` on the warehouse, databases and schemas, and `REFERENCES` on the tables and views (enough for `INFORMATION_SCHEMA` and key listings without `SELECT` on the data). A sync runs a few short statements per database on the warehouse, which Snowflake bills.

## S3 and compatible storage

Data kept as files in object storage is catalogued like a database: a source with the driver `s3` names a bucket and an optional prefix, and every `.parquet`, `.csv`, `.csv.gz` and `.tsv` file under it becomes a table.

```sh
# AWS S3: virtual-hosted requests to https://s3.<region>.amazonaws.com.
echo 's3://acme-lake/raw/shop?region=eu-west-1&access_key_id=AKIA…&secret_access_key=…' \
  | schemacard source add lake --driver s3 --dsn -

# Temporary credentials add their session token.
echo 's3://acme-lake/raw/shop?region=eu-west-1&access_key_id=ASIA…&secret_access_key=…&session_token=…' \
  | schemacard source add lake --driver s3 --dsn -

# Cloudflare R2: the account endpoint and region auto.
echo 's3://acme-lake/shop?endpoint=https://<account>.r2.cloudflarestorage.com&region=auto&access_key_id=…&secret_access_key=…' \
  | schemacard source add lake --driver s3 --dsn -

# MinIO on this machine, over plain HTTP (path-style is the default with an endpoint).
echo 's3://lake/shop?endpoint=http://127.0.0.1:9000&allow_http=true&access_key_id=…&secret_access_key=…' \
  | schemacard source add lake --driver s3 --dsn -

# A public bucket: unsigned requests.
echo 's3://open-data/acme?region=us-east-1&anonymous=true' | schemacard source add open --driver s3 --dsn -

schemacard sync lake
schemacard describe lake:acme-lake.orders/2026-12.parquet
```

| Parameter | Default | Meaning |
|-----------|---------|---------|
| `endpoint` | `https://s3.<region>.amazonaws.com` | Scheme, host and port of the S3 API; no path. |
| `region` | `us-east-1` | Signing region (`auto` for R2). |
| `addressing` | `virtual` on the AWS endpoint, `path` with an `endpoint` or a bucket name with `.` | `path` sends `endpoint/bucket/key`, `virtual` sends `bucket.endpoint/key`. |
| `access_key_id`, `secret_access_key` | — | The key pair; both, or `anonymous=true`. |
| `session_token` | — | For temporary credentials. |
| `anonymous` | `false` | Send unsigned requests, for a public bucket. |
| `allow_http` | `false` | Allow an `http://` endpoint. Requests, their signatures and the data then cross the network in clear: use it for a local MinIO only. |

Values are percent-decoded and `+` stays `+`; write `&`, `=`, `#` and `%` inside a value as `%26`, `%3D`, `%23` and `%25`. The URL is sealed like any connection string and never printed or returned; `--dsn -` keeps it out of the shell history.

**Least privilege.** schemacard only lists and reads (GET requests, with byte ranges); it never writes or deletes. An AWS policy that is enough:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    { "Effect": "Allow", "Action": "s3:ListBucket", "Resource": "arn:aws:s3:::acme-lake",
      "Condition": { "StringLike": { "s3:prefix": "raw/shop/*" } } },
    { "Effect": "Allow", "Action": "s3:GetObject", "Resource": "arn:aws:s3:::acme-lake/raw/shop/*" }
  ]
}
```

On R2, an API token with *Object Read only* on the bucket; on MinIO, a user with the built-in `readonly` policy or one like the above.

**Tables.** The schema is the bucket name and the table name is the object key relative to the prefix, unchanged: under `s3://acme-lake/raw/shop`, the object `raw/shop/orders/2026-12.parquet` is the table `acme-lake.orders/2026-12.parquet`, referenced as `lake:acme-lake.orders/2026-12.parquet` or simply `orders/2026-12.parquet`. Each file is its own table: a folder of files with the same columns (partitions) is not merged into one. Keys ending in `/` and files of other formats are skipped.

- **Parquet:** only the footer is read, with range requests (up to 16 MiB of footer). Columns are the top-level fields, typed from the Parquet logical types (`bigint`, `text`, `date`, `timestamp(us) with time zone`, `decimal(10,2)`, …); a nested field is one column typed `struct`, `list` or `map`. The row count and row groups come from the footer, and each column gets its null count and min/max when every row group records them (not for decimals, unsigned integers and binary columns, whose order would read wrongly, nor for text bounds the writer truncated).
- **CSV** (`.csv`, `.csv.gz`, `.tsv`): the first 1 MiB is read (of compressed bytes for `.csv.gz`, at most 1 MiB once inflated) and at most 10 000 rows; a line the range cuts is dropped. The delimiter is `,`, `;`, tab or `|`, whichever splits the first lines evenly (tab for `.tsv`); the first row is a header when it holds distinct texts and the rows below are not all text, or every column is text. Types are inferred conservatively from the sample: `boolean`, `integer`, `float`, `date`, `timestamp`, or `text` when values disagree (numbers with leading zeros stay `text`). Every column is nullable. Null count, distinct count and min/max **come from the sample**, and the table says so (`stats: … the first N rows only, not the whole file`).
- **Properties.** Each table records the object key, format, size, last modified time and ETag, plus the row count, row groups and writer for Parquet, or the delimiter, header and sample size for CSV. `describe` and `describe_table` show them, with the column stats.
- **Limits.** A sync lists at most 10 000 objects and catalogues at most 1 000 files of 1 000 columns each; more is an error that asks for a narrower prefix, never a partial catalog. A file whose contents cannot be read (not Parquet, not UTF-8, an encrypted footer, a reader failure) stays a table with no columns and its error as a property, and the sync line counts it.

## Code repositories

Agents document a database better when they can read the code that uses it. Register the repositories next to the databases; agents then study a shallow clone of each branch over MCP and link what they learn to tables and columns, citing evidence.

```sh
# GitHub: a fine-grained token with read-only Contents (and Pull requests,
# Issues and Actions for the forge tools), from a file or stdin.
schemacard repo add shop-app --github acme/shop-app --branch main --token-file ~/.config/schemacard/gh-token

# Bitbucket Cloud: a repository access token with read scopes (repository,
# pull requests, pipelines; issues where the token offers that scope).
schemacard repo add shop-etl --bitbucket acme/shop-etl --branch main --token-file - < bb-token

# Any Git server over HTTPS; public repositories need no token.
schemacard repo add shop-dbt --url https://git.acme.test/data/shop-dbt.git --branch main
schemacard repo add private --url https://git.acme.test/x.git --branch main --username ci --token-file -

schemacard repo test shop-app     # reads the branch head without cloning
schemacard repo list              # study state: needs study, studied commit
schemacard repo clone shop-app    # a fresh shallow clone, swapped in on success
schemacard repo remove shop-app   # the repository, its clone and its links
```

A team's documentation can live in the repository: `schemacard repo docs shop-app docs` (or `.` for the root, `--clear` to forget it) lets agents list and read that folder, and nothing outside it.

For GitHub and Bitbucket repositories, agents also follow development through the forge's REST API with the same token, read-only: pull requests, issues and CI runs. Repositories added with `--url` have no forge API.

GitLab and Gitea repositories are added with `--url`: schemacard clones and reads their code, but not their merge requests, issues or pipelines. For those, give the agent the forge's own MCP server beside schemacard: GitLab's built-in MCP server (enabled by a group Owner on gitlab.com, by an administrator on a self-managed instance) or Gitea's [`gitea-mcp`](https://gitea.com/gitea/gitea-mcp). Its token then lives in the agent's MCP configuration, not sealed in schemacard's store, and these servers can also write: give them a token with read-only scopes.

Run `schemacard repo check` from cron once a day: it records each branch head without cloning and marks the repositories whose branch moved as needing study; a failed check keeps the previous head and makes the command fail. It also removes clones idle for 24 hours.

- **Tokens** are sealed with the same key as connection strings and are never printed or returned. There is no flag that takes a token, so it stays out of the shell history and the process list. Use read-only tokens: schemacard only reads.
- **Clones** are shallow, of one branch, made on demand, limited to about 5 minutes and 1 GiB, and kept in `repos/` beside the store (`--repos-dir`, `SCHEMACARD_REPOS_DIR`). That folder must be empty or made by schemacard: it holds a `.schemacard-clones` marker, and nothing is ever removed from a folder without it. A refresh clones again and swaps the new copy in only on success. Requests for the same repository share one clone.
- **git** must be installed. It runs with no system, user or repository configuration, no credential helpers, no redirects, and only HTTPS; a stopped command (a limit, Ctrl-C, SIGTERM) kills git and its helpers.

## dbt projects

Teams that use dbt already describe their models there. `schemacard dbt import` brings those descriptions into a source's catalog, and turns `relationships` tests into join hints:

```sh
schemacard dbt import --source shop --path ~/src/shop-dbt              # a local project
schemacard dbt import --source shop --repo shop-dbt --folder analytics  # a fresh clone of a registered repository
schemacard dbt import --source shop --path ~/src/shop-dbt --schema main --json
```

- **Input.** `target/manifest.json` when the project has one (it names each model's schema and alias); otherwise the `models:` lists of the project's `.yml` and `.yaml` files (not `target/`, `dbt_packages/` or hidden folders), where `--schema` picks the schema of a model found in several.
- **Matching.** A model maps to a table or view of the source by schema and alias, or by name, ignoring case. The report lists every match, every model, column or test that did not match with the reason, and every file left out.
- **Descriptions** of models and columns are proposed for review by `dbt`, citing the dbt file and node; a confirmed description is never replaced, and a text the object already had in any state is not proposed again, so importing twice changes nothing.
- **Relations.** A `relationships` test with a `ref()` target becomes an *inferred* relation between the two columns. `find_join_path` and `schemacard join` follow inferred and confirmed relations besides foreign keys and mark an inferred hop (`inferred: true`, and `/* inferred (R<id>) */` in the JOIN); `describe` shows them; `schemacard review approve R<id>` confirms one and `review reject R<id>` discards it; a review is final. A relation that repeats a foreign key adds no second path.
- **Untrusted files.** No link is followed (a link at `target/` or the manifest is refused); the manifest is read up to 128 MiB, each YAML file up to 1 MiB, at most 5000 YAML files among 100000 entries, 32 folders deep; descriptions over 4000 characters are left out and reported.

## Connect an agent

### stdio

Claude Code, Claude Desktop and most MCP clients accept:

```json
{
  "mcpServers": {
    "schemacard": {
      "command": "schemacard",
      "args": ["serve", "--stdio"]
    }
  }
}
```

With Claude Code: `claude mcp add schemacard -- schemacard serve --stdio`.

### Streamable HTTP

```sh
SCHEMACARD_HTTP_TOKEN=change-me schemacard serve --http :8080   # endpoint: http://127.0.0.1:8080/mcp
# or keep the token in a file readable only by you:
schemacard serve --http :8080 --token-file ~/.config/schemacard/http-token
```

```json
{
  "mcpServers": {
    "schemacard": {
      "type": "http",
      "url": "http://127.0.0.1:8080/mcp",
      "headers": { "Authorization": "Bearer change-me" }
    }
  }
}
```

`:8080` binds loopback. To serve other hosts, bind an address such as `0.0.0.0:8080` with a token (without one the server refuses to start unless you pass `--insecure-no-auth`), pass each name clients use with `--allowed-host` (the Host header is checked against DNS rebinding; by default only `localhost`, `127.0.0.1` and `::1` are accepted), and put TLS in front with a reverse proxy. The token is never taken as a command-line value, so it stays out of the process list; a token that is set but blank is an error.

## Web GUI

`schemacard serve --http` also serves a browser GUI at `/ui`, beside `/mcp`, for one person who keeps the catalog (the owner or a data steward). It shows the same store the CLI and the agents use, with a terminal-like look (monospace, dark by default, light under `prefers-color-scheme: light`); see [`docs/playbook/design.md`](docs/playbook/design.md).

**Open it.** Browse to `http://127.0.0.1:8080/ui`. With a token, `/ui` shows a login form: type the same token `serve` uses, and the GUI answers with a session cookie (`HttpOnly`, `SameSite=Strict`, no `Secure` flag since `serve` speaks plain HTTP; off loopback, put a TLS proxy in front). The `Authorization: Bearer` header does not open `/ui`; it stays for `/mcp`. A logout button ends the session. With no token (loopback), `/ui` opens directly, as `/mcp` does.

**What you can do.**

- Browse the sources, schemas and tables in the left column, and read a table: columns, types, keys, foreign keys, code links, notes, properties and pending proposals.
- Search from the top field: up to 50 hits, the matched words marked.
- Edit a table's or a column's description, and add a note to either. A description is saved as `annotate` saves it, and a note as `note` does, by the `$USER` of the `serve` process, else "human".
- Review what agents proposed at `/ui/review`: description proposals (approve or reject), code links `L<id>` (confirm or discard) and inferred relations `R<id>` (confirm or discard), as `schemacard review` does.
- Read the glossary at `/ui/glossary`, open a term, and add one at `/ui/glossary/add` (term, definition and links, one object per line). A term that already exists is refused; changing a definition stays in `schemacard glossary add`.

**What it never does.** It takes no secret: adding or removing sources and repositories, credentials and syncs stay in the CLI. It runs no SQL against a source and shows no connection string. It has no JavaScript: every page is a full page load and every action a plain HTML form.

**Safety.**

- Every `/ui` request checks its `Host` header against the same allowed hosts as `/mcp`.
- Every write checks its `Origin` header against those hosts and is refused (403) when it is missing or not allowed.
- Responses carry a Content-Security-Policy with no `script-src` (`default-src 'none'`), so no script can run, plus `nosniff`, `no-referrer` and `X-Frame-Options: DENY`. Catalog text is escaped.
- A write acts only on what the page showed: a description, a code link or a relation that changed since the page was drawn is a 409 and nothing is written.

## MCP tools

| Tool | What it does |
|------|--------------|
| `list_databases` | Registered sources with driver, last sync time and object counts. |
| `search_catalog` | Ranked full-text search over names, approved descriptions, notes, sample query titles and the glossary. |
| `describe_table` | Columns (type, nullability, default, primary key, description), foreign keys in and out, notes, sample queries, linked glossary terms, pending proposals; for S3 files, the object's key, format, size and column statistics as `properties`. |
| `find_join_path` | Shortest paths between two tables of one source over foreign keys and inferred or confirmed relations (from dbt tests), in either direction, with each join condition and a `FROM … JOIN … ON …` clause that quotes every schema, table and column name in the source's dialect (`"` or a backtick); hops on inferred relations are marked. |
| `glossary_lookup` | A business term: exact match first, then fuzzy matches, each with its definition and linked objects. |
| `propose_description` | Proposes a description for a database, table or column. Stored as *proposed* until a person runs `schemacard review approve`. |
| `record_note` | Attaches a free-form note to a database, table or column. |
| `add_sample_query` | Attaches a sample query to a table or column. The SQL is stored, never executed. |
| `list_repos` | Registered repositories with branch, clone, head and study state. |
| `clone_repo` | Clones a repository's branch, or with `refresh` makes a fresh clone and swaps it in. |
| `list_repo_folder` | A folder of the clone: folders first, relative paths, never `.git`, at most 1000 entries. |
| `read_repo_file` | A UTF-8 file of the clone, at most 256 KiB, with the commit it was read at. |
| `search_repo_code` | Literal search, case ignored: at most 5000 files and 200 matches, with flags when cut; binaries, links and files over 256 KiB are skipped. |
| `mark_repo_studied` | Records the clone's commit as studied; refused without a clone made from the configured URL and branch. |
| `link_code` | Links a file or folder to a table or column, with evidence (required): a line of the current clone, a catalog table, or a note. |
| `set_docs_folder` | Sets the repository's docs folder, after checking on a fresh clone that it exists on the branch. |
| `list_docs`, `read_doc` | List and read the docs folder only: UTF-8 text up to 256 KiB, from a clone at most 5 minutes old. |
| `list_pull_requests`, `read_pull_request` | GitHub and Bitbucket pull requests: a page of 1-50 (default 20) with `has_more`; one with its description cut at 16 KiB. |
| `list_issues`, `read_issue` | GitHub and Bitbucket issues, the same way (GitHub's list leaves pull requests out). |
| `list_ci_runs`, `read_ci_run` | GitHub Actions workflow runs or Bitbucket Pipelines: status, conclusion, branch and commit; no logs. |

Agents write catalog metadata only, and what they write is attributed as `agent:<name>`, so it never reads as a person's words. No tool connects to a source database, runs SQL, or returns a connection string, a token or a server path.

**Evidence and review.** Links are stored as *inferred* until a person runs `schemacard review approve L<id>` (*confirmed*) or `review reject L<id>` (*discarded*). A confirmed link is never overwritten: an agent's new text waits beside it as a proposal, with its own evidence. A discarded link, a rejected proposal and a rejected description come back only with evidence they did not cite before. `propose_description` takes evidence too. `review list` shows descriptions (`#id`) and links (`L<id>`) with their evidence.

## Known limits

- Clone operations are shared within one process, not across processes: `repo clone` and a running server may clone the same repository at once (each result is kept whole).
- Clones left by a crash are recognized by the time in their folder name; a large jump of the system clock can delay or hasten their removal.
- On Windows git's helper processes are not killed with it, and a signal ends the process without that cleanup.
- A git that is starting while the process stops is waited for at most 2 seconds; one that takes longer to start can outlive the process.
- Server paths are hidden in tool errors by replacing the repos folder's spellings; a path git prints in another form (quoted non-ASCII bytes) is not recognized.
- A refresh can remove the old clone while a read of it runs; a search then fails and asks to run again, but a folder listing may still come back short, since entries removed before they are listed leave no error. Any error reading an entry fails the whole listing with a request to list again, even one that would recur (such as a path too long).
- The one-repository-per-remote rule is checked by schemacard, not by the store, so two `repo add` at the same instant can both succeed.
- For `--url` repositories a trailing `.git` is ignored when comparing remotes.
- `review approve L<id>` confirms the text the link holds at that moment; an agent writing between `review list` and `approve` changes an inferred link's text.
- A confirmed link can be replaced by a proposal, but not deleted, except by removing its repository. `review reject L<id>` on a confirmed link drops only its waiting proposal, though it prints "discarded".
- On a confirmed link, only the last rejected proposal's text is remembered: an older rejected text can be proposed again with its old evidence, and evidence of any rejected proposal counts as already cited. Rejected evidence is kept, once per rejection.
- `review list` shows control, format and other invisible characters as spaces from a fixed list; a few rare invisible or blank-looking characters (such as U+034F and U+2800) are not on it.
- The image smoke test checks that git and its HTTPS helper are present, not that an HTTPS clone works.
- Forge APIs: github.com and bitbucket.org only (no GitHub Enterprise or Bitbucket Data Center). A Bitbucket token without an issue read scope reads issues only where the tracker is public; the error says so. The Bitbucket endpoint shapes are tested against mocks, not against bitbucket.org. A Bitbucket list without a next link reports `has_more` from its size and the page length asked for. No proxy is used, from the environment or the system. Run logs, comments and artifacts are not read.
- Docs and code share one clone per repository. A docs read on a clone older than 5 minutes clones the branch again first, so the code tools then read the new commit, `mark_repo_studied` records it, and a read already under way can fail and ask to be run again. If that clone fails, the docs read fails too; the older clone is not served instead. `set_docs_folder` always clones afresh.
- Tool calls that read clones or check evidence do file work on the server's threads; very many at once slow the server.
- dbt import: links are refused as the project is walked and at each file when it is opened, but a folder above a file swapped for a link between the two is followed; this needs something changing the project during the import. One folder is listed whole before the entry limit applies. Jinja is not rendered (`{{ doc() }}` is imported as written); dbt `sources:`, seeds and snapshots are not imported; only `ref()` targets of `relationships` tests are followed. The manifest field names are recalled from dbt's manifest format and tested against a hand-written fixture.
- Relations stay when a sync drops their columns, but join paths, describe and review leave them out until the columns come back. A re-import adds relations and never retires one whose dbt test was removed: discard it with `review reject R<id>`.
- S3: one table per file, no partitioned datasets; credentials only in the source URL (no AWS profiles, environment variables or instance roles); Parquet nested fields are one column each and Parquet or CSV data beyond the footer or the first MiB is never read. A `&` inside a URL value must be written `%26`, or the value ends there. Naming the AWS endpoint explicitly with a dotted bucket and `addressing=virtual` fails at TLS instead of with a hint. A request that fails while reading a file (network, throttling, credentials without `s3:GetObject`, a file changed or removed during the sync) fails the whole sync, so the catalog keeps the previous columns; run the sync again. There is no retry, so a prefix where jobs keep writing and removing files (such as temporary output) can fail syncs until it is quiet; register a prefix that holds only finished files. A key with `.` or `..` segments cannot be requested and is recorded as that file's error. An object the server refuses for itself rather than for the request (archived in a Glacier class, encrypted with SSE-C or with a KMS key the credentials cannot use) also fails every sync, reported as access denied or a refused request; keep such objects out of the prefix. The CLI filters control and format characters out of names, notes and search results, but not out of `join`'s SQL, foreign-key lines or sample query titles, and notes print on one line. Files of other formats are skipped without a count. A panic while decoding a file is caught and recorded on that file, but a footer that exhausts memory or the stack would end the process. Two top-level Parquet fields with the same name are stored as one column.
- MySQL: TCP only (no Unix socket or named pipe); no `ssl-cipher`, `tls-version` or `ssl-crl` options; triggers, routines, indexes other than the primary key, check constraints and partitions are not catalogued. Unique keys are not shown. A server's own certificate made at first start names no host, so it never passes `verify-identity`. The client library comes from its upstream repository at a fixed commit, for a `verify-ca` fix not yet released. When the 60 s limit passes while a result is still arriving, the sync fails at once but the client library closes that connection in the background, after reading the rest of the result.
- DuckDB: only in a binary built with `--features duckdb`, tested on Linux x86_64 only. A file another process has open for writing cannot be read. Attached databases, sequences, macros, indexes other than the primary key, `CHECK` and `UNIQUE` constraints are not catalogued; the row estimate is DuckDB's own. A file whose path holds the word `pid` or `by user` between spaces gets any DuckDB error reported as a lock by another process.
- BigQuery: one project per source; only service-account keys and access tokens (no user credentials, workload identity, metadata server or impersonation); a given access token is not refreshed, so its source stops syncing when it expires. At most 2,000 tables per source, so a dataset of date-sharded tables (`events_20260101`, ...) can exceed it; list fewer datasets. A foreign key to another project is left out; one into a dataset the source does not read is kept. A field without a type, or a nested field without a name, fails the sync rather than being guessed. Routines, models, policy tags, row access policies and indexes are not catalogued, and nested fields are not separate columns. A failed request (rate limit, a table removed during the sync) fails the whole sync, with no retry. Tested against a local mock of Google's API, not against BigQuery itself.
- Snowflake: one account per source; only unencrypted RSA keys and programmatic access tokens (no passwords, OAuth, SSO or MFA). At most 5,000 tables and 1,000,000 columns per source, a 60 s limit per statement and 90 s of waiting for it. Foreign keys come from `SHOW IMPORTED KEYS`, whose columns were taken from memory (its documentation page could not be found); if Snowflake names them otherwise, foreign keys are left out with a warning rather than guessed. A key into a database the source does not read is left out. Stages, pipes, streams, tasks, functions, procedures, sequences, tags and policies are not catalogued. Names in `databases=` are case-sensitive, as Snowflake stores them (`SHOP`, not `shop`, for a database created unquoted). Without `databases=`, one database the role cannot read (a revoked share, say) fails the sync; list the others. A failed statement fails the whole sync, with no retry. Tested against a local mock of the SQL API, not against Snowflake itself.
- `dbt import --repo` clones, then reads the clone without holding it: a refresh by another process at that moment can make the read fail or read a newer commit than the one printed.
- A `ref('package', 'model')` target is matched by model name; two packages with a model of the same name are not told apart.
- Of two relations over the same columns (or one repeating a foreign key), join paths follow the foreign key or the older relation, with its review state; the copy still waits in `review list`, where reviewing it changes no path. `review` takes any `R<id>`, also one whose columns were dropped and that no listing shows.
- Web GUI: GUI sessions are kept in memory, have no idle timeout and end on logout or when `serve` restarts. The GUI has no page for a database, so a note on a whole source stays in the CLI. A glossary term is added in the GUI but never overwritten there. On the review page, a 404 or 409 is chosen by reading the object again after a failed review, so another process writing the store in between can give a status that contradicts the message (nothing stored is affected). Two relations whose schema, table and column names differ only where a dot falls can hash alike in a stale review form, which matters only if the relation's id was reused, its source re-added under the same name, and author and evidence are the same too. The glossary links box trims each line and skips blank ones, where `glossary add --link` refuses a blank one.

## Security model

- **Read-only sources.** SQLite files open with `SQLITE_OPEN_READ_ONLY` (and `mode=ro` for `file:` URIs) plus `PRAGMA query_only`. DuckDB files open in read-only access mode with external access and extensions off and the configuration locked ([DuckDB](#duckdb)). PostgreSQL is read inside one `READ ONLY`, `REPEATABLE READ` transaction with a local statement timeout; schemacard sets nothing on the session, so it is safe behind a transaction-mode pooler. These are guards against mistakes, not a boundary: give schemacard a role that can only read, which is the real boundary. For example:

  ```sql
  CREATE ROLE catalog_ro LOGIN PASSWORD '…';
  GRANT CONNECT ON DATABASE shop TO catalog_ro;
  -- That is all: schemacard reads only pg_catalog, so no USAGE or SELECT is needed.
  ```

- **Credentials encrypted at rest.** Connection strings are sealed with AES-256-GCM before they reach the store, under a random 96-bit nonce, bound to the source name as associated data. The 256-bit key is a separate file (created `0600` in a `0700` directory on first use), so a copy of the store alone reveals no secret. Back the key up: without it, stored connection strings cannot be read and sources must be added again. `sync` never creates a key, and `source add` refuses a key that does not open the sources already stored.
- **Secrets stay out of output.** `source list` and the MCP tools never return a DSN, and driver errors do not echo it, nor a certificate path or key. `--dsn -` reads it from stdin so it stays out of shell history and the process list.
- **Encrypted connections.** PostgreSQL connections use TLS as `sslmode` says ([PostgreSQL TLS](#postgresql-tls)); TLS changes nothing about the read-only transaction or the session. S3, BigQuery and Snowflake requests use HTTPS (rustls) unless the source URL says `allow_http=true`.
- **Read-only BigQuery.** Tokens made from a service-account key carry only the `bigquery.readonly` scope, and besides the one token request to Google the client sends only GET requests for metadata, follows no redirect and uses no proxy ([BigQuery](#bigquery)).
- **Read-only Snowflake.** Only one plain `SELECT`, `SHOW` or `DESCRIBE` statement per request passes the client's guard, with `MULTI_STATEMENT_COUNT` 1; the role you give is the real boundary, since the SQL API has no read-only session ([Snowflake](#snowflake)).
- **Read-only storage.** The S3 client has GET requests only (listing and byte ranges), follows no redirect and uses no proxy; grant it `s3:ListBucket` and `s3:GetObject` and nothing else ([S3](#s3-and-compatible-storage)).
- **HTTP.** Loopback by default, Host header allow-list, bearer token required off loopback. There is no TLS in the server itself.
- **Web GUI.** With a token, `/ui` opens only with the session cookie of its login form (random id kept in memory, `HttpOnly`, `SameSite=Strict`); a write needs an allowed `Origin`; no script can run under its Content-Security-Policy; no form takes a secret ([Web GUI](#web-gui)).
- **Store file.** Created `0600`. It holds structure and documentation, not data rows.

## How sync works

`schemacard sync` introspects each source and applies the result. Objects keep their identity across syncs, so descriptions, notes, glossary links and sample queries stay attached. An object that disappears is flagged *dropped*, keeps its documentation, leaves the search index, and comes back with everything attached if it reappears. PostgreSQL partitions are shown as their root table. Two syncs of one source that overlap cannot apply out of order: the later one is refused and can be run again.

## Roadmap

- v0.1: PostgreSQL and SQLite drivers, catalog and full-text search, glossary, notes, sample queries, review of proposals, MCP over stdio and HTTP.
- v0.2: TLS for PostgreSQL connections; prebuilt binaries, a container image and a Homebrew tap; the acme shop demo. See [CHANGELOG.md](CHANGELOG.md).
- v0.3: code repositories (GitHub, Bitbucket Cloud, Git over HTTPS), code study over MCP, evidence-backed links between code and tables, read-only pull requests, issues and CI runs, docs folders, dbt import (descriptions and relations), and S3-compatible storage (Parquet and CSV files as tables).
- v0.4: MySQL and MariaDB sources; DuckDB files (cargo feature `duckdb`); BigQuery projects; Snowflake accounts; a web GUI at `/ui` for the person who keeps the catalog.
- Next: more drivers behind the `Driver` trait, column statistics and sample values (opt-in), import and export of the documentation, scheduled sync.

## Development

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

MIT, see [LICENSE](LICENSE).
