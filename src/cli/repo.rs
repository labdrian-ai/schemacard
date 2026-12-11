//! `schemacard repo`: code repositories.

use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Args, Subcommand};

use std::sync::{Arc, Mutex};

use super::{Paths, read_secret_line, write_stdout_line};
use crate::repos::git::Probe;
use crate::repos::service::{CLONE_IDLE, Removal};
use crate::repos::{self, Location};
use crate::store::NewRepo;
use crate::sync::lock;

#[derive(Subcommand)]
pub(super) enum RepoCommand {
    /// Register a repository; its token is encrypted before it is stored
    Add {
        name: String,
        #[command(flatten)]
        host: Host,
        /// Branch to follow
        #[arg(long)]
        branch: String,
        /// Git user name for the token (--url only; GitHub and Bitbucket set their own)
        #[arg(long, conflicts_with_all = ["github", "bitbucket"])]
        username: Option<String>,
        /// File holding a read-only token, or '-' to read it from stdin. There is
        /// no flag taking the token itself, so it stays out of the process list.
        #[arg(long, value_name = "PATH")]
        token_file: Option<PathBuf>,
    },
    /// List repositories with their study state (tokens are never shown)
    List,
    /// Check that the repository and branch can be read, without cloning
    Test { name: String },
    /// Record each branch head without cloning, marking repositories that need
    /// study; meant for cron, once a day. Fails when any check failed.
    Check {
        /// Repository to check; all when omitted
        name: Option<String>,
    },
    /// Make a fresh shallow clone of the branch and swap it in
    Clone { name: String },
    /// Remove a repository and its clone
    Remove { name: String },
    /// Set the docs folder agents read (checked on a fresh clone), or clear it
    Docs {
        name: String,
        /// Folder relative to the repository root, such as docs ('.' for the root)
        #[arg(required_unless_present = "clear")]
        folder: Option<String>,
        /// Forget the docs folder
        #[arg(long, conflicts_with = "folder")]
        clear: bool,
    },
}

impl RepoCommand {
    /// True for the commands that run git (and may leave it running if
    /// stopped without cleanup).
    pub(super) fn runs_git(&self) -> bool {
        matches!(
            self,
            Self::Test { .. }
                | Self::Check { .. }
                | Self::Clone { .. }
                | Self::Remove { .. }
                | Self::Docs { .. }
        )
    }
}

#[derive(Args)]
#[group(required = true, multiple = false)]
pub(super) struct Host {
    /// A GitHub repository
    #[arg(long, value_name = "OWNER/REPO")]
    github: Option<String>,
    /// A Bitbucket Cloud repository
    #[arg(long, value_name = "WORKSPACE/REPO")]
    bitbucket: Option<String>,
    /// Any Git repository over HTTPS, with no credentials in the URL
    #[arg(long, value_name = "URL")]
    url: Option<String>,
}

