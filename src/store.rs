//! The catalog store: schemacard's own SQLite database.
//!
//! It keeps registered sources (with their sealed connection strings), the
//! structure found by the last sync, and the meaning people and agents add:
//! descriptions, notes, sample queries and the glossary. A full-text index
//! (FTS5) covers names, approved descriptions, notes and the glossary.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;

use crate::model::{ForeignKey, Snapshot};

mod dbt;
mod links;
mod relations;
mod repos;
pub use dbt::ImportWrite;
pub use links::{EvidenceView, LinkView, LinkWrite, MAX_EVIDENCE, NewEvidence, text_hash};
pub use relations::{RelationView, RelationWrite, relation_hash};
pub use repos::{CloneRecord, NewRepo, RepoRecord, RepoSummary, needs_study as repos_needs_study};

/// Migrations in order; the store's `user_version` counts those applied.
const MIGRATIONS: &[&str] = &[
    MIGRATION_1,
    repos::MIGRATION_2,
    links::MIGRATION_3,
    relations::MIGRATION_4,
    MIGRATION_5,
];

/// Driver-specific facts (a JSON object) on tables and columns, such as an
/// S3 object's key, format and size.
const MIGRATION_5: &str = "ALTER TABLE objects ADD COLUMN properties TEXT;";
const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

const MIGRATION_1: &str = r#"
CREATE TABLE sources (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    driver TEXT NOT NULL,
    dsn_sealed BLOB NOT NULL,
    created_at TEXT NOT NULL,
    last_synced_at TEXT,
    sync_generation INTEGER NOT NULL DEFAULT 0
);

-- One row per database, table, view or column. A database row has empty
-- schema, table and column names; a table or view row has an empty column.
CREATE TABLE objects (
    id INTEGER PRIMARY KEY,
    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('database', 'table', 'view', 'column')),
    schema_name TEXT NOT NULL DEFAULT '',
    table_name TEXT NOT NULL DEFAULT '',
    column_name TEXT NOT NULL DEFAULT '',
    data_type TEXT,
    nullable INTEGER,
    default_value TEXT,
    ordinal INTEGER,
    pk_position INTEGER,
    row_estimate INTEGER,
    seen_generation INTEGER NOT NULL DEFAULT 0,
    first_seen_at TEXT NOT NULL,
    dropped_at TEXT,
    UNIQUE (source_id, schema_name, table_name, column_name)
);

CREATE TABLE foreign_keys (
    id INTEGER PRIMARY KEY,
    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    from_schema TEXT NOT NULL,
    from_table TEXT NOT NULL,
    from_columns TEXT NOT NULL,
    to_schema TEXT NOT NULL,
    to_table TEXT NOT NULL,
    to_columns TEXT NOT NULL
);
CREATE INDEX foreign_keys_source ON foreign_keys(source_id);

CREATE TABLE descriptions (
    id INTEGER PRIMARY KEY,
    object_id INTEGER NOT NULL REFERENCES objects(id) ON DELETE CASCADE,
    body TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('proposed', 'approved', 'rejected', 'superseded')),
    author TEXT NOT NULL,
    created_at TEXT NOT NULL,
    reviewed_at TEXT
);
CREATE INDEX descriptions_object ON descriptions(object_id, status);

