//! Registered code repositories and their study state.

use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

use super::{Store, collect};
use crate::repos::Provider;

pub(super) const MIGRATION_2: &str = r#"
-- A code repository. The token is sealed like a connection string; the
-- rest is what `repo test`, `repo check`, a clone and a study recorded.
CREATE TABLE repos (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    provider TEXT NOT NULL CHECK (provider IN ('github', 'bitbucket', 'git')),
    url TEXT NOT NULL,
    username TEXT NOT NULL,
    branch TEXT NOT NULL,
    token_sealed BLOB,
    created_at TEXT NOT NULL,
    docs_path TEXT,
    last_test_result TEXT,
    last_test_at TEXT,
    head_commit TEXT,
    checked_at TEXT,
    last_check_error TEXT,
    studied_commit TEXT,
    studied_at TEXT,
    clone_path TEXT,
    clone_commit TEXT,
    clone_url TEXT,
    clone_branch TEXT,
    cloned_at TEXT,
    clone_used_at TEXT,
    UNIQUE (url, branch)
);
"#;

/// What `repo add` stores.
pub struct NewRepo<'a> {
    pub name: &'a str,
    pub provider: Provider,
    pub url: &'a str,
    pub username: &'a str,
    pub branch: &'a str,
    pub token_sealed: Option<&'a [u8]>,
}

/// A repository as stored, with its sealed token. Never serialized.
#[derive(Debug, Clone)]
pub struct RepoRecord {
    pub id: i64,
    pub name: String,
    pub provider: Provider,
    pub url: String,
    pub username: String,
    pub branch: String,
    pub token_sealed: Option<Vec<u8>>,
    pub docs_path: Option<String>,
    pub head_commit: Option<String>,
    pub studied_commit: Option<String>,
    pub clone: Option<CloneRecord>,
}

/// The clone a repository has on disk, and what it was made from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneRecord {
    pub path: String,
    pub commit: String,
    pub url: String,
    pub branch: String,
    pub cloned_at: String,
}

/// A repository as shown to people and agents: no token, only whether one
/// is stored.
#[derive(Debug, Clone, Serialize)]
pub struct RepoSummary {
    pub name: String,
    pub provider: Provider,
    pub url: String,
    pub branch: String,
    pub has_token: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docs_path: Option<String>,
    pub needs_study: bool,
    pub studied_commit: Option<String>,
    pub studied_at: Option<String>,
    pub head_commit: Option<String>,
    pub checked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_check_error: Option<String>,
    pub last_test_result: Option<String>,
    pub last_test_at: Option<String>,
    pub cloned: bool,
    pub clone_commit: Option<String>,
    pub cloned_at: Option<String>,
}

/// Never studied, or the branch moved since: a head that is not known yet
/// does not count as a move.
pub fn needs_study(studied: Option<&str>, head: Option<&str>) -> bool {
    match (studied, head) {
        (None, _) => true,
        (Some(studied), Some(head)) => studied != head,
        (Some(_), None) => false,
    }
}

const RECORD_COLUMNS: &str = "id, name, provider, url, username, branch, token_sealed, docs_path,
    head_commit, studied_commit, clone_path, clone_commit, clone_url, clone_branch, cloned_at";

fn record(r: &rusqlite::Row<'_>) -> rusqlite::Result<RepoRecord> {
    let provider: String = r.get(2)?;
    let clone_path: Option<String> = r.get(10)?;
    let clone = match clone_path {
        Some(path) => Some(CloneRecord {
            path,
            commit: r.get(11)?,
            url: r.get(12)?,
            branch: r.get(13)?,
            cloned_at: r.get(14)?,
        }),
        None => None,
    };
    Ok(RepoRecord {
        id: r.get(0)?,
        name: r.get(1)?,
        provider: Provider::parse(&provider).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, e.into())
        })?,
        url: r.get(3)?,
        username: r.get(4)?,
        branch: r.get(5)?,
        token_sealed: r.get(6)?,
        docs_path: r.get(7)?,
        head_commit: r.get(8)?,
        studied_commit: r.get(9)?,
        clone,
    })
}

