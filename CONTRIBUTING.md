# Contributing

Thanks for helping. Keep changes small and tested.

1. Build and check:

   ```sh
   cargo fmt --check
   cargo clippy --all-targets -- -D warnings
   cargo test
   ```

   `tests/cli.rs` drives the built binary end to end, `tests/http.rs` the HTTP transport over a socket and `tests/mcp.rs` the MCP tools through a real client.

2. The live PostgreSQL tests in `src/drivers/postgres.rs` run when `SCHEMACARD_TEST_PG_DSN` names a database where the tests may create a schema:

   ```sh
   docker run -d --rm -e POSTGRES_PASSWORD=postgres -p 127.0.0.1:5432:5432 postgres:17-alpine
   SCHEMACARD_TEST_PG_DSN='host=127.0.0.1 user=postgres password=postgres dbname=postgres' cargo test
   ```

   The live TLS tests in `tests/postgres_tls.rs` need a server that accepts only TLS. `scripts/pg-tls.sh` makes a throwaway CA and certificates (with `openssl`), starts one in Docker, and prints the two variables the tests read:

   ```sh
   export $(sh scripts/pg-tls.sh "$(mktemp -d)" 5433)
   cargo test --test postgres_tls
   docker rm -f schemacard-pg-tls
   ```

3. Use [conventional commits](https://www.conventionalcommits.org/) (`feat:`, `fix:`, `docs:`, ...).

4. A new driver implements `drivers::Driver` (read the catalog read-only, return a `Snapshot`) and is listed in `drivers::by_name`. It reads inside a read-only transaction and sets nothing on the session, and its errors never contain the connection string.

Use fictional sample data in tests and docs. Report security issues privately to the maintainer rather than in a public issue.
