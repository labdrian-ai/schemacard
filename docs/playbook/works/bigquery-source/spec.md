# Spec: bigquery-source

Type: Feature on the project's technology (Define): the BigQuery REST API over the `reqwest` client schemacard already has.

Status: accepted ([bigquery-source-1](decisions.md)); closed 2026-12-12.

Learned: 2026-12-15.

Delivery: commit directly to main, one commit per unit.

## What and why

Teams keep their warehouse in BigQuery. A source with the driver `bigquery` catalogs the datasets of one Google Cloud project, read through BigQuery's REST API with no Google SDK, so agents find and describe its tables and views like those of any other source ([bigquery-source-2](decisions.md)).

- A source is a URL `bigquery://PROJECT`, with an optional list of datasets, and either a service-account key (inline, or a key file that `source add` reads once and seals into the source) or an access token, given with `--dsn` or `--dsn -` and sealed like any connection string ([bigquery-source-2](decisions.md), [bigquery-source-3](decisions.md)).
- Auth: a service-account key is turned into an OAuth access token with a signed JWT, asking only for the `bigquery.readonly` scope; a given access token is used as it is ([bigquery-source-3](decisions.md)).
- Read-only: only `GET` requests to list datasets, list tables and get each table's metadata. No queries, no jobs, no table data ([bigquery-source-4](decisions.md)).
- Introspection: datasets as schemas; tables, views, materialized views, external tables and snapshots; columns with their GoogleSQL type, nested `RECORD` and `REPEATED` fields in the type and as a property, nullability, default expression and description; descriptions; partitioning, clustering, labels and size; the row count; primary and foreign keys BigQuery holds (declared, not enforced) as keys and relations ([bigquery-source-5](decisions.md)).
- Errors never quote the key, the token or the URL's secrets ([bigquery-source-8](decisions.md)).

## Out of scope

- More than one project per source (add one source per project), projects listed by the credentials, and other Google auth flows (user accounts, workload identity, metadata server, impersonation).
- Table data: samples, previews, column statistics, `INFORMATION_SCHEMA` queries (each is a billed job).
- Routines, models, row access policies, policy tags, search and vector indexes, BigLake and Omni specifics.
- Real BigQuery in CI: no credentials exist; the live test runs only where its environment variable names a source.

## Technology

| Need | Choice | Checked |
|------|--------|---------|
| BigQuery REST API v2 | `datasets.list`, `tables.list` and `tables.get` over `reqwest` as for the forges and S3: no redirects, no proxies, HTTPS only, timeouts and a size cap on every answer ([bigquery-source-4](decisions.md), [bigquery-source-6](decisions.md)) | https://docs.cloud.google.com/bigquery/docs/reference/rest/v2/tables, .../tables/list, .../tables/get, .../datasets/list, 2026-12-12 |
| Service-account OAuth | A JWT signed with RS256 by rustls's aws-lc-rs signer (already built for TLS), posted to `https://oauth2.googleapis.com/token`; `base64` 0.23, already built for `reqwest`, as a direct dependency ([bigquery-source-3](decisions.md), [bigquery-source-7](decisions.md)) | https://developers.google.com/identity/protocols/oauth2/service-account#httprest, 2026-12-12; `Cargo.lock` |
| Tests | A local HTTP mock (axum, as for S3) for the token endpoint and the API; a live test gated by `SCHEMACARD_TEST_BQ_DSN` ([bigquery-source-8](decisions.md)) | |

## Skills

None new.

## Check that says it is done

- Unit tests against the mock, on an acme shop project: datasets and the `datasets` filter, paging of every list, tables and views of each kind, nested and repeated fields, types with parameters, defaults, descriptions, partitioning, clustering, labels, row counts, declared keys and relations; the JWT's header, claims and signature checked against the key's public half, the token used as `Bearer`, one token per sync; HTTP errors (401, 403, 404, rate limits, a redirect, a body over the cap) reported with Google's reason and without the key, the token or the DSN; URL parsing and its refusals; a key file read at `source add` and sealed into the source.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`; existing CI jobs unchanged; `trysm review check --feature bigquery-source` clear; CI green; binary size and clean build time recorded.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | The `bigquery` URL, the service-account key and the access token, the JWT exchange, the HTTP client and its errors | Unit tests against the mock | 2,3 | Done |
| U2 | The driver: datasets, tables, columns, keys and properties; the live test | Unit tests against the mock | 2,3 | Done |
| U3 | README "BigQuery", CHANGELOG, wiki, size and build-time delta | Reading; wiki check | none | Done |
