//! What a dbt import reads from and writes to the store: tables and
//! columns found by name, and descriptions proposed with dbt evidence.

use anyhow::Result;
use rusqlite::params;
use serde::Serialize;

use super::links::{Owner, insert_evidence, normalize};
use super::{ObjectRow, Store, collect, non_empty, now};
use crate::store::NewEvidence;

/// What a dbt import did with one description.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportWrite {
    /// Proposed for review, with the dbt node as evidence.
    Proposed,
    /// The same text was already proposed, approved, rejected or replaced
    /// for this object: nothing is written, so a second import is a no-op.
    AlreadyKnown,
    /// The object has a confirmed description: it is kept, and the dbt
    /// text is not proposed over it.
    ConfirmedKept,
}

impl Store {
    /// Tables and views of a source named `table`, in `schema` when given,
    /// both ignoring case.
    pub fn tables_named(
        &self,
        source_id: i64,
        schema: Option<&str>,
        table: &str,
    ) -> Result<Vec<ObjectRow>> {
        self.objects_where(
            "o.source_id = ?1 AND o.kind IN ('table', 'view')
             AND (?2 IS NULL OR o.schema_name = ?2 COLLATE NOCASE)
             AND o.table_name = ?3 COLLATE NOCASE",
            &[&source_id, &schema, &table],
        )
    }

    /// The columns of `table` named `column`, ignoring case.
    pub fn columns_named(&self, table: &ObjectRow, column: &str) -> Result<Vec<ObjectRow>> {
        self.objects_where(
            "o.source_id = ?1 AND o.schema_name = ?2 AND o.table_name = ?3
             AND o.kind = 'column' AND o.column_name = ?4 COLLATE NOCASE",
            &[&table.source_id, &table.schema, &table.table, &column],
        )
    }

    /// Proposes an imported description unless the object already has
    /// this text in any state, or a confirmed description.
    pub fn import_description(
        &mut self,
        object_id: i64,
        text: &str,
        author: &str,
        evidence: &[NewEvidence],
    ) -> Result<ImportWrite> {
        let text = non_empty(text, "description")?.to_string();
        let author = non_empty(author, "author")?.to_string();
        let tx = self.conn.transaction()?;
        let known: Vec<(String, String)> = collect(
            &tx,
            "SELECT body, status FROM descriptions WHERE object_id = ?1",
            [object_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let wanted = normalize(&text);
        if known.iter().any(|(body, _)| normalize(body) == wanted) {
            return Ok(ImportWrite::AlreadyKnown);
        }
        if known.iter().any(|(_, status)| status == "approved") {
            return Ok(ImportWrite::ConfirmedKept);
        }
        let now = now(&tx)?;
        tx.execute(
            "INSERT INTO descriptions (object_id, body, status, author, created_at)
             VALUES (?1, ?2, 'proposed', ?3, ?4)",
            params![object_id, text, author, now],
        )?;
        let id = tx.last_insert_rowid();
        insert_evidence(&tx, Owner::Description(id), evidence, "active")?;
        tx.commit()?;
        Ok(ImportWrite::Proposed)
    }
}
