//! Reading a clone for code study: list a folder, read a text file, search
//! for a literal. Every path is relative to the clone, never leaves it
//! (links that point outside are refused) and never enters `.git`.

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

/// At most this many entries in one folder listing.
pub const MAX_ENTRIES: usize = 1000;
/// Files larger than this are not read or searched.
pub const MAX_FILE_BYTES: u64 = 256 * 1024;
/// At most this many files are searched.
pub const MAX_SEARCH_FILES: usize = 5000;
/// At most this many matches are returned.
pub const MAX_MATCHES: usize = 200;
/// The longest search query.
pub const MAX_QUERY_CHARS: usize = 200;
/// A matching line is cut to this many characters.
const MAX_LINE_CHARS: usize = 300;

/// A path inside the clone, checked: relative, no `..`, no `.git`, and,
/// once links are resolved, still inside the clone.
pub struct Inside {
    /// The clone-relative path, with '/' separators ("" for the root).
    pub relative: String,
    /// The resolved path on disk.
    pub real: PathBuf,
}

/// The `.git` folder, in any case: macOS and Windows file systems ignore
/// case, so `.GIT` would reach it there.
fn is_git(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git")
}

/// Checks `relative` ("" or "." for the root) against the clone at `root`.
pub fn resolve(root: &Path, relative: &str) -> Result<Inside> {
    let trimmed = relative.trim();
    if trimmed.contains('\0') || trimmed.contains('\\') {
        bail!("invalid path {relative:?}");
    }
    let mut parts = Vec::new();
    for component in Path::new(trimmed).components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => {
                let part = part.to_str().context("the path is not UTF-8")?;
                if is_git(part) {
                    bail!("the .git folder is not readable");
                }
                parts.push(part.to_string());
            }
            _ => bail!("the path must be relative to the repository and stay inside it"),
        }
    }
    let root_real = root
        .canonicalize()
        .with_context(|| "the clone is missing; clone the repository again")?;
    let joined = parts.iter().fold(root_real.clone(), |p, part| p.join(part));
    let real = joined
        .canonicalize()
        .map_err(|_| anyhow::anyhow!("no such file or folder: {}", parts.join("/")))?;
    if !real.starts_with(&root_real) {
        bail!("{} leads outside the repository", parts.join("/"));
    }
    if real.strip_prefix(&root_real).ok().is_some_and(|rest| {
        rest.components()
            .any(|c| c.as_os_str().to_str().is_some_and(is_git))
    }) {
        bail!("the .git folder is not readable");
    }
    Ok(Inside {
        relative: parts.join("/"),
        real,
    })
}

/// A docs folder as stored: relative, `/`-separated, without `.`, `..`,
/// `.git` or a leading `/`; `.` is the repository root.
pub fn docs_folder(text: &str) -> Result<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        bail!("give the docs folder, relative to the repository root ('.' for the root)");
    }
    if trimmed.contains(['\0', '\\']) || trimmed.chars().any(char::is_control) {
        bail!("invalid docs folder {text:?}");
    }
    if trimmed.len() > 1024 {
        bail!("the docs folder path is longer than 1024 bytes");
    }
    let mut parts = Vec::new();
    for component in Path::new(trimmed).components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => {
                let part = part.to_str().context("the path is not UTF-8")?;
                if is_git(part) {
                    bail!("the .git folder cannot be the docs folder");
                }
                parts.push(part);
            }
            _ => bail!("the docs folder must be relative to the repository root, without '..'"),
        }
    }
    Ok(if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    })
}

/// The docs folder of the clone at `root`, on disk: it must exist, be a
/// folder and stay inside the clone.
pub fn docs_root(root: &Path, docs: &str) -> Result<PathBuf> {
    let folder = resolve(root, if docs == "." { "" } else { docs })
        .map_err(|e| anyhow::anyhow!("the docs folder {docs}: {e}"))?;
    if !folder.real.is_dir() {
        bail!("the docs folder {docs} is not a folder on the branch");
    }
    Ok(folder.real)
}

