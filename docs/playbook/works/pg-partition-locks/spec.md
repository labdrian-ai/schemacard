# Spec: pg-partition-locks

Type: Feature on the project's technology (Define); a bug fix.

Status: accepted ([pg-partition-locks-1](decisions.md)); closed 2026-12-14, CI green on ff3f004 (run 49187067496).

Learned: 2026-12-15.

Delivery: commit directly to main.

## What and why

To give a partitioned table a row estimate, the PostgreSQL driver summed its leaf partitions through `pg_partition_tree`. That function takes an `AccessShareLock` on every partition, held until the read-only catalog transaction ends. While a sync runs, DDL on those partitions waits; a sync and a `DROP SCHEMA … CASCADE` can deadlock, as the CI test database did (SQLSTATE 40P01 in `introspects_a_shop_schema_read_only`).

The catalog read must hold no lock on a source's tables. The partition tree is walked through `pg_inherits` with a recursive query instead, summed once per root; the estimates stay the same, and on PostgreSQL 14+ a partition being detached (`DETACH ... CONCURRENTLY`, `inhdetachpending`) is left out, as `pg_partition_tree` leaves it out ([pg-partition-locks-1](decisions.md)).

## Known limit

- `pg_get_expr(adbin, adrelid)`, which renders column defaults and generated expressions, takes a share lock on the table and releases it at once (measured on PostgreSQL 13 and 17). So a sync waits while DDL holds a table that has a default or a generated column, but it holds nothing, so it blocks no DDL and cannot deadlock. Rendering without the relation is not possible for expressions that name columns.
- A pending detach is filtered on the `pg_inherits` edge, so a pending sub-partitioned partition drops its whole subtree, as `pg_partition_tree` does; the test covers only a pending leaf.
- In `a_partition_being_detached_is_not_summed`, a detach that fails at once shows up as "never reached its pending state" after 10 s, not as its own error, and a panic before the cleanup leaves its `sc_detach_*` schema in the test database (as the other live tests do).

## Out of scope

- `pg_partition_root`, used for foreign keys: it reads `pg_inherits` and takes no lock.

## Check that says it is done

- A live test (with `SCHEMACARD_TEST_PG_DSN`) holds an `ACCESS EXCLUSIVE` lock in another session on a table, a view, a partitioned root, a sub-partitioned partition and a leaf, and the catalog read still ends within 10 s. It failed with `pg_partition_tree`.
- A live test on PostgreSQL 14+ leaves a partition pending detach, and it is not summed into its root's estimate.
- The existing live test keeps the same row estimates for partitioned, sub-partitioned and empty partitioned tables, on PostgreSQL 13 and 17.
- The checks pass: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | Partition leaves read through `pg_inherits`; the lock and detach regression tests | The checks above | 4 | Done |