pub(super) async fn run(paths: &Paths, cmd: RepoCommand) -> Result<()> {
    match cmd {
        RepoCommand::Add {
            name,
            host,
            branch,
            username,
            token_file,
        } => add(paths, &name, host, &branch, username, token_file),
        RepoCommand::List => {
            let all = paths.store()?.repos()?;
            if all.is_empty() {
                outln!(
                    "no repositories; add one with: schemacard repo add <name> --github OWNER/REPO --branch main"
                );
            }
            for r in all {
                outln!(
                    "{:<16} {:<9} {} @ {} token={} needs_study={} studied={} head={} cloned={}",
                    r.name,
                    r.provider.as_str(),
                    r.url,
                    r.branch,
                    if r.has_token { "yes" } else { "no" },
                    r.needs_study,
                    short(r.studied_commit.as_deref()),
                    short(r.head_commit.as_deref()),
                    r.cloned
                );
            }
            Ok(())
        }
        RepoCommand::Test { name } => {
            let repos = paths.repos(Arc::new(Mutex::new(paths.store()?)))?;
            let probe = repos.test(&name).await?;
            match &probe {
                Probe::Connected { commit } => outln!("{name}: connected, branch head {commit}"),
                Probe::CredentialRejected { detail } => {
                    outln!("{name}: credential rejected ({detail})")
                }
                Probe::BranchMissing => outln!("{name}: the branch does not exist"),
                Probe::Unreachable { detail } => outln!("{name}: unreachable ({detail})"),
                Probe::Timeout => outln!("{name}: no answer within 30 s"),
            }
            if !matches!(probe, Probe::Connected { .. }) {
                bail!("repository {name} cannot be read: {}", probe.outcome());
            }
            Ok(())
        }
        RepoCommand::Check { name } => {
            let store = Arc::new(Mutex::new(paths.store()?));
            let names = match name {
                Some(name) => vec![name],
                None => lock(&store)?.repos()?.into_iter().map(|r| r.name).collect(),
            };
            let repos = paths.repos(store)?;
            let mut failed = 0;
            for name in names {
                match repos.check(&name).await {
                    Ok(report) => {
                        if !matches!(report.probe, Probe::Connected { .. }) {
                            failed += 1;
                        }
                        let head = match &report.probe {
                            Probe::Connected { commit } => commit.clone(),
                            other => format!("check failed: {}", other.outcome()),
                        };
                        // A closed stdout must not stop the other checks.
                        match write_stdout_line(format_args!(
                            "{name}: {head}{}",
                            if report.needs_study {
                                " (needs study)"
                            } else {
                                ""
                            }
                        )) {
                            Err(e) if !e.is::<super::StdoutClosed>() => return Err(e),
                            _ => {}
                        }
                    }
                    Err(e) => {
                        failed += 1;
                        eprintln!("error: {name}: {e:#}");
                    }
                }
            }
            // The daily check is also when clones idle for 24 h go away.
            match repos.remove_idle(CLONE_IDLE).await {
                Ok(0) => {}
                Ok(n) => eprintln!("removed {n} idle clone folder(s)"),
                Err(e) => eprintln!("warning: removing idle clones: {e:#}"),
            }
            if failed > 0 {
                bail!("{failed} repository check(s) failed");
            }
            Ok(())
        }
        RepoCommand::Clone { name } => {
            let repos = paths.repos(Arc::new(Mutex::new(paths.store()?)))?;
            let clone = repos.clone_repo(&name, None).await?;
            outln!("{name}: cloned {} at {}", clone.branch, clone.commit);
            Ok(())
        }
        RepoCommand::Remove { name } => {
            let repos = paths.repos_with(Arc::new(Mutex::new(paths.store()?)), None);
            match repos.remove(&name).await? {
                Removal::Absent => bail!("no repository named {name}"),
                Removal::Removed => outln!("removed repository {name} and its clone"),
                Removal::FoldersKept(kept) => {
                    outln!("removed repository {name}");
                    eprintln!(
                        "warning: could not delete its clone folder(s): {}",
                        kept.join(", ")
                    );
                }
            }
            Ok(())
        }
        RepoCommand::Docs {
            name,
            folder,
            clear,
        } => {
            let repos = paths.repos(Arc::new(Mutex::new(paths.store()?)))?;
            let folder = if clear { None } else { folder };
            let set = repos.set_docs(&name, folder.as_deref()).await?;
            match (&set.docs_folder, &set.commit) {
                (Some(folder), Some(commit)) => {
                    outln!("{name}: docs folder {folder} (checked at {commit})")
                }
                _ => outln!("{name}: no docs folder"),
            }
            Ok(())
        }
    }
}

fn add(
    paths: &Paths,
    name: &str,
    host: Host,
    branch: &str,
    username: Option<String>,
    token_file: Option<PathBuf>,
) -> Result<()> {
    // Everything that can fail without the token is checked before it is read.
    crate::store::validate_source_name(name)?;
    repos::check_branch(branch)?;
    let location = match (host.github, host.bitbucket, host.url) {
        (Some(path), _, _) => Location::github(&path)?,
        (_, Some(path), _) => Location::bitbucket(&path)?,
        (_, _, Some(url)) => Location::generic(&url, username.as_deref())?,
        _ => bail!("give --github, --bitbucket or --url"),
    };
    let mut store = paths.store()?;
    if store.repo(name)?.is_some() {
        bail!("a repository named {name} already exists");
    }
    if let Some(other) = store.repo_following(&location.url, branch)? {
        bail!(
            "repository {other} already follows {} on branch {branch}",
            location.url
        );
    }
    let sealed = match token_file {
        None => None,
        Some(path) => {
            if location.username.is_empty() {
                bail!("a token needs --username");
            }
            let sealed_with = paths.key_of_sealed_secrets(&store)?;
            let token = read_token(&path)?;
            let cipher = paths.cipher_for_new_secret(sealed_with)?;
            Some(cipher.seal(&repos::token_context(name), token.as_bytes())?)
        }
    };
    store.add_repo(&NewRepo {
        name,
        provider: location.provider,
        url: &location.url,
        username: &location.username,
        branch,
        token_sealed: sealed.as_deref(),
    })?;
    outln!(
        "added repository {name} ({} @ {branch}); run: schemacard repo test {name}",
        location.url
    );
    Ok(())
}

/// Reads a token from a file, or from stdin for `-`. Blank is an error.
fn read_token(path: &std::path::Path) -> Result<String> {
    let raw = if path.as_os_str() == "-" {
        let stdin = std::io::stdin();
        if std::io::IsTerminal::is_terminal(&stdin) {
            eprintln!("token (shown as you type; prefer piping it in):");
        }
        read_secret_line(&mut stdin.lock(), "token")?
    } else {
        crate::crypto::warn_if_readable_by_others(path, "token file");
        std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("cannot read the token file: {}", e.kind()))?
    };
    let token = raw.trim();
    if token.is_empty() {
        bail!("the token is empty");
    }
    if token.chars().any(char::is_control) {
        bail!("the token holds control characters");
    }
    Ok(token.to_string())
}

fn short(commit: Option<&str>) -> &str {
    match commit {
        Some(c) => c.char_indices().nth(12).map_or(c, |(i, _)| &c[..i]),
        None => "-",
    }
}
