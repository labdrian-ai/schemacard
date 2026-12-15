//! Links between code and catalog objects, and the evidence behind them
//! and behind proposed descriptions.
//!
//! A link is `inferred` when an agent writes it, `confirmed` or `discarded`
//! when a person reviews it. A confirmed link is never overwritten: a new
//! agent text waits beside it as a proposal. A discarded link, and a
//! rejected description text, come back only with new evidence.

use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{Store, collect, non_empty, now, object_ref};

pub(super) const MIGRATION_3: &str = r#"
CREATE TABLE code_links (
    id INTEGER PRIMARY KEY,
    object_id INTEGER NOT NULL REFERENCES objects(id) ON DELETE CASCADE,
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    body TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('inferred', 'confirmed', 'discarded')),
    author TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    reviewed_at TEXT,
    proposal TEXT,
    proposal_author TEXT,
    proposal_at TEXT,
    -- The last proposal rejected on this confirmed link: the same text
    -- comes back only with evidence it did not cite.
    rejected_proposal TEXT,
    UNIQUE (object_id, repo_id, path)
);
CREATE INDEX code_links_status ON code_links(status);

CREATE TABLE evidence (
    id INTEGER PRIMARY KEY,
    link_id INTEGER REFERENCES code_links(id) ON DELETE CASCADE,
    description_id INTEGER REFERENCES descriptions(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('code', 'table', 'note', 'dbt')),
    repo TEXT,
    path TEXT,
    line INTEGER,
    commit_id TEXT,
    table_ref TEXT,
    note TEXT,
    fingerprint TEXT NOT NULL,
    created_at TEXT NOT NULL,
    -- active: backs the link or description as reviewed; proposed: backs
    -- the text waiting on a confirmed link; rejected: backed a rejected
    -- proposal, kept so the same proposal needs new evidence.
    state TEXT NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'proposed', 'rejected')),
    CHECK ((link_id IS NULL) <> (description_id IS NULL))
);
CREATE INDEX evidence_link ON evidence(link_id);
CREATE INDEX evidence_description ON evidence(description_id);
"#;

/// At most this many evidence items in one write.
pub const MAX_EVIDENCE: usize = 20;
/// The longest note or explanation, in characters.
pub const MAX_TEXT_CHARS: usize = 4000;

/// Evidence, checked by the caller (a code line exists in the current
/// clone, a table exists in the catalog) before it reaches the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewEvidence {
    /// A line of a file in a repository's clone, at the clone's commit.
    Code {
        repo: String,
        path: String,
        line: u32,
        commit: String,
    },
    /// A catalog table or column, by its reference.
    Table { reference: String },
    /// A free-text note.
    Note { text: String },
    /// A dbt node, by its file and unique id.
    Dbt { path: String, node: String },
}

impl NewEvidence {
    /// What makes two citations the same, whatever the commit: a line seen
    /// again at a later commit is not new evidence.
    fn fingerprint(&self) -> String {
        match self {
            Self::Code {
                repo, path, line, ..
            } => format!("code\u{1f}{repo}\u{1f}{path}\u{1f}{line}"),
            Self::Table { reference } => format!("table\u{1f}{}", reference.to_lowercase()),
            Self::Note { text } => format!("note\u{1f}{}", normalize(text)),
            Self::Dbt { path, node } => format!("dbt\u{1f}{path}\u{1f}{node}"),
        }
    }
}

/// Evidence as shown to agents and people.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct EvidenceView {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LinkView {
    /// `L<number>`, the id `review` takes.
    pub id: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub repo: String,
    pub path: String,
    pub explanation: String,
    pub status: String,
    pub author: String,
    pub updated_at: String,
    /// An agent's newer text for a confirmed link, waiting for review.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_proposal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal_author: Option<String>,
    /// The evidence behind the reviewed text.
    pub evidence: Vec<EvidenceView>,
    /// The evidence behind the waiting proposal, not yet reviewed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub proposal_evidence: Vec<EvidenceView>,
}

