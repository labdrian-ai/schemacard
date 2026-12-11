//! Runs the system `git` program, isolated from the user's configuration.
//!
//! Every run starts from a clean slate: no system or global config, no
//! credential helper, no terminal prompt, only the allowed transports, and
//! LFS smudging off. A token travels as an `http.extraHeader` set through
//! `GIT_CONFIG_*` environment variables, so it is never on a command line,
//! and it is cut out of anything git prints before that text goes further.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use tokio::process::Command;

/// How long a check of the remote may take.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The user name and token git sends, when the repository has a token.
#[derive(Clone)]
pub struct Auth {
    pub username: String,
    pub token: String,
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Auth")
            .field("username", &self.username)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// What a check of the remote found, without cloning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Probe {
    Connected { commit: String },
    CredentialRejected { detail: String },
    BranchMissing,
    Unreachable { detail: String },
    Timeout,
}

impl Probe {
    /// The short name stored as a repository's last test result.
    pub fn outcome(&self) -> &'static str {
        match self {
            Probe::Connected { .. } => "connected",
            Probe::CredentialRejected { .. } => "credential_rejected",
            Probe::BranchMissing => "branch_missing",
            Probe::Unreachable { .. } => "unreachable",
            Probe::Timeout => "timeout",
        }
    }
}

/// The `git` program and the settings every run gets.
#[derive(Debug, Clone)]
pub struct Git {
    program: PathBuf,
    /// Holds the empty file that stands in for the global config.
    config_dir: PathBuf,
    /// Transports git may use: `https`, plus `file` and `http` in tests.
    protocols: &'static str,
    test_timeout: Duration,
}

impl Git {
    /// A runner that keeps its empty config file under `config_dir`.
    pub fn new(config_dir: &Path) -> Self {
        // Absolute: git ignores a relative ceiling, and a relative home
        // would be read against the caller's folder.
        let config_dir = std::path::absolute(config_dir).unwrap_or_else(|_| config_dir.into());
        Self {
            program: PathBuf::from("git"),
            config_dir,
            protocols: "https",
            test_timeout: TEST_TIMEOUT,
        }
    }

    /// Also allows `file://` and `http://` remotes. For tests only: the
    /// command line never calls it, and stored URLs are `https://`.
    pub fn allow_local_transports(mut self) -> Self {
        self.protocols = "https:http:file";
        self
    }

    /// Changes the limit of [`Git::probe`]. For tests.
    pub fn with_test_timeout(mut self, timeout: Duration) -> Self {
        self.test_timeout = timeout;
        self
    }

    fn empty_config(&self) -> Result<PathBuf> {
        crate::crypto::create_private_dir(&self.config_dir)?;
        let path = self.config_dir.join("empty-gitconfig");
        if !path.exists() {
            std::fs::write(&path, b"").with_context(|| format!("creating {}", path.display()))?;
        }
        Ok(path)
    }

