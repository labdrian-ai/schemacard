//! Shortest join paths between tables, following foreign keys in either direction.

use std::collections::{HashMap, VecDeque};

use serde::Serialize;

use crate::model::ForeignKey;

/// One join between two adjacent tables of a path.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct JoinStep {
    pub from: String,
    pub to: String,
    pub foreign_key: String,
    /// Equality conditions with every name quoted, such as
    /// `"main"."orders"."customer_id" = "main"."customers"."id"`.
    pub condition: String,
    /// The hop follows a relation only inferred (such as a dbt test, `R<id>`),
    /// not a declared foreign key or a confirmed relation.
    pub inferred: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct JoinPath {
    pub hops: usize,
    pub steps: Vec<JoinStep>,
    /// A ready-to-adapt `FROM ... JOIN ... ON ...` clause.
    pub sql: String,
}

/// How a source's dialect quotes the names in the SQL of a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// `"name"`, a `"` inside doubled. The dialect of postgres, sqlite, duckdb
    /// and s3, and of a driver name this code does not know.
    DoubleQuote,
    /// `` `name` ``, a backtick inside doubled (mysql, mariadb).
    MysqlBacktick,
    /// `` `name` ``, a backtick inside written `` \` `` and a `\` as `\\` (bigquery).
    BigQuery,
    /// Like [`Dialect::DoubleQuote`], and the stored schema `DATABASE.SCHEMA`
    /// is split at its first `.` into two quoted parts. A database name
    /// holding a `.` gives wrong SQL (a known limit).
    Snowflake,
}

impl Dialect {
    /// The dialect of a driver name as stored with the source.
    pub fn from_driver(driver: &str) -> Dialect {
        match driver {
            "mysql" | "mariadb" => Dialect::MysqlBacktick,
            "bigquery" => Dialect::BigQuery,
            "snowflake" => Dialect::Snowflake,
            _ => Dialect::DoubleQuote,
        }
    }

    /// One name part, quoted.
    pub fn quote(self, name: &str) -> String {
        match self {
            Dialect::DoubleQuote | Dialect::Snowflake => {
                format!("\"{}\"", name.replace('"', "\"\""))
            }
            Dialect::MysqlBacktick => format!("`{}`", name.replace('`', "``")),
            Dialect::BigQuery => {
                format!("`{}`", name.replace('\\', "\\\\").replace('`', "\\`"))
            }
        }
    }

    /// `schema.table`, every part quoted.
    fn qualified(self, schema: &str, table: &str) -> String {
        let schema = match (self, schema.split_once('.')) {
            (Dialect::Snowflake, Some((database, schema))) => {
                format!("{}.{}", self.quote(database), self.quote(schema))
            }
            _ => self.quote(schema),
        };
        format!("{schema}.{}", self.quote(table))
    }
}

/// An edge of the graph: a foreign key walked forward (child to parent) or backward.
#[derive(Clone, Copy)]
struct Edge {
    fk: usize,
    forward: bool,
}

/// A table, identified by its separate `(schema, table)` values, never by the
/// joined text: (main, a.b) and (main.a, b) are two tables.
type Node = (String, String);

fn node(schema: &str, table: &str) -> Node {
    (schema.to_string(), table.to_string())
}

fn text(dialect: Dialect, node: &Node) -> String {
    dialect.qualified(&node.0, &node.1)
}

/// One hop of a path being built: from table, to table, and the key walked.
type Hop = (Node, Node, Edge);

/// Finds up to `max_paths` shortest paths from `from` to `to`, where both
/// are `(schema, table)` pairs. Self-referencing keys are skipped.
/// Returns an empty list when no path exists. The SQL and the conditions
/// quote every name in `dialect`; the `from` and `to` of the steps are plain
/// display text.
pub fn find_paths(
    foreign_keys: &[ForeignKey],
    dialect: Dialect,
    from: (&str, &str),
    to: (&str, &str),
    max_paths: usize,
) -> Vec<JoinPath> {
    find_paths_marked(foreign_keys, &[], dialect, from, to, max_paths)
}