/// What `link_code` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkWrite {
    /// A new link, inferred.
    Created,
    /// An inferred link, with the new text and evidence added.
    Updated,
    /// A confirmed link: kept as it is; the text waits as a proposal.
    ProposedOnConfirmed,
    /// A discarded link, back to inferred on new evidence.
    Reopened,
}

/// Lowercase, single spaces: two texts that differ only in case or
/// spacing are the same text.
pub(super) fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn check_evidence(evidence: &[NewEvidence]) -> Result<()> {
    if evidence.is_empty() {
        bail!("evidence is required: cite a repository file and line, a catalog table, or a note");
    }
    if evidence.len() > MAX_EVIDENCE {
        bail!("at most {MAX_EVIDENCE} evidence items");
    }
    for item in evidence {
        if let NewEvidence::Note { text } = item {
            let text = non_empty(text, "an evidence note")?;
            if text.chars().count() > MAX_TEXT_CHARS {
                bail!("an evidence note is longer than {MAX_TEXT_CHARS} characters");
            }
        }
    }
    Ok(())
}

fn check_text(text: &str, what: &str) -> Result<String> {
    let text = non_empty(text, what)?;
    if text.chars().count() > MAX_TEXT_CHARS {
        bail!("the {what} is longer than {MAX_TEXT_CHARS} characters");
    }
    Ok(text.to_string())
}

pub(super) enum Owner {
    Link(i64),
    Description(i64),
}

/// Adds the evidence in `state`, skipping a citation the owner already has
/// in that state, so citing the same line again adds nothing.
pub(super) fn insert_evidence(
    tx: &Transaction<'_>,
    owner: Owner,
    evidence: &[NewEvidence],
    state: &str,
) -> Result<()> {
    let now = now(tx)?;
    let (link_id, description_id) = match owner {
        Owner::Link(id) => (Some(id), None),
        Owner::Description(id) => (None, Some(id)),
    };
    for item in evidence {
        let known: bool = tx
            .query_row(
                "SELECT 1 FROM evidence WHERE link_id IS ?1 AND description_id IS ?2
                   AND fingerprint = ?3 AND state = ?4",
                params![link_id, description_id, item.fingerprint(), state],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if known {
            continue;
        }
        let (kind, repo, path, line, commit, table, note) = match item {
            NewEvidence::Code {
                repo,
                path,
                line,
                commit,
            } => (
                "code",
                Some(repo.as_str()),
                Some(path.as_str()),
                Some(*line),
                Some(commit.as_str()),
                None,
                None,
            ),
            NewEvidence::Table { reference } => (
                "table",
                None,
                None,
                None,
                None,
                Some(reference.as_str()),
                None,
            ),
            NewEvidence::Note { text } => ("note", None, None, None, None, None, Some(text.trim())),
            NewEvidence::Dbt { path, node } => (
                "dbt",
                None,
                Some(path.as_str()),
                None,
                None,
                Some(node.as_str()),
                None,
            ),
        };
        tx.execute(
            "INSERT INTO evidence (link_id, description_id, kind, repo, path, line, commit_id,
                 table_ref, note, fingerprint, created_at, state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                link_id,
                description_id,
                kind,
                repo,
                path,
                line,
                commit,
                table,
                note,
                item.fingerprint(),
                now,
                state
            ],
        )?;
    }
    Ok(())
}

/// The fingerprints already cited for a link or for the given descriptions.
fn fingerprints(conn: &rusqlite::Connection, condition: &str, id: i64) -> Result<Vec<String>> {
    collect(
        conn,
        &format!("SELECT fingerprint FROM evidence WHERE {condition}"),
        [id],
        |r| r.get(0),
    )
}

fn has_new(evidence: &[NewEvidence], known: &[String]) -> bool {
    evidence.iter().any(|e| !known.contains(&e.fingerprint()))
}

