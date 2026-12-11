//! What the command line and the MCP tools do with repositories: test,
//! check, clone and read them. The store lock is never held while git runs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

use super::forge::{Forge, Target};
use super::git::{Auth, CloneLimits, Git, Probe};
use crate::crypto::Cipher;
use crate::store::{CloneRecord, RepoRecord, Store};
use crate::sync::lock;

/// A clone not used for this long is removed.
pub const CLONE_IDLE: Duration = Duration::from_secs(24 * 60 * 60);
/// Docs are read from a clone at most this old.
pub const DOCS_MAX_AGE: Duration = Duration::from_secs(5 * 60);

/// A repository's docs folder after it was set or cleared.
#[derive(Debug, Serialize)]
pub struct DocsFolder {
    pub repo: String,
    pub docs_folder: Option<String>,
    /// The commit the folder was checked at.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

/// The repositories of one store, with the key that opens their tokens.
pub struct Repos {
    store: Arc<Mutex<Store>>,
    cipher: Option<Arc<Cipher>>,
    git: Git,
    clones_dir: PathBuf,
    limits: CloneLimits,
    /// One lock per repository; it holds when its last clone finished.
    ops: Mutex<HashMap<i64, Arc<tokio::sync::Mutex<Option<LastClone>>>>>,
    /// Clone attempts started, for tests.
    attempts: std::sync::atomic::AtomicUsize,
    /// The forge API client, made on first use.
    forge: Mutex<Option<Arc<Forge>>>,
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
        // Absolute, so the "inside the clones directory" check compares
        // like with like.
        let clones_dir = std::path::absolute(&clones_dir).unwrap_or(clones_dir);
        Self {
            store,
            cipher,
            git,
            clones_dir,
            limits: CloneLimits::default(),
            ops: Mutex::new(HashMap::new()),
            attempts: std::sync::atomic::AtomicUsize::new(0),
            forge: Mutex::new(None),
        }
    }