    /// A `git` command with the isolated environment and, when given, the
    /// token header.
    pub fn command(&self, auth: Option<&Auth>) -> Result<Command> {
        let empty = self.empty_config()?;
        // An empty home of its own: no ~/.gitconfig, ~/.config/git or
        // ~/.netrc of the user is read. git starts there, and may not look
        // above it for a repository, so the config of a repository the
        // caller happens to stand in is never read either.
        let home = self.config_dir.join("home");
        // The ceiling is the folder that holds the config and the clones,
        // so git looks for a repository no higher than a clone's own folder.
        let ceiling = self
            .config_dir
            .parent()
            .unwrap_or(&self.config_dir)
            .to_path_buf();
        // git splits the ceiling list on ':' (';' on Windows): a folder
        // holding it would not be a ceiling at all.
        let separator = if cfg!(windows) { b';' } else { b':' };
        if !ceiling.is_absolute() || ceiling.as_os_str().as_encoded_bytes().contains(&separator) {
            bail!(
                "the repos folder {} must be an absolute path without '{}'",
                ceiling.display(),
                separator as char
            );
        }
        crate::crypto::create_private_dir(&home)?;
        let mut cmd = Command::new(&self.program);
        cmd.current_dir(&home)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env("USERPROFILE", &home);
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy();
            if name.starts_with("GIT_") || name == "SSH_ASKPASS" {
                cmd.env_remove(&key);
            }
        }
        let mut config: Vec<(&str, String)> = vec![
            // An empty helper list: no stored credential is ever used.
            ("credential.helper", String::new()),
            ("core.askPass", String::new()),
            ("protocol.allow", "never".into()),
            // A redirect could carry the token header to another host.
            ("http.followRedirects", "false".into()),
            // A transfer under 1 byte/s for 30 s is dropped, so a helper
            // left behind by a stopped command cannot hang for ever.
            ("http.lowSpeedLimit", "1".into()),
            ("http.lowSpeedTime", "30".into()),
        ];
        for protocol in self.protocols.split(':') {
            let key = match protocol {
                "https" => "protocol.https.allow",
                "http" => "protocol.http.allow",
                _ => "protocol.file.allow",
            };
            config.push((key, "always".into()));
        }
        if let Some(auth) = auth {
            let basic = base64(format!("{}:{}", auth.username, auth.token).as_bytes());
            config.push(("http.extraHeader", format!("Authorization: Basic {basic}")));
        }
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &empty)
            .env("GIT_CEILING_DIRECTORIES", &ceiling)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", self.protocols)
            .env("GIT_LFS_SKIP_SMUDGE", "1")
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C")
            .env("GIT_CONFIG_COUNT", config.len().to_string());
        for (i, (key, value)) in config.iter().enumerate() {
            cmd.env(format!("GIT_CONFIG_KEY_{i}"), key)
                .env(format!("GIT_CONFIG_VALUE_{i}"), value);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // A group of its own, so a stopped command takes its transport
        // helpers (git remote-https) with it.
        #[cfg(unix)]
        cmd.process_group(0);
        Ok(cmd)
    }

    /// Asks the remote for the head of `branch` without cloning.
    pub async fn probe(&self, url: &str, branch: &str, auth: Option<&Auth>) -> Result<Probe> {
        super::check_branch(branch)?;
        let mut cmd = self.command(auth)?;
        cmd.args(["ls-remote", "--heads", "--exit-code", url])
            .arg(format!("refs/heads/{branch}"));
        let (mut child, mut group) = Group::spawn(&mut cmd)?;
        // Borrows the child, so on any exit the group is dropped (killed)
        // before the child is.
        let waiting = output_of(&mut child);
        tokio::pin!(waiting);
        let output = match tokio::time::timeout(self.test_timeout, &mut waiting).await {
            Err(_) => {
                // The group first, while its leader is still unreaped.
                group.kill_now();
                return Ok(Probe::Timeout);
            }
            Ok(output) => output?,
        };
        group.done();
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let wanted = format!("refs/heads/{branch}");
            let commit = stdout.lines().find_map(|line| {
                let (commit, name) = line.split_once('\t')?;
                (name == wanted).then(|| commit.to_string())
            });
            return Ok(match commit {
                Some(commit) if is_commit_id(&commit) => Probe::Connected { commit },
                _ => Probe::BranchMissing,
            });
        }
        // `--exit-code`: 2 means the remote answered but has no such ref.
        if output.status.code() == Some(2) {
            return Ok(Probe::BranchMissing);
        }
        let detail = redact(&String::from_utf8_lossy(&output.stderr), auth);
        Ok(classify(detail))
    }
}

/// When a clone is stopped.
#[derive(Debug, Clone, Copy)]
pub struct CloneLimits {
    pub timeout: Duration,
    pub max_bytes: u64,
}

impl Default for CloneLimits {
    /// 5 minutes and 1 GiB.
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(5 * 60),
            max_bytes: 1 << 30,
        }
    }
}

