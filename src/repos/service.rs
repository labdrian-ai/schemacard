//! What the command line and the MCP tools do with repositories: test,
//! check, clone and read them. The store lock is never held while git runs.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

use super::git::{Auth, Git, Probe};
use crate::crypto::Cipher;
use crate::store::{RepoRecord, Store};
use crate::sync::lock;

/// The repositories of one store, with the key that opens their tokens.
pub struct Repos {
    store: Arc<Mutex<Store>>,
    cipher: Option<Arc<Cipher>>,
    git: Git,
    clones_dir: PathBuf,
}

/// What `repo check` found for one repository.
#[derive(Debug, Clone, Serialize)]
pub struct CheckReport {
    pub name: String,
    #[serde(flatten)]
    pub probe: Probe,
    pub needs_study: bool,
}

impl Repos {
    /// `cipher` may be absent when no key file exists; then only
    /// repositories without a token can be reached.
    pub fn new(
        store: Arc<Mutex<Store>>,
        cipher: Option<Arc<Cipher>>,
        git: Git,
        clones_dir: PathBuf,
    ) -> Self {
        Self {
            store,
            cipher,
            git,
            clones_dir,
        }
    }

    pub fn store(&self) -> &Arc<Mutex<Store>> {
        &self.store
    }

    pub fn git(&self) -> &Git {
        &self.git
    }

    pub fn clones_dir(&self) -> &std::path::Path {
        &self.clones_dir
    }

    pub fn record(&self, name: &str) -> Result<RepoRecord> {
        lock(&self.store)?.require_repo(name)
    }

    /// The user name and token git sends for `repo`, if it has a token.
    pub fn auth(&self, repo: &RepoRecord) -> Result<Option<Auth>> {
        let Some(sealed) = &repo.token_sealed else {
            return Ok(None);
        };
        let cipher = self.cipher.as_ref().ok_or_else(|| {
            anyhow!(
                "repository {} has a token, but no key file was found to open it",
                repo.name
            )
        })?;
        let token = String::from_utf8(cipher.open(&super::token_context(&repo.name), sealed)?)
            .context("the stored token is not text")?;
        Ok(Some(Auth {
            username: repo.username.clone(),
            token,
        }))
    }

    /// Checks the repository and branch without cloning, and stores the
    /// outcome.
    pub async fn test(&self, name: &str) -> Result<Probe> {
        let repo = self.record(name)?;
        let auth = self.auth(&repo)?;
        let probe = self
            .git
            .probe(&repo.url, &repo.branch, auth.as_ref())
            .await?;
        lock(&self.store)?.record_repo_test(repo.id, probe.outcome())?;
        Ok(probe)
    }

    /// Reads the branch head without cloning and stores it; a failure is
    /// stored as the check's error and keeps the head known before.
    pub async fn check(&self, name: &str) -> Result<CheckReport> {
        let repo = self.record(name)?;
        let auth = self.auth(&repo)?;
        let probe = self
            .git
            .probe(&repo.url, &repo.branch, auth.as_ref())
            .await?;
        let head = match &probe {
            Probe::Connected { commit } => Ok(commit.as_str()),
            other => Err(other.outcome()),
        };
        let mut store = lock(&self.store)?;
        store.record_repo_check(repo.id, head)?;
        let after = store.require_repo(name)?;
        Ok(CheckReport {
            name: name.to_string(),
            probe,
            needs_study: crate::store::repos_needs_study(
                after.studied_commit.as_deref(),
                after.head_commit.as_deref(),
            ),
        })
    }

    /// Fails when the repository does not exist.
    pub fn require(&self, name: &str) -> Result<()> {
        if lock(&self.store)?.repo(name)?.is_none() {
            bail!("no repository named {name}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repos::Provider;
    use crate::repos::git::tests::{fixture, test_git};
    use crate::store::NewRepo;

    pub(crate) fn repos_for(url: &str, dir: &std::path::Path) -> Repos {
        let mut store = Store::open_in_memory().unwrap();
        store
            .add_repo(&NewRepo {
                name: "shop",
                provider: Provider::Git,
                url,
                username: "",
                branch: "main",
                token_sealed: None,
            })
            .unwrap();
        Repos::new(
            Arc::new(Mutex::new(store)),
            None,
            test_git(dir),
            dir.join("clones"),
        )
    }

    #[tokio::test]
    async fn a_check_records_the_head_and_a_failed_check_keeps_it() {
        let repo = fixture(&[("README.md", "acme\n")]);
        let repos = repos_for(&repo.url, repo.dir.path());
        let first = repos.check("shop").await.unwrap();
        assert!(first.needs_study, "never studied");
        let summary = &lock(repos.store()).unwrap().repos().unwrap()[0];
        assert_eq!(summary.head_commit.as_deref(), Some(repo.commit.as_str()));

        // The branch moves: the check follows it.
        let moved = repo.commit_file("docs/notes.md", "orders are append-only\n");
        repos.check("shop").await.unwrap();
        let summary = &lock(repos.store()).unwrap().repos().unwrap()[0];
        assert_eq!(summary.head_commit.as_deref(), Some(moved.as_str()));
        let repo_commit = moved;

        // The remote disappears: the check fails and the head stays.
        std::fs::rename(
            repo.dir.path().join("shop.git"),
            repo.dir.path().join("moved.git"),
        )
        .unwrap();
        let failed = repos.check("shop").await.unwrap();
        assert_eq!(failed.probe.outcome(), "unreachable");
        let summary = &lock(repos.store()).unwrap().repos().unwrap()[0];
        assert_eq!(summary.head_commit.as_deref(), Some(repo_commit.as_str()));
        assert_eq!(summary.last_check_error.as_deref(), Some("unreachable"));
    }

    #[tokio::test]
    async fn a_test_stores_its_outcome() {
        let repo = fixture(&[("README.md", "acme\n")]);
        let repos = repos_for(&repo.url, repo.dir.path());
        assert_eq!(repos.test("shop").await.unwrap().outcome(), "connected");
        let summary = &lock(repos.store()).unwrap().repos().unwrap()[0];
        assert_eq!(summary.last_test_result.as_deref(), Some("connected"));
        assert!(summary.last_test_at.is_some());
        assert!(repos.test("nope").await.is_err());
    }

    #[tokio::test]
    async fn a_token_without_a_key_is_a_clear_error() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .add_repo(&NewRepo {
                name: "private",
                provider: Provider::Github,
                url: "https://github.com/acme/private.git",
                username: "x-access-token",
                branch: "main",
                token_sealed: Some(b"sealed"),
            })
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let repos = Repos::new(
            Arc::new(Mutex::new(store)),
            None,
            test_git(dir.path()),
            dir.path().join("clones"),
        );
        let err = repos.test("private").await.unwrap_err().to_string();
        assert!(err.contains("no key file"), "{err}");
    }
}