#[derive(Debug, Serialize)]
pub struct Entry {
    pub path: String,
    /// "dir", "file" or "link".
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct Listing {
    pub path: String,
    pub entries: Vec<Entry>,
    /// True when the folder held more than `MAX_ENTRIES` entries.
    pub truncated: bool,
}

/// The entries of a folder: folders first, then files, each by name, with
/// clone-relative paths; `.git` is left out.
pub fn list_folder(root: &Path, relative: &str) -> Result<Listing> {
    let folder = resolve(root, relative)?;
    if !folder.real.is_dir() {
        bail!("{} is not a folder", folder.relative);
    }
    let mut entries = Vec::new();
    // An entry that cannot be read means the folder changed (a refresh
    // removed the clone): the listing fails rather than come back short.
    let changed = || anyhow::anyhow!("the clone changed while it was listed; list again");
    for entry in std::fs::read_dir(&folder.real).map_err(|_| changed())? {
        let entry = entry.map_err(|_| changed())?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if is_git(&name) {
            continue;
        }
        let meta = entry.path().symlink_metadata().map_err(|_| changed())?;
        let (kind, size) = if meta.file_type().is_symlink() {
            ("link", None)
        } else if meta.is_dir() {
            ("dir", None)
        } else {
            ("file", Some(meta.len()))
        };
        let path = if folder.relative.is_empty() {
            name
        } else {
            format!("{}/{name}", folder.relative)
        };
        entries.push(Entry { path, kind, size });
    }
    entries.sort_by(|a, b| (a.kind != "dir", &a.path).cmp(&(b.kind != "dir", &b.path)));
    let truncated = entries.len() > MAX_ENTRIES;
    entries.truncate(MAX_ENTRIES);
    Ok(Listing {
        path: folder.relative,
        entries,
        truncated,
    })
}

#[derive(Debug, Serialize)]
pub struct FileText {
    pub path: String,
    pub size: u64,
    pub lines: usize,
    pub text: String,
}

/// A UTF-8 text file of at most `MAX_FILE_BYTES`.
pub fn read_file(root: &Path, relative: &str) -> Result<FileText> {
    let file = resolve(root, relative)?;
    let meta = std::fs::metadata(&file.real)?;
    if !meta.is_file() {
        bail!("{} is not a file", file.relative);
    }
    if meta.len() > MAX_FILE_BYTES {
        bail!(
            "{} is {} KiB; files over {} KiB are not read",
            file.relative,
            meta.len() / 1024,
            MAX_FILE_BYTES / 1024
        );
    }
    let bytes = std::fs::read(&file.real)?;
    let text = String::from_utf8(bytes)
        .map_err(|_| anyhow::anyhow!("{} is not UTF-8 text", file.relative))?;
    Ok(FileText {
        path: file.relative,
        size: meta.len(),
        lines: text.lines().count(),
        text,
    })
}

#[derive(Debug, Serialize)]
pub struct Match {
    pub path: String,
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Serialize)]
pub struct SearchResult {
    pub query: String,
    pub matches: Vec<Match>,
    pub files_searched: usize,
    /// More than `MAX_SEARCH_FILES` files were under the folder; the rest
    /// were not searched.
    pub files_capped: bool,
    /// More than `MAX_MATCHES` matches; the rest are not returned.
    pub matches_capped: bool,
}

