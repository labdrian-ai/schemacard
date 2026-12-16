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
    /// Equality conditions, such as `main.orders.customer_id = main.customers.id`.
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

fn qualified(schema: &str, table: &str) -> String {
    format!("{schema}.{table}")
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

fn text(node: &Node) -> String {
    qualified(&node.0, &node.1)
}

/// One hop of a path being built: from table, to table, and the key walked.
type Hop = (Node, Node, Edge);

/// Finds up to `max_paths` shortest paths from `from` to `to`, where both
/// are `(schema, table)` pairs. Self-referencing keys are skipped.
/// Returns an empty list when no path exists.
pub fn find_paths(
    foreign_keys: &[ForeignKey],
    from: (&str, &str),
    to: (&str, &str),
    max_paths: usize,
) -> Vec<JoinPath> {
    find_paths_marked(foreign_keys, &[], from, to, max_paths)
}

/// Like [`find_paths`], where `inferred[i]` says that key `i` is only
/// inferred (a relation no person confirmed and no foreign key declares):
/// its hops are marked, in the step and in the SQL.
pub fn find_paths_marked(
    foreign_keys: &[ForeignKey],
    inferred: &[bool],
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
            sql: format!("FROM {}", text(&from)),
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
            paths.push(build_path(foreign_keys, inferred, &from, &suffix));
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
    from: &Node,
    hops: &[Hop],
) -> JoinPath {
    let mut sql = format!("FROM {}", text(from));
    let steps: Vec<JoinStep> = hops
        .iter()
        .map(|(a, b, edge)| {
            let fk = &foreign_keys[edge.fk];
            let child = qualified(&fk.from_schema, &fk.from_table);
            let parent = qualified(&fk.to_schema, &fk.to_table);
            let condition = fk
                .from_columns
                .iter()
                .zip(&fk.to_columns)
                .map(|(c, p)| {
                    let (left, right) = if edge.forward {
                        (format!("{child}.{c}"), format!("{parent}.{p}"))
                    } else {
                        (format!("{parent}.{p}"), format!("{child}.{c}"))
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
            let (a, b) = (text(a), text(b));
            sql.push_str(&format!("\nJOIN {b} {mark}ON {condition}"));
            JoinStep {
                from: a,
                to: b,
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
        let paths = find_paths(&shop(), ("s", "customers"), ("s", "products"), 3);
        assert_eq!(paths.len(), 1);
        let path = &paths[0];
        assert_eq!(path.hops, 3);
        let hops: Vec<_> = path.steps.iter().map(|s| s.to.as_str()).collect();
        assert_eq!(hops, ["s.orders", "s.order_items", "s.products"]);
        assert_eq!(
            path.steps[0].condition,
            "s.customers.id = s.orders.customer_id"
        );
        assert_eq!(
            path.steps[2].condition,
            "s.order_items.product_id = s.products.id"
        );
        assert!(path.sql.starts_with("FROM s.customers\nJOIN s.orders ON"));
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
        let paths = find_paths(&keys, ("s", "orders"), ("s", "customers"), 5);
        assert_eq!(paths.len(), 2);
        let names: Vec<_> = paths
            .iter()
            .map(|p| p.steps[0].foreign_key.as_str())
            .collect();
        assert!(names.contains(&"orders_customer") && names.contains(&"orders_ship_to"));
        assert_eq!(
            find_paths(&keys, ("s", "orders"), ("s", "customers"), 1).len(),
            1
        );
    }

    #[test]
    fn composite_keys_join_on_every_column() {
        let keys = vec![fk("ab", "a", &["x", "y"], "b", &["x", "y"])];
        let paths = find_paths(&keys, ("s", "a"), ("s", "b"), 1);
        assert_eq!(
            paths[0].steps[0].condition,
            "s.a.x = s.b.x AND s.a.y = s.b.y"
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
            ("s", "customers"),
            ("s", "refunds"),
            3,
        );
        assert_eq!(paths[0].hops, 2);
        assert!(!paths[0].steps[0].inferred);
        assert!(paths[0].steps[1].inferred);
        assert!(
            paths[0].sql.ends_with(
                "JOIN s.refunds /* inferred (R4) */ ON s.orders.id = s.refunds.order_id"
            ),
            "{}",
            paths[0].sql
        );
        assert!(
            find_paths(&keys, ("s", "customers"), ("s", "refunds"), 3)[0]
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

        assert_eq!(find_paths(&keys, dotted_table, x, 3).len(), 1);
        assert!(find_paths(&keys, dotted_table, y, 3).is_empty());
        assert_eq!(find_paths(&keys, dotted_schema, y, 3).len(), 1);
        assert!(find_paths(&keys, dotted_schema, x, 3).is_empty());
        // Walking back from a target never crosses into the other table.
        assert!(find_paths(&keys, x, dotted_schema, 3).is_empty());
        assert!(find_paths(&keys, y, dotted_table, 3).is_empty());
        assert!(find_paths(&keys, dotted_table, dotted_schema, 3).is_empty());

        // The key each step follows is the one of the table the path started at.
        let from_table = &find_paths(&keys, dotted_table, x, 3)[0];
        assert_eq!(from_table.steps.len(), 1);
        assert_eq!(from_table.steps[0].foreign_key, "ab_x");
        let from_schema = &find_paths(&keys, dotted_schema, y, 3)[0];
        assert_eq!(from_schema.steps.len(), 1);
        assert_eq!(from_schema.steps[0].foreign_key, "ab_y");
    }

    #[test]
    fn unreachable_and_trivial_cases() {
        assert!(find_paths(&shop(), ("s", "customers"), ("s", "employees"), 3).is_empty());
        assert!(find_paths(&shop(), ("s", "customers"), ("s", "nowhere"), 3).is_empty());
        let same = find_paths(&shop(), ("s", "orders"), ("s", "orders"), 3);
        assert_eq!(same[0].hops, 0);
        assert!(find_paths(&shop(), ("s", "orders"), ("s", "customers"), 0).is_empty());
    }
}