fn evidence_views(
    conn: &rusqlite::Connection,
    condition: &str,
    id: i64,
) -> Result<Vec<EvidenceView>> {
    collect(
        conn,
        &format!(
            "SELECT kind, repo, path, line, commit_id, table_ref, note FROM evidence
             WHERE {condition} ORDER BY id"
        ),
        [id],
        |r| {
            Ok(EvidenceView {
                kind: r.get(0)?,
                repo: r.get(1)?,
                path: r.get(2)?,
                line: r.get(3)?,
                commit: r.get(4)?,
                table: r.get(5)?,
                note: r.get(6)?,
            })
        },
    )
}

impl Store {
    /// Writes an agent's link between a catalog object and a file or
    /// folder of a repository, with its evidence (required).
    pub fn link_code(
        &mut self,
        object_id: i64,
        repo_id: i64,
        path: &str,
        explanation: &str,
        author: &str,
        evidence: &[NewEvidence],
    ) -> Result<(i64, LinkWrite)> {
        check_evidence(evidence)?;
        let explanation = check_text(explanation, "explanation")?;
        let author = non_empty(author, "author")?.to_string();
        let path = non_empty(path, "path")?.to_string();
        let tx = self.conn.transaction()?;
        let now = now(&tx)?;
        let existing: Option<(i64, String)> = tx
            .query_row(
                "SELECT id, status FROM code_links WHERE object_id = ?1 AND repo_id = ?2 AND path = ?3",
                params![object_id, repo_id, path],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (id, write) = match existing {
            None => {
                tx.execute(
                    "INSERT INTO code_links (object_id, repo_id, path, body, status, author,
                         created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, 'inferred', ?5, ?6, ?6)",
                    params![object_id, repo_id, path, explanation, author, now],
                )?;
                (tx.last_insert_rowid(), LinkWrite::Created)
            }
            Some((id, status)) => match status.as_str() {
                "inferred" => {
                    tx.execute(
                        "UPDATE code_links SET body = ?2, author = ?3, updated_at = ?4 WHERE id = ?1",
                        params![id, explanation, author, now],
                    )?;
                    (id, LinkWrite::Updated)
                }
                "confirmed" => {
                    // The reviewed text and its evidence stay as they are;
                    // the proposal and its evidence wait apart. A text
                    // rejected here comes back only with new evidence.
                    let rejected: Option<String> = tx.query_row(
                        "SELECT rejected_proposal FROM code_links WHERE id = ?1",
                        [id],
                        |r| r.get(0),
                    )?;
                    if rejected.is_some_and(|r| normalize(&r) == normalize(&explanation)) {
                        let known = fingerprints(&tx, "link_id = ?1 AND state = 'rejected'", id)?;
                        if !has_new(evidence, &known) {
                            bail!(
                                "this text was rejected in review for L{id}; it is proposed again only with new evidence"
                            );
                        }
                    }
                    // A newer proposal replaces the one waiting, with its evidence.
                    tx.execute(
                        "DELETE FROM evidence WHERE link_id = ?1 AND state = 'proposed'",
                        [id],
                    )?;
                    tx.execute(
                        "UPDATE code_links SET proposal = ?2, proposal_author = ?3, proposal_at = ?4
                         WHERE id = ?1",
                        params![id, explanation, author, now],
                    )?;
                    insert_evidence(&tx, Owner::Link(id), evidence, "proposed")?;
                    tx.commit()?;
                    return Ok((id, LinkWrite::ProposedOnConfirmed));
                }
                _ => {
                    let known = fingerprints(&tx, "link_id = ?1", id)?;
                    if !has_new(evidence, &known) {
                        bail!(
                            "this link was discarded in review (L{id}); it is proposed again only with new evidence"
                        );
                    }
                    tx.execute(
                        "UPDATE code_links SET status = 'inferred', body = ?2, author = ?3,
                             updated_at = ?4, reviewed_at = NULL
                         WHERE id = ?1",
                        params![id, explanation, author, now],
                    )?;
                    (id, LinkWrite::Reopened)
                }
            },
        };
        insert_evidence(&tx, Owner::Link(id), evidence, "active")?;
        tx.commit()?;
        Ok((id, write))
    }