    /// Another forge client, such as one pointed at a local server. For tests.
    pub fn with_forge(self, forge: Forge) -> Self {
        *self.forge.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(forge));
        self
    }

    /// The forge client and what it reads for repository `name`: refused
    /// for a generic Git repository, which has no forge API.
    pub fn forge_target(&self, name: &str) -> Result<(Arc<Forge>, Target)> {
        let repo = self.record(name)?;
        let Some((owner, path)) = super::forge_path(repo.provider, &repo.url) else {
            bail!(
                "{} is a Git repository with no forge API; pull requests, issues and CI runs are read from GitHub and Bitbucket only",
                repo.name
            );
        };
        let token = self.auth(&repo)?.map(|a| a.token);
        let forge = {
            let mut slot = self.forge.lock().unwrap_or_else(|e| e.into_inner());
            match &*slot {
                Some(forge) => forge.clone(),
                None => {
                    let forge = Arc::new(Forge::new()?);
                    *slot = Some(forge.clone());
                    forge
                }
            }
        };
        Ok((
            forge,
            Target {
                name: repo.name,
                provider: repo.provider,
                owner,
                repo: path,
                token,
            },
        ))
    }

    /// Other clone limits. For tests.
    pub fn with_limits(mut self, limits: CloneLimits) -> Self {
        self.limits = limits;
        self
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

    /// The lock that serializes clone operations on one repository.
    fn op_lock(&self, id: i64) -> Result<Arc<tokio::sync::Mutex<Option<LastClone>>>> {
        let mut ops = self
            .ops
            .lock()
            .map_err(|_| anyhow!("clone lock poisoned"))?;
        Ok(ops.entry(id).or_default().clone())
    }

    /// Clones the repository, or makes a fresh clone and swaps it in. A
    /// request that waited while another one cloned the same repository
    /// gets that clone instead of making its own. With `max_age`, a clone
    /// younger than it, made from the configured URL and branch, is reused.
    /// A failed clone leaves the previous one as it was.
    pub async fn clone_repo(&self, name: &str, max_age: Option<Duration>) -> Result<CloneInfo> {
        let asked = Instant::now();
        let id = self.record(name)?.id;
        let op = self.op_lock(id)?;
        let mut last_done = op.lock().await;
        let repo = self.record(name)?;
        if let Some(clone) = self.usable_clone(&repo)? {
            // Only a successful clone made while this request waited counts
            // as its answer; a failed one falls to the check below.
            let shared = last_done
                .as_ref()
                .is_some_and(|l| l.at >= asked && l.error.is_none());
            let fresh = match max_age {
                Some(max_age) => lock(&self.store)?
                    .clone_age_seconds(repo.id)?
                    .is_some_and(|age| age >= 0.0 && age < max_age.as_secs_f64()),
                None => false,
            };
            if shared || fresh {
                lock(&self.store)?.touch_clone(repo.id)?;
                return Ok(CloneInfo::from(&repo.name, &clone, false));
            }
        }

        // A clone that ended while this request waited answers it too,
        // failure included, so N requests make one attempt, not N. Checked
        // after reuse, so a usable clone still serves a request that
        // accepts it.
        if let Some(last) = last_done.as_ref().filter(|l| l.at >= asked)
            && let Some(error) = &last.error
        {
            bail!("cloning repository {name}: {error}");
        }

        let auth = self.auth(&repo)?;
        self.claim_clones_dir()?;
        let parent = self.clones_dir.join(repo.id.to_string());
        crate::crypto::create_private_dir(&parent)?;
        self.attempts
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dest = parent.join(format!("{}-{}", now_millis(), rand::random::<u32>()));
        let cloned = self
            .git
            .shallow_clone(&repo.url, &repo.branch, auth.as_ref(), &dest, self.limits)
            .await;
        let commit = match cloned {
            Ok(commit) => commit,
            Err(e) => {
                *last_done = Some(LastClone {
                    at: Instant::now(),
                    error: Some(format!("{e:#}")),
                });
                return Err(e.context(format!("cloning repository {name}")));
            }
        };
        let clone = CloneRecord {
            path: dest.to_string_lossy().into_owned(),
            commit,
            url: repo.url.clone(),
            branch: repo.branch.clone(),
            cloned_at: String::new(),
        };
        let recorded = lock(&self.store)?.record_clone(repo.id, &clone);
        if let Err(e) = recorded {
            let _ = std::fs::remove_dir_all(&dest);
            return Err(e);
        }
        if let Some(old) = &repo.clone {
            self.remove_folder(&old.path);
        }
        *last_done = Some(LastClone {
            at: Instant::now(),
            error: None,
        });
        let repo = self.record(name)?;
        let clone = repo
            .clone
            .ok_or_else(|| anyhow!("the clone of {name} was removed meanwhile"))?;
        Ok(CloneInfo::from(&repo.name, &clone, true))
    }

    /// Sets the docs folder after checking, on a fresh clone of the
    /// branch, that it is a folder there; `None` clears it.
    pub async fn set_docs(&self, name: &str, folder: Option<&str>) -> Result<DocsFolder> {
        let Some(folder) = folder else {
            let repo = self.record(name)?;
            lock(&self.store)?.set_docs_path(repo.id, None)?;
            return Ok(DocsFolder {
                repo: repo.name,
                docs_folder: None,
                commit: None,
            });
        };
        let folder = super::files::docs_folder(folder)?;
        self.clone_repo(name, None).await?;
        let (repo, clone) = self.current_clone(name)?;
        let root = PathBuf::from(&clone.path);
        let checked = folder.clone();
        tokio::task::spawn_blocking(move || super::files::docs_root(&root, &checked)).await??;
        lock(&self.store)?.set_docs_path(repo.id, Some(&folder))?;
        Ok(DocsFolder {
            repo: repo.name,
            docs_folder: Some(folder),
            commit: Some(clone.commit),
        })
    }

    /// The docs folder of a clone at most `DOCS_MAX_AGE` old, cloning
    /// again when it is older, with the clone's commit.
    pub async fn docs(&self, name: &str) -> Result<(String, String, PathBuf)> {
        let repo = self.record(name)?;
        let Some(folder) = repo.docs_path else {
            bail!(
                "repository {} has no docs folder; set one with set_docs_folder or `schemacard repo docs`",
                repo.name
            );
        };
        self.clone_repo(name, Some(DOCS_MAX_AGE)).await?;
        let (repo, clone) = self.current_clone(name)?;
        let root = PathBuf::from(&clone.path);
        let docs =
            tokio::task::spawn_blocking(move || super::files::docs_root(&root, &folder)).await??;
        Ok((repo.name, clone.commit, docs))
    }

    /// The repository's clone, when its folder exists and it was made from
    /// the configured URL and branch.
    fn usable_clone(&self, repo: &RepoRecord) -> Result<Option<CloneRecord>> {
        Ok(repo.clone.clone().filter(|c| {
            c.url == repo.url && c.branch == repo.branch && self.is_clone_folder(&c.path)
        }))
    }

    /// The clone that the file tools read, marked as used now. Fails
    /// without a clone made from the configured URL and branch.
    pub fn current_clone(&self, name: &str) -> Result<(RepoRecord, CloneRecord)> {
        let repo = self.record(name)?;
        let clone = self.usable_clone(&repo)?.ok_or_else(|| {
            anyhow!("repository {name} has no current clone; clone it first (clone_repo)")
        })?;
        lock(&self.store)?.touch_clone(repo.id)?;
        Ok((repo, clone))
    }

    /// Records that the code was studied at the clone's commit. Refused
    /// without a clone, or when the clone was made from another URL or
    /// branch than the repository has now.
    pub fn mark_studied(&self, name: &str) -> Result<StudyMark> {
        let repo = self.record(name)?;
        let Some(recorded) = &repo.clone else {
            bail!("repository {name} has no clone; clone and study it before marking it studied");
        };
        if recorded.url != repo.url || recorded.branch != repo.branch {
            bail!(
                "the clone of {name} was made from another URL or branch; clone it again before marking it studied"
            );
        }
        let Some(clone) = self.usable_clone(&repo)? else {
            bail!(
                "the clone of {name} is gone from disk; clone it again before marking it studied"
            );
        };
        let at = lock(&self.store)?.mark_studied(repo.id, &clone.commit)?;
        Ok(StudyMark {
            repo: repo.name,
            studied_commit: clone.commit.clone(),
            studied_at: at,
        })
    }

    /// Removes clones not used for `idle`, and folders under the clones
    /// directory that no repository records (left by a crash or a removed
    /// repository). Returns how many folders were removed.
    pub async fn remove_idle(&self, idle: Duration) -> Result<usize> {
        let mut removed = 0;
        let idle_clones = lock(&self.store)?.idle_clones(idle.as_secs() as i64)?;
        for (id, path) in idle_clones {
            let op = self.op_lock(id)?;
            let _held = op.lock().await;
            // One statement that also checks it is still idle, so a use by
            // this or another process meanwhile keeps the clone.
            if lock(&self.store)?.clear_clone_if_idle(id, &path, idle.as_secs() as i64)?
                && self.remove_folder(&path)
            {
                removed += 1;
            }
        }
        removed += self.remove_orphans().await?;
        Ok(removed)
    }

    /// Removes clone folders no repository records. Only folders named as
    /// schemacard names them and older than any clone can run, so a clone
    /// another process is making or has just recorded is left alone.
    async fn remove_orphans(&self) -> Result<usize> {
        let Ok(entries) = std::fs::read_dir(&self.clones_dir) else {
            return Ok(0);
        };
        let min_age = self.limits.timeout + ORPHAN_MARGIN;
        let mut removed = 0;
        for entry in entries.flatten() {
            let Some(id) = entry
                .file_name()
                .to_str()
                .filter(|n| is_digits(n))
                .and_then(|n| n.parse::<i64>().ok())
            else {
                continue;
            };
            let op = self.op_lock(id)?;
            let Ok(_held) = op.try_lock() else {
                continue; // a clone is running there
            };
            for child in clone_children(&entry.path()) {
                if folder_age(&child).is_none_or(|age| age < min_age) {
                    continue;
                }
                // Read now, not before the loop: a clone recorded meanwhile
                // is current.
                // Compared by folder name: the folder is under this id, and
                // names are unique, so another spelling of the clones
                // directory (a link, a relative --db) cannot hide the clone.
                let current = lock(&self.store)?
                    .repo_records()?
                    .into_iter()
                    .find(|r| r.id == id)
                    .and_then(|r| r.clone.map(|c| PathBuf::from(c.path)));
                let is_current = current
                    .as_deref()
                    .and_then(Path::file_name)
                    .is_some_and(|name| Some(name) == child.file_name());
                if !is_current && self.remove_folder(&child.to_string_lossy()) {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    /// Removes a repository and its clone folders.
    pub async fn remove(&self, name: &str) -> Result<Removal> {
        let Some(repo) = lock(&self.store)?.repo(name)? else {
            return Ok(Removal::Absent);
        };
        let op = self.op_lock(repo.id)?;
        let _held = op.lock().await;
        lock(&self.store)?.remove_repo(name)?;
        let parent = self.clones_dir.join(repo.id.to_string());
        let mut kept = Vec::new();
        for child in clone_children(&parent) {
            if !self.remove_folder(&child.to_string_lossy()) {
                kept.push(child.display().to_string());
            }
        }
        // Only when empty: anything else in it was not made by schemacard.
        let _ = std::fs::remove_dir(&parent);
        Ok(if kept.is_empty() {
            Removal::Removed
        } else {
            Removal::FoldersKept(kept)
        })
    }

    /// True for a clone folder schemacard made: exactly
    /// `<clones dir>/<repo id>/<millis>-<number>`, both levels real folders
    /// and not links, so neither a tampered store nor a link inside the
    /// clones directory can point a removal or a read elsewhere.
    fn is_clone_folder(&self, path: &str) -> bool {
        let path = Path::new(path);
        let Ok(rest) = path.strip_prefix(&self.clones_dir) else {
            return false;
        };
        let parts: Vec<_> = rest.components().collect();
        let [
            std::path::Component::Normal(id),
            std::path::Component::Normal(leaf),
        ] = parts[..]
        else {
            return false;
        };
        let named = id.to_str().is_some_and(is_digits) && leaf.to_str().is_some_and(is_clone_name);
        let real_dir = |p: &Path| p.symlink_metadata().is_ok_and(|m| m.is_dir());
        let canonical_root = self.clones_dir.canonicalize().ok();
        named
            && real_dir(&self.clones_dir.join(id))
            && real_dir(path)
            && canonical_root.is_some_and(|root| {
                path.canonicalize()
                    .is_ok_and(|real| real.starts_with(&root))
            })
    }

    /// Makes the clones directory schemacard's before the first clone: it
    /// is created, or it is empty but for git's private settings folder,
    /// and then gets the marker. A folder that already holds anything else
    /// is refused, so cleaning never reaches files schemacard did not make.
    fn claim_clones_dir(&self) -> Result<()> {
        // One claim at a time in this process, so two first clones of
        // different repositories do not take each other's marker as foreign.
        static CLAIM: Mutex<()> = Mutex::new(());
        let _claim = CLAIM.lock().unwrap_or_else(|e| e.into_inner());
        if self.has_marker() {
            return Ok(());
        }
        crate::crypto::create_private_dir(&self.clones_dir)
            .map_err(|_| anyhow!("the repos folder cannot be created"))?;
        let foreign = std::fs::read_dir(&self.clones_dir)
            .map_err(|_| anyhow!("the repos folder cannot be read"))?
            .flatten()
            // git's settings folder counts as schemacard's only when it is a
            // real folder, not a link or a file with its name.
            .any(|e| e.file_name() != GIT_SETTINGS_DIR || !e.file_type().is_ok_and(|t| t.is_dir()));
        // Another process may have claimed it meanwhile: its marker is then
        // the only other entry.
        if foreign && !self.has_marker() {
            bail!(
                "the repos folder holds files schemacard did not make and has no {OWNER_MARKER} file; \
                 point --repos-dir at an empty folder"
            );
        }
        // create_new: a link or anything else already at the marker's name
        // fails the write instead of being followed.
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.clones_dir.join(OWNER_MARKER))
            .and_then(|mut f| {
                use std::io::Write;
                f.write_all(b"clones made by schemacard; removed when idle\n")
            });
        match written {
            Ok(()) => Ok(()),
            Err(_) if self.has_marker() => Ok(()),
            Err(_) => bail!("the repos folder cannot be written"),
        }
    }

    /// True when the clones directory holds schemacard's marker: a regular
    /// file, not a link or anything else with its name.
    fn has_marker(&self) -> bool {
        self.clones_dir
            .join(OWNER_MARKER)
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_file())
    }

    /// Deletes a clone folder, but only one that `is_clone_folder`.
    fn remove_folder(&self, path: &str) -> bool {
        if !self.has_marker() {
            tracing::warn!(
                "not removing {path}: {} has no {OWNER_MARKER} file, so it is not schemacard's",
                self.clones_dir.display()
            );
            return false;
        }
        if !self.is_clone_folder(path) {
            tracing::warn!(
                "not removing {path}: it is not a clone folder of {}",
                self.clones_dir.display()
            );
            return false;
        }
        match std::fs::remove_dir_all(path) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("could not remove {path}: {e}");
                false
            }
        }
    }
}

