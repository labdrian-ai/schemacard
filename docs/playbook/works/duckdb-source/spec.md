# Spec: duckdb-source

Type: Feature that adds a technology (Define, Technology, Skills): the DuckDB engine.

Status: accepted ([duckdb-source-1](decisions.md)); closed 2026-12-12.

Learned: 2026-12-15.

Delivery: commit directly to main, one commit per unit.

## What and why

Analysts keep local and shared data in DuckDB files. A source with the driver `duckdb` catalogs one DuckDB database file, opened read-only, so agents find and describe its tables like those of a SQLite file ([duckdb-source-2](decisions.md)).

- A source is the path of an existing DuckDB file, given with `--dsn` or `--dsn -`, made absolute and checked at `source add`, and sealed like any connection string ([duckdb-source-2](decisions.md)).
- Read-only: the file is opened in DuckDB's read-only access mode, with file access outside the database, extension loading and installing turned off and the configuration locked; only DuckDB's catalog functions are read ([duckdb-source-3](decisions.md)).
- Introspection: every schema of the file, its tables and views, columns (type, nullability, default, generated expression), primary keys, foreign keys as relations, the row estimate of each table, and table, view and column comments as the property `comment` ([duckdb-source-4](decisions.md)).
- The driver is heavy, so it is a cargo feature `duckdb`, off by default; the release binaries and the image are built without it ([duckdb-source-5](decisions.md), [duckdb-source-6](decisions.md)).
- Errors never quote the path, nor DuckDB's lock message with its process and user names.

## Out of scope

- MotherDuck (`md:`), remote files (`s3://`, `https://`), in-memory databases, and files DuckDB reads through extensions (SQLite, Postgres).
- Attached databases, sequences, macros, indexes other than the primary key, `CHECK` and `UNIQUE` constraints, types (`ENUM`s are kept as their column type), tags.
- A DuckDB file another process holds open for writing: DuckDB's lock refuses it, and the sync fails with that reason.
- Running any statement other than catalog reads.

## Technology

| Need | Choice | Checked |
|------|--------|---------|
| DuckDB engine | `duckdb` 1.20001.0 (DuckDB 2.0.1) with only `bundled`: the engine compiled from its C++ sources into the binary, no system library, no download, no extensions; optional, behind the cargo feature `duckdb` ([duckdb-source-5](decisions.md), [duckdb-source-7](decisions.md)) | `cargo info duckdb`, 1.20001.0, rust-version 1.88; a spike on 2026-12-12 |
| Tests in CI | A CI job `duckdb` that runs clippy and the tests with the feature on, on Linux x86_64 ([duckdb-source-6](decisions.md)) | |

## Skills

None new.

## Check that says it is done

- Unit tests (with `--features duckdb`), each on an acme shop DuckDB file made in a temporary directory: tables, views, columns, defaults, a generated column, comments, composite primary and foreign keys, estimates, two schemas; writes, `ATTACH`, reading other files and changing settings refused; refusals of a missing file, a directory, `:memory:`, an empty path, a file that is not DuckDB; no path in any error, and DuckDB's lock message reduced to its reason.
- Without the feature: `duckdb` is still a known name and `source add` and `sync` say how to build with it.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` with and without the feature, `cargo test` with and without it; a CI job `duckdb`; existing jobs unchanged; the default and static musl builds still work; `trysm review check --feature duckdb-source` clear; CI green; binary size and clean build time with and without the feature recorded.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | Feature `duckdb` and its driver: path checks, read-only open, introspection; the hint in builds without it | Unit tests with and without the feature | 2,3 | Done |
| U2 | CI job `duckdb` | CI green | 5 | Done |
| U3 | README "DuckDB", CHANGELOG, wiki, size and build-time delta, which targets get it | Reading; wiki check | none | Done |