    /// Records a description proposed by an agent with its evidence. A text
    /// that was rejected for the object is refused unless the evidence
    /// holds something the rejected proposal did not cite.
    pub fn propose_description_with_evidence(
        &mut self,
        object_id: i64,
        text: &str,
        author: &str,
        evidence: &[NewEvidence],
    ) -> Result<i64> {
        let text = non_empty(text, "description")?.to_string();
        let author = non_empty(author, "author")?.to_string();
        if !evidence.is_empty() {
            check_evidence(evidence)?;
        }
        let tx = self.conn.transaction()?;
        let rejected: Vec<(i64, String)> = collect(
            &tx,
            "SELECT id, body FROM descriptions WHERE object_id = ?1 AND status = 'rejected'",
            [object_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let wanted = normalize(&text);
        for (rejected_id, body) in rejected {
            if normalize(&body) == wanted {
                let known = fingerprints(&tx, "description_id = ?1", rejected_id)?;
                if !has_new(evidence, &known) {
                    bail!(
                        "this description was rejected in review (#{rejected_id}); it is proposed again only with new evidence"
                    );
                }
            }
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
        Ok(id)
    }

    /// The evidence cited for a description proposal.
    pub fn description_evidence(&self, description_id: i64) -> Result<Vec<EvidenceView>> {
        evidence_views(&self.conn, "description_id = ?1", description_id)
    }

    /// Confirms or discards a link; for a confirmed link with a waiting
    /// proposal, takes or drops the proposal.
    pub fn review_link(&mut self, id: i64, approve: bool) -> Result<()> {
        self.review_link_checked(id, approve, None)?;
        Ok(())
    }

    /// As `review_link`, for a person who saw a text: if the SHA-256 (lowercase
    /// hex, see `text_hash`) of the text the review would act on (the waiting
    /// proposal of a confirmed link, else the link's text) is not
    /// `expected_hash`, or `expected_hash` is none, nothing is written and the
    /// answer is `false` (`true`: the review was written). The texts are
    /// compared byte for byte, through their hashes.
    pub fn review_link_if_current(
        &mut self,
        id: i64,
        approve: bool,
        expected_hash: Option<&str>,
    ) -> Result<bool> {
        self.review_link_checked(id, approve, Some(expected_hash))
    }

    /// `check` is none for no check, else the expected hash (none: always stale).
    fn review_link_checked(
        &mut self,
        id: i64,
        approve: bool,
        check: Option<Option<&str>>,
    ) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now(&tx)?;
        let found: Option<(String, String, Option<String>)> = tx
            .query_row(
                "SELECT status, body, proposal FROM code_links WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((status, body, proposal)) = found else {
            bail!("no link with id L{id}");
        };
        if let Some(expected) = check {
            let shown = match (status.as_str(), &proposal) {
                ("confirmed", Some(p)) => p,
                _ => &body,
            };
            let same = expected.is_some_and(|e| e == text_hash(shown));
            if !same {
                return Ok(false);
            }
        }
        match (status.as_str(), proposal.is_some(), approve) {
            ("inferred", _, true) => tx.execute(
                "UPDATE code_links SET status = 'confirmed', reviewed_at = ?2 WHERE id = ?1",
                params![id, now],
            )?,
            ("inferred", _, false) => tx.execute(
                "UPDATE code_links SET status = 'discarded', reviewed_at = ?2 WHERE id = ?1",
                params![id, now],
            )?,
            ("confirmed", true, true) => {
                // The proposal's evidence now backs the text; the old text's
                // evidence no longer does.
                tx.execute(
                    "DELETE FROM evidence WHERE link_id = ?1 AND state = 'active'",
                    [id],
                )?;
                tx.execute(
                    "UPDATE evidence SET state = 'active' WHERE link_id = ?1 AND state = 'proposed'",
                    [id],
                )?;
                tx.execute(
                    "UPDATE code_links SET body = proposal, author = proposal_author,
                         updated_at = proposal_at, reviewed_at = ?2,
                         proposal = NULL, proposal_author = NULL, proposal_at = NULL
                     WHERE id = ?1",
                    params![id, now],
                )?
            }
            ("confirmed", true, false) => {
                tx.execute(
                    "UPDATE evidence SET state = 'rejected' WHERE link_id = ?1 AND state = 'proposed'",
                    [id],
                )?;
                tx.execute(
                    "UPDATE code_links SET rejected_proposal = proposal,
                         proposal = NULL, proposal_author = NULL, proposal_at = NULL,
                         reviewed_at = ?2
                     WHERE id = ?1",
                    params![id, now],
                )?
            }
            (status, _, _) => bail!("link L{id} is already {status}, with nothing waiting"),
        };
        tx.commit()?;
        Ok(true)
    }

    /// The object a link (any status) is about, none for an unknown id.
    pub fn link_object_id(&self, link_id: i64) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT object_id FROM code_links WHERE id = ?1",
                [link_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Links waiting for review: inferred ones, and confirmed ones with a
    /// proposal, oldest first.
    pub fn pending_links(&self) -> Result<Vec<LinkView>> {
        self.links_where(
            "(l.status = 'inferred' OR (l.status = 'confirmed' AND l.proposal IS NOT NULL))",
        )
    }

    /// The links of the given objects (an `o.id IN (...)` condition), not
    /// discarded ones.
    pub(super) fn links_of(&self, ids_condition: &str) -> Result<Vec<LinkView>> {
        self.links_where(&format!("l.status <> 'discarded' AND {ids_condition}"))
    }

    fn links_where(&self, condition: &str) -> Result<Vec<LinkView>> {
        let rows: Vec<(LinkView, i64)> = collect(
            &self.conn,
            &format!(
                "SELECT l.id, s.name, o.schema_name, o.table_name, o.column_name, r.name, l.path,
                        l.body, l.status, l.author, l.updated_at, l.proposal, l.proposal_author
                 FROM code_links l JOIN objects o ON o.id = l.object_id
                 JOIN sources s ON s.id = o.source_id JOIN repos r ON r.id = l.repo_id
                 WHERE {condition} ORDER BY l.id"
            ),
            [],
            |r| {
                let id: i64 = r.get(0)?;
                Ok((
                    LinkView {
                        id: format!("L{id}"),
                        reference: object_ref(
                            &r.get::<_, String>(1)?,
                            &r.get::<_, String>(2)?,
                            &r.get::<_, String>(3)?,
                            &r.get::<_, String>(4)?,
                        ),
                        repo: r.get(5)?,
                        path: r.get(6)?,
                        explanation: r.get(7)?,
                        status: r.get(8)?,
                        author: r.get(9)?,
                        updated_at: r.get(10)?,
                        pending_proposal: r.get(11)?,
                        proposal_author: r.get(12)?,
                        evidence: Vec::new(),
                        proposal_evidence: Vec::new(),
                    },
                    id,
                ))
            },
        )?;
        rows.into_iter()
            .map(|(mut view, id)| {
                view.evidence =
                    evidence_views(&self.conn, "link_id = ?1 AND state = 'active'", id)?;
                view.proposal_evidence =
                    evidence_views(&self.conn, "link_id = ?1 AND state = 'proposed'", id)?;
                Ok(view)
            })
            .collect()
    }
}

/// The SHA-256 of the bytes of `text`, in lowercase hex: what a review form
/// posts to say which text it showed.
pub fn text_hash(text: &str) -> String {
    crate::s3::sigv4::hex(&Sha256::digest(text.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repos::Provider;
    use crate::store::NewRepo;

    fn store_with_table() -> (Store, i64, i64) {
        let (mut store, _) = crate::store::tests::store_with_shop();
        let repo = store
            .add_repo(&NewRepo {
                name: "models",
                provider: Provider::Git,
                url: "https://git.acme.test/models.git",
                username: "",
                branch: "main",
                token_sealed: None,
            })
            .unwrap();
        let table = store.resolve_table(Some("shop"), "orders").unwrap();
        (store, table.id, repo)
    }

    fn code(line: u32) -> NewEvidence {
        NewEvidence::Code {
            repo: "models".into(),
            path: "models/orders.sql".into(),
            line,
            commit: "a".repeat(40),
        }
    }

    #[test]
    fn a_link_needs_evidence() {
        let (mut store, table, repo) = store_with_table();
        let err = store
            .link_code(
                table,
                repo,
                "models/orders.sql",
                "builds orders",
                "agent:x",
                &[],
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("evidence is required"), "{err}");
        assert!(store.pending_links().unwrap().is_empty());
    }

    #[test]
    fn a_link_names_its_object_whatever_its_status() {
        let (mut store, table, repo) = store_with_table();
        assert_eq!(store.link_object_id(1).unwrap(), None);
        let (id, _) = store
            .link_code(
                table,
                repo,
                "models/orders.sql",
                "builds orders",
                "agent:x",
                &[code(1)],
            )
            .unwrap();
        assert_eq!(store.link_object_id(id).unwrap(), Some(table));
        store.review_link(id, false).unwrap();
        assert_eq!(store.link_object_id(id).unwrap(), Some(table));
        assert_eq!(store.link_object_id(id + 1).unwrap(), None);
    }

    #[test]
    fn a_confirmed_link_is_never_overwritten() {
        let (mut store, table, repo) = store_with_table();
        let (id, write) = store
            .link_code(
                table,
                repo,
                "models/orders.sql",
                "builds orders",
                "agent:x",
                &[code(1)],
            )
            .unwrap();
        assert_eq!(write, LinkWrite::Created);
        store.review_link(id, true).unwrap();
        let (_, write) = store
            .link_code(
                table,
                repo,
                "models/orders.sql",
                "deletes orders",
                "agent:y",
                &[code(2)],
            )
            .unwrap();
        assert_eq!(write, LinkWrite::ProposedOnConfirmed);
        let pending = store.pending_links().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].explanation, "builds orders");
        assert_eq!(pending[0].status, "confirmed");
        assert_eq!(
            pending[0].pending_proposal.as_deref(),
            Some("deletes orders")
        );
        // Rejecting the proposal keeps the confirmed text.
        store.review_link(id, false).unwrap();
        let ids = format!("o.id IN ({table})");
        let links = store.links_of(&ids).unwrap();
        assert_eq!(links[0].explanation, "builds orders");
        assert_eq!(links[0].status, "confirmed");
        assert!(links[0].pending_proposal.is_none());
    }

    #[test]
    fn a_proposal_on_a_confirmed_link_keeps_its_evidence_apart() {
        let (mut store, table, repo) = store_with_table();
        let path = "models/orders.sql";
        let (id, _) = store
            .link_code(table, repo, path, "builds orders", "agent:x", &[code(1)])
            .unwrap();
        store.review_link(id, true).unwrap();
        store
            .link_code(table, repo, path, "deletes orders", "agent:y", &[code(5)])
            .unwrap();
        let ids = format!("o.id IN ({table})");
        let link = &store.links_of(&ids).unwrap()[0];
        assert_eq!(
            link.evidence.len(),
            1,
            "the reviewed text keeps only its own"
        );
        assert_eq!(link.proposal_evidence[0].line, Some(5));
        assert_eq!(link.proposal_author.as_deref(), Some("agent:y"));
        // Rejected: its evidence never backs the confirmed text, and the
        // same text needs new evidence to come back.
        store.review_link(id, false).unwrap();
        let link = &store.links_of(&ids).unwrap()[0];
        assert_eq!(link.evidence.len(), 1);
        assert!(link.proposal_evidence.is_empty());
        let err = store
            .link_code(table, repo, path, "Deletes  orders", "agent:y", &[code(5)])
            .unwrap_err()
            .to_string();
        assert!(err.contains("rejected"), "{err}");
        store
            .link_code(table, repo, path, "deletes orders", "agent:y", &[code(6)])
            .unwrap();
        // Accepted: the proposal's evidence replaces the old text's.
        store.review_link(id, true).unwrap();
        let link = &store.links_of(&ids).unwrap()[0];
        assert_eq!(link.explanation, "deletes orders");
        assert_eq!(link.evidence[0].line, Some(6));
        assert_eq!(link.evidence.len(), 1);
    }

    fn link_state(store: &Store, id: i64) -> (String, String, Option<String>) {
        store
            .conn
            .query_row(
                "SELECT status, body, proposal FROM code_links WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    }

    #[test]
    fn a_review_of_a_changed_inferred_text_or_without_text_writes_nothing() {
        let (mut store, table, repo) = store_with_table();
        let path = "models/orders.sql";
        let (id, _) = store
            .link_code(table, repo, path, "builds orders", "agent:x", &[code(1)])
            .unwrap();
        let (_, write) = store
            .link_code(table, repo, path, "deletes orders", "agent:y", &[code(2)])
            .unwrap();
        assert_eq!(write, LinkWrite::Updated);
        let before = link_state(&store, id);
        for approve in [true, false] {
            let old = text_hash("builds orders");
            for expected in [Some(old.as_str()), Some("builds orders"), Some(""), None] {
                let done = store.review_link_if_current(id, approve, expected).unwrap();
                assert!(!done, "{approve} {expected:?}");
                assert_eq!(link_state(&store, id), before);
            }
        }
        assert!(
            store
                .review_link_if_current(id, true, Some(&text_hash("deletes orders")))
                .unwrap()
        );
        assert_eq!(link_state(&store, id).0, "confirmed");
    }

    #[test]
    fn the_text_hash_is_the_lowercase_hex_sha256_of_the_bytes() {
        assert_eq!(
            text_hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_checked_review_takes_the_hash_of_a_text_differing_by_any_byte_as_stale() {
        let stored = "one\r\ntwo \"q\" \0 end";
        let (mut store, table, repo) = store_with_table();
        let (id, _) = store
            .link_code(
                table,
                repo,
                "models/orders.sql",
                stored,
                "agent:x",
                &[code(1)],
            )
            .unwrap();
        let before = link_state(&store, id);
        let others = [
            "one\ntwo \"q\" \0 end",
            "one\rtwo \"q\" \0 end",
            "one\r\ntwo \"q\" \u{fffd} end",
            "one\r\ntwo \"q\"  end",
            "one\r\ntwo \"q\" \0 end ",
            "One\r\ntwo \"q\" \0 end",
        ];
        for other in others {
            assert!(
                !store
                    .review_link_if_current(id, true, Some(&text_hash(other)))
                    .unwrap(),
                "{other:?}"
            );
            assert_eq!(link_state(&store, id), before);
        }
        assert!(
            store
                .review_link_if_current(id, true, Some(&text_hash(stored)))
                .unwrap()
        );
        assert_eq!(link_state(&store, id).0, "confirmed");
    }

    #[test]
    fn a_review_of_a_replaced_proposal_writes_nothing_and_the_shown_one_is_taken_or_rejected() {
        let (mut store, table, repo) = store_with_table();
        let path = "models/orders.sql";
        let (id, _) = store
            .link_code(table, repo, path, "builds orders", "agent:x", &[code(1)])
            .unwrap();
        store.review_link(id, true).unwrap();
        store
            .link_code(table, repo, path, "deletes orders", "agent:y", &[code(2)])
            .unwrap();
        store
            .link_code(table, repo, path, "drops orders", "agent:y", &[code(3)])
            .unwrap();
        let before = link_state(&store, id);
        // The link's text, and the replaced proposal, are not what waits now.
        let (built, deleted) = (text_hash("builds orders"), text_hash("deletes orders"));
        for expected in [Some(built.as_str()), Some(deleted.as_str()), None] {
            for approve in [true, false] {
                assert!(
                    !store.review_link_if_current(id, approve, expected).unwrap(),
                    "{approve} {expected:?}"
                );
                assert_eq!(link_state(&store, id), before);
            }
        }
        assert!(
            store
                .review_link_if_current(id, true, Some(&text_hash("drops orders")))
                .unwrap()
        );
        let (status, body, proposal) = link_state(&store, id);
        assert_eq!(
            (status.as_str(), body.as_str()),
            ("confirmed", "drops orders")
        );
        assert_eq!(proposal, None);
        store
            .link_code(table, repo, path, "deletes orders", "agent:y", &[code(4)])
            .unwrap();
        assert!(
            store
                .review_link_if_current(id, false, Some(&deleted))
                .unwrap()
        );
        assert_eq!(link_state(&store, id).1, "drops orders");
    }

    #[test]
    fn a_checked_review_keeps_the_errors_of_an_unknown_link_and_one_with_nothing_waiting() {
        let (mut store, table, repo) = store_with_table();
        let (id, _) = store
            .link_code(
                table,
                repo,
                "models/orders.sql",
                "builds orders",
                "agent:x",
                &[code(1)],
            )
            .unwrap();
        let err = store
            .review_link_if_current(id + 1, true, Some(&text_hash("x")))
            .unwrap_err()
            .to_string();
        assert!(err.contains("no link with id"), "{err}");
        store.review_link(id, true).unwrap();
        let err = store
            .review_link_if_current(id, true, Some(&text_hash("builds orders")))
            .unwrap_err()
            .to_string();
        assert!(err.contains("nothing waiting"), "{err}");
    }

    #[test]
    fn a_discarded_link_comes_back_only_with_new_evidence() {
        let (mut store, table, repo) = store_with_table();
        let (id, _) = store
            .link_code(
                table,
                repo,
                "models/orders.sql",
                "builds orders",
                "agent:x",
                &[code(1)],
            )
            .unwrap();
        store.review_link(id, false).unwrap();
        let err = store
            .link_code(
                table,
                repo,
                "models/orders.sql",
                "builds orders!",
                "agent:x",
                &[code(1)],
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("new evidence"), "{err}");
        let (_, write) = store
            .link_code(
                table,
                repo,
                "models/orders.sql",
                "builds orders",
                "agent:x",
                &[code(1), code(9)],
            )
            .unwrap();
        assert_eq!(write, LinkWrite::Reopened);
        // The line cited again is not stored twice.
        assert_eq!(store.pending_links().unwrap()[0].evidence.len(), 2);
    }

    #[test]
    fn a_rejected_description_comes_back_only_with_new_evidence() {
        let (mut store, table, _) = store_with_table();
        let note = NewEvidence::Note {
            text: "read in the order service".into(),
        };
        let id = store
            .propose_description_with_evidence(
                table,
                "Orders placed",
                "agent:x",
                &[note.clone()][..],
            )
            .unwrap();
        store.review(id, false).unwrap();
        for evidence in [vec![], vec![note.clone()]] {
            let err = store
                .propose_description_with_evidence(
                    table,
                    "  orders   PLACED ",
                    "agent:x",
                    &evidence,
                )
                .unwrap_err()
                .to_string();
            assert!(err.contains("rejected"), "{err}");
        }
        let id = store
            .propose_description_with_evidence(table, "Orders placed", "agent:x", &[code(3)])
            .unwrap();
        assert_eq!(store.description_evidence(id).unwrap()[0].line, Some(3));
        // Another text needs no evidence.
        store
            .propose_description_with_evidence(table, "Orders of customers", "agent:x", &[])
            .unwrap();
    }

    #[test]
    fn removing_a_repository_removes_its_links() {
        let (mut store, table, repo) = store_with_table();
        store
            .link_code(
                table,
                repo,
                "models/orders.sql",
                "builds orders",
                "agent:x",
                &[code(1)],
            )
            .unwrap();
        store.remove_repo("models").unwrap();
        assert!(store.pending_links().unwrap().is_empty());
    }
}