/// Like [`find_paths`], where `inferred[i]` says that key `i` is only
/// inferred (a relation no person confirmed and no foreign key declares):
/// its hops are marked, in the step and in the SQL.
pub fn find_paths_marked(
    foreign_keys: &[ForeignKey],
    inferred: &[bool],
    dialect: Dialect,
    from: (&str, &str),
    to: (&str, &str),
    max_paths: usize,
) -> Vec<JoinPath> {
    let from = node(from.0, from.1);
    let to = node(to.0, to.1);
    if max_paths == 0 {
        return Vec::new();
    }
    if from == to {
        return vec![JoinPath {
            hops: 0,
            steps: Vec::new(),
            sql: format!("FROM {}", text(dialect, &from)),
        }];
    }

    let mut adjacency: HashMap<Node, Vec<(Node, Edge)>> = HashMap::new();
    for (i, fk) in foreign_keys.iter().enumerate() {
        let child = node(&fk.from_schema, &fk.from_table);
        let parent = node(&fk.to_schema, &fk.to_table);
        if child == parent {
            continue;
        }
        adjacency.entry(child.clone()).or_default().push((
            parent.clone(),
            Edge {
                fk: i,
                forward: true,
            },
        ));
        adjacency.entry(parent).or_default().push((
            child,
            Edge {
                fk: i,
                forward: false,
            },
        ));
    }

    // Breadth-first search that keeps every predecessor on a shortest path.
    let mut distance: HashMap<Node, usize> = HashMap::from([(from.clone(), 0)]);
    let mut predecessors: HashMap<Node, Vec<(Node, Edge)>> = HashMap::new();
    let mut queue = VecDeque::from([from.clone()]);
    while let Some(node) = queue.pop_front() {
        let d = distance[&node];
        if distance.get(&to).is_some_and(|&target| d >= target) {
            break;
        }
        for (next, edge) in adjacency.get(&node).into_iter().flatten() {
            match distance.get(next) {
                None => {
                    distance.insert(next.clone(), d + 1);
                    predecessors
                        .entry(next.clone())
                        .or_default()
                        .push((node.clone(), *edge));
                    queue.push_back(next.clone());
                }
                Some(&nd) if nd == d + 1 => predecessors
                    .entry(next.clone())
                    .or_default()
                    .push((node.clone(), *edge)),
                Some(_) => {}
            }
        }
    }
    if !distance.contains_key(&to) {
        return Vec::new();
    }

    // Walk predecessors back from the target, depth first, until enough paths.
    let mut paths = Vec::new();
    let mut stack: Vec<(Node, Vec<Hop>)> = vec![(to.clone(), Vec::new())];
    while let Some((node, suffix)) = stack.pop() {
        if node == from {
            paths.push(build_path(foreign_keys, inferred, dialect, &from, &suffix));
            if paths.len() == max_paths {
                break;
            }
            continue;
        }
        for (prev, edge) in predecessors.get(&node).into_iter().flatten().rev() {
            let mut steps = vec![(prev.clone(), node.clone(), *edge)];
            steps.extend(suffix.iter().cloned());
            stack.push((prev.clone(), steps));
        }
    }
    paths
}

