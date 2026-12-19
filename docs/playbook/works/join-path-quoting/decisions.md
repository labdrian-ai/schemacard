# Decisions: join-path-quoting

| ID | Date | Decision | Who decided | Their words |
|----|------|----------|-------------|-------------|
| join-path-quoting-1 | 2026-12-19 | Join-path SQL (the FROM/JOIN clause and the ON conditions) always quotes every schema, table and column part in the source's dialect: `"` for postgres, sqlite, duckdb, snowflake and s3; a backtick for mysql/mariadb and bigquery. Correct for dots, case folding and reserved words with no keyword lists; every existing example changes. Quoting only when needed, with per-dialect case folding and reserved-word lists, was the other option. | Decided - owner (Adrian) | "Always (Recommended)" |
| join-path-quoting-2 | 2026-12-19 | A Snowflake schema, stored as the joined `DATABASE.SCHEMA`, is split at its first `.` and quoted as two parts. Known limit: a database name holding a `.` gives wrong SQL. Storing the database apart, so the split is exact, at the cost of a driver and store change and a resync, was the other option. | Decided - owner (Adrian) | "Split at first dot (Recommended)" |
| join-path-quoting-3 | 2026-12-19 | The spec is accepted as written: one unit U1. | Decided - owner (Adrian) | "Accept (Recommended)" |
