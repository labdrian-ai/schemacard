//! Relations between columns that no foreign key declares, such as dbt
//! `relationships` tests. A relation is `inferred` when imported, and
//! `confirmed` or `discarded` when a person reviews it. Join paths follow
//! inferred and confirmed relations, never discarded ones.

use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

use super::{ObjectRow, Store, collect, now};
use crate::model::ForeignKey;

pub(super) const MIGRATION_4: &str = r#"
CREATE TABLE relations (
    id INTEGER PRIMARY KEY,
    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    from_schema TEXT NOT NULL,
    from_table TEXT NOT NULL,
    from_column TEXT NOT NULL,
    to_schema TEXT NOT NULL,
    to_table TEXT NOT NULL,
    to_column TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('inferred', 'confirmed', 'discarded')),
    author TEXT NOT NULL,
    -- What the relation was inferred from: the dbt file and test node.
    evidence_path TEXT NOT NULL,
    evidence_node TEXT NOT NULL,
    created_at TEXT NOT NULL,
    reviewed_at TEXT,
    UNIQUE (source_id, from_schema, from_table, from_column, to_schema, to_table, to_column)
);
CREATE INDEX relations_source ON relations(source_id, status);
"#;

/// A relation as shown to agents and people.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RelationView {
    /// `R<number>`, the id `review` takes.
    pub id: String,
    pub source: String,
    /// `schema.table.column` of the referencing column.
    pub from: String,
    /// `schema.table.column` of the referenced column.
    pub to: String,
    pub status: String,
    pub author: String,
    pub evidence_path: String,
    pub evidence_node: String,
}

/// What an import did with one relation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationWrite {
    /// Stored as inferred.
    Added,
    /// Already stored, in whatever state a review left it: a discarded
    /// relation stays discarded.
    Known,
}

type Ends = (String, String, Vec<String>, String, String, Vec<String>);

fn ends(key: &ForeignKey) -> Ends {
    (
        key.from_schema.clone(),
        key.from_table.clone(),
        key.from_columns.clone(),
        key.to_schema.clone(),
        key.to_table.clone(),
        key.to_columns.clone(),
    )
}

fn reversed(key: &ForeignKey) -> Ends {
    (
        key.to_schema.clone(),
        key.to_table.clone(),
        key.to_columns.clone(),
        key.from_schema.clone(),
        key.from_table.clone(),
        key.from_columns.clone(),
    )
}

/// Both columns of a relation still exist in the catalog.
const PRESENT: &str = "EXISTS (SELECT 1 FROM objects o WHERE o.source_id = r.source_id
        AND o.kind = 'column' AND o.dropped_at IS NULL AND o.schema_name = r.from_schema
        AND o.table_name = r.from_table AND o.column_name = r.from_column)
    AND EXISTS (SELECT 1 FROM objects o WHERE o.source_id = r.source_id
        AND o.kind = 'column' AND o.dropped_at IS NULL AND o.schema_name = r.to_schema
        AND o.table_name = r.to_table AND o.column_name = r.to_column)";