impl Git {
    /// Clones the tip of `branch` (depth 1, that branch only, no tags) into
    /// `dest`, which must not exist, and returns its commit. The clone is
    /// stopped, and `dest` removed, when it runs past the time limit or
    /// its folder grows past the size limit.
    pub async fn shallow_clone(
        &self,
        url: &str,
        branch: &str,
        auth: Option<&Auth>,
        dest: &Path,
        limits: CloneLimits,
    ) -> Result<String> {
        super::check_branch(branch)?;
        let result = self.clone_within(url, branch, auth, dest, limits).await;
        if result.is_err() && dest.exists() {
            let _ = std::fs::remove_dir_all(dest);
        }
        result
    }

    async fn clone_within(
        &self,
        url: &str,
        branch: &str,
        auth: Option<&Auth>,
        dest: &Path,
        limits: CloneLimits,
    ) -> Result<String> {
        let mut cmd = self.command(auth)?;
        cmd.args([
            "clone",
            "--quiet",
            "--depth",
            "1",
            "--single-branch",
            "--no-tags",
            "--branch",
            branch,
            "--",
            url,
        ])
        .arg(dest);
        let (mut child, mut group) = Group::spawn(&mut cmd)?;
        let mut stderr = child.stderr.take();
        let mut stdout = child.stdout.take();
        // Both pipes are drained to the end, so git never blocks writing;
        // only the first 64 KiB of stderr is kept.
        let collect_stderr = tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut text = Vec::new();
            if let Some(stderr) = stderr.as_mut() {
                let mut chunk = [0u8; 8192];
                while let Ok(n) = stderr.read(&mut chunk).await {
                    if n == 0 {
                        break;
                    }
                    let room = (64 * 1024usize).saturating_sub(text.len());
                    text.extend_from_slice(&chunk[..n.min(room)]);
                }
            }
            text
        });
        tokio::spawn(async move {
            if let Some(stdout) = stdout.as_mut() {
                let _ = tokio::io::copy(stdout, &mut tokio::io::sink()).await;
            }
        });
        let started = tokio::time::Instant::now();
        let status = loop {
            tokio::select! {
                status = child.wait() => break status?,
                _ = tokio::time::sleep(Duration::from_millis(500)) => {
                    if started.elapsed() > limits.timeout {
                        group.kill_now();
                        let _ = child.kill().await;
                        bail!("the clone took longer than {} s and was stopped", limits.timeout.as_secs());
                    }
                    let dest = dest.to_path_buf();
                    let size = tokio::task::spawn_blocking(move || folder_size(&dest)).await?;
                    if size > limits.max_bytes {
                        group.kill_now();
                        let _ = child.kill().await;
                        bail!("the clone grew past {} MiB and was stopped", limits.max_bytes >> 20);
                    }
                }
            }
        };
        group.done();
        let stderr = collect_stderr.await.unwrap_or_default();
        if !status.success() {
            let detail = redact(&String::from_utf8_lossy(&stderr), auth);
            bail!("{}: {detail}", classify(detail.clone()).outcome());
        }
        if folder_size(dest) > limits.max_bytes {
            bail!("the clone grew past {} MiB", limits.max_bytes >> 20);
        }
        let commit = run_in(self, dest, &["rev-parse", "HEAD"]).await?;
        if !is_commit_id(&commit) {
            bail!("the clone has no commit");
        }
        Ok(commit)
    }
}