/// A clone folder older than the clone time limit plus this, and recorded
/// by no repository, is left from a crash and removed.
const ORPHAN_MARGIN: Duration = Duration::from_secs(10 * 60);

/// The file that marks a clones directory as schemacard's. It is written
/// only into a folder schemacard made or found empty (see
/// `claim_clones_dir`), and without it no folder there is removed, so a
/// --repos-dir pointed at a folder of the user's own never loses anything.
const OWNER_MARKER: &str = ".schemacard-clones";

/// The folder of git's private settings inside the clones directory (see
/// `Paths::repos` in the CLI).
pub const GIT_SETTINGS_DIR: &str = ".git-config";

/// How the last clone of a repository ended, for requests that waited.
#[derive(Debug)]
struct LastClone {
    at: Instant,
    error: Option<String>,
}

/// What `remove` did.
#[derive(Debug, PartialEq, Eq)]
pub enum Removal {
    Absent,
    Removed,
    /// The repository is gone, but these folders could not be deleted.
    FoldersKept(Vec<String>),
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `<millis>-<number>`, as `clone_repo` names a clone folder.
fn is_clone_name(s: &str) -> bool {
    s.split_once('-')
        .is_some_and(|(a, b)| is_digits(a) && is_digits(b))
}

/// The folders in `parent` named as clone folders, not following links.
fn clone_children(parent: &Path) -> Vec<PathBuf> {
    let real_dir = |p: &Path| p.symlink_metadata().is_ok_and(|m| m.is_dir());
    if !real_dir(parent) {
        return Vec::new();
    }
    let Ok(children) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    children
        .flatten()
        .map(|c| c.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_clone_name)
                && real_dir(p)
        })
        .collect()
}