fn build_path(
    foreign_keys: &[ForeignKey],
    inferred: &[bool],
    dialect: Dialect,
    from: &Node,
    hops: &[Hop],
) -> JoinPath {
    let mut sql = format!("FROM {}", text(dialect, from));
    let steps: Vec<JoinStep> = hops
        .iter()
        .map(|(a, b, edge)| {
            let fk = &foreign_keys[edge.fk];
            let child = dialect.qualified(&fk.from_schema, &fk.from_table);
            let parent = dialect.qualified(&fk.to_schema, &fk.to_table);
            let condition = fk
                .from_columns
                .iter()
                .zip(&fk.to_columns)
                .map(|(c, p)| {
                    let child_column = format!("{child}.{}", dialect.quote(c));
                    let parent_column = format!("{parent}.{}", dialect.quote(p));
                    let (left, right) = if edge.forward {
                        (child_column, parent_column)
                    } else {
                        (parent_column, child_column)
                    };
                    format!("{left} = {right}")
                })
                .collect::<Vec<_>>()
                .join(" AND ");
            let is_inferred = inferred.get(edge.fk).copied().unwrap_or(false);
            // A block comment, so SQL appended to the line or joined into
            // one line is never commented out.
            let mark = if is_inferred {
                format!("/* inferred ({}) */ ", fk.name)
            } else {
                String::new()
            };
            sql.push_str(&format!("\nJOIN {} {mark}ON {condition}", text(dialect, b)));
            JoinStep {
                from: format!("{}.{}", a.0, a.1),
                to: format!("{}.{}", b.0, b.1),
                foreign_key: fk.name.clone(),
                condition,
                inferred: is_inferred,
            }
        })
        .collect();
    JoinPath {
        hops: steps.len(),
        steps,
        sql,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const Q: Dialect = Dialect::DoubleQuote;

    fn fk(name: &str, from: &str, from_cols: &[&str], to: &str, to_cols: &[&str]) -> ForeignKey {
        ForeignKey {
            name: name.into(),
            from_schema: "s".into(),
            from_table: from.into(),
            from_columns: from_cols.iter().map(|c| c.to_string()).collect(),
            to_schema: "s".into(),
            to_table: to.into(),
            to_columns: to_cols.iter().map(|c| c.to_string()).collect(),
        }
    }

    fn shop() -> Vec<ForeignKey> {
        vec![
            fk(
                "orders_customer",
                "orders",
                &["customer_id"],
                "customers",
                &["id"],
            ),
            fk(
                "items_order",
                "order_items",
                &["order_id"],
                "orders",
                &["id"],
            ),
            fk(
                "items_product",
                "order_items",
                &["product_id"],
                "products",
                &["id"],
            ),
            fk(
                "employees_manager",
                "employees",
                &["manager_id"],
                "employees",
                &["id"],
            ),
        ]
    }

    #[test]
    fn finds_multi_hop_path_across_directions() {
        let paths = find_paths(&shop(), Q, ("s", "customers"), ("s", "products"), 3);
        assert_eq!(paths.len(), 1);
        let path = &paths[0];
        assert_eq!(path.hops, 3);
        let hops: Vec<_> = path.steps.iter().map(|s| s.to.as_str()).collect();
        assert_eq!(hops, ["s.orders", "s.order_items", "s.products"]);
        assert_eq!(
            path.steps[0].condition,
            r#""s"."customers"."id" = "s"."orders"."customer_id""#
        );
        assert_eq!(
            path.steps[2].condition,
            r#""s"."order_items"."product_id" = "s"."products"."id""#
        );
        assert!(
            path.sql
                .starts_with("FROM \"s\".\"customers\"\nJOIN \"s\".\"orders\" ON")
        );
    }

    #[test]
    fn each_dialect_quotes_every_part() {
        let keys = vec![fk("ab", "a", &["x"], "b", &["y"])];
        for (dialect, q) in [
            (Dialect::DoubleQuote, "\""),
            (Dialect::MysqlBacktick, "`"),
            (Dialect::BigQuery, "`"),
            (Dialect::Snowflake, "\""),
            (Dialect::from_driver("mariadb"), "`"),
            (Dialect::from_driver("postgres"), "\""),
            (Dialect::from_driver("no-such-driver"), "\""),
        ] {
            let path = &find_paths(&keys, dialect, ("s", "a"), ("s", "b"), 1)[0];
            assert_eq!(
                path.sql,
                format!(
                    "FROM {q}s{q}.{q}a{q}\nJOIN {q}s{q}.{q}b{q} ON {q}s{q}.{q}a{q}.{q}x{q} = {q}s{q}.{q}b{q}.{q}y{q}"
                ),
                "{dialect:?}"
            );
            // Display text stays plain.
            assert_eq!(
                (path.steps[0].from.as_str(), path.steps[0].to.as_str()),
                ("s.a", "s.b")
            );
        }
        assert_eq!(Dialect::from_driver("mysql"), Dialect::MysqlBacktick);
        assert_eq!(Dialect::from_driver("bigquery"), Dialect::BigQuery);
        assert_eq!(Dialect::from_driver("snowflake"), Dialect::Snowflake);
    }

    #[test]
    fn a_quote_inside_a_name_is_doubled_or_escaped() {
        assert_eq!(Dialect::DoubleQuote.quote(r#"a"b"#), r#""a""b""#);
        assert_eq!(Dialect::MysqlBacktick.quote("a`b"), "`a``b`");
        assert_eq!(Dialect::BigQuery.quote("a`b"), "`a\\`b`");
        assert_eq!(Dialect::BigQuery.quote("a\\b"), "`a\\\\b`");
        // A `"` needs no escape in a backtick dialect, nor a backtick in a `"` one.
        assert_eq!(Dialect::MysqlBacktick.quote(r#"a"b"#), "`a\"b`");
        assert_eq!(Dialect::DoubleQuote.quote("a`b"), "\"a`b\"");
    }

    #[test]
    fn only_snowflake_splits_a_schema_at_its_first_dot() {
        let dotted = vec![keyed("ab_x", ("main", "a.b"), ("main", "x"))];
        let path = &find_paths(&dotted, Q, ("main", "a.b"), ("main", "x"), 1)[0];
        assert!(
            path.sql.starts_with("FROM \"main\".\"a.b\"\nJOIN"),
            "{}",
            path.sql
        );
        assert_eq!(path.steps[0].from, "main.a.b");

        let keys = vec![keyed(
            "ab",
            ("SHOP.PUBLIC", "orders"),
            ("SHOP.PUBLIC", "customers"),
        )];
        let from = ("SHOP.PUBLIC", "orders");
        let to = ("SHOP.PUBLIC", "customers");
        let snow = &find_paths(&keys, Dialect::Snowflake, from, to, 1)[0];
        assert_eq!(
            snow.sql,
            "FROM \"SHOP\".\"PUBLIC\".\"orders\"\nJOIN \"SHOP\".\"PUBLIC\".\"customers\" ON \"SHOP\".\"PUBLIC\".\"orders\".\"id\" = \"SHOP\".\"PUBLIC\".\"customers\".\"id\""
        );
        // Another driver never splits a name on dots.
        let other = &find_paths(&keys, Q, from, to, 1)[0];
        assert!(
            other.sql.starts_with("FROM \"SHOP.PUBLIC\".\"orders\""),
            "{}",
            other.sql
        );
    }

    #[test]
    fn returns_every_shortest_alternative_up_to_the_limit() {
        let mut keys = shop();
        keys.push(fk(
            "orders_ship_to",
            "orders",
            &["ship_to_id"],
            "customers",
            &["id"],
        ));
        let paths = find_paths(&keys, Q, ("s", "orders"), ("s", "customers"), 5);
        assert_eq!(paths.len(), 2);
        let names: Vec<_> = paths
            .iter()
            .map(|p| p.steps[0].foreign_key.as_str())
            .collect();
        assert!(names.contains(&"orders_customer") && names.contains(&"orders_ship_to"));
        assert_eq!(
            find_paths(&keys, Q, ("s", "orders"), ("s", "customers"), 1).len(),
            1
        );
    }

    #[test]
    fn composite_keys_join_on_every_column() {
        let keys = vec![fk("ab", "a", &["x", "y"], "b", &["x", "y"])];
        let paths = find_paths(&keys, Q, ("s", "a"), ("s", "b"), 1);
        assert_eq!(
            paths[0].steps[0].condition,
            r#""s"."a"."x" = "s"."b"."x" AND "s"."a"."y" = "s"."b"."y""#
        );
    }

    #[test]
    fn inferred_hops_are_marked() {
        let keys = vec![
            fk(
                "orders_customer",
                "orders",
                &["customer_id"],
                "customers",
                &["id"],
            ),
            fk("R4", "refunds", &["order_id"], "orders", &["id"]),
        ];
        let paths = find_paths_marked(
            &keys,
            &[false, true],
            Q,
            ("s", "customers"),
            ("s", "refunds"),
            3,
        );
        assert_eq!(paths[0].hops, 2);
        assert!(!paths[0].steps[0].inferred);
        assert!(paths[0].steps[1].inferred);
        assert!(
            paths[0].sql.ends_with(
                r#"JOIN "s"."refunds" /* inferred (R4) */ ON "s"."orders"."id" = "s"."refunds"."order_id""#
            ),
            "{}",
            paths[0].sql
        );
        assert!(
            find_paths(&keys, Q, ("s", "customers"), ("s", "refunds"), 3)[0]
                .steps
                .iter()
                .all(|s| !s.inferred)
        );
    }

    fn keyed(name: &str, from: (&str, &str), to: (&str, &str)) -> ForeignKey {
        ForeignKey {
            name: name.into(),
            from_schema: from.0.into(),
            from_table: from.1.into(),
            from_columns: vec!["id".into()],
            to_schema: to.0.into(),
            to_table: to.1.into(),
            to_columns: vec!["id".into()],
        }
    }

    #[test]
    fn tables_whose_joined_names_collide_stay_apart() {
        // (main, a.b) and (main.a, b) both join to the text "main.a.b".
        let keys = vec![
            keyed("ab_x", ("main", "a.b"), ("main", "x")),
            keyed("ab_y", ("main.a", "b"), ("main", "y")),
        ];
        let dotted_table = ("main", "a.b");
        let dotted_schema = ("main.a", "b");
        let (x, y) = (("main", "x"), ("main", "y"));

        assert_eq!(find_paths(&keys, Q, dotted_table, x, 3).len(), 1);
        assert!(find_paths(&keys, Q, dotted_table, y, 3).is_empty());
        assert_eq!(find_paths(&keys, Q, dotted_schema, y, 3).len(), 1);
        assert!(find_paths(&keys, Q, dotted_schema, x, 3).is_empty());
        // Walking back from a target never crosses into the other table.
        assert!(find_paths(&keys, Q, x, dotted_schema, 3).is_empty());
        assert!(find_paths(&keys, Q, y, dotted_table, 3).is_empty());
        assert!(find_paths(&keys, Q, dotted_table, dotted_schema, 3).is_empty());

        // The key each step follows is the one of the table the path started at.
        let from_table = &find_paths(&keys, Q, dotted_table, x, 3)[0];
        assert_eq!(from_table.steps.len(), 1);
        assert_eq!(from_table.steps[0].foreign_key, "ab_x");
        let from_schema = &find_paths(&keys, Q, dotted_schema, y, 3)[0];
        assert_eq!(from_schema.steps.len(), 1);
        assert_eq!(from_schema.steps[0].foreign_key, "ab_y");
    }

    #[test]
    fn unreachable_and_trivial_cases() {
        assert!(find_paths(&shop(), Q, ("s", "customers"), ("s", "employees"), 3).is_empty());
        assert!(find_paths(&shop(), Q, ("s", "customers"), ("s", "nowhere"), 3).is_empty());
        let same = find_paths(&shop(), Q, ("s", "orders"), ("s", "orders"), 3);
        assert_eq!(same[0].hops, 0);
        assert!(find_paths(&shop(), Q, ("s", "orders"), ("s", "customers"), 0).is_empty());
    }
}
