# schemacard

A self-hosted knowledge service for your databases, served to AI agents over [MCP](https://modelcontextprotocol.io).

schemacard connects **read-only** to the databases you register, records their structure (schemas, tables, views, columns, keys, relationships), and keeps what people and agents know about them: descriptions, a business glossary, notes and sample queries. Agents query that catalog through MCP tools, over stdio or streamable HTTP. They never get credentials and never run SQL through schemacard.

One binary, one SQLite file of its own, MIT licensed.

## Why

Agents that write SQL or answer data questions fail on the same things people do: which table holds what, how two tables join, what "active customer" means here, and which column is a trap. That knowledge usually lives in a few heads. schemacard keeps it next to the schema, lets agents read it, and lets them propose additions that a person approves.

## Quickstart

```sh
cargo install --git https://github.com/labdrian-ai/schemacard   # or: cargo build --release

schemacard init                                  # store + key file
schemacard source add shop --driver sqlite --dsn ./acme-shop.db
echo 'host=db.internal user=catalog_ro password=… dbname=shop' \
  | schemacard source add warehouse --driver postgres --dsn -    # '-' reads the DSN from stdin
schemacard sync                                  # introspect every source
schemacard search customer
schemacard describe shop:main.orders
schemacard join shop:main.customers shop:main.products
schemacard annotate shop:main.orders "One row per completed checkout"
schemacard glossary add "Basket size" "Average items per order" --link shop:main.order_items
schemacard review list                           # proposals written by agents
schemacard serve --stdio                         # or: schemacard serve --http :8080
```

Objects are referenced as `table`, `schema.table`, `table.column` or `schema.table.column`, optionally prefixed with `source:` (`shop:main.orders`). A name that exists in two sources needs the prefix or `--source`; a reference that could name a table or a column is reported as ambiguous. References have at most 8 dot-separated parts.

Defaults: the store is in the platform data directory (`~/.local/share/schemacard/schemacard.db` on Linux; `--db`, `SCHEMACARD_DB`) and the key is `~/.config/schemacard/key` (on Linux the platform config directory; `--key-file`, `SCHEMACARD_KEY_FILE`). Logs go to stderr; set `SCHEMACARD_LOG=debug` for more.

### Sources

- **SQLite**: a file path, or a `file:` URI naming an absolute path (`file:/data/shop.db?immutable=1`). The file must already be a database; in-memory databases, a `vfs` parameter, `%`-escapes in parameters and `#` fragments are refused.
- **PostgreSQL** 12 or later: a key-value (`host=… user=… dbname=…`) or URL connection string. Connections are not encrypted in v0.1, so keep them on a trusted network.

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
- **Secrets stay out of output.** `source list` and the MCP tools never return a DSN, and driver errors do not echo it. `--dsn -` reads it from stdin so it stays out of shell history and the process list.
- **HTTP.** Loopback by default, Host header allow-list, bearer token required off loopback. There is no TLS in the server itself.
- **Store file.** Created `0600`. It holds structure and documentation, not data rows.

## How sync works

`schemacard sync` introspects each source and applies the result. Objects keep their identity across syncs, so descriptions, notes, glossary links and sample queries stay attached. An object that disappears is flagged *dropped*, keeps its documentation, leaves the search index, and comes back with everything attached if it reappears. PostgreSQL partitions are shown as their root table. Two syncs of one source that overlap cannot apply out of order: the later one is refused and can be run again.

## Roadmap

- v0.1 (this): PostgreSQL and SQLite drivers, catalog and full-text search, glossary, notes, sample queries, review of proposals, MCP over stdio and HTTP.
- Next: TLS for PostgreSQL connections, more drivers behind the `Driver` trait (MySQL, BigQuery), column statistics and sample values (opt-in), import and export of the documentation, scheduled sync.

## Development

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

MIT, see [LICENSE](LICENSE).