/// How long ago the folder's name says it was made.
fn folder_age(path: &Path) -> Option<Duration> {
    let millis: u128 = path
        .file_name()?
        .to_str()?
        .split_once('-')?
        .0
        .parse()
        .ok()?;
    let now = now_millis();
    (now >= millis).then(|| Duration::from_millis((now - millis) as u64))
}

/// A clone as shown to agents: no folder path.
#[derive(Debug, Clone, Serialize)]
pub struct CloneInfo {
    pub repo: String,
    pub commit: String,
    pub branch: String,
    pub cloned_at: String,
    /// True when this request made the clone, false when it reused one.
    pub fresh: bool,
}

impl CloneInfo {
    fn from(repo: &str, clone: &CloneRecord, fresh: bool) -> Self {
        Self {
            repo: repo.to_string(),
            commit: clone.commit.clone(),
            branch: clone.branch.clone(),
            cloned_at: clone.cloned_at.clone(),
            fresh,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StudyMark {
    pub repo: String,
    pub studied_commit: String,
    pub studied_at: String,
}

fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) mod tests {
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
    async fn a_refresh_swaps_in_a_new_clone_and_a_failed_one_keeps_the_old() {
        let repo = fixture(&[("README.md", "acme\n")]);
        let repos = repos_for(&repo.url, repo.dir.path());
        let first = repos.clone_repo("shop", None).await.unwrap();
        assert!(first.fresh);
        assert_eq!(first.commit, repo.commit);
        let (_, clone) = repos.current_clone("shop").unwrap();
        let first_path = PathBuf::from(&clone.path);
        assert!(first_path.join("README.md").is_file());
        assert!(first_path.starts_with(repos.clones_dir()));

        // A clone younger than max_age is reused.
        let reused = repos
            .clone_repo("shop", Some(Duration::from_secs(300)))
            .await
            .unwrap();
        assert!(!reused.fresh);

        let moved = repo.commit_file("orders.sql", "select 1;\n");
        let second = repos.clone_repo("shop", None).await.unwrap();
        assert_eq!(second.commit, moved);
        assert!(!first_path.exists(), "the old clone was not removed");

        std::fs::rename(
            repo.dir.path().join("shop.git"),
            repo.dir.path().join("gone.git"),
        )
        .unwrap();
        assert!(repos.clone_repo("shop", None).await.is_err());
        let (_, kept) = repos.current_clone("shop").unwrap();
        assert_eq!(kept.commit, moved);
        assert!(PathBuf::from(&kept.path).join("orders.sql").is_file());
        // Nothing half-made is left beside it.
        let parent = PathBuf::from(&kept.path).parent().unwrap().to_path_buf();
        assert_eq!(std::fs::read_dir(parent).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn requests_at_the_same_time_share_one_clone() {
        let repo = fixture(&[("README.md", "acme\n")]);
        let repos = Arc::new(repos_for(&repo.url, repo.dir.path()));
        let tasks: Vec<_> = (0..6)
            .map(|_| {
                let repos = repos.clone();
                tokio::spawn(async move { repos.clone_repo("shop", None).await.unwrap() })
            })
            .collect();
        let mut fresh = 0;
        for task in tasks {
            if task.await.unwrap().fresh {
                fresh += 1;
            }
        }
        assert_eq!(fresh, 1, "each waiting request should reuse the clone");
    }

    #[tokio::test]
    async fn a_clone_past_its_size_or_time_limit_is_stopped_and_removed() {
        let big = "x".repeat(64 * 1024);
        let repo = fixture(&[("big.txt", &big)]);
        let repos = repos_for(&repo.url, repo.dir.path()).with_limits(CloneLimits {
            timeout: Duration::from_secs(60),
            max_bytes: 4 * 1024,
        });
        let err = repos.clone_repo("shop", None).await.unwrap_err();
        assert!(format!("{err:#}").contains("grew past"), "{err:#}");
        assert!(repos.current_clone("shop").is_err());
        let dir = repos.clones_dir().join("1");
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);

        // A server that never answers: the time limit stops the clone.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        });
        let silent = format!("http://{addr}/shop.git");
        let repos = repos_for(&silent, repo.dir.path()).with_limits(CloneLimits {
            timeout: Duration::from_millis(600),
            max_bytes: 1 << 30,
        });
        let err = repos.clone_repo("shop", None).await.unwrap_err();
        assert!(format!("{err:#}").contains("longer than"), "{err:#}");
    }

    #[tokio::test]
    async fn idle_clones_and_stray_folders_are_removed() {
        let repo = fixture(&[("README.md", "acme\n")]);
        let repos = repos_for(&repo.url, repo.dir.path());
        repos.clone_repo("shop", None).await.unwrap();
        // Left by a crash an hour ago: removed.
        let hour_ago = now_millis() - 3_600_000;
        let stray = repos.clones_dir().join("999").join(format!("{hour_ago}-7"));
        std::fs::create_dir_all(&stray).unwrap();
        // Being made right now, perhaps by another process: kept.
        let in_flight = repos
            .clones_dir()
            .join("999")
            .join(format!("{}-8", now_millis()));
        std::fs::create_dir_all(&in_flight).unwrap();
        // Not named as schemacard names clones: never touched.
        let foreign = repos.clones_dir().join("2024").join("photos");
        std::fs::create_dir_all(&foreign).unwrap();

        assert_eq!(repos.remove_idle(CLONE_IDLE).await.unwrap(), 1);
        assert!(!stray.exists());
        assert!(in_flight.exists() && foreign.exists());
        assert!(repos.current_clone("shop").is_ok(), "a fresh clone is kept");

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(repos.remove_idle(Duration::ZERO).await.unwrap(), 1);
        assert!(repos.current_clone("shop").is_err());
        assert_eq!(
            std::fs::read_dir(repos.clones_dir().join("1"))
                .unwrap()
                .count(),
            0
        );
    }

    /// A link inside the clones directory never leads a removal outside it,
    /// and a store pointing elsewhere is not obeyed.
    #[cfg(unix)]
    #[tokio::test]
    async fn links_and_a_tampered_store_cannot_point_a_removal_outside() {
        let repo = fixture(&[("README.md", "acme\n")]);
        let repos = repos_for(&repo.url, repo.dir.path());
        let outside = tempfile::tempdir().unwrap();
        let old = now_millis() - 3_600_000;
        let victim = outside.path().join(format!("{old}-1"));
        std::fs::create_dir_all(&victim).unwrap();
        std::fs::create_dir_all(repos.clones_dir()).unwrap();
        std::os::unix::fs::symlink(outside.path(), repos.clones_dir().join("5")).unwrap();
        repos.remove_idle(CLONE_IDLE).await.unwrap();
        assert!(victim.exists(), "a removal followed a link");

        // A clone record pointing through the link is refused too.
        assert!(
            !repos.remove_folder(
                &repos
                    .clones_dir()
                    .join("5")
                    .join(format!("{old}-1"))
                    .to_string_lossy()
            )
        );
        assert!(victim.exists());
        let removal = repos.remove("shop").await.unwrap();
        assert_eq!(removal, Removal::Removed);
        assert!(victim.exists());
    }

    /// Requests that waited on a failed clone get its failure, not a
    /// clone attempt each.
    #[tokio::test]
    async fn waiting_requests_share_a_failure() {
        let repo = fixture(&[("README.md", "acme\n")]);
        std::fs::rename(
            repo.dir.path().join("shop.git"),
            repo.dir.path().join("gone.git"),
        )
        .unwrap();
        let repos = Arc::new(repos_for(&repo.url, repo.dir.path()));
        let tasks: Vec<_> = (0..4)
            .map(|_| {
                let repos = repos.clone();
                tokio::spawn(async move { repos.clone_repo("shop", None).await.unwrap_err() })
            })
            .collect();
        let mut errors = Vec::new();
        for task in tasks {
            errors.push(format!("{:#}", task.await.unwrap()));
        }
        assert!(errors.iter().all(|e| e.contains("cloning repository shop")));
        // The first attempt answered the requests that waited on it; only
        // a request that arrived after it ended tries again.
        let attempts = repos.attempts.load(std::sync::atomic::Ordering::Relaxed);
        assert!(attempts < 4, "{attempts} attempts for 4 requests at once");
    }

    /// A failure does not hide a usable clone from a request that accepts
    /// the current clone.
    #[tokio::test]
    async fn a_failed_refresh_leaves_the_clone_for_others() {
        let repo = fixture(&[("README.md", "acme\n")]);
        let repos = Arc::new(repos_for(&repo.url, repo.dir.path()));
        repos.clone_repo("shop", None).await.unwrap();
        std::fs::rename(
            repo.dir.path().join("shop.git"),
            repo.dir.path().join("gone.git"),
        )
        .unwrap();
        let refresh = {
            let repos = repos.clone();
            tokio::spawn(async move { repos.clone_repo("shop", None).await })
        };
        let reuse = {
            let repos = repos.clone();
            tokio::spawn(async move { repos.clone_repo("shop", Some(Duration::MAX)).await })
        };
        assert!(refresh.await.unwrap().is_err());
        assert!(!reuse.await.unwrap().unwrap().fresh);
    }

    /// A docs folder is saved only when it is a folder on the branch, is
    /// read only inside, and a link in it that leads out is refused.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_docs_folder_is_checked_on_the_branch_and_reads_stay_inside() {
        use crate::repos::git::tests::sync_git;
        let repo = fixture(&[
            ("README.md", "acme\n"),
            ("docs/orders.md", "orders are append-only\n"),
            ("docs/guide/customers.md", "customers have one email\n"),
        ]);
        let work = repo.dir.path().join("work");
        std::os::unix::fs::symlink("../README.md", work.join("docs/escape.md")).unwrap();
        sync_git(&work, &["add", "-A"]);
        sync_git(&work, &["commit", "-q", "-m", "link"]);
        let bare = repo.dir.path().join("shop.git");
        sync_git(&work, &["push", "-q", bare.to_str().unwrap(), "main"]);
        let repos = repos_for(&repo.url, repo.dir.path());

        let err = repos.docs("shop").await.unwrap_err().to_string();
        assert!(err.contains("no docs folder"), "{err}");
        for bad in ["../docs", "/docs", "docs/../..", ".git", "", "docs\\x"] {
            assert!(repos.set_docs("shop", Some(bad)).await.is_err(), "{bad}");
        }
        let err = repos.set_docs("shop", Some("missing")).await.unwrap_err();
        assert!(format!("{err:#}").contains("missing"), "{err:#}");
        assert!(repos.record("shop").unwrap().docs_path.is_none());
        let err = repos.set_docs("shop", Some("README.md")).await.unwrap_err();
        assert!(format!("{err:#}").contains("not a folder"), "{err:#}");

        let set = repos.set_docs("shop", Some("./docs/")).await.unwrap();
        assert_eq!(set.docs_folder.as_deref(), Some("docs"));
        let (_, _, docs) = repos.docs("shop").await.unwrap();
        let listing = crate::repos::files::list_folder(&docs, "").unwrap();
        let paths: Vec<_> = listing.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["guide", "escape.md", "orders.md"]);
        let read = crate::repos::files::read_file(&docs, "guide/customers.md").unwrap();
        assert_eq!(read.text, "customers have one email\n");
        for outside in ["../README.md", "escape.md", "/etc/passwd"] {
            assert!(
                crate::repos::files::read_file(&docs, outside).is_err(),
                "{outside}"
            );
        }

        let root = repos.set_docs("shop", Some(".")).await.unwrap();
        assert_eq!(root.docs_folder.as_deref(), Some("."));
        let (_, _, docs) = repos.docs("shop").await.unwrap();
        assert!(crate::repos::files::read_file(&docs, "README.md").is_ok());
        repos.set_docs("shop", None).await.unwrap();
        assert!(repos.record("shop").unwrap().docs_path.is_none());
    }

    /// A link with the marker's name is not the marker: the claim is
    /// refused and nothing is written where the link points.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_linked_marker_is_refused_and_not_followed() {
        let repo = fixture(&[("README.md", "acme\n")]);
        let repos = repos_for(&repo.url, repo.dir.path());
        let target = repo.dir.path().join("elsewhere");
        std::fs::create_dir_all(repos.clones_dir()).unwrap();
        std::os::unix::fs::symlink(&target, repos.clones_dir().join(OWNER_MARKER)).unwrap();
        let err = repos.clone_repo("shop", None).await.unwrap_err();
        assert!(format!("{err:#}").contains("did not make"), "{err:#}");
        assert!(!target.exists(), "the link was followed");
    }

