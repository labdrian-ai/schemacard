# schemacard

[![CI](https://github.com/labdrian-ai/schemacard/actions/workflows/ci.yml/badge.svg)](https://github.com/labdrian-ai/schemacard/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/labdrian-ai/schemacard)](https://github.com/labdrian-ai/schemacard/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A self-hosted knowledge service for your databases, served to AI agents over [MCP](https://modelcontextprotocol.io).

schemacard connects **read-only** to the databases you register, records their structure (schemas, tables, views, columns, keys, relationships), and keeps what people and agents know about them: descriptions, a business glossary, notes and sample queries. Agents query that catalog through MCP tools, over stdio or streamable HTTP. They never get credentials and never run SQL through schemacard.

One binary, one SQLite file of its own, MIT licensed.

## Why

Agents that write SQL or answer data questions fail on the same things people do: which table holds what, how two tables join, what "active customer" means here, and which column is a trap. That knowledge usually lives in a few heads. schemacard keeps it next to the schema, lets agents read it, and lets them propose additions that a person approves.

## Install

**Prebuilt binary.** Each [release](https://github.com/labdrian-ai/schemacard/releases/latest) has an archive per platform, holding the binary, LICENSE and this README, and a `SHA256SUMS` file:

| Platform | Archive |
|----------|---------|
| Linux x86_64 (static, musl) | `schemacard-v0.2.0-x86_64-unknown-linux-musl.tar.gz` |
| Linux arm64 (static, musl) | `schemacard-v0.2.0-aarch64-unknown-linux-musl.tar.gz` |
| macOS Apple silicon | `schemacard-v0.2.0-aarch64-apple-darwin.tar.gz` |
| macOS Intel | `schemacard-v0.2.0-x86_64-apple-darwin.tar.gz` |
| Windows x86_64 | `schemacard-v0.2.0-x86_64-pc-windows-msvc.zip` |

```sh
v=v0.2.0 t=x86_64-unknown-linux-musl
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

In Cursor, use `"url": "http://127.0.0.1:8080/mcp"` and `"headers": { "Authorization": "Bearer change-me" }` instead of `command` and `args`.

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

## MCP tools

| Tool | What it does |
|------|--------------|
| `list_databases` | Registered sources with driver, last sync time and object counts. |
| `search_catalog` | Ranked full-text search over names, approved descriptions, notes, sample query titles and the glossary. |
| `describe_table` | Columns (type, nullability, default, primary key, description), foreign keys in and out, notes, sample queries, linked glossary terms, pending proposals. |
| `find_join_path` | Shortest foreign-key paths between two tables of one source, in either direction, with each join condition and a `FROM … JOIN … ON …` clause. |
| `glossary_lookup` | A business term: exact match first, then fuzzy matches, each with its definition and linked objects. |
| `propose_description` | Proposes a description for a database, table or column. Stored as *proposed* until a person runs `schemacard review approve`. |
| `record_note` | Attaches a free-form note to a database, table or column. |
| `add_sample_query` | Attaches a sample query to a table or column. The SQL is stored, never executed. |

Agents write catalog metadata only, and what they write is attributed as `agent:<name>`, so it never reads as a person's words. No tool connects to a source database, runs SQL, or returns a connection string.

## Security model

- **Read-only sources.** SQLite files open with `SQLITE_OPEN_READ_ONLY` (and `mode=ro` for `file:` URIs) plus `PRAGMA query_only`. PostgreSQL is read inside one `READ ONLY`, `REPEATABLE READ` transaction with a local statement timeout; schemacard sets nothing on the session, so it is safe behind a transaction-mode pooler. These are guards against mistakes, not a boundary: give schemacard a role that can only read, which is the real boundary. For example:

  ```sql
  CREATE ROLE catalog_ro LOGIN PASSWORD '…';
  GRANT CONNECT ON DATABASE shop TO catalog_ro;
  -- That is all: schemacard reads only pg_catalog, so no USAGE or SELECT is needed.
  ```

- **Credentials encrypted at rest.** Connection strings are sealed with AES-256-GCM before they reach the store, under a random 96-bit nonce, bound to the source name as associated data. The 256-bit key is a separate file (created `0600` in a `0700` directory on first use), so a copy of the store alone reveals no secret. Back the key up: without it, stored connection strings cannot be read and sources must be added again. `sync` never creates a key, and `source add` refuses a key that does not open the sources already stored.
- **Secrets stay out of output.** `source list` and the MCP tools never return a DSN, and driver errors do not echo it, nor a certificate path or key. `--dsn -` reads it from stdin so it stays out of shell history and the process list.
- **Encrypted connections.** PostgreSQL connections use TLS as `sslmode` says ([PostgreSQL TLS](#postgresql-tls)); TLS changes nothing about the read-only transaction or the session.
- **HTTP.** Loopback by default, Host header allow-list, bearer token required off loopback. There is no TLS in the server itself.
- **Store file.** Created `0600`. It holds structure and documentation, not data rows.

## How sync works

`schemacard sync` introspects each source and applies the result. Objects keep their identity across syncs, so descriptions, notes, glossary links and sample queries stay attached. An object that disappears is flagged *dropped*, keeps its documentation, leaves the search index, and comes back with everything attached if it reappears. PostgreSQL partitions are shown as their root table. Two syncs of one source that overlap cannot apply out of order: the later one is refused and can be run again.

## Roadmap

- v0.1: PostgreSQL and SQLite drivers, catalog and full-text search, glossary, notes, sample queries, review of proposals, MCP over stdio and HTTP.
- v0.2: TLS for PostgreSQL connections; prebuilt binaries, a container image and a Homebrew tap; the acme shop demo. See [CHANGELOG.md](CHANGELOG.md).
- Next: more drivers behind the `Driver` trait (MySQL, BigQuery), column statistics and sample values (opt-in), import and export of the documentation, scheduled sync.

## Development

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

MIT, see [LICENSE](LICENSE).
