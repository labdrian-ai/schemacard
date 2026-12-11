//! Code repositories registered next to the databases.
//!
//! A repository is read-only to schemacard: it is checked with `git
//! ls-remote`, cloned shallow on demand, and read through the code-study
//! tools. Its token is sealed with the store's key and never shown.

use anyhow::{Result, bail};
use serde::Serialize;

pub mod files;
pub mod forge;
pub mod git;
pub mod service;

/// Where a repository is hosted, which decides its clone URL, the git user
/// that carries a token, and which forge API it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Github,
    Bitbucket,
    /// Any Git host over HTTPS; it has no forge API.
    Git,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Github => "github",
            Provider::Bitbucket => "bitbucket",
            Provider::Git => "git",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        Ok(match text {
            "github" => Provider::Github,
            "bitbucket" => Provider::Bitbucket,
            "git" => Provider::Git,
            other => bail!("unknown repository provider {other}"),
        })
    }
}

/// GitHub ignores the user name when a token is the password; Bitbucket
/// wants this fixed name for repository access tokens.
const GITHUB_TOKEN_USER: &str = "x-access-token";
const BITBUCKET_TOKEN_USER: &str = "x-token-auth";

/// Where to clone from and as whom, before it is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub provider: Provider,
    pub url: String,
    /// The git user name that goes with the token.
    pub username: String,
}

impl Location {
    /// `owner/repo` on github.com.
    pub fn github(path: &str) -> Result<Self> {
        let (owner, repo) = owner_and_repo(path, "--github OWNER/REPO")?;
        Ok(Self {
            provider: Provider::Github,
            url: format!("https://github.com/{owner}/{repo}.git"),
            username: GITHUB_TOKEN_USER.into(),
        })
    }

    /// `workspace/repo` on bitbucket.org.
    pub fn bitbucket(path: &str) -> Result<Self> {
        let (workspace, repo) = owner_and_repo(path, "--bitbucket WORKSPACE/REPO")?;
        Ok(Self {
            provider: Provider::Bitbucket,
            url: format!("https://bitbucket.org/{workspace}/{repo}.git"),
            username: BITBUCKET_TOKEN_USER.into(),
        })
    }

    /// Any host over HTTPS. The URL carries no credentials, query or
    /// fragment; the user name goes with the token.
    pub fn generic(url: &str, username: Option<&str>) -> Result<Self> {
        check_https_url(url)?;
        // The host is case-insensitive and a trailing `/` changes nothing.
        let (host, path) = url["https://".len()..]
            .split_once('/')
            .unwrap_or((&url["https://".len()..], ""));
        let url = format!(
            "https://{}/{}",
            host.to_ascii_lowercase(),
            path.trim_end_matches('/')
        );
        let url = url.trim_end_matches('/');
        let username = username.map(str::trim).unwrap_or("");
        if username.chars().any(|c| c.is_control() || c == ':') {
            bail!("the user name may not hold ':' or control characters");
        }
        Ok(Self {
            provider: Provider::Git,
            url: url.to_string(),
            username: username.to_string(),
        })
    }
}

/// What makes two URLs the same remote: the host and path without a
/// trailing `/` or `.git`, ignoring case on the host, and on the whole path
/// for GitHub and Bitbucket, which ignore it too.
pub fn remote_key(url: &str) -> String {
    let rest = url.strip_prefix("https://").unwrap_or(url);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    // `:443` is the https default and `www.` an alias on the two forges.
    let host = host.to_ascii_lowercase();
    let host = host.strip_suffix(":443").unwrap_or(&host);
    let host = match host.strip_prefix("www.") {
        Some(bare @ ("github.com" | "bitbucket.org")) => bare,
        _ => host,
    }
    .to_string();
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if host == "github.com" || host == "bitbucket.org" {
        format!("{host}/{}", path.to_ascii_lowercase())
    } else {
        format!("{host}/{path}")
    }
}

/// The `owner` and `repo` of a GitHub or Bitbucket URL that [`Location`]
/// built, for the forge APIs.
pub fn forge_path(provider: Provider, url: &str) -> Option<(String, String)> {
    let host = match provider {
        Provider::Github => "https://github.com/",
        Provider::Bitbucket => "https://bitbucket.org/",
        Provider::Git => return None,
    };
    let rest = url.strip_prefix(host)?.strip_suffix(".git")?;
    let (owner, repo) = rest.split_once('/')?;
    Some((owner.to_string(), repo.to_string()))
}

fn owner_and_repo<'a>(path: &'a str, usage: &str) -> Result<(&'a str, &'a str)> {
    let path = path.trim().trim_end_matches(".git");
    let Some((owner, repo)) = path.split_once('/') else {
        bail!("give {usage}");
    };
    for part in [owner, repo] {
        let ok = !part.is_empty()
            && part.len() <= 100
            && !part.starts_with('.')
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !ok {
            bail!("give {usage}, with letters, digits, '-', '_' or '.' in each part");
        }
    }
    Ok((owner, repo))
}

