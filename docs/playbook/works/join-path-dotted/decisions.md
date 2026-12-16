# Decisions: join-path-dotted

| ID | Date | Decision | Who decided | Their words |
|----|------|----------|-------------|-------------|
| join-path-dotted-1 | 2026-12-16 | Fix only the search: join paths identify tables by (schema, table); the returned SQL keeps writing `schema.table` unquoted, so for a dotted name it stays ambiguous. Quoting a name part per source dialect (`"` or `` ` ``), only when needed or always, were the other options. | Decided - owner (Adrian) | "Search only (Recommended)" |
| join-path-dotted-2 | 2026-12-16 | The spec is accepted as written: one unit U1. | Decided - owner (Adrian) | "Accept (Recommended)" |
