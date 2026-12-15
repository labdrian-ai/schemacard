# Spec: dbt-import

Type: Feature that adds a technology (Define, Technology, Skills): a YAML parser for dbt's `schema.yml` files.

Status: accepted ([dbt-import-1](decisions.md)); closed 2026-12-11.

Learned: 2026-12-15.

Delivery: commit directly to main, one commit per unit.

## What and why

Teams that use dbt already describe their models and columns there. `schemacard dbt import` brings those descriptions, and the `relationships` tests as join hints, into the catalog of a database source, from a local folder or a repository source ([dbt-import-2](decisions.md)).

- Input: `target/manifest.json` when it exists, else the `models:` entries of the project's `.yml` files ([dbt-import-3](decisions.md)).
- Each dbt model maps to a catalog table of the chosen source by schema and name (alias first), case-insensitive; the report lists what matched and every node that did not, with the reason ([dbt-import-4](decisions.md)).
- Descriptions are imported as proposals (inferred) by `dbt`, citing the dbt file as evidence; a confirmed description is never overwritten, and a text already proposed, approved or rejected is not proposed again, so a second import changes nothing ([dbt-import-5](decisions.md)).
- `relationships` tests become inferred relations between the two tables; `find_join_path` follows them and marks each such hop inferred ([dbt-import-6](decisions.md)).

## Out of scope

- dbt `sources:`, seeds, snapshots, docs blocks (`{{ doc() }}` is imported as written), Jinja rendering, running dbt.

## Technology

| Need | Choice | Checked |
|------|--------|---------|
| YAML of `schema.yml` (untrusted, from repositories) | `serde-saphyr` 3, deserialize only: panic-free parsing with budget limits ([dbt-import-7](decisions.md)) | `cargo info serde-saphyr`, 3.0.0, MSRV 1.89, 2026-12-11 |

## Skills

None new.

## Check that says it is done

- Tests with a fixture dbt project for the acme shop: manifest and YAML paths, matched and unmatched nodes, idempotent re-import, a confirmed description kept, relations used by `find_join_path` and marked inferred; import from a repository source through a bare repository.
- The checks pass; `trysm review check --feature dbt-import` is clear; CI green.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | Parse manifest and YAML; map nodes; import descriptions with evidence; `dbt import --path` with its report | Fixture tests | 1,3 | Done |
| U2 | Relations from `relationships` tests (store schema 4), `find_join_path` and `describe_table` show them; `--repo` input | Fixture and join tests | 1,3 | Done |
| U3 | README and CHANGELOG | Reading | none | Done |