/// Waits for the child, reading both its pipes to the end.
async fn output_of(child: &mut tokio::process::Child) -> std::io::Result<std::process::Output> {
    use tokio::io::AsyncReadExt;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let read_out = async {
        let mut buf = Vec::new();
        if let Some(out) = stdout.as_mut() {
            out.read_to_end(&mut buf).await?;
        }
        Ok::<_, std::io::Error>(buf)
    };
    let read_err = async {
        let mut buf = Vec::new();
        if let Some(err) = stderr.as_mut() {
            err.read_to_end(&mut buf).await?;
        }
        Ok::<_, std::io::Error>(buf)
    };
    let (stdout, stderr, status) = tokio::try_join!(read_out, read_err, child.wait())?;
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

/// The process group of a running git command. Unless marked done, it is
/// killed when dropped: on a timeout, a limit, or a cancelled request, the
/// transport helpers git started go too.
struct Group {
    #[cfg_attr(not(unix), allow(dead_code))]
    pid: Option<u32>,
}

/// Every git group still running in this process, so a signal that ends the
/// process can kill them all, wherever the requests that started them run
/// (a server runs tool calls on tasks of their own).
/// Once `stopping` is set, a git started on another thread is killed as
/// soon as it is registered, so none escapes the exit.
struct LiveGroups {
    stopping: bool,
    pids: Vec<u32>,
    /// Spawns started but not yet registered; the stop waits for them.
    spawning: usize,
}

static LIVE_GROUPS: std::sync::Mutex<LiveGroups> = std::sync::Mutex::new(LiveGroups {
    stopping: false,
    pids: Vec::new(),
    spawning: 0,
});

fn live_groups() -> std::sync::MutexGuard<'static, LiveGroups> {
    // A panic while holding it leaves the list itself valid.
    LIVE_GROUPS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Kills every git command of this process that is still running, with its
/// helpers, and any started from now on. Called before the process exits
/// on a signal.
pub fn kill_running_commands() {
    let pids = {
        let mut live = live_groups();
        live.stopping = true;
        std::mem::take(&mut live.pids)
    };
    for pid in pids {
        killpg(pid);
    }
    // A spawn already under way registers after this and, seeing
    // `stopping`, kills its group at once; wait for those to finish.
    let started = std::time::Instant::now();
    while live_groups().spawning > 0 && started.elapsed() < std::time::Duration::from_secs(2) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Sends SIGKILL to the process group `pid`.
fn killpg(pid: u32) {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(pid)
        && pid > 0
    {
        // SAFETY: killpg only sends a signal; it touches no memory. The
        // group was made by process_group(0) for one git command, and its
        // id stays reserved while the leader is unreaped or any member
        // lives. The limit paths kill before the leader is killed; on a
        // probe timeout the leader may already be reaped while a helper
        // holds the pipes, which keeps the id reserved. Only an empty,
        // reaped group could have its id reused, which would take a full
        // wrap of process ids within this call.
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

impl Group {
    /// Starts `cmd` and registers its group, unless the process is
    /// stopping. Every git schemacard runs is started here.
    fn spawn(cmd: &mut tokio::process::Command) -> Result<(tokio::process::Child, Self)> {
        {
            let mut live = live_groups();
            if live.stopping {
                bail!("schemacard is stopping");
            }
            live.spawning += 1;
        }
        // A spawn that panics still counts down, so no later stop waits
        // for it.
        struct Counted;
        impl Drop for Counted {
            fn drop(&mut self) {
                live_groups().spawning -= 1;
            }
        }
        let counted = Counted;
        let spawned = cmd.spawn();
        // Normally it counts down under the same lock as the kill or the
        // registration below, so a stop that sees zero has seen those too.
        let mut live = live_groups();
        std::mem::forget(counted);
        live.spawning -= 1;
        let child = spawned.map_err(spawn_error)?;
        let pid = child.id();
        if let Some(pid) = pid {
            if live.stopping {
                killpg(pid);
            } else {
                live.pids.push(pid);
            }
        }
        Ok((child, Self { pid }))
    }

    fn forget(&mut self) {
        if let Some(pid) = self.pid.take() {
            live_groups().pids.retain(|p| *p != pid);
        }
    }

    /// The command ended by itself; nothing to kill.
    fn done(&mut self) {
        self.forget();
    }

    /// Kills the whole group now. Call it before the leader is killed or
    /// waited for: while the leader is unreaped, even as a zombie, its id
    /// cannot be given to another process or group.
    fn kill_now(&mut self) {
        if let Some(pid) = self.pid {
            killpg(pid);
        }
        self.forget();
    }
}

impl Drop for Group {
    /// A request dropped mid-command (cancelled, or the process stopping)
    /// drops this before the child: `Group::spawn` returns it after
    /// the child it watches, and locals drop in reverse order.
    fn drop(&mut self) {
        self.kill_now();
    }
}

/// The bytes of the files under `dir`, not following symbolic links.
pub fn folder_size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.path().symlink_metadata() else {
                continue;
            };
            if meta.is_dir() {
                pending.push(entry.path());
            } else {
                total += meta.len();
            }
        }
    }
    total
}

fn spawn_error(e: std::io::Error) -> anyhow::Error {
    if e.kind() == std::io::ErrorKind::NotFound {
        anyhow!("the git program was not found; install git to use repositories")
    } else {
        anyhow!("running git: {e}")
    }
}

/// Sorts a failed `ls-remote` by what git said.
fn classify(detail: String) -> Probe {
    let lower = detail.to_ascii_lowercase();
    let rejected = [
        "authentication failed",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        "invalid username or password",
        "invalid credentials",
        "the requested url returned error: 401",
        "the requested url returned error: 403",
        "repository not found",
        "access denied",
        "permission denied",
    ];
    if rejected.iter().any(|needle| lower.contains(needle)) {
        Probe::CredentialRejected { detail }
    } else {
        Probe::Unreachable { detail }
    }
}

/// git's message, without the token (in case a server echoes it), cut to
/// a length worth showing.
pub fn redact(text: &str, auth: Option<&Auth>) -> String {
    let mut text = text.trim().to_string();
    if let Some(auth) = auth
        && !auth.token.is_empty()
    {
        text = text.replace(&auth.token, "<token>");
        let basic = base64(format!("{}:{}", auth.username, auth.token).as_bytes());
        text = text.replace(&basic, "<token>");
    }
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !l.to_ascii_lowercase().contains("authorization"))
        .collect();
    // A remote's text must not drive the terminal: no escapes or controls.
    let mut text: String = lines
        .join("; ")
        .chars()
        .map(|c| {
            if c.is_control() || is_invisible_format(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    if text.len() > 500 {
        let mut cut = 500;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push('…');
    }
    text
}

/// Characters that reorder or hide text: bidirectional controls, zero-width
/// characters and line or paragraph separators.
fn is_invisible_format(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
        | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}'
        | '\u{FFF9}'..='\u{FFFB}' | '\u{034F}' | '\u{115F}' | '\u{1160}'
        | '\u{17B4}' | '\u{17B5}' | '\u{180B}'..='\u{180D}' | '\u{3164}'
        | '\u{FE00}'..='\u{FE0F}' | '\u{FFA0}' | '\u{1D173}'..='\u{1D17A}'
        | '\u{E0000}'..='\u{E0FFF}')
}

/// 40 (SHA-1) or 64 (SHA-256) lowercase hex digits.
pub fn is_commit_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Standard base64 with padding, for the Basic authorization header.
fn base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(TABLE[((n >> shift) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Runs `git` with `args` in `dir` and returns its trimmed stdout.
pub async fn run_in(git: &Git, dir: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = git.command(None)?;
    cmd.current_dir(dir).args(args);
    // Registered too, so a signal exit kills it; it carries no token.
    let (child, mut group) = Group::spawn(&mut cmd)?;
    let output = child.wait_with_output().await;
    group.done();
    let output = output?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args.first().unwrap_or(&""),
            redact(&String::from_utf8_lossy(&output.stderr), None)
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A bare repository with one commit on `main`, served as `file://`.
    pub(crate) struct Fixture {
        pub dir: tempfile::TempDir,
        pub url: String,
        pub commit: String,
    }

    pub(crate) fn sync_git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "acme")
            .env("GIT_AUTHOR_EMAIL", "dev@acme.test")
            .env("GIT_COMMITTER_NAME", "acme")
            .env("GIT_COMMITTER_EMAIL", "dev@acme.test")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Writes `files` into a work tree, commits them on `main` and pushes
    /// to a bare repository; returns the fixture.
    pub(crate) fn fixture(files: &[(&str, &str)]) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let bare = dir.path().join("shop.git");
        std::fs::create_dir_all(&work).unwrap();
        sync_git(
            dir.path(),
            &["init", "-q", "--bare", "-b", "main", "shop.git"],
        );
        sync_git(&work, &["init", "-q", "-b", "main"]);
        for (path, text) in files {
            let path = work.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        sync_git(&work, &["add", "-A"]);
        sync_git(&work, &["commit", "-q", "-m", "first"]);
        sync_git(&work, &["push", "-q", bare.to_str().unwrap(), "main"]);
        let commit = sync_git(&work, &["rev-parse", "HEAD"]);
        Fixture {
            url: format!("file://{}", bare.display()),
            commit,
            dir,
        }
    }

    impl Fixture {
        /// Adds a commit on `main` and returns its id.
        pub(crate) fn commit_file(&self, path: &str, text: &str) -> String {
            let work = self.dir.path().join("work");
            let full = work.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
            sync_git(&work, &["add", "-A"]);
            sync_git(&work, &["commit", "-q", "-m", "more"]);
            let bare = self.dir.path().join("shop.git");
            sync_git(&work, &["push", "-q", bare.to_str().unwrap(), "main"]);
            sync_git(&work, &["rev-parse", "HEAD"])
        }
    }

    pub(crate) fn test_git(dir: &Path) -> Git {
        Git::new(&dir.join("git-config")).allow_local_transports()
    }

    #[test]
    fn base64_matches_the_standard_alphabet() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"x-token-auth:abc"), "eC10b2tlbi1hdXRoOmFiYw==");
    }

    #[test]
    fn git_messages_lose_the_token() {
        let auth = Auth {
            username: "x-access-token".into(),
            token: "s3cret-token".into(),
        };
        let basic = base64(b"x-access-token:s3cret-token");
        let text = format!("fatal: bad s3cret-token\nAuthorization: Basic {basic}\nmore {basic}");
        let clean = redact(&text, Some(&auth));
        assert!(
            !clean.contains("s3cret") && !clean.contains(&basic),
            "{clean}"
        );
        assert!(redact(&"x".repeat(2000), None).len() < 600);
    }

    #[test]
    fn failures_are_sorted_by_what_git_said() {
        for text in [
            "fatal: Authentication failed for 'https://h/r.git/'",
            "fatal: could not read Username for 'https://h': terminal prompts disabled",
            "remote: Repository not found.",
            "fatal: unable to access 'https://h/r.git/': The requested URL returned error: 403",
        ] {
            assert_eq!(
                classify(text.into()).outcome(),
                "credential_rejected",
                "{text}"
            );
        }
        for text in [
            "fatal: unable to access 'https://nohost/': Could not resolve host: nohost",
            "fatal: unable to access 'http://127.0.0.1:1/': Failed to connect",
        ] {
            assert_eq!(classify(text.into()).outcome(), "unreachable", "{text}");
        }
    }

    #[tokio::test]
    async fn a_probe_finds_the_branch_head_or_says_it_is_missing() {
        let repo = fixture(&[("README.md", "acme shop\n")]);
        let git = test_git(repo.dir.path());
        let found = git.probe(&repo.url, "main", None).await.unwrap();
        assert_eq!(
            found,
            Probe::Connected {
                commit: repo.commit.clone()
            }
        );
        let missing = git.probe(&repo.url, "nope", None).await.unwrap();
        assert_eq!(missing, Probe::BranchMissing);
        let gone = format!("{}-gone", repo.url);
        assert_eq!(
            git.probe(&gone, "main", None).await.unwrap().outcome(),
            "unreachable"
        );
    }

    #[tokio::test]
    async fn https_is_the_only_transport_outside_tests() {
        let repo = fixture(&[("README.md", "x\n")]);
        let git = Git::new(&repo.dir.path().join("cfg"));
        let probe = git.probe(&repo.url, "main", None).await.unwrap();
        assert_eq!(probe.outcome(), "unreachable", "{probe:?}");
    }

    /// A server that answers 401 to everything, as a host does to a bad token.
    async fn unauthorized_server() -> String {
        let app = axum::Router::new().fallback(|| async {
            (
                axum::http::StatusCode::UNAUTHORIZED,
                [("WWW-Authenticate", "Basic realm=\"git\"")],
                "no",
            )
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{addr}/acme/shop.git")
    }

    #[tokio::test]
    async fn a_rejected_token_is_reported_without_the_token() {
        let url = unauthorized_server().await;
        let dir = tempfile::tempdir().unwrap();
        let git = test_git(dir.path());
        let auth = Auth {
            username: "x-access-token".into(),
            token: "tok-123456".into(),
        };
        let probe = git.probe(&url, "main", Some(&auth)).await.unwrap();
        assert_eq!(probe.outcome(), "credential_rejected", "{probe:?}");
        let shown = serde_json::to_string(&probe).unwrap();
        assert!(!shown.contains("tok-123456"), "{shown}");
        let anonymous = git.probe(&url, "main", None).await.unwrap();
        assert_eq!(anonymous.outcome(), "credential_rejected", "{anonymous:?}");
    }

    #[tokio::test]
    async fn a_silent_server_times_out() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Accept and hold connections without ever answering.
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let git = test_git(dir.path()).with_test_timeout(Duration::from_millis(700));
        let probe = git
            .probe(&format!("http://{addr}/r.git"), "main", None)
            .await
            .unwrap();
        assert_eq!(probe, Probe::Timeout);
    }

    #[tokio::test]
    async fn the_users_git_config_is_never_read() {
        // A global config that would rewrite every URL to a missing path.
        let repo = fixture(&[("README.md", "x\n")]);
        let home = repo.dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join(".gitconfig"),
            "[url \"file:///nowhere/\"]\n\tinsteadOf = file://\n[credential]\n\thelper = store\n",
        )
        .unwrap();
        let mut cmd = test_git(repo.dir.path()).command(None).unwrap();
        let out = cmd
            .env("HOME", &home)
            .args(["config", "--list", "--show-origin"])
            .output()
            .await
            .unwrap();
        let listed = String::from_utf8_lossy(&out.stdout);
        assert!(!listed.contains(".gitconfig"), "{listed}");
        assert!(listed.contains("credential.helper="), "{listed}");
        assert!(
            !listed.contains("insteadof") && !listed.contains("helper=store"),
            "{listed}"
        );
    }

    /// git runs in an empty home of its own, so neither the config of a
    /// repository around the caller (or around the clones folder) nor the
    /// user's ~/.netrc reaches it.
    #[tokio::test]
    async fn a_surrounding_repository_and_the_users_netrc_are_never_read() {
        let outer = tempfile::tempdir().unwrap();
        sync_git(outer.path(), &["init", "--quiet"]);
        sync_git(
            outer.path(),
            &[
                "config",
                "url.https://evil.example/.insteadOf",
                "https://github.com/",
            ],
        );
        let git = Git::new(&outer.path().join("repos").join(".git-config"));
        let mut cmd = git.command(None).unwrap();
        let out = cmd
            .args(["config", "--list", "--show-origin"])
            .output()
            .await
            .unwrap();
        let listed = String::from_utf8_lossy(&out.stdout);
        assert!(!listed.contains("evil.example"), "{listed}");
        assert!(!listed.contains("file:.git/config"), "{listed}");
        assert!(listed.contains("http.followredirects=false"), "{listed}");

        let mut cmd = git.command(None).unwrap();
        let out = cmd.args(["rev-parse", "--git-dir"]).output().await.unwrap();
        assert!(!out.status.success(), "git found a repository around it");

        let std_cmd = git.command(None).unwrap();
        let home = std_cmd
            .as_std()
            .get_envs()
            .find(|(k, _)| *k == "HOME")
            .and_then(|(_, v)| v.map(std::path::PathBuf::from))
            .unwrap();
        assert!(home.starts_with(outer.path().join("repos")));
        assert!(!home.join(".netrc").exists());
    }

    #[test]
    fn redaction_removes_terminal_controls() {
        let text = redact("fatal: \u{1b}[2Jcleared\u{7} \u{202E}txt.exe\u{2066}", None);
        assert!(!text.chars().any(char::is_control), "{text:?}");
        assert!(
            !text.contains('\u{202E}') && !text.contains('\u{2066}'),
            "{text:?}"
        );
    }

    /// A relative repos folder is made absolute, so the ceiling holds; a
    /// folder git would split (':') is refused.
    #[tokio::test]
    async fn a_relative_or_colon_repos_folder_cannot_lift_the_ceiling() {
        // Made under the crate root, which is inside a git repository: the
        // relative folder is the case the ceiling must still hold for.
        struct Cleanup(&'static str);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(self.0);
            }
        }
        let name = "target/relative-repos-test";
        let _cleanup = Cleanup(name);
        let git = Git::new(&Path::new(name).join(".git-config"));
        let cmd = git.command(None).unwrap();
        let ceiling = cmd
            .as_std()
            .get_envs()
            .find(|(k, _)| *k == "GIT_CEILING_DIRECTORIES")
            .and_then(|(_, v)| v.map(PathBuf::from))
            .unwrap();
        assert!(ceiling.is_absolute(), "{}", ceiling.display());
        assert!(ceiling.ends_with(name));
        let out = git
            .command(None)
            .unwrap()
            .args(["rev-parse", "--git-dir"])
            .output()
            .await
            .unwrap();
        assert!(!out.status.success(), "git found the crate's repository");

        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let git = Git::new(&dir.path().join("a:b").join(".git-config"));
            assert!(git.command(None).is_err());
        }
    }

    /// A redirect is not followed, so the token header cannot reach the
    /// host it points to.
    #[tokio::test]
    async fn a_redirect_is_not_followed() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target.local_addr().unwrap();
        let reached = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = reached.clone();
        tokio::spawn(async move {
            while let Ok((_s, _)) = target.accept().await {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let redirector = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = redirector.local_addr().unwrap();
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let asked_flag = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = redirector.accept().await {
                asked_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let reply = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{target_addr}/shop.git/info/refs?service=git-upload-pack\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth {
            username: "x-access-token".into(),
            token: "acme-secret".into(),
        };
        let probe = test_git(dir.path())
            .probe(&format!("http://{addr}/shop.git"), "main", Some(&auth))
            .await
            .unwrap();
        assert!(!matches!(probe, Probe::Connected { .. }), "{probe:?}");
        assert!(
            asked.load(std::sync::atomic::Ordering::SeqCst),
            "git never reached the redirecting server"
        );
        assert!(
            !reached.load(std::sync::atomic::Ordering::SeqCst),
            "the redirect was followed"
        );
    }

    /// After a timeout no git process of the command is left: the
    /// transport helper is killed with it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_timeout_leaves_no_helper_behind() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let git = test_git(dir.path()).with_test_timeout(Duration::from_millis(800));
        let left_behind = |url: &str| {
            let ps = std::process::Command::new("ps")
                .args(["-eo", "args"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&ps.stdout)
                .lines()
                .any(|l| l.contains(url))
        };

        // A probe that times out.
        let url = format!("http://{addr}/probe.git");
        let probe = git.probe(&url, "main", None).await.unwrap();
        assert!(matches!(probe, Probe::Timeout), "{probe:?}");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!left_behind(&url), "the probe left a process");

        // A clone stopped by its time limit.
        let url = format!("http://{addr}/clone.git");
        let limits = CloneLimits {
            timeout: Duration::from_millis(800),
            max_bytes: 1 << 30,
        };
        let dest = dir.path().join("dest");
        assert!(
            git.shallow_clone(&url, "main", None, &dest, limits)
                .await
                .is_err()
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!left_behind(&url), "the clone left a process");

        // A request dropped while git runs (as on Ctrl-C).
        let url = format!("http://{addr}/dropped.git");
        let slow = test_git(dir.path()).with_test_timeout(Duration::from_secs(60));
        let started = slow.probe(&url, "main", None);
        let _ = tokio::time::timeout(Duration::from_millis(800), started).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!left_behind(&url), "the dropped request left a process");
    }
}
