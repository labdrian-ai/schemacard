# Spec: pg-partition-locks

Type: Feature on the project's technology (Define); a bug fix.

Status: accepted ([pg-partition-locks-1](decisions.md)).

Delivery: commit directly to main.

## What and why

To give a partitioned table a row estimate, the PostgreSQL driver summed its leaf partitions through `pg_partition_tree`. That function takes an `AccessShareLock` on every partition, held until the read-only catalog transaction ends. While a sync runs, DDL on those partitions waits; a sync and a `DROP SCHEMA … CASCADE` can deadlock, as the CI test database did (SQLSTATE 40P01 in `introspects_a_shop_schema_read_only`).

The catalog read must take no lock on a source's tables. The partition tree is walked through `pg_inherits` with a recursive query instead; the estimates stay the same ([pg-partition-locks-1](decisions.md)).

## Out of scope

- `pg_partition_root`, used for foreign keys: it reads `pg_inherits` and takes no lock.

## Check that says it is done

- A live test (with `SCHEMACARD_TEST_PG_DSN`) holds an `ACCESS EXCLUSIVE` lock on a partition in another session, and the catalog read still ends within 10 s. It failed with `pg_partition_tree`.
- The existing live test keeps the same row estimates for partitioned, sub-partitioned and empty partitioned tables.
- The checks pass: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

## Units

| Unit | What | Check | Risk | Status |
|------|------|-------|------|--------|
| U1 | Partition leaves read through `pg_inherits`; the lock regression test | The checks above | 4 | Pending |