impl Store {
    /// Records an inferred relation between two columns of one source,
    /// unless it is already stored.
    pub fn add_relation(
        &mut self,
        from: &ObjectRow,
        to: &ObjectRow,
        author: &str,
        evidence_path: &str,
        evidence_node: &str,
    ) -> Result<RelationWrite> {
        if from.kind != "column" || to.kind != "column" {
            bail!("a relation joins two columns");
        }
        if from.source_id != to.source_id {
            bail!("a relation stays in one source");
        }
        let now = now(&self.conn)?;
        let added = self.conn.execute(
            "INSERT OR IGNORE INTO relations (source_id, from_schema, from_table, from_column,
                 to_schema, to_table, to_column, status, author, evidence_path, evidence_node,
                 created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'inferred', ?8, ?9, ?10, ?11)",
            params![
                from.source_id,
                from.schema,
                from.table,
                from.column,
                to.schema,
                to.table,
                to.column,
                author,
                evidence_path,
                evidence_node,
                now
            ],
        )?;
        Ok(if added == 1 {
            RelationWrite::Added
        } else {
            RelationWrite::Known
        })
    }

    /// Inferred and confirmed relations of a source as keys a join path can
    /// walk, each with whether it is still only inferred. A key is named
    /// `R<id>`.
    pub fn relation_keys(&self, source_id: i64) -> Result<Vec<(ForeignKey, bool)>> {
        collect(
            &self.conn,
            &format!("SELECT id, from_schema, from_table, from_column, to_schema, to_table, to_column, status
             FROM relations r WHERE source_id = ?1 AND status <> 'discarded' AND {PRESENT}
             ORDER BY id"),
            [source_id],
            |r| {
                Ok((
                    ForeignKey {
                        name: format!("R{}", r.get::<_, i64>(0)?),
                        from_schema: r.get(1)?,
                        from_table: r.get(2)?,
                        from_columns: vec![r.get(3)?],
                        to_schema: r.get(4)?,
                        to_table: r.get(5)?,
                        to_columns: vec![r.get(6)?],
                    },
                    r.get::<_, String>(7)? == "inferred",
                ))
            },
        )
    }

    /// Every key a join path may walk in a source: its foreign keys, then
    /// its inferred and confirmed relations, with whether each key is only
    /// inferred.
    pub fn join_keys(&self, source_id: i64) -> Result<(Vec<ForeignKey>, Vec<bool>)> {
        let mut keys = self.foreign_keys(source_id)?;
        let mut inferred = vec![false; keys.len()];
        for (key, only_inferred) in self.relation_keys(source_id)? {
            // A relation that repeats a foreign key or an earlier relation,
            // in either direction, would only add a copy of the same path.
            let same = |k: &ForeignKey| ends(k) == ends(&key) || ends(k) == reversed(&key);
            if keys.iter().any(same) {
                continue;
            }
            keys.push(key);
            inferred.push(only_inferred);
        }
        Ok((keys, inferred))
    }

    /// Relations of a table, either side, leaving out discarded ones and
    /// ones whose columns were dropped, as join paths do.
    pub fn relations_of(&self, table: &ObjectRow) -> Result<Vec<RelationView>> {
        self.relations_where(
            &format!(
                "r.source_id = ?1 AND r.status <> 'discarded' AND {PRESENT}
                 AND ((r.from_schema = ?2 AND r.from_table = ?3) OR (r.to_schema = ?2 AND r.to_table = ?3))"
            ),
            params![table.source_id, table.schema, table.table],
        )
    }

    /// Relations waiting for review whose columns exist, oldest first.
    pub fn pending_relations(&self) -> Result<Vec<RelationView>> {
        self.relations_where(&format!("r.status = 'inferred' AND {PRESENT}"), params![])
    }

    fn relations_where(
        &self,
        condition: &str,
        args: impl rusqlite::Params,
    ) -> Result<Vec<RelationView>> {
        collect(
            &self.conn,
            &format!(
                "SELECT r.id, r.from_schema, r.from_table, r.from_column, r.to_schema, r.to_table,
                        r.to_column, r.status, r.author, r.evidence_path, r.evidence_node, s.name
                 FROM relations r JOIN sources s ON s.id = r.source_id
                 WHERE {condition} ORDER BY r.id"
            ),
            args,
            |r| {
                let part = |i: usize| r.get::<_, String>(i);
                Ok(RelationView {
                    id: format!("R{}", r.get::<_, i64>(0)?),
                    source: part(11)?,
                    from: format!("{}.{}.{}", part(1)?, part(2)?, part(3)?),
                    to: format!("{}.{}.{}", part(4)?, part(5)?, part(6)?),
                    status: part(7)?,
                    author: part(8)?,
                    evidence_path: part(9)?,
                    evidence_node: part(10)?,
                })
            },
        )
    }

    /// The table ids of the two ends of a relation (any status), looked up by
    /// the relation's own source, schema and table columns. The outer none is
    /// for an id no relation has; an inner none is an end whose table is not in
    /// the catalog.
    pub fn relation_tables(&self, relation_id: i64) -> Result<Option<(Option<i64>, Option<i64>)>> {
        let found: Option<(i64, String, String, String, String)> = self
            .conn
            .query_row(
                "SELECT source_id, from_schema, from_table, to_schema, to_table
                 FROM relations WHERE id = ?1",
                [relation_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((source_id, from_schema, from_table, to_schema, to_table)) = found else {
            return Ok(None);
        };
        Ok(Some((
            self.table_id(source_id, &from_schema, &from_table)?,
            self.table_id(source_id, &to_schema, &to_table)?,
        )))
    }

    /// Confirms or discards an inferred relation. A review is final, as for
    /// links: a reviewed relation is refused.
    pub fn review_relation(&mut self, id: i64, approve: bool) -> Result<()> {
        let now = now(&self.conn)?;
        let wanted = if approve { "confirmed" } else { "discarded" };
        // One statement: only an inferred relation changes.
        let changed = self.conn.execute(
            "UPDATE relations SET status = ?2, reviewed_at = ?3 WHERE id = ?1 AND status = 'inferred'",
            params![id, wanted, now],
        )?;
        if changed == 1 {
            return Ok(());
        }
        let status: Option<String> = self
            .conn
            .query_row("SELECT status FROM relations WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        match status {
            None => bail!("no relation with id R{id}"),
            Some(status) => bail!("relation R{id} is already {status}"),
        }
    }
}