/// Lines holding `query`, case ignored, in the text files under `relative`.
/// Links, binary files (a NUL byte, or not UTF-8) and files over
/// `MAX_FILE_BYTES` are skipped.
pub fn search(root: &Path, relative: &str, query: &str) -> Result<SearchResult> {
    // Literal: spaces around the text are part of it.
    if query.trim().is_empty() {
        bail!("the query is empty");
    }
    if query.chars().count() > MAX_QUERY_CHARS {
        bail!("the query is longer than {MAX_QUERY_CHARS} characters");
    }
    let needle = query.to_lowercase();
    let start = resolve(root, relative)?;
    let root_real = root.canonicalize()?;
    let mut result = SearchResult {
        query: query.to_string(),
        matches: Vec::new(),
        files_searched: 0,
        files_capped: false,
        matches_capped: false,
    };
    // A file or folder that cannot be read fails the search, so a partial
    // result (a refresh removing the clone meanwhile) is never reported as
    // complete.
    let changed = || anyhow::anyhow!("the clone changed while it was searched; search again");
    let mut pending = vec![start.real];
    let mut files = Vec::new();
    'walk: while let Some(dir) = pending.pop() {
        let meta = dir.symlink_metadata().map_err(|_| changed())?;
        if meta.is_file() {
            files.push(dir);
            continue;
        }
        let mut children = std::fs::read_dir(&dir)
            .map_err(|_| changed())?
            .map(|e| e.map(|e| e.path()))
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|_| changed())?;
        children.sort();
        let mut folders = Vec::new();
        // Files in name order, so a capped search keeps the first ones.
        for child in children {
            if child
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_git)
            {
                continue;
            }
            let meta = child.symlink_metadata().map_err(|_| changed())?;
            if meta.is_dir() {
                folders.push(child);
            } else if meta.is_file() {
                if files.len() >= MAX_SEARCH_FILES {
                    result.files_capped = true;
                    break 'walk;
                }
                files.push(child);
            }
        }
        // Reversed, so popping walks the folders in name order.
        pending.extend(folders.into_iter().rev());
    }
    files.sort();
    for file in files {
        let meta = file.symlink_metadata().map_err(|_| changed())?;
        if meta.len() > MAX_FILE_BYTES {
            continue;
        }
        let bytes = std::fs::read(&file).map_err(|_| changed())?;
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        result.files_searched += 1;
        let path = file
            .strip_prefix(&root_real)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        for (index, line) in text.lines().enumerate() {
            if line.to_lowercase().contains(&needle) {
                if result.matches.len() >= MAX_MATCHES {
                    result.matches_capped = true;
                    return Ok(result);
                }
                result.matches.push(Match {
                    path: path.clone(),
                    line: index + 1,
                    text: line.trim().chars().take(MAX_LINE_CHARS).collect(),
                });
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clone() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/config"), "[core]\n").unwrap();
        std::fs::create_dir_all(root.join("models/orders")).unwrap();
        std::fs::write(root.join("README.md"), "Acme shop\n").unwrap();
        std::fs::write(
            root.join("models/orders/orders.sql"),
            "select order_id,\n  customer_id\nfrom raw.orders\n",
        )
        .unwrap();
        std::fs::write(
            root.join("models/customers.sql"),
            "select * from Customers\n",
        )
        .unwrap();
        std::fs::write(root.join("logo.png"), b"\x89PNG\0\0orders").unwrap();
        dir
    }

    #[test]
    fn a_folder_lists_folders_first_and_never_git() {
        let dir = clone();
        let root = list_folder(dir.path(), "").unwrap();
        let paths: Vec<_> = root.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["models", "README.md", "logo.png"]);
        let models = list_folder(dir.path(), "./models").unwrap();
        let paths: Vec<_> = models.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["models/orders", "models/customers.sql"]);
        assert!(!models.truncated);
    }

    #[test]
    fn a_long_folder_is_cut_and_flagged() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..MAX_ENTRIES + 5 {
            std::fs::write(dir.path().join(format!("f{i:05}.txt")), "x").unwrap();
        }
        let listing = list_folder(dir.path(), "").unwrap();
        assert_eq!(listing.entries.len(), MAX_ENTRIES);
        assert!(listing.truncated);
    }

    #[test]
    fn paths_outside_the_clone_or_in_git_are_refused() {
        let dir = clone();
        for bad in [
            "../x",
            "/etc/passwd",
            ".git/config",
            "models/../../x",
            ".git",
        ] {
            assert!(read_file(dir.path(), bad).is_err(), "{bad}");
        }
        assert!(list_folder(dir.path(), ".git").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn links_that_leave_the_clone_are_refused_and_never_searched() {
        let dir = clone();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "orders secret\n").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            dir.path().join("leak.txt"),
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("away")).unwrap();
        std::os::unix::fs::symlink(dir.path().join(".git/config"), dir.path().join("cfg")).unwrap();
        assert!(read_file(dir.path(), "leak.txt").is_err());
        assert!(list_folder(dir.path(), "away").is_err());
        assert!(read_file(dir.path(), "cfg").is_err(), "a link into .git");
        let found = search(dir.path(), "", "secret").unwrap();
        assert!(found.matches.is_empty());
        // A link that stays inside is fine to read.
        std::os::unix::fs::symlink(dir.path().join("README.md"), dir.path().join("readme"))
            .unwrap();
        assert_eq!(read_file(dir.path(), "readme").unwrap().text, "Acme shop\n");
    }

    #[test]
    fn only_small_utf8_files_are_read() {
        let dir = clone();
        let file = read_file(dir.path(), "models/orders/orders.sql").unwrap();
        assert_eq!(file.lines, 3);
        let err = read_file(dir.path(), "logo.png").unwrap_err().to_string();
        assert!(err.contains("not UTF-8"), "{err}");
        std::fs::write(
            dir.path().join("big.txt"),
            "x".repeat(MAX_FILE_BYTES as usize + 1),
        )
        .unwrap();
        let err = read_file(dir.path(), "big.txt").unwrap_err().to_string();
        assert!(err.contains("not read"), "{err}");
        assert!(read_file(dir.path(), "models").is_err());
    }

    #[test]
    fn search_is_literal_case_insensitive_and_skips_binaries() {
        let dir = clone();
        let found = search(dir.path(), "", "CUSTOMERS").unwrap();
        let hits: Vec<_> = found
            .matches
            .iter()
            .map(|m| (m.path.as_str(), m.line))
            .collect();
        assert_eq!(hits, [("models/customers.sql", 1)]);
        let found = search(dir.path(), "", "customer_id").unwrap();
        assert_eq!(found.matches[0].path, "models/orders/orders.sql");
        assert_eq!(found.matches[0].line, 2);
        assert_eq!(found.matches[0].text, "customer_id");
        // Regex characters are literal; the binary logo is skipped.
        assert!(
            search(dir.path(), "", "order_.d")
                .unwrap()
                .matches
                .is_empty()
        );
        let orders = search(dir.path(), "", "orders").unwrap();
        assert!(orders.matches.iter().all(|m| m.path != "logo.png"));
        // Under a folder only.
        let scoped = search(dir.path(), "models/orders", "select").unwrap();
        assert_eq!(scoped.matches.len(), 1);
        assert!(search(dir.path(), "", "").is_err());
        assert!(search(dir.path(), "", &"q".repeat(MAX_QUERY_CHARS + 1)).is_err());
    }

    #[test]
    fn search_caps_matches_and_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("many.txt"),
            "hit\n".repeat(MAX_MATCHES + 10),
        )
        .unwrap();
        let found = search(dir.path(), "", "hit").unwrap();
        assert_eq!(found.matches.len(), MAX_MATCHES);
        assert!(found.matches_capped);

        let dir = tempfile::tempdir().unwrap();
        for i in 0..MAX_SEARCH_FILES + 3 {
            std::fs::write(dir.path().join(format!("{i:05}.txt")), "x\n").unwrap();
        }
        let found = search(dir.path(), "", "nothing").unwrap();
        assert!(found.files_capped);
        assert_eq!(found.files_searched, MAX_SEARCH_FILES);
    }
}
