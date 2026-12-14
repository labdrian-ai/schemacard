# Decisions: pg-partition-locks

| ID | Date | Decision | Who decided | Their words |
|----|------|----------|-------------|-------------|
| pg-partition-locks-1 | 2026-12-14 | Fix the CI deadlock in the driver: read partition leaves through `pg_inherits`, which takes no lock, and add a regression test that a sync ends while another session holds an exclusive lock on a partition. The alternative was to run the Postgres tests one at a time, which would leave syncs locking partitions on real databases. | Decided - owner (Adrian) | "Lock-free driver (Recommended)" |