/// The repository that already follows `url` (however spelled, see
/// [`crate::repos::remote_key`]) on `branch`, if any.
fn same_remote(conn: &rusqlite::Connection, url: &str, branch: &str) -> Result<Option<String>> {
    let key = crate::repos::remote_key(url);
    let rows: Vec<(String, String)> = collect(
        conn,
        "SELECT name, url FROM repos WHERE branch = ?1",
        [branch],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(rows
        .into_iter()
        .find(|(_, other)| crate::repos::remote_key(other) == key)
        .map(|(name, _)| name))
}

impl Store {
    /// The repository that already follows this remote and branch, so a
    /// caller can refuse a duplicate before it reads a token.
    pub fn repo_following(&self, url: &str, branch: &str) -> Result<Option<String>> {
        same_remote(&self.conn, url, branch)
    }

    /// Registers a repository. Its name, and its URL with its branch, must
    /// be new.
    pub fn add_repo(&mut self, repo: &NewRepo<'_>) -> Result<i64> {
        super::validate_source_name(repo.name)?;
        crate::repos::check_branch(repo.branch)?;
        let now = self.now()?;
        let tx = self.conn.transaction()?;
        let name_taken = tx
            .query_row("SELECT 1 FROM repos WHERE name = ?1", [repo.name], |_| {
                Ok(())
            })
            .optional()?
            .is_some();
        if name_taken {
            bail!("a repository named {} already exists", repo.name);
        }
        if let Some(other) = same_remote(&tx, repo.url, repo.branch)? {
            bail!(
                "repository {other} already follows {} on branch {}",
                repo.url,
                repo.branch
            );
        }
        tx.execute(
            "INSERT INTO repos (name, provider, url, username, branch, token_sealed, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                repo.name,
                repo.provider.as_str(),
                repo.url,
                repo.username,
                repo.branch,
                repo.token_sealed,
                now
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(id)
    }

    pub fn repo(&self, name: &str) -> Result<Option<RepoRecord>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {RECORD_COLUMNS} FROM repos WHERE name = ?1"),
                [name],
                record,
            )
            .optional()?)
    }

    /// The repository, or an error that names it.
    pub fn require_repo(&self, name: &str) -> Result<RepoRecord> {
        self.repo(name)?
            .ok_or_else(|| anyhow::anyhow!("no repository named {name}"))
    }

    pub fn repo_records(&self) -> Result<Vec<RepoRecord>> {
        collect(
            &self.conn,
            &format!("SELECT {RECORD_COLUMNS} FROM repos ORDER BY name"),
            [],
            record,
        )
    }

    /// Every repository with its study state, by name.
    pub fn repos(&self) -> Result<Vec<RepoSummary>> {
        collect(
            &self.conn,
            "SELECT name, provider, url, branch, token_sealed IS NOT NULL, docs_path,
                    studied_commit, studied_at, head_commit, checked_at, last_check_error,
                    last_test_result, last_test_at, clone_path IS NOT NULL, clone_commit, cloned_at
             FROM repos ORDER BY name",
            [],
            |r| {
                let provider: String = r.get(1)?;
                let studied: Option<String> = r.get(6)?;
                let head: Option<String> = r.get(8)?;
                Ok(RepoSummary {
                    name: r.get(0)?,
                    provider: Provider::parse(&provider).unwrap_or(Provider::Git),
                    url: r.get(2)?,
                    branch: r.get(3)?,
                    has_token: r.get(4)?,
                    docs_path: r.get(5)?,
                    needs_study: needs_study(studied.as_deref(), head.as_deref()),
                    studied_commit: studied,
                    studied_at: r.get(7)?,
                    head_commit: head,
                    checked_at: r.get(9)?,
                    last_check_error: r.get(10)?,
                    last_test_result: r.get(11)?,
                    last_test_at: r.get(12)?,
                    cloned: r.get(13)?,
                    clone_commit: r.get(14)?,
                    cloned_at: r.get(15)?,
                })
            },
        )
    }

    /// Records the outcome of `repo test` and when it ran.
    pub fn record_repo_test(&mut self, id: i64, outcome: &str) -> Result<()> {
        let now = self.now()?;
        self.conn.execute(
            "UPDATE repos SET last_test_result = ?2, last_test_at = ?3 WHERE id = ?1",
            params![id, outcome, now],
        )?;
        Ok(())
    }

    /// Records a check: the branch head when it was read, or else the
    /// error, keeping the head known before so a failed check never changes
    /// whether the repository needs study.
    pub fn record_repo_check(&mut self, id: i64, head: Result<&str, &str>) -> Result<()> {
        let now = self.now()?;
        match head {
            Ok(head) => self.conn.execute(
                "UPDATE repos SET head_commit = ?2, checked_at = ?3, last_check_error = NULL
                 WHERE id = ?1",
                params![id, head, now],
            )?,
            Err(error) => self.conn.execute(
                "UPDATE repos SET checked_at = ?2, last_check_error = ?3 WHERE id = ?1",
                params![id, now, error],
            )?,
        };
        Ok(())
    }

    /// Sets or clears the docs folder, a path already checked against the
    /// branch.
    pub fn set_docs_path(&mut self, id: i64, path: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE repos SET docs_path = ?2 WHERE id = ?1",
            params![id, path],
        )?;
        Ok(())
    }

    /// Records the clone now on disk; it counts as just used.
    pub fn record_clone(&mut self, id: i64, clone: &CloneRecord) -> Result<()> {
        let now = self.now()?;
        self.conn.execute(
            "UPDATE repos SET clone_path = ?2, clone_commit = ?3, clone_url = ?4,
                 clone_branch = ?5, cloned_at = ?6, clone_used_at = ?6
             WHERE id = ?1",
            params![id, clone.path, clone.commit, clone.url, clone.branch, now],
        )?;
        Ok(())
    }

    /// Forgets a repository's clone, once its folder is gone.
    pub fn clear_clone(&mut self, id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE repos SET clone_path = NULL, clone_commit = NULL, clone_url = NULL,
                 clone_branch = NULL, cloned_at = NULL, clone_used_at = NULL
             WHERE id = ?1",
            [id],
        )?;
        Ok(())
    }

    /// Forgets the clone at `path` only if it is still the recorded one and
    /// still unused for `idle_seconds`. Returns whether it did.
    pub fn clear_clone_if_idle(&mut self, id: i64, path: &str, idle_seconds: i64) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE repos SET clone_path = NULL, clone_commit = NULL, clone_url = NULL,
                 clone_branch = NULL, cloned_at = NULL, clone_used_at = NULL
             WHERE id = ?1 AND clone_path = ?2
               AND clone_used_at < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?3)",
            params![id, path, format!("-{idle_seconds} seconds")],
        )?;
        Ok(changed == 1)
    }

    /// Marks a clone as used now, which postpones its removal.
    pub fn touch_clone(&mut self, id: i64) -> Result<()> {
        let now = self.now()?;
        self.conn.execute(
            "UPDATE repos SET clone_used_at = ?2 WHERE id = ?1 AND clone_path IS NOT NULL",
            params![id, now],
        )?;
        Ok(())
    }

    /// Repositories whose clone was not used for `idle_seconds`, with the
    /// clone's folder.
    pub fn idle_clones(&self, idle_seconds: i64) -> Result<Vec<(i64, String)>> {
        collect(
            &self.conn,
            "SELECT id, clone_path FROM repos
             WHERE clone_path IS NOT NULL
               AND clone_used_at < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)",
            [format!("-{idle_seconds} seconds")],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    /// The age of a clone in seconds, when there is one.
    pub fn clone_age_seconds(&self, id: i64) -> Result<Option<f64>> {
        Ok(self.conn.query_row(
            "SELECT (julianday('now') - julianday(cloned_at)) * 86400.0 FROM repos WHERE id = ?1",
            [id],
            |r| r.get(0),
        )?)
    }

    /// Records that the code was studied at the clone's commit.
    pub fn mark_studied(&mut self, id: i64, commit: &str) -> Result<String> {
        let now = self.now()?;
        self.conn.execute(
            "UPDATE repos SET studied_commit = ?2, studied_at = ?3 WHERE id = ?1",
            params![id, commit, now],
        )?;
        Ok(now)
    }

    /// Removes a repository. Returns false if absent. Its clone on disk is
    /// the caller's to remove.
    pub fn remove_repo(&mut self, name: &str) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM repos WHERE name = ?1", [name])?
            > 0)
    }

    /// One secret already sealed in the store, with the context it was
    /// sealed under, so a new secret is sealed only with the same key.
    pub fn any_sealed_secret(&self) -> Result<Option<(String, Vec<u8>)>> {
        let source: Option<(String, Vec<u8>)> = self
            .conn
            .query_row(
                "SELECT name, dsn_sealed FROM sources ORDER BY id LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if source.is_some() {
            return Ok(source);
        }
        Ok(self
            .conn
            .query_row(
                "SELECT name, token_sealed FROM repos WHERE token_sealed IS NOT NULL
                 ORDER BY id LIMIT 1",
                [],
                |r| {
                    Ok((
                        crate::repos::token_context(&r.get::<_, String>(0)?),
                        r.get(1)?,
                    ))
                },
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo<'a>(name: &'a str, url: &'a str, branch: &'a str) -> NewRepo<'a> {
        NewRepo {
            name,
            provider: Provider::Github,
            url,
            username: "x-access-token",
            branch,
            token_sealed: Some(b"sealed"),
        }
    }

    #[test]
    fn a_repository_is_unique_by_name_and_by_url_with_branch() {
        let mut store = Store::open_in_memory().unwrap();
        let url = "https://github.com/acme/shop.git";
        store.add_repo(&repo("shop", url, "main")).unwrap();
        assert!(store.add_repo(&repo("shop", url, "dev")).is_err());
        let err = store
            .add_repo(&repo("shop2", url, "main"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("shop"), "{err}");
        assert!(
            store
                .add_repo(&repo("shop3", "https://github.com/Acme/Shop", "main"))
                .is_err()
        );
        store.add_repo(&repo("shop-dev", url, "dev")).unwrap();
        assert!(store.add_repo(&repo("bad", url, "-x")).is_err());
        assert!(store.add_repo(&repo("bad name", url, "x")).is_err());

        let all = store.repos().unwrap();
        assert_eq!(all.len(), 2);
        assert!(all[0].has_token && all[0].needs_study && !all[0].cloned);
        let json = serde_json::to_string(&all).unwrap();
        assert!(!json.contains("sealed"), "{json}");

        assert!(store.remove_repo("shop").unwrap());
        assert!(!store.remove_repo("shop").unwrap());
        assert!(store.repo("shop").unwrap().is_none());
    }

    #[test]
    fn a_sealed_token_counts_as_a_secret_of_the_store() {
        let mut store = Store::open_in_memory().unwrap();
        assert!(store.any_sealed_secret().unwrap().is_none());
        let mut public = repo("pub", "https://github.com/acme/pub.git", "main");
        public.token_sealed = None;
        store.add_repo(&public).unwrap();
        assert!(store.any_sealed_secret().unwrap().is_none());
        store
            .add_repo(&repo("shop", "https://github.com/acme/shop.git", "main"))
            .unwrap();
        let (context, sealed) = store.any_sealed_secret().unwrap().unwrap();
        assert_eq!(
            (context.as_str(), sealed.as_slice()),
            ("repo:shop", &b"sealed"[..])
        );
    }

    #[test]
    fn needs_study_until_studied_at_the_head() {
        assert!(needs_study(None, None));
        assert!(needs_study(None, Some("a")));
        assert!(!needs_study(Some("a"), Some("a")));
        assert!(needs_study(Some("a"), Some("b")));
        assert!(!needs_study(Some("a"), None));
    }

    #[test]
    fn two_processes_upgrading_one_store_at_once_both_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(&format!(
                "BEGIN; {} PRAGMA user_version = 1; COMMIT;",
                super::super::MIGRATION_1
            ))
            .unwrap();
        }
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let (path, barrier) = (path.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    Store::open(&path).map(|_| ())
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap().unwrap();
        }
    }

    #[test]
    fn a_version_1_store_gains_the_repository_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(&format!(
                "BEGIN; {} PRAGMA user_version = 1; COMMIT;",
                super::super::MIGRATION_1
            ))
            .unwrap();
        }
        let mut store = Store::open(&path).unwrap();
        store
            .add_repo(&repo("shop", "https://github.com/acme/shop.git", "main"))
            .unwrap();
        let version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, super::super::SCHEMA_VERSION);
    }
}