CREATE TABLE notes (
    id INTEGER PRIMARY KEY,
    object_id INTEGER NOT NULL REFERENCES objects(id) ON DELETE CASCADE,
    body TEXT NOT NULL,
    author TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX notes_object ON notes(object_id);

CREATE TABLE sample_queries (
    id INTEGER PRIMARY KEY,
    object_id INTEGER NOT NULL REFERENCES objects(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    sql TEXT NOT NULL,
    author TEXT NOT NULL,
    verified INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);
CREATE INDEX sample_queries_object ON sample_queries(object_id);

CREATE TABLE glossary (
    id INTEGER PRIMARY KEY,
    term TEXT NOT NULL UNIQUE COLLATE NOCASE,
    definition TEXT NOT NULL,
    author TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE glossary_links (
    term_id INTEGER NOT NULL REFERENCES glossary(id) ON DELETE CASCADE,
    object_id INTEGER NOT NULL REFERENCES objects(id) ON DELETE CASCADE,
    PRIMARY KEY (term_id, object_id)
);

-- rowid = object id * 2 for objects, term id * 2 + 1 for glossary terms.
CREATE VIRTUAL TABLE search_index USING fts5(
    title, body, kind UNINDEXED, source UNINDEXED, ref UNINDEXED,
    tokenize = 'unicode61'
);
"#;

/// A catalog object as stored, with the source it belongs to.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ObjectRow {
    pub id: i64,
    pub source_id: i64,
    pub source: String,
    pub kind: String,
    pub schema: String,
    pub table: String,
    pub column: String,
    pub dropped: bool,
}

impl ObjectRow {
    /// `schema.table`, the name used in join paths and SQL.
    pub fn qualified_table(&self) -> String {
        format!("{}.{}", self.schema, self.table)
    }

    /// The canonical reference: `source`, `source:schema.table` or
    /// `source:schema.table.column`.
    pub fn reference(&self) -> String {
        object_ref(&self.source, &self.schema, &self.table, &self.column)
    }

    pub fn is_table(&self) -> bool {
        self.kind == "table" || self.kind == "view"
    }
}

fn object_ref(source: &str, schema: &str, table: &str, column: &str) -> String {
    match (table.is_empty(), column.is_empty()) {
        (true, _) => source.to_string(),
        (false, true) => format!("{source}:{schema}.{table}"),
        (false, false) => format!("{source}:{schema}.{table}.{column}"),
    }
}

/// One table or view in a source's listing.
#[derive(Debug, Clone, PartialEq)]
pub struct TableEntry {
    /// The object id, which survives syncs.
    pub id: i64,
    pub schema: String,
    pub name: String,
    /// `table` or `view`.
    pub kind: String,
}

/// A registered source, with its sealed connection string.
#[derive(Debug, Clone)]
pub struct SourceRecord {
    pub id: i64,
    pub name: String,
    pub driver: String,
    pub dsn_sealed: Vec<u8>,
    /// Counts applied syncs; a sync applies only over the generation it read.
    pub sync_generation: i64,
}

/// A registered source as shown to people and agents. Never holds the DSN.
#[derive(Debug, Clone, Serialize)]
pub struct SourceSummary {
    pub name: String,
    pub driver: String,
    pub created_at: String,
    pub last_synced_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub tables: i64,
    pub views: i64,
    pub columns: i64,
    pub foreign_keys: i64,
    pub dropped_objects: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SyncReport {
    pub tables: usize,
    pub views: usize,
    pub columns: usize,
    pub foreign_keys: usize,
    pub added: usize,
    pub restored: usize,
    pub dropped: usize,
    /// Tables the driver could not read, kept with an `error` property.
    pub unreadable: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    /// The object id of a table, view, column or database hit; absent for a
    /// glossary term, which has no object.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub kind: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub title: String,
    pub snippet: String,
    pub score: f64,
}

/// What `Store::set_description_if_current` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DescriptionSave {
    /// The description was stored, with this id.
    Saved(i64),
    /// The text is the current one: nothing was written.
    Unchanged,
    /// The approved description is not the expected one: nothing was written.
    /// It carries the approved description the transaction found (none if
    /// there is none), so a caller shows that one and reads nothing again.
    Stale(Option<Description>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Description {
    /// The description row's id, the GUI's edit-form version; not in the JSON.
    #[serde(skip)]
    pub id: i64,
    pub text: String,
    pub author: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Proposal {
    pub id: i64,
    #[serde(rename = "ref")]
    pub reference: String,
    pub text: String,
    pub author: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Note {
    pub id: i64,
    #[serde(rename = "ref")]
    pub reference: String,
    pub text: String,
    pub author: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SampleQuery {
    pub id: i64,
    #[serde(rename = "ref")]
    pub reference: String,
    pub title: String,
    pub sql: String,
    pub author: String,
    pub verified: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ColumnDescription {
    /// The column's object id, for the GUI's edit link; not in the JSON.
    #[serde(skip)]
    pub id: i64,
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    pub primary_key: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dropped: bool,
    /// Driver facts, such as sample stats of a CSV column.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub properties: Option<crate::model::Properties>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ForeignKeyView {
    pub name: String,
    pub from: String,
    pub from_columns: Vec<String>,
    pub to: String,
    pub to_columns: Vec<String>,
    /// The two ends as (schema, table), exact; for callers that must not
    /// split the joined `from` and `to` text. Not part of the JSON.
    #[serde(skip)]
    pub from_end: (String, String),
    #[serde(skip)]
    pub to_end: (String, String),
}

#[derive(Debug, Clone, Serialize)]
pub struct TableDescription {
    #[serde(rename = "ref")]
    pub reference: String,
    pub source: String,
    pub schema: String,
    pub name: String,
    pub kind: String,
    pub dropped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row_estimate: Option<i64>,
    /// Driver facts, such as an S3 object's key, format and size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub properties: Option<crate::model::Properties>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Description>,
    pub columns: Vec<ColumnDescription>,
    pub primary_key: Vec<String>,
    pub foreign_keys_out: Vec<ForeignKeyView>,
    pub foreign_keys_in: Vec<ForeignKeyView>,
    pub pending_proposals: Vec<Proposal>,
    pub notes: Vec<Note>,
    pub sample_queries: Vec<SampleQuery>,
    pub glossary_terms: Vec<String>,
    /// Code linked to the table or its columns, with evidence; discarded
    /// links are left out.
    pub code_links: Vec<LinkView>,
    /// Relations no foreign key declares (such as dbt tests), from or to
    /// this table; discarded ones are left out.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<RelationView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GlossaryEntry {
    pub term: String,
    pub definition: String,
    pub author: String,
    /// `exact` or `fuzzy`.
    #[serde(rename = "match")]
    pub match_kind: String,
    pub linked_objects: Vec<String>,
}

/// A glossary term as stored, for the GUI.
#[derive(Debug, Clone)]
pub struct GlossaryTerm {
    pub id: i64,
    pub term: String,
    pub definition: String,
    pub author: String,
    pub updated_at: String,
}

pub struct Store {
    conn: Connection,
}

impl Store {
    /// Opens (creating when needed) the store at `path`. A new file is
    /// created with mode 0600 in a 0700 directory.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            crate::crypto::create_private_dir(parent)?;
        }
        if !path.exists() {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options
                .open(path)
                .with_context(|| format!("creating store {}", path.display()))?;
        }
        let conn =
            Connection::open(path).with_context(|| format!("opening store {}", path.display()))?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        // Switching a store to WAL while another process opens it can
        // answer "locked" at once, without the busy wait: retry for as long.
        let started = std::time::Instant::now();
        loop {
            match conn.execute_batch("PRAGMA journal_mode = WAL;") {
                Ok(()) => break,
                Err(rusqlite::Error::SqliteFailure(e, _))
                    if e.code == rusqlite::ErrorCode::DatabaseBusy
                        && started.elapsed() < std::time::Duration::from_secs(5) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => return Err(e.into()),
            }
        }
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            bail!("store was created by a newer schemacard (schema {version})");
        }
        if version < SCHEMA_VERSION {
            migrate(&conn)?;
        }
        Ok(Self { conn })
    }

    fn now(&self) -> Result<String> {
        now(&self.conn)
    }

    // ----- sources -----

    /// Registers a source and its database object. Fails if the name is taken.
    pub fn add_source(&mut self, name: &str, driver: &str, dsn_sealed: &[u8]) -> Result<i64> {
        validate_source_name(name)?;
        let now = self.now()?;
        let tx = self.conn.transaction()?;
        let exists: bool = tx
            .query_row("SELECT 1 FROM sources WHERE name = ?1", [name], |_| Ok(()))
            .optional()?
            .is_some();
        if exists {
            bail!("a source named {name} already exists");
        }
        tx.execute(
            "INSERT INTO sources (name, driver, dsn_sealed, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![name, driver, dsn_sealed, now],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO objects (source_id, kind, first_seen_at) VALUES (?1, 'database', ?2)",
            params![id, now],
        )?;
        let object_id = tx.last_insert_rowid();
        reindex_object(&tx, object_id)?;
        tx.commit()?;
        Ok(id)
    }

    /// Removes a source and everything attached to it. Returns false if absent.
    pub fn remove_source(&mut self, name: &str) -> Result<bool> {
        let tx = self.conn.transaction()?;
        let removed = tx.execute("DELETE FROM sources WHERE name = ?1", [name])? > 0;
        if removed {
            tx.execute("DELETE FROM search_index WHERE source = ?1", [name])?;
            let terms: Vec<i64> = collect(&tx, "SELECT id FROM glossary", [], |r| r.get(0))?;
            for term in terms {
                reindex_term(&tx, term)?;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    pub fn source(&self, name: &str) -> Result<Option<SourceRecord>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, name, driver, dsn_sealed, sync_generation FROM sources WHERE name = ?1",
                [name],
                |r| {
                    Ok(SourceRecord {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        driver: r.get(2)?,
                        dsn_sealed: r.get(3)?,
                        sync_generation: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn source_names(&self) -> Result<Vec<String>> {
        collect(
            &self.conn,
            "SELECT name FROM sources ORDER BY name",
            [],
            |r| r.get(0),
        )
    }

    pub fn sources(&self) -> Result<Vec<SourceSummary>> {
        collect(
            &self.conn,
            "SELECT s.name, s.driver, s.created_at, s.last_synced_at,
                (SELECT d.body FROM objects o JOIN descriptions d ON d.object_id = o.id
                  WHERE o.source_id = s.id AND o.kind = 'database' AND d.status = 'approved'
                  ORDER BY d.id DESC LIMIT 1),
                (SELECT count(*) FROM objects WHERE source_id = s.id AND kind = 'table' AND dropped_at IS NULL),
                (SELECT count(*) FROM objects WHERE source_id = s.id AND kind = 'view' AND dropped_at IS NULL),
                (SELECT count(*) FROM objects WHERE source_id = s.id AND kind = 'column' AND dropped_at IS NULL),
                (SELECT count(*) FROM foreign_keys WHERE source_id = s.id),
                (SELECT count(*) FROM objects WHERE source_id = s.id AND dropped_at IS NOT NULL)
             FROM sources s ORDER BY s.name",
            [],
            |r| {
                Ok(SourceSummary {
                    name: r.get(0)?,
                    driver: r.get(1)?,
                    created_at: r.get(2)?,
                    last_synced_at: r.get(3)?,
                    description: r.get(4)?,
                    tables: r.get(5)?,
                    views: r.get(6)?,
                    columns: r.get(7)?,
                    foreign_keys: r.get(8)?,
                    dropped_objects: r.get(9)?,
                })
            },
        )
    }

    /// The live (not dropped) tables and views of one source, by schema then
    /// name. A source that does not exist has none.
    pub fn live_tables(&self, source: &str) -> Result<Vec<TableEntry>> {
        collect(
            &self.conn,
            "SELECT o.id, o.schema_name, o.table_name, o.kind
             FROM objects o JOIN sources s ON s.id = o.source_id
             WHERE s.name = ?1 AND o.kind IN ('table', 'view') AND o.dropped_at IS NULL
             ORDER BY o.schema_name, o.table_name",
            [source],
            |r| {
                Ok(TableEntry {
                    id: r.get(0)?,
                    schema: r.get(1)?,
                    name: r.get(2)?,
                    kind: r.get(3)?,
                })
            },
        )
    }

    /// The id of the table or view with exactly this schema and name in a
    /// source, a live one before a dropped one. No name is split or
    /// matched loosely, so a name holding dots or blanks is found as stored.
    pub fn table_id(&self, source_id: i64, schema: &str, table: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM objects
                 WHERE source_id = ?1 AND schema_name = ?2 AND table_name = ?3
                   AND kind IN ('table', 'view')
                 ORDER BY dropped_at IS NOT NULL, id LIMIT 1",
                params![source_id, schema, table],
                |r| r.get(0),
            )
            .optional()?)
    }

    // ----- sync -----

    /// Applies a fresh snapshot to a source. Objects keep their ids (and so
    /// their descriptions, notes and links) across syncs; objects missing
    /// from the snapshot are flagged as dropped, and come back if they reappear.
    ///
    /// `read_generation` is the source's `sync_generation` when the sync
    /// started. If another sync was applied since, this one is refused, so
    /// an older snapshot never overwrites a newer one. Tables and columns
    /// with empty names are skipped: the empty name marks a table's own row.
    pub fn apply_snapshot(
        &mut self,
        source_id: i64,
        read_generation: i64,
        snapshot: &Snapshot,
    ) -> Result<SyncReport> {
        let now = self.now()?;
        let tx = self.conn.transaction()?;
        let generation: Option<i64> = tx
            .query_row(
                "UPDATE sources SET sync_generation = sync_generation + 1, last_synced_at = ?2
                 WHERE id = ?1 AND sync_generation = ?3 RETURNING sync_generation",
                params![source_id, now, read_generation],
                |r| r.get(0),
            )
            .optional()?;
        let Some(generation) = generation else {
            let exists: bool = tx
                .query_row("SELECT 1 FROM sources WHERE id = ?1", [source_id], |_| {
                    Ok(())
                })
                .optional()?
                .is_some();
            if !exists {
                bail!("the source was removed while it was being synced");
            }
            bail!("another sync of this source finished first; run sync again");
        };
        tx.execute(
            "UPDATE objects SET seen_generation = ?2 WHERE source_id = ?1 AND kind = 'database'",
            params![source_id, generation],
        )?;

        let mut report = SyncReport::default();
        for table in &snapshot.tables {
            if table.schema.is_empty() || table.name.is_empty() {
                tracing::warn!("skipping a table with an empty schema or name");
                continue;
            }
            match table.kind {
                crate::model::TableKind::Table => report.tables += 1,
                crate::model::TableKind::View => report.views += 1,
            }
            if table.properties.contains_key("error") {
                report.unreadable += 1;
            }
            let row = ObjectFields {
                kind: table.kind.as_str(),
                schema: &table.schema,
                table: &table.name,
                column: "",
                data_type: None,
                nullable: None,
                default: None,
                ordinal: None,
                pk_position: None,
                row_estimate: table.row_estimate,
                properties: properties_json(&table.properties)?,
            };
            upsert_object(&tx, source_id, generation, &now, &row, &mut report)?;
            for column in &table.columns {
                if column.name.is_empty() {
                    tracing::warn!("skipping a column with an empty name in {}", table.name);
                    continue;
                }
                report.columns += 1;
                let pk_position = table
                    .primary_key
                    .iter()
                    .position(|c| c == &column.name)
                    .map(|p| p as i64 + 1);
                let row = ObjectFields {
                    kind: "column",
                    schema: &table.schema,
                    table: &table.name,
                    column: &column.name,
                    data_type: Some(&column.data_type),
                    nullable: Some(column.nullable),
                    default: column.default.as_deref(),
                    ordinal: Some(column.ordinal),
                    pk_position,
                    row_estimate: None,
                    properties: properties_json(&column.properties)?,
                };
                upsert_object(&tx, source_id, generation, &now, &row, &mut report)?;
            }
        }
        report.dropped = tx.execute(
            "UPDATE objects SET dropped_at = ?3
             WHERE source_id = ?1 AND seen_generation <> ?2 AND dropped_at IS NULL",
            params![source_id, generation, now],
        )?;

        tx.execute("DELETE FROM foreign_keys WHERE source_id = ?1", [source_id])?;
        for fk in &snapshot.foreign_keys {
            tx.execute(
                "INSERT INTO foreign_keys (source_id, name, from_schema, from_table, from_columns,
                     to_schema, to_table, to_columns)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    source_id,
                    fk.name,
                    fk.from_schema,
                    fk.from_table,
                    serde_json::to_string(&fk.from_columns)?,
                    fk.to_schema,
                    fk.to_table,
                    serde_json::to_string(&fk.to_columns)?,
                ],
            )?;
        }
        report.foreign_keys = snapshot.foreign_keys.len();

        let ids: Vec<i64> = collect(
            &tx,
            "SELECT id FROM objects WHERE source_id = ?1",
            [source_id],
            |r| r.get(0),
        )?;
        for id in ids {
            reindex_object(&tx, id)?;
        }
        tx.commit()?;
        Ok(report)
    }

    pub fn foreign_keys(&self, source_id: i64) -> Result<Vec<ForeignKey>> {
        let rows: Vec<(String, String, String, String, String, String, String)> = collect(
            &self.conn,
            "SELECT name, from_schema, from_table, from_columns, to_schema, to_table, to_columns
             FROM foreign_keys WHERE source_id = ?1 ORDER BY id",
            [source_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )?;
        rows.into_iter()
            .map(|(name, fs, ft, fc, ts, tt, tc)| {
                Ok(ForeignKey {
                    name,
                    from_schema: fs,
                    from_table: ft,
                    from_columns: serde_json::from_str(&fc)?,
                    to_schema: ts,
                    to_table: tt,
                    to_columns: serde_json::from_str(&tc)?,
                })
            })
            .collect()
    }

    // ----- resolving references -----

    /// Resolves a reference to one object.
    ///
    /// `path` is `table`, `schema.table`, `table.column` or
    /// `schema.table.column`, optionally prefixed by `source:`. An empty path
    /// names the source's database. `source` narrows the search when given.
    /// Matching ignores case when no exact-case match exists; an object still
    /// present wins over a dropped one; anything still ambiguous, such as a
    /// path that reads both as a table and as a column, is an error.
    ///
    /// Names may themselves hold `.` or `:` (both are legal quoted
    /// identifiers): a prefix counts as a source only when such a source
    /// exists, and every way of splitting the dotted parts into schema,
    /// table and column is tried; an empty part never stands alone for a
    /// schema or a column. A path has at most [`MAX_REFERENCE_PARTS`] parts,
    /// which bounds the number of splits, so a name with more dots than that
    /// cannot be named.
    pub fn resolve(&self, source: Option<&str>, path: &str) -> Result<ObjectRow> {
        self.resolve_as(source, path, false)
    }

    fn resolve_as(&self, source: Option<&str>, path: &str, tables_only: bool) -> Result<ObjectRow> {
        let source = source.map(str::trim).filter(|s| !s.is_empty());
        if let Some(name) = source
            && self.source(name)?.is_none()
        {
            bail!("no source named {name}");
        }
        let (source, path) = match path.split_once(':') {
            Some((prefix, rest)) if self.source(prefix)?.is_some() => match source {
                Some(given) if given != prefix => {
                    bail!("{path:?} names source {prefix}, but source {given} was given")
                }
                _ => (Some(prefix), rest),
            },
            _ => (source, path),
        };
        let path = path.trim();
        if path.is_empty() {
            let name = match source {
                Some(name) => name.to_string(),
                None => {
                    let names = self.source_names()?;
                    match names.as_slice() {
                        [only] => only.clone(),
                        _ => bail!("name a source: {}", names.join(", ")),
                    }
                }
            };
            return self
                .objects_where("s.name = ?1 AND o.kind = 'database'", &[&name])?
                .into_iter()
                .next()
                .ok_or_else(|| anyhow!("no source named {name}"));
        }

        if path.len() > MAX_REFERENCE_LEN {
            bail!("reference is longer than {MAX_REFERENCE_LEN} bytes");
        }
        if path.split('.').count() > MAX_REFERENCE_PARTS {
            bail!("reference {path:?} has more than {MAX_REFERENCE_PARTS} dot-separated parts");
        }
        let src = source.unwrap_or("");
        let readings: Vec<Reading> = readings(path)
            .into_iter()
            .filter(|r| !tables_only || r.column.is_empty())
            .collect();
        let mut candidates: Vec<ObjectRow> = Vec::new();
        for r in &readings {
            let found = self.objects_where(
                "(?1 = '' OR s.name = ?1) AND o.kind <> 'database'
                 AND (?2 IS NULL OR o.schema_name = ?2 COLLATE NOCASE)
                 AND o.table_name = ?3 COLLATE NOCASE AND o.column_name = ?4 COLLATE NOCASE",
                &[&src, &r.schema, &r.table, &r.column],
            )?;
            for object in found {
                if !candidates.iter().any(|c| c.id == object.id) {
                    candidates.push(object);
                }
            }
        }
        pick_one(candidates, &readings, path)
    }

    /// Resolves the far end of a join from `from`. With no source given, it
    /// is looked up in `from`'s source unless it names its own source; a
    /// table in another source is an error, since joins stay in one source.
    pub fn resolve_join_target(
        &self,
        source: Option<&str>,
        from: &ObjectRow,
        to: &str,
    ) -> Result<ObjectRow> {
        let source = source.map(str::trim).filter(|s| !s.is_empty());
        let names_own_source = match to.split_once(':') {
            Some((prefix, _)) => self.source(prefix)?.is_some(),
            None => false,
        };
        let look_in = match source {
            Some(given) => Some(given),
            None if names_own_source => None,
            None => Some(from.source.as_str()),
        };
        let to = self.resolve_table(look_in, to)?;
        if from.source != to.source {
            bail!(
                "{} and {} are in different sources; a join stays in one source",
                from.reference(),
                to.reference()
            );
        }
        Ok(to)
    }

    /// Resolves a reference that must name a table or view.
    pub fn resolve_table(&self, source: Option<&str>, table: &str) -> Result<ObjectRow> {
        let object = self.resolve_as(source, table, true)?;
        if !object.is_table() {
            bail!(
                "{} is a {}, not a table or view",
                object.reference(),
                object.kind
            );
        }
        Ok(object)
    }

    /// The quoting dialect of the source an object belongs to, chosen from its driver.
    pub fn join_dialect(&self, object: &ObjectRow) -> Result<crate::joinpath::Dialect> {
        let source = self
            .source(&object.source)?
            .with_context(|| format!("source {} is not registered", object.source))?;
        Ok(crate::joinpath::Dialect::from_driver(&source.driver))
    }

    /// Resolves a table, or a column of it when `column` is given, or the
    /// source's database when `table` is empty.
    pub fn resolve_target(
        &self,
        source: Option<&str>,
        table: Option<&str>,
        column: Option<&str>,
    ) -> Result<ObjectRow> {
        let table = table.unwrap_or("").trim();
        match column.map(str::trim).filter(|c| !c.is_empty()) {
            None => self.resolve(source, table),
            Some(column) => {
                if table.is_empty() {
                    bail!("a column needs its table");
                }
                let parent = self.resolve_table(source, table)?;
                let found = self.objects_where(
                    "o.source_id = ?1 AND o.schema_name = ?2 AND o.table_name = ?3
                     AND o.kind = 'column' AND o.column_name = ?4 COLLATE NOCASE",
                    &[&parent.source_id, &parent.schema, &parent.table, &column],
                )?;
                let reading = Reading {
                    schema: Some(parent.schema.clone()),
                    table: parent.table.clone(),
                    column: column.to_string(),
                };
                pick_one(found, &[reading], column)
            }
        }
    }

    fn objects_where(
        &self,
        condition: &str,
        args: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<ObjectRow>> {
        let sql = format!(
            "SELECT o.id, o.source_id, s.name, o.kind, o.schema_name, o.table_name, o.column_name,
                    o.dropped_at IS NOT NULL
             FROM objects o JOIN sources s ON s.id = o.source_id
             WHERE {condition}
             ORDER BY s.name, o.schema_name, o.table_name, o.ordinal, o.column_name"
        );
        collect(&self.conn, &sql, args, object_row)
    }

    fn object(&self, id: i64) -> Result<ObjectRow> {
        self.objects_where("o.id = ?1", &[&id])?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("object {id} not found"))
    }

    // ----- meaning -----

    /// Records an approved description written by a person; it replaces the
    /// current one.
    pub fn set_description(&mut self, object_id: i64, text: &str, author: &str) -> Result<i64> {
        let text = non_empty(text, "description")?;
        let author = non_empty(author, "author")?;
        let now = self.now()?;
        // One transaction: the earlier description is superseded only if
        // the new one is stored.
        let tx = self.conn.transaction()?;
        let id = store_description(&tx, object_id, text, author, &now)?;
        tx.commit()?;
        Ok(id)
    }

    /// Like `set_description`, but only if `expected` (the id of the
    /// approved description the caller saw, none for no approved one) is still
    /// the current one, and not when the text is already the current one. The
    /// check and the write are one write-locking transaction, so another
    /// process cannot commit between them.
    pub fn set_description_if_current(
        &mut self,
        object_id: i64,
        expected: Option<i64>,
        text: &str,
        author: &str,
    ) -> Result<DescriptionSave> {
        let now = self.now()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = current_description(&tx, object_id)?;
        if current.as_ref().map(|d| d.id) != expected {
            return Ok(DescriptionSave::Stale(current));
        }
        if current.is_some_and(|d| d.text == text.trim()) {
            return Ok(DescriptionSave::Unchanged);
        }
        let text = non_empty(text, "description")?;
        let author = non_empty(author, "author")?;
        let id = store_description(&tx, object_id, text, author, &now)?;
        tx.commit()?;
        Ok(DescriptionSave::Saved(id))
    }

    /// Records a description proposed by an agent, waiting for review.
    pub fn propose_description(&mut self, object_id: i64, text: &str, author: &str) -> Result<i64> {
        let text = non_empty(text, "description")?;
        let author = non_empty(author, "author")?;
        let now = self.now()?;
        self.conn.execute(
            "INSERT INTO descriptions (object_id, body, status, author, created_at)
             VALUES (?1, ?2, 'proposed', ?3, ?4)",
            params![object_id, text, author, now],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Approves or rejects a proposed description.
    pub fn review(&mut self, proposal_id: i64, approve: bool) -> Result<()> {
        let now = self.now()?;
        let tx = self.conn.transaction()?;
        let found: Option<(i64, String)> = tx
            .query_row(
                "SELECT object_id, status FROM descriptions WHERE id = ?1",
                [proposal_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((object_id, status)) = found else {
            bail!("no proposal with id {proposal_id}");
        };
        if status != "proposed" {
            bail!("proposal {proposal_id} is already {status}");
        }
        if approve {
            tx.execute(
                "UPDATE descriptions SET status = 'superseded'
                 WHERE object_id = ?1 AND status = 'approved'",
                [object_id],
            )?;
        }
        tx.execute(
            "UPDATE descriptions SET status = ?2, reviewed_at = ?3 WHERE id = ?1",
            params![
                proposal_id,
                if approve { "approved" } else { "rejected" },
                now
            ],
        )?;
        reindex_object(&tx, object_id)?;
        tx.commit()?;
        Ok(())
    }

    /// The object a description row, of any status, is for; none for an id no
    /// description has.
    pub fn description_object_id(&self, description_id: i64) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT object_id FROM descriptions WHERE id = ?1",
                [description_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Proposals waiting for review, oldest first.
    pub fn pending_proposals(&self) -> Result<Vec<Proposal>> {
        self.proposals_where("1 = 1", &[])
    }

    fn proposals_where(
        &self,
        condition: &str,
        args: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<Proposal>> {
        let sql = format!(
            "SELECT d.id, s.name, o.schema_name, o.table_name, o.column_name, d.body, d.author, d.created_at
             FROM descriptions d JOIN objects o ON o.id = d.object_id JOIN sources s ON s.id = o.source_id
             WHERE d.status = 'proposed' AND {condition} ORDER BY d.id"
        );
        collect(&self.conn, &sql, args, |r| {
            Ok(Proposal {
                id: r.get(0)?,
                reference: object_ref(
                    &r.get::<_, String>(1)?,
                    &r.get::<_, String>(2)?,
                    &r.get::<_, String>(3)?,
                    &r.get::<_, String>(4)?,
                ),
                text: r.get(5)?,
                author: r.get(6)?,
                created_at: r.get(7)?,
            })
        })
    }

    pub fn add_note(&mut self, object_id: i64, text: &str, author: &str) -> Result<i64> {
        let text = non_empty(text, "note")?;
        let author = non_empty(author, "author")?;
        let now = self.now()?;
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO notes (object_id, body, author, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![object_id, text, author, now],
        )?;
        let id = tx.last_insert_rowid();
        reindex_object(&tx, object_id)?;
        tx.commit()?;
        Ok(id)
    }

    pub fn add_sample_query(
        &mut self,
        object_id: i64,
        title: &str,
        sql: &str,
        author: &str,
        verified: bool,
    ) -> Result<i64> {
        let title = non_empty(title, "title")?;
        let sql = non_empty(sql, "sql")?;
        let author = non_empty(author, "author")?;
        let now = self.now()?;
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO sample_queries (object_id, title, sql, author, verified, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![object_id, title, sql, author, verified, now],
        )?;
        let id = tx.last_insert_rowid();
        reindex_object(&tx, object_id)?;
        tx.commit()?;
        Ok(id)
    }

    /// Adds a glossary term or updates its definition, and links it to objects.
    pub fn glossary_upsert(
        &mut self,
        term: &str,
        definition: &str,
        author: &str,
        links: &[i64],
    ) -> Result<i64> {
        Ok(self
            .glossary_save(term, definition, author, links, true)?
            .expect("an upsert always yields an id"))
    }

    /// Adds a glossary term and links it, never overwriting: a term that
    /// already exists (ignoring case) is left untouched, nothing is written
    /// and the answer is `None`. The check and the insert are one statement
    /// in one transaction, so a term added in between is never replaced.
    pub fn glossary_add(
        &mut self,
        term: &str,
        definition: &str,
        author: &str,
        links: &[i64],
    ) -> Result<Option<i64>> {
        self.glossary_save(term, definition, author, links, false)
    }

    /// The insert, links and reindex that `glossary_upsert` and
    /// `glossary_add` share; `overwrite` says what an existing term does.
    fn glossary_save(
        &mut self,
        term: &str,
        definition: &str,
        author: &str,
        links: &[i64],
        overwrite: bool,
    ) -> Result<Option<i64>> {
        let term = non_empty(term, "term")?;
        let definition = non_empty(definition, "definition")?;
        let author = non_empty(author, "author")?;
        let now = self.now()?;
        let on_conflict = if overwrite {
            "DO UPDATE SET definition = excluded.definition,
                 author = excluded.author, updated_at = excluded.updated_at"
        } else {
            "DO NOTHING"
        };
        let tx = self.conn.transaction()?;
        let id: Option<i64> = tx
            .query_row(
                &format!(
                    "INSERT INTO glossary (term, definition, author, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?4)
                     ON CONFLICT (term) {on_conflict}
                     RETURNING id"
                ),
                params![term, definition, author, now],
                |r| r.get(0),
            )
            .optional()?;
        let Some(id) = id else {
            return Ok(None);
        };
        for object_id in links {
            tx.execute(
                "INSERT OR IGNORE INTO glossary_links (term_id, object_id) VALUES (?1, ?2)",
                params![id, object_id],
            )?;
            reindex_object(&tx, *object_id)?;
        }
        reindex_term(&tx, id)?;
        tx.commit()?;
        Ok(Some(id))
    }

    /// Looks a term up: exact matches (ignoring case) first, then fuzzy ones
    /// from the full-text index and substring matches.
    pub fn glossary_lookup(&self, term: &str, limit: usize) -> Result<Vec<GlossaryEntry>> {
        // An empty needle would be a substring of every term.
        let term = non_empty(term, "term")?;
        let mut ids: Vec<(i64, &str)> = Vec::new();
        if let Some(id) = self
            .conn
            .query_row("SELECT id FROM glossary WHERE term = ?1", [term], |r| {
                r.get(0)
            })
            .optional()?
        {
            ids.push((id, "exact"));
        }
        let mut fuzzy: Vec<i64> = Vec::new();
        for any in [false, true] {
            if let Some(q) = fts_query(term, any) {
                fuzzy.extend(collect(
                    &self.conn,
                    "SELECT rowid / 2 FROM search_index
                     WHERE search_index MATCH ?1 AND kind = 'term' ORDER BY rank LIMIT ?2",
                    params![q, limit as i64],
                    |r| r.get::<_, i64>(0),
                )?);
            }
        }
        fuzzy.extend(collect(
            &self.conn,
            "SELECT id FROM glossary WHERE instr(lower(term), lower(?1)) > 0
                 OR instr(lower(?1), lower(term)) > 0 ORDER BY length(term) LIMIT ?2",
            params![term, limit as i64],
            |r| r.get::<_, i64>(0),
        )?);
        for id in fuzzy {
            if !ids.iter().any(|(seen, _)| *seen == id) {
                ids.push((id, "fuzzy"));
            }
        }
        ids.truncate(limit);
        ids.into_iter()
            .map(|(id, kind)| self.glossary_entry(id, kind))
            .collect()
    }

    /// Every glossary term, A to Z ignoring case.
    pub fn glossary_terms(&self) -> Result<Vec<GlossaryTerm>> {
        collect(
            &self.conn,
            "SELECT id, term, definition, author, updated_at FROM glossary ORDER BY term, id",
            [],
            glossary_term_row,
        )
    }

    /// The term spelled exactly as given, ignoring case (never a fuzzy
    /// match, unlike `glossary_lookup`).
    pub fn glossary_term(&self, term: &str) -> Result<Option<GlossaryTerm>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, term, definition, author, updated_at FROM glossary WHERE term = ?1",
                [term],
                glossary_term_row,
            )
            .optional()?)
    }

    /// The objects a term is linked to, dropped ones included.
    pub fn glossary_linked(&self, term_id: i64) -> Result<Vec<ObjectRow>> {
        self.objects_where(
            "o.id IN (SELECT object_id FROM glossary_links WHERE term_id = ?1)",
            &[&term_id],
        )
    }

    fn glossary_entry(&self, id: i64, match_kind: &str) -> Result<GlossaryEntry> {
        let (term, definition, author): (String, String, String) = self.conn.query_row(
            "SELECT term, definition, author FROM glossary WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let linked_objects = self
            .objects_where(
                "o.id IN (SELECT object_id FROM glossary_links WHERE term_id = ?1)",
                &[&id],
            )?
            .iter()
            .map(|o| {
                if o.dropped {
                    format!("{} (dropped)", o.reference())
                } else {
                    o.reference()
                }
            })
            .collect();
        Ok(GlossaryEntry {
            term,
            definition,
            author,
            match_kind: match_kind.to_string(),
            linked_objects,
        })
    }

    // ----- search -----

    /// Full-text search over the catalog, best matches first. Every word of
    /// the query must match (as a prefix); when nothing does, any word may.
    pub fn search(
        &self,
        query: &str,
        source: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        self.search_marked(query, source, limit, "[", "]")
    }

    /// `search` with the given markers around the matched words of each
    /// snippet. A caller that must tell a marker from catalog text passes
    /// markers the text cannot hold (the GUI builds them from a random nonce).
    pub fn search_marked(
        &self,
        query: &str,
        source: Option<&str>,
        limit: usize,
        open: &str,
        close: &str,
    ) -> Result<Vec<SearchHit>> {
        let source = source.map(str::trim).filter(|s| !s.is_empty());
        if let Some(name) = source
            && self.source(name)?.is_none()
        {
            bail!("no source named {name}");
        }
        if fts_query(query, false).is_none() {
            bail!("give at least one word or number to search for");
        }
        for any in [false, true] {
            let Some(q) = fts_query(query, any) else {
                return Ok(Vec::new());
            };
            let hits = collect(
                &self.conn,
                "SELECT kind, ref, title,
                        snippet(search_index, 1, ?4, ?5, '…', 12),
                        bm25(search_index, 5.0, 1.0)
                          * CASE WHEN kind = 'column' THEN 1.0 ELSE 1.5 END AS weighted,
                        rowid
                 FROM search_index
                 WHERE search_index MATCH ?1 AND (?2 = '' OR source = ?2 OR kind = 'term')
                 ORDER BY weighted LIMIT ?3",
                params![q, source.unwrap_or(""), limit as i64, open, close],
                |r| {
                    let kind: String = r.get(0)?;
                    let rowid: i64 = r.get(5)?;
                    Ok(SearchHit {
                        id: (kind != "term").then_some(rowid / 2),
                        kind,
                        reference: r.get(1)?,
                        title: r.get(2)?,
                        snippet: r.get(3)?,
                        score: -r.get::<_, f64>(4)?,
                    })
                },
            )?;
            if !hits.is_empty() {
                return Ok(hits);
            }
        }
        Ok(Vec::new())
    }

    // ----- describe -----

    pub fn describe_table(&self, table: &ObjectRow) -> Result<TableDescription> {
        if !table.is_table() {
            bail!("{} is not a table or view", table.reference());
        }
        let (row_estimate, properties): (Option<i64>, Option<String>) = self.conn.query_row(
            "SELECT row_estimate, properties FROM objects WHERE id = ?1",
            [table.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        type ColumnRow = (
            i64,
            String,
            Option<String>,
            Option<bool>,
            Option<String>,
            Option<i64>,
            bool,
            Option<String>,
        );
        let column_rows: Vec<ColumnRow> = collect(
            &self.conn,
            "SELECT id, column_name, data_type, nullable, default_value, pk_position, dropped_at IS NOT NULL,
                    properties
             FROM objects WHERE source_id = ?1 AND schema_name = ?2 AND table_name = ?3
               AND kind = 'column'
             ORDER BY dropped_at IS NOT NULL, ordinal",
            params![table.source_id, table.schema, table.table],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            },
        )?;
        let mut primary_key: Vec<(i64, String)> = Vec::new();
        let mut columns = Vec::new();
        let mut object_ids = vec![table.id];
        for (id, name, data_type, nullable, default, pk, dropped, column_properties) in column_rows
        {
            object_ids.push(id);
            if let (Some(pos), false) = (pk, dropped) {
                primary_key.push((pos, name.clone()));
            }
            columns.push(ColumnDescription {
                id,
                description: self.current_description(id)?.map(|d| d.text),
                name,
                data_type: data_type.unwrap_or_default(),
                nullable: nullable.unwrap_or(true),
                default,
                // Same rule as the primary_key list: dropped columns are not in it.
                primary_key: pk.is_some() && !dropped,
                dropped,
                properties: parse_properties(column_properties),
            });
        }
        primary_key.sort();

        let (mut foreign_keys_out, mut foreign_keys_in) = (Vec::new(), Vec::new());
        for fk in self.foreign_keys(table.source_id)? {
            // Exact (schema, table) equality: the joined text is for display only.
            let out = fk.from_schema == table.schema && fk.from_table == table.table;
            let into = fk.to_schema == table.schema && fk.to_table == table.table;
            if !out && !into {
                continue;
            }
            let view = ForeignKeyView {
                name: fk.name,
                from: format!("{}.{}", fk.from_schema, fk.from_table),
                from_columns: fk.from_columns,
                to: format!("{}.{}", fk.to_schema, fk.to_table),
                to_columns: fk.to_columns,
                from_end: (fk.from_schema, fk.from_table),
                to_end: (fk.to_schema, fk.to_table),
            };
            if out {
                foreign_keys_out.push(view.clone());
            }
            if into {
                foreign_keys_in.push(view);
            }
        }

        let ids = object_ids
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let ids_condition = format!("o.id IN ({ids})");
        let notes = collect(
            &self.conn,
            &format!(
                "SELECT n.id, s.name, o.schema_name, o.table_name, o.column_name, n.body, n.author, n.created_at
                 FROM notes n JOIN objects o ON o.id = n.object_id JOIN sources s ON s.id = o.source_id
                 WHERE {ids_condition} ORDER BY n.id"
            ),
            [],
            |r| {
                Ok(Note {
                    id: r.get(0)?,
                    reference: object_ref(&r.get::<_, String>(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?),
                    text: r.get(5)?,
                    author: r.get(6)?,
                    created_at: r.get(7)?,
                })
            },
        )?;
        let sample_queries = collect(
            &self.conn,
            &format!(
                "SELECT q.id, s.name, o.schema_name, o.table_name, o.column_name, q.title, q.sql,
                        q.author, q.verified, q.created_at
                 FROM sample_queries q JOIN objects o ON o.id = q.object_id JOIN sources s ON s.id = o.source_id
                 WHERE {ids_condition} ORDER BY q.verified DESC, q.id"
            ),
            [],
            |r| {
                Ok(SampleQuery {
                    id: r.get(0)?,
                    reference: object_ref(&r.get::<_, String>(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?),
                    title: r.get(5)?,
                    sql: r.get(6)?,
                    author: r.get(7)?,
                    verified: r.get(8)?,
                    created_at: r.get(9)?,
                })
            },
        )?;
        let glossary_terms = collect(
            &self.conn,
            &format!(
                "SELECT DISTINCT g.term FROM glossary g
                 JOIN glossary_links l ON l.term_id = g.id JOIN objects o ON o.id = l.object_id
                 WHERE {ids_condition} ORDER BY g.term"
            ),
            [],
            |r| r.get(0),
        )?;

        Ok(TableDescription {
            reference: table.reference(),
            source: table.source.clone(),
            schema: table.schema.clone(),
            name: table.table.clone(),
            kind: table.kind.clone(),
            dropped: table.dropped,
            row_estimate,
            properties: parse_properties(properties),
            description: self.current_description(table.id)?,
            columns,
            primary_key: primary_key.into_iter().map(|(_, n)| n).collect(),
            foreign_keys_out,
            foreign_keys_in,
            pending_proposals: self.proposals_where(&ids_condition, &[])?,
            notes,
            sample_queries,
            glossary_terms,
            code_links: self.links_of(&ids_condition)?,
            relations: self.relations_of(table)?,
        })
    }

    /// The approved description of an object, if any.
    pub fn current_description(&self, object_id: i64) -> Result<Option<Description>> {
        current_description(&self.conn, object_id)
    }

    /// The object behind an id, for callers holding one from a write.
    pub fn object_by_id(&self, id: i64) -> Result<ObjectRow> {
        self.object(id)
    }
}

/// Applies the migrations the store lacks. The write lock is taken first
/// (`BEGIN IMMEDIATE`) and the version read again under it, so two
/// processes opening an old store at once never apply one migration twice.
fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let applied = (|| -> Result<()> {
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            bail!("store was created by a newer schemacard (schema {version})");
        }
        for (index, migration) in MIGRATIONS.iter().enumerate() {
            let target = index as i64 + 1;
            if version < target {
                conn.execute_batch(migration)?;
                conn.execute_batch(&format!("PRAGMA user_version = {target}"))?;
            }
        }
        Ok(())
    })();
    match applied {
        Ok(()) => Ok(conn.execute_batch("COMMIT")?),
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

struct ObjectFields<'a> {
    kind: &'a str,
    schema: &'a str,
    table: &'a str,
    column: &'a str,
    data_type: Option<&'a str>,
    nullable: Option<bool>,
    default: Option<&'a str>,
    ordinal: Option<i64>,
    pk_position: Option<i64>,
    row_estimate: Option<i64>,
    /// JSON object text, or `None` when the driver reported none.
    properties: Option<String>,
}

/// The stored properties; text that is not a JSON object reads as none.
fn parse_properties(text: Option<String>) -> Option<crate::model::Properties> {
    text.and_then(|t| serde_json::from_str(&t).ok())
}

fn properties_json(properties: &crate::model::Properties) -> Result<Option<String>> {
    if properties.is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::to_string(properties)?))
}

fn upsert_object(
    tx: &Transaction<'_>,
    source_id: i64,
    generation: i64,
    now: &str,
    f: &ObjectFields<'_>,
    report: &mut SyncReport,
) -> Result<()> {
    let existing: Option<(i64, bool)> = tx
        .query_row(
            "SELECT id, dropped_at IS NOT NULL FROM objects
             WHERE source_id = ?1 AND schema_name = ?2 AND table_name = ?3 AND column_name = ?4",
            params![source_id, f.schema, f.table, f.column],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match existing {
        Some((id, was_dropped)) => {
            if was_dropped {
                report.restored += 1;
            }
            tx.execute(
                "UPDATE objects SET kind = ?2, data_type = ?3, nullable = ?4, default_value = ?5,
                     ordinal = ?6, pk_position = ?7, row_estimate = ?8, seen_generation = ?9,
                     dropped_at = NULL, properties = ?10
                 WHERE id = ?1",
                params![
                    id,
                    f.kind,
                    f.data_type,
                    f.nullable,
                    f.default,
                    f.ordinal,
                    f.pk_position,
                    f.row_estimate,
                    generation,
                    f.properties
                ],
            )?;
        }
        None => {
            report.added += 1;
            tx.execute(
                "INSERT INTO objects (source_id, kind, schema_name, table_name, column_name, data_type,
                     nullable, default_value, ordinal, pk_position, row_estimate, seen_generation,
                     first_seen_at, properties)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    source_id,
                    f.kind,
                    f.schema,
                    f.table,
                    f.column,
                    f.data_type,
                    f.nullable,
                    f.default,
                    f.ordinal,
                    f.pk_position,
                    f.row_estimate,
                    generation,
                    now,
                    f.properties
                ],
            )?;
        }
    }
    Ok(())
}

/// Supersedes the approved description of the object and stores a new one.
fn store_description(
    tx: &Transaction,
    object_id: i64,
    text: &str,
    author: &str,
    now: &str,
) -> Result<i64> {
    tx.execute(
        "UPDATE descriptions SET status = 'superseded'
         WHERE object_id = ?1 AND status = 'approved'",
        [object_id],
    )?;
    tx.execute(
        "INSERT INTO descriptions (object_id, body, status, author, created_at, reviewed_at)
         VALUES (?1, ?2, 'approved', ?3, ?4, ?4)",
        params![object_id, text, author, now],
    )?;
    let id = tx.last_insert_rowid();
    reindex_object(tx, object_id)?;
    Ok(id)
}

/// Rewrites the search row of one object. Dropped objects leave the index.
fn reindex_object(conn: &Connection, object_id: i64) -> Result<()> {
    conn.execute("DELETE FROM search_index WHERE rowid = ?1", [object_id * 2])?;
    type IndexRow = (String, String, String, String, String, Option<String>, bool);
    let row: Option<IndexRow> = conn
        .query_row(
            "SELECT s.name, o.kind, o.schema_name, o.table_name, o.column_name, o.data_type,
                    o.dropped_at IS NOT NULL
             FROM objects o JOIN sources s ON s.id = o.source_id WHERE o.id = ?1",
            [object_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((source, kind, schema, table, column, data_type, dropped)) = row else {
        return Ok(());
    };
    if dropped {
        return Ok(());
    }
    let reference = object_ref(&source, &schema, &table, &column);
    let title = match kind.as_str() {
        "database" => source.clone(),
        "column" => format!("{schema}.{table}.{column}"),
        _ => format!("{schema}.{table}"),
    };
    let mut body: Vec<String> = vec![kind.clone()];
    // Repeat names with separators as spaces, so `customer_id` also matches "customer".
    for name in [&table, &column] {
        if !name.is_empty() {
            body.push(name.replace(['_', '-'], " "));
        }
    }
    if let Some(data_type) = data_type {
        body.push(data_type);
    }
    if let Some(description) = current_description(conn, object_id)? {
        body.push(description.text);
    }
    body.extend(collect(
        conn,
        "SELECT body FROM notes WHERE object_id = ?1 ORDER BY id",
        [object_id],
        |r| r.get::<_, String>(0),
    )?);
    body.extend(collect(
        conn,
        "SELECT title FROM sample_queries WHERE object_id = ?1 ORDER BY id",
        [object_id],
        |r| r.get::<_, String>(0),
    )?);
    body.extend(collect(
        conn,
        "SELECT g.term FROM glossary g JOIN glossary_links l ON l.term_id = g.id
         WHERE l.object_id = ?1 ORDER BY g.term",
        [object_id],
        |r| r.get::<_, String>(0),
    )?);
    conn.execute(
        "INSERT INTO search_index (rowid, title, body, kind, source, ref) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![object_id * 2, title, body.join("\n"), kind, source, reference],
    )?;
    Ok(())
}

fn glossary_term_row(r: &rusqlite::Row) -> rusqlite::Result<GlossaryTerm> {
    Ok(GlossaryTerm {
        id: r.get(0)?,
        term: r.get(1)?,
        definition: r.get(2)?,
        author: r.get(3)?,
        updated_at: r.get(4)?,
    })
}

fn reindex_term(conn: &Connection, term_id: i64) -> Result<()> {
    let rowid = term_id * 2 + 1;
    conn.execute("DELETE FROM search_index WHERE rowid = ?1", [rowid])?;
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT term, definition FROM glossary WHERE id = ?1",
            [term_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((term, definition)) = row else {
        return Ok(());
    };
    let linked: Vec<String> = collect(
        conn,
        "SELECT o.table_name || ' ' || o.column_name FROM glossary_links l
         JOIN objects o ON o.id = l.object_id WHERE l.term_id = ?1",
        [term_id],
        |r| r.get(0),
    )?;
    let body = format!("{definition}\n{}", linked.join("\n"));
    conn.execute(
        "INSERT INTO search_index (rowid, title, body, kind, source, ref) VALUES (?1, ?2, ?3, 'term', '', ?4)",
        params![rowid, term, body, format!("glossary:{term}")],
    )?;
    Ok(())
}

fn current_description(conn: &Connection, object_id: i64) -> Result<Option<Description>> {
    Ok(conn
        .query_row(
            "SELECT body, author, coalesce(reviewed_at, created_at), id FROM descriptions
             WHERE object_id = ?1 AND status = 'approved' ORDER BY id DESC LIMIT 1",
            [object_id],
            |r| {
                Ok(Description {
                    id: r.get(3)?,
                    text: r.get(0)?,
                    author: r.get(1)?,
                    updated_at: r.get(2)?,
                })
            },
        )
        .optional()?)
}

fn object_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ObjectRow> {
    Ok(ObjectRow {
        id: r.get(0)?,
        source_id: r.get(1)?,
        source: r.get(2)?,
        kind: r.get(3)?,
        schema: r.get(4)?,
        table: r.get(5)?,
        column: r.get(6)?,
        dropped: r.get(7)?,
    })
}

/// Most dot-separated parts a reference may have. Every split of the parts
/// is tried, n(n+1)/2 of them, so this bounds the work an agent can ask for.
pub const MAX_REFERENCE_PARTS: usize = 8;
/// Longest reference accepted, in bytes.
pub const MAX_REFERENCE_LEN: usize = 512;

/// One way to read a dotted reference: an optional schema, a table, and a
/// column (empty for the table itself).
struct Reading {
    schema: Option<String>,
    table: String,
    column: String,
}

impl Reading {
    fn matches_exactly(&self, o: &ObjectRow) -> bool {
        self.schema.as_ref().is_none_or(|s| *s == o.schema)
            && self.table == o.table
            && self.column == o.column
    }
}

/// Every reading of `path`: its dot-separated parts split into
/// [schema.]table[.column], each group joined back with dots, so names
/// that hold dots are reachable too.
fn readings(path: &str) -> Vec<Reading> {
    let parts: Vec<&str> = path.split('.').collect();
    let n = parts.len();
    let join = |range: std::ops::Range<usize>| parts[range].join(".");
    let mut out = Vec::new();
    for column_start in (1..=n).rev() {
        let column = if column_start == n {
            String::new()
        } else {
            join(column_start..n)
        };
        // A part split off as a column or a schema must name something: an
        // empty one would match a table's own row (column '') or nothing.
        if column_start < n && column.is_empty() {
            continue;
        }
        out.push(Reading {
            schema: None,
            table: join(0..column_start),
            column: column.clone(),
        });
        for table_start in 1..column_start {
            out.push(Reading {
                schema: Some(join(0..table_start)),
                table: join(table_start..column_start),
                column: column.clone(),
            });
        }
    }
    out.retain(|r| !r.table.is_empty() && r.schema.as_ref().is_none_or(|s| !s.is_empty()));
    out
}

/// Narrows candidates to one: exact-case matches first, then present over
/// dropped.
fn pick_one(candidates: Vec<ObjectRow>, readings: &[Reading], path: &str) -> Result<ObjectRow> {
    if candidates.is_empty() {
        bail!("nothing in the catalog matches {path:?}; run search_catalog or sync first");
    }
    let exact_case = |o: &ObjectRow| readings.iter().any(|r| r.matches_exactly(o));
    let mut pool = candidates;
    // No preference between a table and a column: a path that reads as both
    // is ambiguous before any other rule runs, so neither case nor a dropped
    // flag can send a write to the wrong kind of object.
    let has_table = pool.iter().any(|o| o.column.is_empty());
    let has_column = pool.iter().any(|o| !o.column.is_empty());
    if !(has_table && has_column) {
        for filter in [
            &exact_case as &dyn Fn(&ObjectRow) -> bool,
            &|o: &ObjectRow| !o.dropped,
        ] {
            if pool.len() > 1 && pool.iter().any(filter) {
                pool.retain(filter);
            }
        }
    }
    if pool.len() == 1 {
        return Ok(pool.remove(0));
    }
    let options: HashSet<String> = pool.iter().map(ObjectRow::reference).collect();
    let mut options: Vec<_> = options.into_iter().collect();
    options.sort();
    bail!("{path:?} is ambiguous; use one of: {}", options.join(", "))
}

/// Turns free text into an FTS5 query of quoted prefix terms, joined by AND
/// (or OR when `any`). Returns None when the text has no searchable word.
pub fn fts_query(text: &str, any: bool) -> Option<String> {
    let terms: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{}\"*", w.to_lowercase()))
        .collect();
    if terms.is_empty() {
        return None;
    }
    Some(terms.join(if any { " OR " } else { " " }))
}

/// A source name is 1-64 ASCII letters, digits, `_` or `-`.
pub fn validate_source_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !ok {
        bail!("names use letters, digits, '_' or '-' (at most 64)");
    }
    Ok(())
}

fn non_empty<'a>(value: &'a str, what: &str) -> Result<&'a str> {
    let value = value.trim();
    if value.is_empty() {
        bail!("{what} must not be empty");
    }
    Ok(value)
}

fn now(conn: &Connection) -> Result<String> {
    Ok(
        conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |r| {
            r.get(0)
        })?,
    )
}

fn collect<T, P: rusqlite::Params>(
    conn: &Connection,
    sql: &str,
    params: P,
    map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params, map)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Column, Table, TableKind};

    fn column(name: &str, data_type: &str, ordinal: i64) -> Column {
        Column {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            default: None,
            ordinal,
            properties: Default::default(),
        }
    }

    fn table(name: &str, columns: &[&str]) -> Table {
        Table {
            schema: "main".into(),
            name: name.into(),
            kind: TableKind::Table,
            columns: columns
                .iter()
                .enumerate()
                .map(|(i, c)| column(c, "INTEGER", i as i64 + 1))
                .collect(),
            primary_key: vec!["id".into()],
            row_estimate: None,
            properties: Default::default(),
        }
    }

    fn shop_snapshot() -> Snapshot {
        Snapshot {
            tables: vec![
                table("customers", &["id", "email"]),
                table("orders", &["id", "customer_id", "total_cents"]),
            ],
            foreign_keys: vec![ForeignKey {
                name: "orders_customer".into(),
                from_schema: "main".into(),
                from_table: "orders".into(),
                from_columns: vec!["customer_id".into()],
                to_schema: "main".into(),
                to_table: "customers".into(),
                to_columns: vec!["id".into()],
            }],
        }
    }

    fn generation(store: &Store, source_id: i64) -> i64 {
        store
            .conn
            .query_row(
                "SELECT sync_generation FROM sources WHERE id = ?1",
                [source_id],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn at(schema: &str, name: &str) -> Table {
        let mut t = table(name, &["id"]);
        t.schema = schema.into();
        t
    }

    #[test]
    fn foreign_keys_match_a_table_by_exact_schema_and_name() {
        let mut store = Store::open_in_memory().unwrap();
        let id = store.add_source("odd", "sqlite", b"sealed").unwrap();
        let snapshot = Snapshot {
            tables: vec![at("main", "a.b"), at("main.a", "b"), at("main", "orders")],
            foreign_keys: vec![ForeignKey {
                name: "dotted".into(),
                from_schema: "main".into(),
                from_table: "a.b".into(),
                from_columns: vec!["id".into()],
                to_schema: "main".into(),
                to_table: "orders".into(),
                to_columns: vec!["id".into()],
            }],
        };
        store.apply_snapshot(id, 0, &snapshot).unwrap();
        let describe = |schema: &str, name: &str| {
            let oid = store.table_id(id, schema, name).unwrap().unwrap();
            store
                .describe_table(&store.object_by_id(oid).unwrap())
                .unwrap()
        };
        let dotted = describe("main", "a.b");
        assert_eq!(dotted.foreign_keys_out.len(), 1);
        assert!(dotted.foreign_keys_in.is_empty());
        let other = describe("main.a", "b");
        assert!(other.foreign_keys_out.is_empty());
        assert!(other.foreign_keys_in.is_empty());
        let orders = describe("main", "orders");
        assert_eq!(orders.foreign_keys_in.len(), 1);
        // The serialized shape is unchanged: the other end's parts stay out of it.
        let json = serde_json::to_value(&dotted.foreign_keys_out[0]).unwrap();
        let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["from", "from_columns", "name", "to", "to_columns"]);
    }

    #[test]
    fn table_id_finds_the_live_object_and_the_same_one_after_a_drop_and_return() {
        let (mut store, id) = store_with_shop();
        let live = store.table_id(id, "main", "orders").unwrap().unwrap();
        // The columns of a table share its schema and name but are not tables.
        assert_eq!(store.object_by_id(live).unwrap().kind, "table");
        // A sync without the table drops it; it is still found by its id.
        let mut snapshot = shop_snapshot();
        snapshot.tables.retain(|t| t.name != "orders");
        snapshot.foreign_keys.clear();
        store
            .apply_snapshot(id, generation(&store, id), &snapshot)
            .unwrap();
        assert_eq!(store.table_id(id, "main", "orders").unwrap(), Some(live));
        // A table of that name coming back restores the same object: the
        // store keeps one row per (schema, name), so a dropped and a live
        // object never share a name and the live-first order has no case.
        store
            .apply_snapshot(id, generation(&store, id), &shop_snapshot())
            .unwrap();
        assert_eq!(store.table_id(id, "main", "orders").unwrap(), Some(live));
        assert!(!store.object_by_id(live).unwrap().dropped);
    }

    #[test]
    fn a_sync_that_read_an_older_generation_is_refused() {
        let (mut store, id) = store_with_shop();
        let stale = generation(&store, id);
        store.apply_snapshot(id, stale, &shop_snapshot()).unwrap();
        let mut smaller = shop_snapshot();
        smaller.tables.pop();
        let err = store.apply_snapshot(id, stale, &smaller).unwrap_err();
        assert!(err.to_string().contains("run sync again"));
        assert!(!store.resolve(None, "orders").unwrap().dropped);
    }

    #[test]
    fn empty_names_in_a_snapshot_are_skipped() {
        let mut store = Store::open_in_memory().unwrap();
        let id = store.add_source("shop", "sqlite", b"sealed").unwrap();
        let mut snapshot = shop_snapshot();
        snapshot.tables.push(table("", &["id"]));
        snapshot.tables[0].columns.push(column("", "TEXT", 9));
        let report = store
            .apply_snapshot(id, generation(&store, id), &snapshot)
            .unwrap();
        assert_eq!((report.tables, report.columns), (2, 5));
    }

    #[test]
    fn names_holding_dots_or_colons_resolve() {
        let mut store = Store::open_in_memory().unwrap();
        let id = store.add_source("shop", "sqlite", b"sealed").unwrap();
        let mut snapshot = shop_snapshot();
        snapshot.tables.push(table("v1.events", &["id", "at:utc"]));
        snapshot.tables.push(table("x:y", &["id"]));
        snapshot.tables.push(table(".tmp", &["id", "total."]));
        store
            .apply_snapshot(id, generation(&store, id), &snapshot)
            .unwrap();
        let t = store.resolve(None, "v1.events").unwrap();
        assert_eq!((t.table.as_str(), t.column.as_str()), ("v1.events", ""));
        let t = store.resolve(None, "main.v1.events").unwrap();
        assert_eq!(t.table, "v1.events");
        let c = store.resolve(None, "shop:main.v1.events.at:utc").unwrap();
        assert_eq!(c.column, "at:utc");
        assert_eq!(store.resolve(None, "x:y").unwrap().table, "x:y");
        assert_eq!(store.resolve(None, ".tmp").unwrap().table, ".tmp");
        assert_eq!(store.resolve(None, ".tmp.total.").unwrap().column, "total.");
        assert_eq!(store.resolve(Some(""), "orders").unwrap().table, "orders");
        let c = store
            .resolve_target(None, Some("v1.events"), Some("at:utc"))
            .unwrap();
        assert_eq!(c.column, "at:utc");
        assert!(store.resolve(Some("other"), "orders").is_err());
    }

    #[test]
    fn set_description_supersedes_only_when_it_stores() {
        let (mut store, _) = store_with_shop();
        let orders = store.resolve(None, "orders").unwrap();
        store
            .set_description(orders.id, "Placed orders", "ada")
            .unwrap();
        // Make the INSERT fail after the UPDATE that supersedes has run.
        store
            .conn
            .execute_batch(
                "CREATE TEMP TRIGGER refuse BEFORE INSERT ON descriptions
                 BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            )
            .unwrap();
        assert!(store.set_description(orders.id, "Replaced", "ada").is_err());
        let current = store.current_description(orders.id).unwrap().unwrap();
        assert_eq!(current.text, "Placed orders");
    }

    #[test]
    fn a_conditional_save_is_decided_against_the_file_when_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("schemacard.db");
        let mut ours = Store::open(&path).unwrap();
        let id = ours.add_source("shop", "sqlite", b"x").unwrap();
        let generation = generation(&ours, id);
        ours.apply_snapshot(id, generation, &shop_snapshot())
            .unwrap();
        let orders = ours.resolve(None, "orders").unwrap();
        let first = ours.set_description(orders.id, "First", "ada").unwrap();
        // The caller saw `first`; another process then saves its own text.
        let mut theirs = Store::open(&path).unwrap();
        let second = theirs.set_description(orders.id, "Second", "bob").unwrap();
        let saved = ours.set_description_if_current(orders.id, Some(first), "Mine", "ada");
        // A stale answer carries the description it found, so the caller
        // needs no second read that another process could change.
        let DescriptionSave::Stale(Some(found)) = saved.unwrap() else {
            panic!("not stale with the current description");
        };
        assert_eq!((found.id, found.text.as_str()), (second, "Second"));
        let current = theirs.current_description(orders.id).unwrap().unwrap();
        assert_eq!((current.id, current.text.as_str()), (second, "Second"));
        // The version it now holds goes through, once; the same text twice
        // writes nothing; none expected when one is approved is stale.
        let saved = ours.set_description_if_current(orders.id, Some(second), "Mine", "ada");
        let DescriptionSave::Saved(mine) = saved.unwrap() else {
            panic!("not saved");
        };
        let again = ours.set_description_if_current(orders.id, Some(mine), " Mine ", "ada");
        assert_eq!(again.unwrap(), DescriptionSave::Unchanged);
        let none = ours.set_description_if_current(orders.id, None, "Other", "ada");
        let DescriptionSave::Stale(Some(found)) = none.unwrap() else {
            panic!("not stale with the current description");
        };
        assert_eq!((found.id, found.text.as_str()), (mine, "Mine"));
        let blank = ours.set_description_if_current(orders.id, Some(mine), "  ", "ada");
        assert!(blank.is_err());
        let current = ours.current_description(orders.id).unwrap().unwrap();
        assert_eq!((current.id, current.text.as_str()), (mine, "Mine"));
    }

    #[test]
    fn a_dropped_column_is_not_in_the_primary_key() {
        let (mut store, id) = store_with_shop();
        let mut later = shop_snapshot();
        later.tables[0].columns.retain(|c| c.name != "id");
        later.tables[0].primary_key.clear();
        store
            .apply_snapshot(id, generation(&store, id), &later)
            .unwrap();
        let customers = store.resolve_table(None, "customers").unwrap();
        let d = store.describe_table(&customers).unwrap();
        assert!(d.primary_key.is_empty(), "{:?}", d.primary_key);
        let old_id = d.columns.iter().find(|c| c.name == "id").unwrap();
        assert!(old_id.dropped && !old_id.primary_key);
    }

    #[test]
    fn a_sync_of_a_removed_source_says_so() {
        let (mut store, id) = store_with_shop();
        let read = generation(&store, id);
        store.remove_source("shop").unwrap();
        let err = store
            .apply_snapshot(id, read, &shop_snapshot())
            .unwrap_err();
        assert!(err.to_string().contains("removed"), "{err}");
    }

    #[test]
    fn references_are_bounded_and_empty_parts_name_nothing() {
        let (store, _) = store_with_shop();
        assert!(store.resolve(None, "orders.").is_err());
        assert!(store.resolve(None, ".orders").is_err());
        let deep = ["a"; MAX_REFERENCE_PARTS + 1].join(".");
        assert!(
            store
                .resolve(None, &deep)
                .unwrap_err()
                .to_string()
                .contains("parts")
        );
        assert!(
            store
                .resolve(None, &"x".repeat(MAX_REFERENCE_LEN + 1))
                .is_err()
        );
        let dots = ".".repeat(10_000);
        assert!(store.resolve(None, &dots).is_err());
    }

    #[test]
    fn a_path_that_reads_as_a_table_and_a_column_is_ambiguous() {
        let mut store = Store::open_in_memory().unwrap();
        let id = store.add_source("shop", "sqlite", b"sealed").unwrap();
        let mut snapshot = shop_snapshot();
        // main.sales.orders is a column; sales.orders (schema sales) a table.
        snapshot.tables.push(table("sales", &["id", "orders"]));
        let mut in_sales = table("orders", &["id"]);
        in_sales.schema = "sales".into();
        snapshot.tables.push(in_sales);
        // The same shape with a schema whose case differs from the path.
        snapshot.tables.push(table("billing", &["id", "invoices"]));
        let mut in_billing = table("invoices", &["id"]);
        in_billing.schema = "Billing".into();
        snapshot.tables.push(in_billing);
        store
            .apply_snapshot(id, generation(&store, id), &snapshot)
            .unwrap();
        for path in ["sales.orders", "billing.invoices"] {
            let err = store.resolve(None, path).unwrap_err().to_string();
            assert!(err.contains("ambiguous"), "{path}: {err}");
        }
        assert_eq!(
            store.resolve_table(None, "sales.orders").unwrap().schema,
            "sales"
        );
    }

    #[test]
    fn a_join_stays_in_one_source() {
        let (mut store, _) = store_with_shop();
        let other = store.add_source("other", "sqlite", b"sealed").unwrap();
        store
            .apply_snapshot(other, generation(&store, other), &shop_snapshot())
            .unwrap();
        let from = store.resolve_table(Some("shop"), "orders").unwrap();
        let to = store.resolve_join_target(None, &from, "customers").unwrap();
        assert_eq!(to.source, "shop");
        let err = store
            .resolve_join_target(None, &from, "other:main.customers")
            .unwrap_err()
            .to_string();
        assert!(err.contains("different sources"), "{err}");
        assert_eq!(
            store
                .resolve_join_target(Some(""), &from, "customers")
                .unwrap()
                .source,
            "shop"
        );
    }

    #[test]
    fn an_empty_glossary_lookup_is_refused() {
        let (mut store, _) = store_with_shop();
        store
            .glossary_upsert("GMV", "Gross merchandise value", "ada", &[])
            .unwrap();
        assert!(store.glossary_lookup("", 10).is_err());
        assert!(store.glossary_lookup("  ", 10).is_err());
    }

    pub(super) fn store_with_shop() -> (Store, i64) {
        let mut store = Store::open_in_memory().unwrap();
        let id = store.add_source("shop", "sqlite", b"sealed").unwrap();
        store
            .apply_snapshot(id, generation(&store, id), &shop_snapshot())
            .unwrap();
        (store, id)
    }

    #[test]
    fn relation_tables_looks_the_tables_up_by_the_relations_own_columns() {
        let (mut store, id) = store_with_shop();
        // A second source with the same names, and a table whose name holds a dot.
        let other = store.add_source("other", "sqlite", b"sealed").unwrap();
        let mut snapshot = shop_snapshot();
        snapshot.tables.push(table("x.y", &["id", "customer_id"]));
        snapshot.foreign_keys.clear();
        store
            .apply_snapshot(other, generation(&store, other), &snapshot)
            .unwrap();
        let column = |source: &str, table: &str, column: &str| {
            store
                .resolve_target(Some(source), Some(table), Some(column))
                .unwrap()
        };
        let from = column("other", "x.y", "customer_id");
        let to = column("other", "main.customers", "id");
        let orders_column = column("shop", "main.orders", "customer_id");
        let customers_column = column("shop", "main.customers", "id");
        store
            .add_relation(&from, &to, "agent:x", "m.yml", "n")
            .unwrap();
        store
            .add_relation(&orders_column, &customers_column, "agent:x", "m.yml", "n")
            .unwrap();
        let table_of =
            |source: i64, name: &str| store.table_id(source, "main", name).unwrap().unwrap();
        assert_eq!(
            store.relation_tables(1).unwrap(),
            Some((
                Some(table_of(other, "x.y")),
                Some(table_of(other, "customers"))
            ))
        );
        assert_eq!(
            store.relation_tables(2).unwrap(),
            Some((
                Some(table_of(id, "orders")),
                Some(table_of(id, "customers"))
            ))
        );
        assert_ne!(table_of(id, "orders"), table_of(other, "orders"));
        // No such relation is not the same as a table that is gone.
        assert_eq!(store.relation_tables(3).unwrap(), None);
        store
            .conn
            .execute("DELETE FROM objects WHERE table_name = 'x.y'", [])
            .unwrap();
        assert_eq!(
            store.relation_tables(1).unwrap(),
            Some((None, Some(table_of(other, "customers"))))
        );
    }

    #[test]
    fn live_tables_lists_one_source_without_dropped_ones() {
        let (mut store, id) = store_with_shop();
        let other = store.add_source("other", "sqlite", b"sealed").unwrap();
        let mut snapshot = Snapshot::default();
        snapshot.tables.push(table("elsewhere", &["id"]));
        store
            .apply_snapshot(other, generation(&store, other), &snapshot)
            .unwrap();
        let mut view = table("a_view", &["id"]);
        view.kind = TableKind::View;
        view.schema = "aux".into();
        let mut snapshot = shop_snapshot();
        snapshot.tables.push(view);
        store
            .apply_snapshot(id, generation(&store, id), &snapshot)
            .unwrap();
        let entries = store.live_tables("shop").unwrap();
        let shown: Vec<_> = entries
            .iter()
            .map(|t| (t.schema.as_str(), t.name.as_str(), t.kind.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("aux", "a_view", "view"),
                ("main", "customers", "table"),
                ("main", "orders", "table"),
            ]
        );
        // Each entry carries the id of its object, found again by name.
        for t in &entries {
            let object = store.object_by_id(t.id).unwrap();
            assert_eq!(
                (object.schema, object.table),
                (t.schema.clone(), t.name.clone())
            );
            assert_eq!(
                store
                    .table_id(object.source_id, &t.schema, &t.name)
                    .unwrap(),
                Some(t.id)
            );
        }
        assert_eq!(store.table_id(id, "main", "nope").unwrap(), None);
        // A table gone from the next sync is dropped, so no longer listed.
        store
            .apply_snapshot(id, generation(&store, id), &shop_snapshot())
            .unwrap();
        let names: Vec<_> = store
            .live_tables("shop")
            .unwrap()
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(names, ["customers", "orders"]);
        assert!(store.live_tables("nope").unwrap().is_empty());
    }

    #[test]
    fn source_names_are_unique_and_validated() {
        let mut store = Store::open_in_memory().unwrap();
        store.add_source("shop", "sqlite", b"x").unwrap();
        assert!(store.add_source("shop", "sqlite", b"x").is_err());
        assert!(store.add_source("bad name", "sqlite", b"x").is_err());
        assert!(store.add_source("a:b", "sqlite", b"x").is_err());
        assert_eq!(store.source("shop").unwrap().unwrap().dsn_sealed, b"x");
    }

    #[test]
    fn resync_keeps_descriptions_and_flags_dropped_objects() {
        let (mut store, id) = store_with_shop();
        let email = store.resolve(None, "customers.email").unwrap();
        store
            .set_description(email.id, "Login email", "ada")
            .unwrap();
        let orders = store.resolve(None, "orders").unwrap();
        store
            .add_note(orders.id, "Totals are in cents", "ada")
            .unwrap();

        // Same snapshot again: nothing added, nothing dropped, ids stable.
        let report = store
            .apply_snapshot(id, generation(&store, id), &shop_snapshot())
            .unwrap();
        assert_eq!((report.added, report.dropped), (0, 0));
        assert_eq!(store.resolve(None, "customers.email").unwrap().id, email.id);

        // Drop the orders table and the email column.
        let mut smaller = shop_snapshot();
        smaller.tables = vec![table("customers", &["id"])];
        smaller.foreign_keys.clear();
        let report = store
            .apply_snapshot(id, generation(&store, id), &smaller)
            .unwrap();
        assert_eq!(report.dropped, 5, "orders + 3 columns + email");
        let email_again = store.resolve(None, "customers.email").unwrap();
        assert!(email_again.dropped);
        assert_eq!(
            store.current_description(email.id).unwrap().unwrap().text,
            "Login email"
        );
        assert!(store.search("cents", None, 10).unwrap().is_empty());

        // Bring them back: the description and note are still attached.
        let report = store
            .apply_snapshot(id, generation(&store, id), &shop_snapshot())
            .unwrap();
        assert_eq!(report.restored, 5);
        assert!(!store.resolve(None, "customers.email").unwrap().dropped);
        assert!(
            store
                .search("cents", None, 10)
                .unwrap()
                .iter()
                .any(|h| h.reference == "shop:main.orders")
        );
        let summary = &store.sources().unwrap()[0];
        assert_eq!(
            (summary.tables, summary.columns, summary.foreign_keys),
            (2, 5, 1)
        );
        assert_eq!(summary.dropped_objects, 0);
    }

    #[test]
    fn resolve_accepts_the_reference_forms() {
        let (store, _) = store_with_shop();
        let table = store.resolve(None, "orders").unwrap();
        assert_eq!(table.reference(), "shop:main.orders");
        assert_eq!(store.resolve(None, "main.orders").unwrap().id, table.id);
        assert_eq!(
            store.resolve(None, "shop:main.orders").unwrap().id,
            table.id
        );
        assert_eq!(store.resolve(Some("shop"), "ORDERS").unwrap().id, table.id);
        let col = store.resolve(None, "orders.customer_id").unwrap();
        assert_eq!(col.kind, "column");
        assert_eq!(
            store.resolve(None, "main.orders.customer_id").unwrap().id,
            col.id
        );
        assert_eq!(
            store
                .resolve_target(None, Some("orders"), Some("customer_id"))
                .unwrap()
                .id,
            col.id
        );
        assert_eq!(store.resolve(None, "").unwrap().kind, "database");
        assert!(store.resolve(None, "nope").is_err());
        assert!(store.resolve(Some("other"), "orders").is_err());
        assert!(store.resolve_table(None, "orders.customer_id").is_err());
    }

    #[test]
    fn ambiguous_names_across_sources_are_rejected() {
        let (mut store, _) = store_with_shop();
        let other = store.add_source("archive", "sqlite", b"x").unwrap();
        store
            .apply_snapshot(other, generation(&store, other), &shop_snapshot())
            .unwrap();
        let err = store.resolve(None, "orders").unwrap_err().to_string();
        assert!(err.contains("archive:main.orders") && err.contains("shop:main.orders"));
        assert_eq!(
            store.resolve(Some("archive"), "orders").unwrap().source,
            "archive"
        );
    }

    #[test]
    fn proposals_wait_for_review() {
        let (mut store, _) = store_with_shop();
        let orders = store.resolve(None, "orders").unwrap();
        let p1 = store
            .propose_description(orders.id, "Customer purchases", "agent-1")
            .unwrap();
        assert!(store.current_description(orders.id).unwrap().is_none());
        assert!(store.search("purchases", None, 5).unwrap().is_empty());
        assert_eq!(store.pending_proposals().unwrap().len(), 1);

        store.review(p1, true).unwrap();
        assert_eq!(
            store.current_description(orders.id).unwrap().unwrap().text,
            "Customer purchases"
        );
        assert!(store.review(p1, false).is_err(), "already reviewed");
        assert_eq!(
            store.search("purchases", None, 5).unwrap()[0].reference,
            "shop:main.orders"
        );

        let p2 = store
            .propose_description(orders.id, "Wrong", "agent-2")
            .unwrap();
        store.review(p2, false).unwrap();
        assert_eq!(
            store.current_description(orders.id).unwrap().unwrap().text,
            "Customer purchases"
        );
        assert!(store.pending_proposals().unwrap().is_empty());
        assert!(store.review(999, true).is_err());
    }

    #[test]
    fn search_ranks_names_and_matches_word_parts() {
        let (mut store, _) = store_with_shop();
        let email = store.resolve(None, "customers.email").unwrap();
        store
            .set_description(email.id, "Where receipts are sent", "ada")
            .unwrap();

        // A table outranks its own columns, whose short rows bm25 would favour.
        assert_eq!(
            store.search("orders", None, 10).unwrap()[0].reference,
            "shop:main.orders"
        );

        let hits = store.search("customer", None, 10).unwrap();
        assert_eq!(hits[0].reference, "shop:main.customers");
        assert!(
            hits.iter()
                .any(|h| h.reference == "shop:main.orders.customer_id")
        );

        let hits = store.search("receipts", None, 10).unwrap();
        assert_eq!(hits[0].reference, "shop:main.customers.email");
        assert!(hits[0].snippet.contains("[receipts]"));

        // No hit has every word, so any word may match.
        assert!(!store.search("receipts zebra", None, 10).unwrap().is_empty());
        // Nothing searchable, or a source that does not exist, is an error,
        // never an empty answer that reads as "no match".
        assert!(store.search("\"*) -", None, 10).is_err());
        assert!(store.search("", None, 10).is_err());
        let err = store.search("orders", Some("elsewhere"), 10).unwrap_err();
        assert!(err.to_string().contains("no source named"));
    }

    #[test]
    fn a_search_hit_carries_the_object_id_and_a_term_has_none() {
        let (mut store, _) = store_with_shop();
        let orders = store.resolve(None, "orders").unwrap();
        let total = store.resolve(None, "orders.total_cents").unwrap();
        store
            .glossary_upsert("Churn", "Customers who stopped ordering", "ada", &[])
            .unwrap();
        let hits = store.search("orders", None, 10).unwrap();
        let table = hits.iter().find(|h| h.kind == "table").unwrap();
        assert_eq!(table.id, Some(orders.id));
        let column = hits
            .iter()
            .find(|h| h.reference == "shop:main.orders.total_cents");
        assert_eq!(column.unwrap().id, Some(total.id));
        let hits = store.search("churn", None, 10).unwrap();
        assert_eq!(hits[0].kind, "term");
        assert_eq!(hits[0].id, None);
        let json = serde_json::to_value(&hits[0]).unwrap();
        assert!(json.get("id").is_none());
    }

    #[test]
    fn glossary_terms_lists_every_term_a_to_z_ignoring_case() {
        let (mut store, _) = store_with_shop();
        assert!(store.glossary_terms().unwrap().is_empty());
        for term in ["churn", "Zebra", "apple", "Banana"] {
            store.glossary_upsert(term, "Def", "ada", &[]).unwrap();
        }
        let terms = store.glossary_terms().unwrap();
        let names: Vec<&str> = terms.iter().map(|t| t.term.as_str()).collect();
        assert_eq!(names, ["apple", "Banana", "churn", "Zebra"]);
        assert_eq!(terms[0].definition, "Def");
        assert_eq!(terms[0].author, "ada");
        assert!(!terms[0].updated_at.is_empty());
        // Exact and case-insensitive, never fuzzy.
        assert_eq!(
            store.glossary_term("BANANA").unwrap().unwrap().term,
            "Banana"
        );
        assert!(store.glossary_term("ban").unwrap().is_none());
    }

    #[test]
    fn glossary_add_refuses_an_existing_term_ignoring_case_and_writes_nothing() {
        let (mut store, _) = store_with_shop();
        let orders = store.resolve(None, "orders").unwrap();
        let total = store.resolve(None, "orders.total_cents").unwrap();
        let id = store
            .glossary_add("GMV", "Gross value", "ada", &[orders.id])
            .unwrap()
            .expect("a new term is added");
        let before = store.glossary_term("GMV").unwrap().unwrap();
        assert_eq!(before.id, id);
        assert!(
            store
                .glossary_add("gmv", "Other", "bob", &[total.id])
                .unwrap()
                .is_none()
        );
        let after = store.glossary_term("GMV").unwrap().unwrap();
        assert_eq!(
            (
                after.term.as_str(),
                after.definition.as_str(),
                after.author.as_str()
            ),
            ("GMV", "Gross value", "ada")
        );
        assert_eq!(after.updated_at, before.updated_at);
        assert_eq!(store.glossary_terms().unwrap().len(), 1);
        let linked = store.glossary_linked(id).unwrap();
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].id, orders.id);
        // Blank input is still refused, and a new term matches the upsert.
        assert!(store.glossary_add(" ", "d", "ada", &[]).is_err());
        assert!(store.glossary_add("t", " ", "ada", &[]).is_err());
        let other = store
            .glossary_add(" Churn ", " Lost customers ", "ada", &[])
            .unwrap()
            .unwrap();
        let t = store.glossary_term("churn").unwrap().unwrap();
        assert_eq!(
            (t.id, t.term.as_str(), t.definition.as_str()),
            (other, "Churn", "Lost customers")
        );
    }

    #[test]
    fn custom_markers_wrap_the_matched_words_and_default_ones_do_not_change() {
        let (mut store, _) = store_with_shop();
        let email = store.resolve(None, "customers.email").unwrap();
        store
            .set_description(email.id, "Where receipts are sent", "ada")
            .unwrap();
        let hits = store
            .search_marked("receipts", None, 10, "<<", ">>")
            .unwrap();
        assert!(hits[0].snippet.contains("<<receipts>>"));
        let hits = store.search("receipts", None, 10).unwrap();
        assert!(hits[0].snippet.contains("[receipts]"));
    }

    #[test]
    fn glossary_links_and_lookup() {
        let (mut store, _) = store_with_shop();
        let orders = store.resolve(None, "orders").unwrap();
        let total = store.resolve(None, "orders.total_cents").unwrap();
        store
            .glossary_upsert(
                "GMV",
                "Gross merchandise value: sum of order totals",
                "ada",
                &[orders.id, total.id],
            )
            .unwrap();
        store
            .glossary_upsert("Churn", "Customers who stopped ordering", "ada", &[])
            .unwrap();

        let exact = store.glossary_lookup("gmv", 5).unwrap();
        assert_eq!(exact[0].match_kind, "exact");
        assert_eq!(
            exact[0].linked_objects,
            ["shop:main.orders", "shop:main.orders.total_cents"]
        );

        let fuzzy = store.glossary_lookup("merchandise", 5).unwrap();
        assert_eq!(
            (fuzzy[0].term.as_str(), fuzzy[0].match_kind.as_str()),
            ("GMV", "fuzzy")
        );
        assert_eq!(store.glossary_lookup("chur", 5).unwrap()[0].term, "Churn");
        assert!(store.glossary_lookup("zebra", 5).unwrap().is_empty());

        // Upsert updates the definition and keeps links.
        store
            .glossary_upsert("gmv", "Gross merchandise value", "bob", &[])
            .unwrap();
        let updated = &store.glossary_lookup("GMV", 5).unwrap()[0];
        assert_eq!(updated.definition, "Gross merchandise value");
        assert_eq!(updated.linked_objects.len(), 2);

        // Linked terms make the table findable by the term.
        assert!(
            store
                .search("gmv", None, 10)
                .unwrap()
                .iter()
                .any(|h| h.reference == "shop:main.orders")
        );
    }

    #[test]
    fn describe_table_gathers_structure_and_meaning() {
        let (mut store, _) = store_with_shop();
        let orders = store.resolve(None, "orders").unwrap();
        let customer_id = store.resolve(None, "orders.customer_id").unwrap();
        store
            .set_description(orders.id, "One row per checkout", "ada")
            .unwrap();
        store
            .set_description(customer_id.id, "Buyer", "ada")
            .unwrap();
        store
            .propose_description(customer_id.id, "The buyer", "agent")
            .unwrap();
        store
            .add_note(customer_id.id, "Guest checkouts use customer 0", "ada")
            .unwrap();
        store
            .add_sample_query(
                orders.id,
                "Orders per customer",
                "SELECT customer_id, count(*) FROM orders GROUP BY 1",
                "ada",
                true,
            )
            .unwrap();

        let d = store.describe_table(&orders).unwrap();
        assert_eq!(d.description.unwrap().text, "One row per checkout");
        assert_eq!(d.primary_key, ["id"]);
        assert_eq!(d.columns[1].description.as_deref(), Some("Buyer"));
        assert_eq!(d.foreign_keys_out[0].to, "main.customers");
        assert!(d.foreign_keys_in.is_empty());
        assert_eq!(
            d.pending_proposals[0].reference,
            "shop:main.orders.customer_id"
        );
        assert_eq!(d.notes[0].reference, "shop:main.orders.customer_id");
        assert!(d.sample_queries[0].verified);

        let customers = store.resolve(None, "customers").unwrap();
        let d = store.describe_table(&customers).unwrap();
        assert_eq!(d.foreign_keys_in[0].from, "main.orders");
        assert!(store.describe_table(&customer_id).is_err());
    }

    #[test]
    fn removing_a_source_removes_its_catalog() {
        let (mut store, _) = store_with_shop();
        assert!(store.remove_source("shop").unwrap());
        assert!(!store.remove_source("shop").unwrap());
        assert!(store.search("orders", None, 10).unwrap().is_empty());
        assert!(store.sources().unwrap().is_empty());
    }

    #[test]
    fn store_file_is_private_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data").join("schemacard.db");
        {
            let mut store = Store::open(&path).unwrap();
            store.add_source("shop", "sqlite", b"x").unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.source_names().unwrap(), ["shop"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn fts_query_quotes_every_word() {
        assert_eq!(
            fts_query("Order items!", false).unwrap(),
            "\"order\"* \"items\"*"
        );
        assert_eq!(fts_query("a b", true).unwrap(), "\"a\"* OR \"b\"*");
        assert!(fts_query("  ** ", false).is_none());
    }
}