    /// A link to a real file is not the marker either, and a file or link
    /// with the git settings folder's name is foreign.
    #[cfg(unix)]
    #[tokio::test]
    async fn only_real_entries_count_as_schemacards() {
        let repo = fixture(&[("README.md", "acme\n")]);
        let repos = repos_for(&repo.url, repo.dir.path());
        let target = repo.dir.path().join("a-file");
        std::fs::write(&target, "mine\n").unwrap();
        std::fs::create_dir_all(repos.clones_dir()).unwrap();
        let marker = repos.clones_dir().join(OWNER_MARKER);
        std::os::unix::fs::symlink(&target, &marker).unwrap();
        let err = repos.clone_repo("shop", None).await.unwrap_err();
        assert!(format!("{err:#}").contains("did not make"), "{err:#}");
        std::fs::remove_file(&marker).unwrap();
        let settings = repos.clones_dir().join(GIT_SETTINGS_DIR);
        let _ = std::fs::remove_dir_all(&settings);
        std::fs::write(&settings, "not a folder\n").unwrap();
        let err = repos.clone_repo("shop", None).await.unwrap_err();
        assert!(format!("{err:#}").contains("did not make"), "{err:#}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "mine\n");
    }

    /// A clones directory without schemacard's marker (one the user owns)
    /// loses nothing, even folders named as clones are named.
    #[tokio::test]
    async fn a_folder_without_the_marker_is_never_cleaned() {
        let repo = fixture(&[("README.md", "acme\n")]);
        let repos = repos_for(&repo.url, repo.dir.path());
        let theirs = repos.clones_dir().join("12").join("20240101-1");
        std::fs::create_dir_all(&theirs).unwrap();
        assert_eq!(repos.remove_idle(Duration::ZERO).await.unwrap(), 0);
        // A clone does not make the folder schemacard's: it is refused.
        let err = repos.clone_repo("shop", None).await.unwrap_err();
        assert!(format!("{err:#}").contains("did not make"), "{err:#}");
        assert!(!repos.clones_dir().join(OWNER_MARKER).exists());
        assert_eq!(repos.remove_idle(Duration::ZERO).await.unwrap(), 0);
        assert!(theirs.exists());
    }

    #[tokio::test]
    async fn marking_studied_needs_a_clone_on_disk() {
        let repo = fixture(&[("README.md", "acme\n")]);
        let repos = repos_for(&repo.url, repo.dir.path());
        repos.clone_repo("shop", None).await.unwrap();
        let (_, clone) = repos.current_clone("shop").unwrap();
        std::fs::remove_dir_all(&clone.path).unwrap();
        let err = repos.mark_studied("shop").unwrap_err().to_string();
        assert!(err.contains("gone from disk"), "{err}");
    }

    #[tokio::test]
    async fn marking_studied_needs_a_clone_and_clears_needs_study() {
        let repo = fixture(&[("README.md", "acme\n")]);
        let repos = repos_for(&repo.url, repo.dir.path());
        let err = repos.mark_studied("shop").unwrap_err().to_string();
        assert!(err.contains("no clone"), "{err}");
        repos.clone_repo("shop", None).await.unwrap();
        repos.check("shop").await.unwrap();
        let mark = repos.mark_studied("shop").unwrap();
        assert_eq!(mark.studied_commit, repo.commit);
        assert!(!repos.check("shop").await.unwrap().needs_study);
        repo.commit_file("more.sql", "select 2;\n");
        assert!(repos.check("shop").await.unwrap().needs_study);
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