/// An `https://` URL with a host and no credentials, query, fragment,
/// spaces or control characters.
pub fn check_https_url(url: &str) -> Result<()> {
    let Some(rest) = url.strip_prefix("https://") else {
        bail!("the repository URL must start with https://");
    };
    if url.len() > 2048 {
        bail!("the repository URL is longer than 2048 bytes");
    }
    if url
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        bail!("the repository URL may not hold spaces or control characters");
    }
    if url.contains(['?', '#']) {
        bail!("the repository URL may not hold a query or a fragment");
    }
    let authority = rest.split('/').next().unwrap_or("");
    if authority.contains('@') {
        bail!("the repository URL may not hold credentials; pass the token with --token-file");
    }
    if authority.is_empty() || authority.starts_with(':') {
        bail!("the repository URL has no host");
    }
    Ok(())
}

/// A branch name git accepts, and one that can never be read as an option:
/// no leading `-`, no `..`, no `@{`, none of ` ~^:?*[\`, no control
/// characters, and no part that starts with `.` or ends with `.lock`.
pub fn check_branch(branch: &str) -> Result<()> {
    let ok = !branch.is_empty()
        && branch.len() <= 255
        && !branch.starts_with('-')
        && !branch.contains("..")
        && !branch.contains("@{")
        && branch != "@"
        && !branch.ends_with('.')
        && !branch
            .chars()
            .any(|c| c.is_control() || " ~^:?*[\\".contains(c))
        && branch
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"));
    if !ok {
        bail!("{branch:?} is not a valid branch name");
    }
    Ok(())
}

/// The context a repository's token is sealed under, so a token sealed for
/// one repository (or a connection string) never opens as another's.
pub fn token_context(name: &str) -> String {
    format!("repo:{name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_and_bitbucket_build_their_urls_and_users() {
        let gh = Location::github("acme/shop-api").unwrap();
        assert_eq!(gh.url, "https://github.com/acme/shop-api.git");
        assert_eq!(gh.username, "x-access-token");
        let bb = Location::bitbucket("acme/shop.api.git").unwrap();
        assert_eq!(bb.url, "https://bitbucket.org/acme/shop.api.git");
        assert_eq!(bb.username, "x-token-auth");
        assert_eq!(
            forge_path(Provider::Github, &gh.url),
            Some(("acme".into(), "shop-api".into()))
        );
        assert_eq!(forge_path(Provider::Git, &gh.url), None);
        for bad in [
            "acme",
            "acme/",
            "/shop",
            "acme/shop/x",
            "acme/../x",
            "a b/c",
            ".x/y",
        ] {
            assert!(Location::github(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn generic_urls_are_https_without_credentials_or_query() {
        assert!(Location::generic("https://git.example.com/acme/shop.git", Some("ci")).is_ok());
        for bad in [
            "http://git.example.com/a.git",
            "ssh://git@git.example.com/a.git",
            "git@git.example.com:a.git",
            "https://user:pw@git.example.com/a.git",
            "https://token@git.example.com/a.git",
            "https://git.example.com/a.git?x=1",
            "https://git.example.com/a.git#main",
            "https:///a.git",
            "https://git.example.com/a b.git",
            "https://git.example.com/a\n.git",
            "-https://x",
        ] {
            assert!(check_https_url(bad).is_err(), "{bad}");
        }
        assert!(Location::generic("https://h/a.git", Some("a:b")).is_err());
        assert_eq!(
            Location::generic("https://GIT.Example.com/Acme/Shop.git/", None)
                .unwrap()
                .url,
            "https://git.example.com/Acme/Shop.git"
        );
    }

    #[test]
    fn one_remote_has_one_key_however_it_is_spelled() {
        let gh = Location::github("acme/shop").unwrap().url;
        for same in [
            "https://github.com/acme/shop",
            "https://GitHub.com/Acme/Shop.git/",
            "https://github.com:443/Acme/Shop",
            "https://www.github.com/acme/shop",
            &Location::github("Acme/Shop").unwrap().url,
        ] {
            assert_eq!(remote_key(same), remote_key(&gh), "{same}");
        }
        assert_eq!(
            remote_key("https://git.example.com/a.git"),
            remote_key("https://GIT.example.com/a/")
        );
        // Other hosts may treat path case as meaningful.
        assert_ne!(
            remote_key("https://git.example.com/A.git"),
            remote_key("https://git.example.com/a.git")
        );
    }

    #[test]
    fn branch_names_are_never_options_or_revisions() {
        for good in ["main", "release/1.2", "feature-x", "v1"] {
            check_branch(good).unwrap();
        }
        for bad in [
            "",
            "-b",
            "--upload-pack=x",
            "a..b",
            "a b",
            "a~1",
            "a^",
            "a:b",
            "@",
            "a@{1}",
            "a/",
            "/a",
            ".hidden",
            "a.lock",
            "a\n",
            "a*",
        ] {
            assert!(check_branch(bad).is_err(), "{bad:?}");
        }
    }
}
