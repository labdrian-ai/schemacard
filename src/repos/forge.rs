//! Read-only clients for the GitHub and Bitbucket Cloud REST APIs: the pull
//! requests, issues and CI runs of a registered repository, a page at a
//! time, with the repository's stored token.
//!
//! Only GET requests are made. Redirects are not followed, so the token is
//! never sent to another host, and the token appears in no output or error.

use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde::Serialize;
use serde_json::Value;

use super::Provider;

/// Items per page: at most this many, this many when not given.
pub const MAX_PER_PAGE: u32 = 50;
pub const DEFAULT_PER_PAGE: u32 = 20;
/// The last page that can be asked for.
pub const MAX_PAGE: u32 = 1000;
/// A pull request's or issue's text is cut at this many bytes.
pub const MAX_BODY_BYTES: usize = 16 * 1024;
/// A forge answer larger than this is refused.
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

const GITHUB_API: &str = "https://api.github.com";
const BITBUCKET_API: &str = "https://api.bitbucket.org/2.0";

/// An HTTPS client for both forges.
pub struct Forge {
    client: reqwest::Client,
    github: String,
    bitbucket: String,
}

/// The repository a call reads, with its token. Not `Debug`, so the token
/// cannot reach a log by accident.
pub struct Target {
    /// The repository's name in schemacard.
    pub name: String,
    pub provider: Provider,
    pub owner: String,
    pub repo: String,
    pub token: Option<String>,
}

/// Which pull requests or issues a list returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Open,
    Closed,
    All,
}

impl State {
    pub fn parse(text: Option<&str>) -> Result<Self> {
        Ok(match text.map(str::trim).unwrap_or("open") {
            "" | "open" => State::Open,
            "closed" => State::Closed,
            "all" => State::All,
            other => bail!("state is open, closed or all, not {other:?}"),
        })
    }
}

/// A page of a list, as asked for.
#[derive(Debug, Clone, Copy)]
pub struct PageRequest {
    pub page: u32,
    pub per_page: u32,
}

impl PageRequest {
    /// `page` from 1 to [`MAX_PAGE`] (default 1), `per_page` from 1 to
    /// [`MAX_PER_PAGE`] (default [`DEFAULT_PER_PAGE`]).
    pub fn new(page: Option<u32>, per_page: Option<u32>) -> Result<Self> {
        let page = page.unwrap_or(1);
        let per_page = per_page.unwrap_or(DEFAULT_PER_PAGE);
        if !(1..=MAX_PAGE).contains(&page) {
            bail!("page is 1-{MAX_PAGE}");
        }
        if !(1..=MAX_PER_PAGE).contains(&per_page) {
            bail!("per_page is 1-{MAX_PER_PAGE}");
        }
        Ok(Self { page, per_page })
    }
}

/// One page of items; `has_more` says whether a next page exists.
#[derive(Debug, Serialize)]
pub struct Page<T> {
    pub repo: String,
    pub page: u32,
    pub per_page: u32,
    pub has_more: bool,
    pub items: Vec<T>,
}

#[derive(Debug, Default, Serialize)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    /// open, closed or merged on GitHub; open, merged, declined or
    /// superseded on Bitbucket.
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub body_truncated: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Bitbucket's kind (bug, enhancement, proposal, task) and priority.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub body_truncated: bool,
}

/// A GitHub Actions workflow run or a Bitbucket pipeline.
#[derive(Debug, Default, Serialize)]
pub struct CiRun {
    /// What read_ci_run takes: a number on GitHub, a `{uuid}` on Bitbucket.
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// queued, in_progress, completed and the like, lowercased.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// success, failure, cancelled (GitHub); successful, failed, stopped
    /// (Bitbucket); lowercased. Absent while the run is not finished.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// An answer: its JSON and whether GitHub's `Link` header names a next page.
struct Answer {
    json: Value,
    link_next: bool,
}

impl Forge {
    /// The public GitHub and Bitbucket Cloud APIs, over HTTPS only.
    pub fn new() -> Result<Self> {
        Self::build(GITHUB_API, BITBUCKET_API, true)
    }

    /// Other API roots, over plain HTTP too: for tests against a local
    /// server. Never used with a stored token outside tests.
    pub fn with_bases(github: &str, bitbucket: &str) -> Result<Self> {
        Self::build(github, bitbucket, false)
    }

    fn build(github: &str, bitbucket: &str, https_only: bool) -> Result<Self> {
        let client = reqwest::Client::builder()
            .https_only(https_only)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("schemacard/", env!("CARGO_PKG_VERSION")))
            // No proxy from the environment either: the token goes straight
            // to the forge.
            .no_proxy()
            .build()
            .map_err(|_| anyhow!("the HTTPS client for the forge APIs cannot be set up"))?;
        Ok(Self {
            client,
            github: github.trim_end_matches('/').to_string(),
            bitbucket: bitbucket.trim_end_matches('/').to_string(),
        })
    }

    fn root(&self, t: &Target) -> Result<String> {
        Ok(match t.provider {
            Provider::Github => format!("{}/repos/{}/{}", self.github, t.owner, t.repo),
            Provider::Bitbucket => {
                format!("{}/repositories/{}/{}", self.bitbucket, t.owner, t.repo)
            }
            Provider::Git => bail!(
                "{} is a Git repository with no forge API; pull requests, issues and CI runs are read from GitHub and Bitbucket only",
                t.name
            ),
        })
    }

    async fn get(&self, t: &Target, url: &str, query: &[(&str, String)]) -> Result<Answer> {
        let mut request = self.client.get(url).query(query);
        request = match t.provider {
            Provider::Github => request
                .header("accept", "application/vnd.github+json")
                .header("x-github-api-version", "2022-11-28"),
            _ => request.header("accept", "application/json"),
        };
        if let Some(token) = &t.token {
            request = request.bearer_auth(token);
        }
        let mut response = request
            .send()
            .await
            .map_err(|e| anyhow!("the forge API could not be reached: {}", e.without_url()))?;
        let status = response.status();
        if !status.is_success() {
            // GitHub's primary limit sets the remaining count to 0; its
            // secondary limits, and Bitbucket's, send retry-after.
            let headers = response.headers();
            let rate_limited = headers
                .get("x-ratelimit-remaining")
                .is_some_and(|v| v.as_bytes() == b"0")
                || headers.contains_key("retry-after");
            bail!(status_message(status.as_u16(), rate_limited));
        }
        let link_next = response
            .headers()
            .get_all("link")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| v.split(',').any(|part| part.contains("rel=\"next\"")));
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| anyhow!("the forge's answer was cut off: {}", e.without_url()))?
        {
            if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                bail!("the forge's answer is larger than 8 MiB");
            }
            body.extend_from_slice(&chunk);
        }
        let json =
            serde_json::from_slice(&body).map_err(|_| anyhow!("the forge's answer is not JSON"))?;
        Ok(Answer { json, link_next })
    }

    pub async fn list_pull_requests(
        &self,
        t: &Target,
        state: State,
        page: PageRequest,
    ) -> Result<Page<PullRequest>> {
        let root = self.root(t)?;
        match t.provider {
            Provider::Github => {
                let state = match state {
                    State::Open => "open",
                    State::Closed => "closed",
                    State::All => "all",
                };
                let mut query = github_page(page);
                query.push(("state", state.into()));
                let answer = self.get(t, &format!("{root}/pulls"), &query).await?;
                let items = array(&answer.json)?
                    .iter()
                    .map(|v| github_pull(v, false))
                    .collect();
                Ok(t.page(page, answer.link_next, items))
            }
            _ => {
                let states: &[&str] = match state {
                    State::Open => &["OPEN"],
                    State::Closed => &["MERGED", "DECLINED", "SUPERSEDED"],
                    State::All => &["OPEN", "MERGED", "DECLINED", "SUPERSEDED"],
                };
                let mut query = bitbucket_page(page);
                query.extend(states.iter().map(|s| ("state", s.to_string())));
                let answer = self.get(t, &format!("{root}/pullrequests"), &query).await?;
                let items = values(&answer.json)?
                    .iter()
                    .map(|v| bitbucket_pull(v, false))
                    .collect();
                Ok(t.page(page, has_next(&answer.json, page), items))
            }
        }
    }

    pub async fn read_pull_request(&self, t: &Target, number: u64) -> Result<PullRequest> {
        let root = self.root(t)?;
        Ok(match t.provider {
            Provider::Github => {
                let answer = self.get(t, &format!("{root}/pulls/{number}"), &[]).await?;
                github_pull(&answer.json, true)
            }
            _ => {
                let answer = self
                    .get(t, &format!("{root}/pullrequests/{number}"), &[])
                    .await?;
                bitbucket_pull(&answer.json, true)
            }
        })
    }

    pub async fn list_issues(
        &self,
        t: &Target,
        state: State,
        page: PageRequest,
    ) -> Result<Page<Issue>> {
        let root = self.root(t)?;
        match t.provider {
            Provider::Github => {
                let state = match state {
                    State::Open => "open",
                    State::Closed => "closed",
                    State::All => "all",
                };
                let mut query = github_page(page);
                query.push(("state", state.into()));
                let answer = self.get(t, &format!("{root}/issues"), &query).await?;
                // GitHub lists pull requests among issues; they are left out,
                // so a page can hold fewer items than asked for.
                let items = array(&answer.json)?
                    .iter()
                    .filter(|v| v.get("pull_request").is_none())
                    .map(|v| github_issue(v, false))
                    .collect();
                Ok(t.page(page, answer.link_next, items))
            }
            _ => {
                let mut query = bitbucket_page(page);
                match state {
                    State::Open => query.push((
                        "q",
                        r#"state="new" OR state="open" OR state="on hold""#.into(),
                    )),
                    State::Closed => query.push((
                        "q",
                        r#"state!="new" AND state!="open" AND state!="on hold""#.into(),
                    )),
                    State::All => {}
                }
                let answer = self
                    .get(t, &format!("{root}/issues"), &query)
                    .await
                    .map_err(bitbucket_issues_hint)?;
                let items = values(&answer.json)?
                    .iter()
                    .map(|v| bitbucket_issue(v, false))
                    .collect();
                Ok(t.page(page, has_next(&answer.json, page), items))
            }
        }
    }

    pub async fn read_issue(&self, t: &Target, number: u64) -> Result<Issue> {
        let root = self.root(t)?;
        Ok(match t.provider {
            Provider::Github => {
                let answer = self.get(t, &format!("{root}/issues/{number}"), &[]).await?;
                if answer.json.get("pull_request").is_some() {
                    bail!("#{number} is a pull request; read it with read_pull_request");
                }
                github_issue(&answer.json, true)
            }
            _ => {
                let answer = self
                    .get(t, &format!("{root}/issues/{number}"), &[])
                    .await
                    .map_err(|e| {
                        if e.to_string().contains("HTTP 403") {
                            bitbucket_issues_hint(e)
                        } else {
                            e
                        }
                    })?;
                bitbucket_issue(&answer.json, true)
            }
        })
    }

    pub async fn list_ci_runs(
        &self,
        t: &Target,
        branch: Option<&str>,
        page: PageRequest,
    ) -> Result<Page<CiRun>> {
        let root = self.root(t)?;
        if let Some(branch) = branch {
            super::check_branch(branch)?;
        }
        match t.provider {
            Provider::Github => {
                let mut query = github_page(page);
                if let Some(branch) = branch {
                    query.push(("branch", branch.into()));
                }
                let answer = self.get(t, &format!("{root}/actions/runs"), &query).await?;
                let runs = answer
                    .json
                    .get("workflow_runs")
                    .and_then(Value::as_array)
                    .ok_or_else(|| anyhow!("the forge's answer has no workflow runs"))?;
                let items = runs.iter().map(github_run).collect();
                Ok(t.page(page, answer.link_next, items))
            }
            _ => {
                if branch.is_some() {
                    bail!("the branch filter is available for GitHub only");
                }
                let mut query = bitbucket_page(page);
                query.push(("sort", "-created_on".into()));
                let answer = self.get(t, &format!("{root}/pipelines"), &query).await?;
                let items = values(&answer.json)?.iter().map(bitbucket_run).collect();
                Ok(t.page(page, has_next(&answer.json, page), items))
            }
        }
    }

    pub async fn read_ci_run(&self, t: &Target, id: &str) -> Result<CiRun> {
        let root = self.root(t)?;
        let id = id.trim();
        Ok(match t.provider {
            Provider::Github => {
                if id.is_empty() || id.len() > 20 || !id.bytes().all(|b| b.is_ascii_digit()) {
                    bail!("a GitHub run id is a number, as list_ci_runs gives it");
                }
                let answer = self
                    .get(t, &format!("{root}/actions/runs/{id}"), &[])
                    .await?;
                github_run(&answer.json)
            }
            _ => {
                let uuid = id.trim_start_matches('{').trim_end_matches('}');
                let ok =
                    uuid.len() == 36 && uuid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
                if !ok {
                    bail!("a Bitbucket pipeline id is a {{uuid}}, as list_ci_runs gives it");
                }
                let answer = self
                    .get(t, &format!("{root}/pipelines/%7B{uuid}%7D"), &[])
                    .await?;
                bitbucket_run(&answer.json)
            }
        })
    }
}

impl Target {
    fn page<T>(&self, page: PageRequest, has_more: bool, items: Vec<T>) -> Page<T> {
        Page {
            repo: self.name.clone(),
            page: page.page,
            per_page: page.per_page,
            has_more,
            items,
        }
    }
}

fn status_message(status: u16, rate_limited: bool) -> String {
    match status {
        401 => "the forge refused the repository's token (HTTP 401): it is missing, expired or revoked; set a new one with repo add".into(),
        403 | 429 if rate_limited || status == 429 => {
            format!("the forge's rate limit is reached (HTTP {status}); try again later")
        }
        403 => "the forge refused access (HTTP 403): the token lacks a read permission this needs".into(),
        404 => "not found (HTTP 404): no such item, or the repository's token cannot see it".into(),
        300..=399 => format!(
            "the forge answered with a redirect (HTTP {status}), which is not followed: the repository may have moved"
        ),
        other => format!("the forge answered HTTP {other}"),
    }
}

/// Bitbucket's repository access tokens have no issue scope: a list of
/// issues refused with 403 or 404 says so. A 401 is the token itself, and
/// a 404 on one issue may be a missing number, so neither gets the hint.
fn bitbucket_issues_hint(e: anyhow::Error) -> anyhow::Error {
    let text = e.to_string();
    if ["HTTP 403", "HTTP 404"].iter().any(|s| text.contains(s)) {
        anyhow!(
            "{text}. Bitbucket repository access tokens cannot read issues: they are readable only when the repository's issue tracker is on and public"
        )
    } else {
        e
    }
}

fn github_page(page: PageRequest) -> Vec<(&'static str, String)> {
    vec![
        ("per_page", page.per_page.to_string()),
        ("page", page.page.to_string()),
    ]
}

fn bitbucket_page(page: PageRequest) -> Vec<(&'static str, String)> {
    vec![
        ("pagelen", page.per_page.to_string()),
        ("page", page.page.to_string()),
    ]
}

fn array(json: &Value) -> Result<&Vec<Value>> {
    json.as_array()
        .ok_or_else(|| anyhow!("the forge's answer is not a list"))
}

fn values(json: &Value) -> Result<&Vec<Value>> {
    json.get("values")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("the forge's answer is not a list"))
}

/// A Bitbucket list has a next page when it links one, or, for lists that
/// give only their `size` (pipelines), when the pages so far hold fewer.
fn has_next(json: &Value, page: PageRequest) -> bool {
    if json.get("next").and_then(Value::as_str).is_some() {
        return true;
    }
    json.get("size")
        .and_then(Value::as_u64)
        .is_some_and(|size| u64::from(page.page) * u64::from(page.per_page) < size)
}

/// The text at `path`, if it is a string.
fn text(v: &Value, path: &[&str]) -> Option<String> {
    let mut at = v;
    for key in path {
        at = at.get(key)?;
    }
    at.as_str().map(str::to_string)
}

fn lower(v: &Value, path: &[&str]) -> Option<String> {
    text(v, path).map(|s| s.to_ascii_lowercase())
}

fn number(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// The text cut at [`MAX_BODY_BYTES`] on a character boundary.
fn body(text: Option<String>) -> (Option<String>, bool) {
    match text {
        Some(mut s) if s.len() > MAX_BODY_BYTES => {
            let mut end = MAX_BODY_BYTES;
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            s.truncate(end);
            (Some(s), true)
        }
        other => (other, false),
    }
}

fn github_pull(v: &Value, full: bool) -> PullRequest {
    let merged_at = text(v, &["merged_at"]);
    let state = if merged_at.is_some() {
        "merged".into()
    } else {
        text(v, &["state"]).unwrap_or_default()
    };
    let (body, body_truncated) = if full {
        body(text(v, &["body"]))
    } else {
        (None, false)
    };
    PullRequest {
        number: number(v, "number"),
        title: text(v, &["title"]).unwrap_or_default(),
        state,
        author: text(v, &["user", "login"]),
        draft: v.get("draft").and_then(Value::as_bool),
        source_branch: text(v, &["head", "ref"]),
        target_branch: text(v, &["base", "ref"]),
        head_commit: text(v, &["head", "sha"]),
        merge_commit: if full {
            text(v, &["merge_commit_sha"])
        } else {
            None
        },
        created_at: text(v, &["created_at"]),
        updated_at: text(v, &["updated_at"]),
        closed_at: text(v, &["closed_at"]),
        merged_at,
        url: text(v, &["html_url"]),
        body,
        body_truncated,
    }
}

fn bitbucket_pull(v: &Value, full: bool) -> PullRequest {
    let (body, body_truncated) = if full {
        body(text(v, &["description"]))
    } else {
        (None, false)
    };
    PullRequest {
        number: number(v, "id"),
        title: text(v, &["title"]).unwrap_or_default(),
        state: lower(v, &["state"]).unwrap_or_default(),
        author: text(v, &["author", "display_name"]),
        draft: v.get("draft").and_then(Value::as_bool),
        source_branch: text(v, &["source", "branch", "name"]),
        target_branch: text(v, &["destination", "branch", "name"]),
        head_commit: text(v, &["source", "commit", "hash"]),
        merge_commit: if full {
            text(v, &["merge_commit", "hash"])
        } else {
            None
        },
        created_at: text(v, &["created_on"]),
        updated_at: text(v, &["updated_on"]),
        url: text(v, &["links", "html", "href"]),
        body,
        body_truncated,
        ..PullRequest::default()
    }
}

fn github_issue(v: &Value, full: bool) -> Issue {
    let (body, body_truncated) = if full {
        body(text(v, &["body"]))
    } else {
        (None, false)
    };
    Issue {
        number: number(v, "number"),
        title: text(v, &["title"]).unwrap_or_default(),
        state: text(v, &["state"]).unwrap_or_default(),
        author: text(v, &["user", "login"]),
        labels: v
            .get("labels")
            .and_then(Value::as_array)
            .map(|labels| labels.iter().filter_map(|l| text(l, &["name"])).collect())
            .unwrap_or_default(),
        created_at: text(v, &["created_at"]),
        updated_at: text(v, &["updated_at"]),
        closed_at: text(v, &["closed_at"]),
        url: text(v, &["html_url"]),
        body,
        body_truncated,
        ..Issue::default()
    }
}

fn bitbucket_issue(v: &Value, full: bool) -> Issue {
    let (body, body_truncated) = if full {
        body(text(v, &["content", "raw"]))
    } else {
        (None, false)
    };
    Issue {
        number: number(v, "id"),
        title: text(v, &["title"]).unwrap_or_default(),
        state: text(v, &["state"]).unwrap_or_default(),
        author: text(v, &["reporter", "display_name"]),
        kind: text(v, &["kind"]),
        priority: text(v, &["priority"]),
        created_at: text(v, &["created_on"]),
        updated_at: text(v, &["updated_on"]),
        url: text(v, &["links", "html", "href"]),
        body,
        body_truncated,
        ..Issue::default()
    }
}

fn github_run(v: &Value) -> CiRun {
    CiRun {
        id: v
            .get("id")
            .and_then(Value::as_u64)
            .map(|n| n.to_string())
            .unwrap_or_default(),
        number: v.get("run_number").and_then(Value::as_u64),
        name: text(v, &["name"]),
        status: lower(v, &["status"]),
        conclusion: lower(v, &["conclusion"]),
        branch: text(v, &["head_branch"]),
        commit: text(v, &["head_sha"]),
        event: text(v, &["event"]),
        created_at: text(v, &["created_at"]),
        updated_at: text(v, &["updated_at"]),
        url: text(v, &["html_url"]),
    }
}

fn bitbucket_run(v: &Value) -> CiRun {
    CiRun {
        id: text(v, &["uuid"]).unwrap_or_default(),
        number: v.get("build_number").and_then(Value::as_u64),
        status: lower(v, &["state", "name"]),
        conclusion: lower(v, &["state", "result", "name"]),
        branch: text(v, &["target", "ref_name"]),
        commit: text(v, &["target", "commit", "hash"]),
        event: lower(v, &["trigger", "name"]),
        created_at: text(v, &["created_on"]),
        updated_at: text(v, &["completed_on"]),
        ..CiRun::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{Path, RawQuery};
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use serde_json::json;

    const TOKEN: &str = "acme-secret-token";

    fn authorized(headers: &HeaderMap) -> bool {
        headers.get("authorization").and_then(|v| v.to_str().ok())
            == Some(&format!("Bearer {TOKEN}"))
    }

    fn pull(n: u64, merged: bool) -> Value {
        json!({
            "number": n, "title": format!("Add orders view {n}"), "state": if merged { "closed" } else { "open" },
            "user": {"login": "dev-a"}, "draft": false,
            "head": {"ref": "feature/orders", "sha": "a".repeat(40)}, "base": {"ref": "main"},
            "merged_at": if merged { json!("2026-12-01T10:00:00Z") } else { Value::Null },
            "created_at": "2026-11-30T10:00:00Z", "updated_at": "2026-12-01T10:00:00Z",
            "html_url": format!("https://github.com/acme/shop/pull/{n}"),
            "body": "x".repeat(20_000), "merge_commit_sha": "b".repeat(40)
        })
    }

    async fn github_pulls(headers: HeaderMap, RawQuery(q): RawQuery) -> Response {
        if !authorized(&headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let q = q.unwrap_or_default();
        assert!(q.contains("state=closed"), "{q}");
        assert!(q.contains("per_page=2") && q.contains("page=1"), "{q}");
        (
            [(
                "link",
                "<http://x/pulls?page=2>; rel=\"next\", <http://x/pulls?page=5>; rel=\"last\"",
            )],
            axum::Json(json!([pull(7, true), pull(6, false)])),
        )
            .into_response()
    }

    async fn github_pull_one(headers: HeaderMap, Path(n): Path<u64>) -> Response {
        if !authorized(&headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        if n == 404 {
            return StatusCode::NOT_FOUND.into_response();
        }
        axum::Json(pull(n, true)).into_response()
    }

    async fn github_issues(headers: HeaderMap) -> Response {
        if !authorized(&headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        axum::Json(json!([
            {"number": 3, "title": "Orders total is wrong", "state": "open", "user": {"login": "dev-b"},
             "labels": [{"name": "bug"}], "body": "see orders.total"},
            {"number": 4, "title": "a pull request", "state": "open", "pull_request": {}}
        ]))
        .into_response()
    }

    async fn github_issue_one(Path(n): Path<u64>) -> Response {
        let mut v = json!({"number": n, "title": "t", "state": "open", "body": "text"});
        if n == 4 {
            v["pull_request"] = json!({});
        }
        axum::Json(v).into_response()
    }

    async fn github_runs(RawQuery(q): RawQuery) -> Response {
        assert!(q.unwrap_or_default().contains("branch=main"));
        axum::Json(json!({"total_count": 1, "workflow_runs": [
            {"id": 99, "run_number": 12, "name": "ci", "status": "completed", "conclusion": "failure",
             "head_branch": "main", "head_sha": "c".repeat(40), "event": "push"}
        ]}))
        .into_response()
    }

    async fn moved() -> Response {
        (
            StatusCode::MOVED_PERMANENTLY,
            [("location", "http://elsewhere.invalid/")],
        )
            .into_response()
    }

    async fn bitbucket_pulls(headers: HeaderMap, RawQuery(q): RawQuery) -> Response {
        if !authorized(&headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let q = q.unwrap_or_default();
        for state in ["MERGED", "DECLINED", "SUPERSEDED"] {
            assert!(q.contains(&format!("state={state}")), "{q}");
        }
        assert!(q.contains("pagelen=20"), "{q}");
        axum::Json(json!({
            "values": [{"id": 5, "title": "Rename customers.email", "state": "MERGED",
                "author": {"display_name": "Dev C"},
                "source": {"branch": {"name": "rename"}, "commit": {"hash": "d".repeat(12)}},
                "destination": {"branch": {"name": "main"}},
                "links": {"html": {"href": "https://bitbucket.org/acme/shop/pull-requests/5"}}}],
            "page": 1, "pagelen": 20, "next": "https://api.bitbucket.org/2.0/x?page=2"
        }))
        .into_response()
    }

    async fn bitbucket_issues(RawQuery(q): RawQuery) -> Response {
        let q = q.unwrap_or_default();
        if q.contains("state%21%3D") || q.contains("state!%3D") {
            return axum::Json(json!({"values": [{"id": 2, "title": "old", "state": "resolved"}]}))
                .into_response();
        }
        StatusCode::NOT_FOUND.into_response()
    }

    async fn bitbucket_pipelines() -> Response {
        axum::Json(json!({"page": 1, "pagelen": 20, "size": 45, "values": [
            {"uuid": "{0f6f8e5c-1d1a-4c5e-9a7e-2b3c4d5e6f70}", "build_number": 31,
             "state": {"name": "IN_PROGRESS"}}
        ]}))
        .into_response()
    }

    /// A refusal per repository name: forbidden, the primary and secondary
    /// rate limits, and too many requests.
    async fn refused(Path(repo): Path<String>) -> Response {
        match repo.as_str() {
            "forbidden" => StatusCode::FORBIDDEN.into_response(),
            "primary" => (StatusCode::FORBIDDEN, [("x-ratelimit-remaining", "0")]).into_response(),
            "secondary" => (
                StatusCode::FORBIDDEN,
                [("x-ratelimit-remaining", "4000"), ("retry-after", "60")],
            )
                .into_response(),
            _ => StatusCode::TOO_MANY_REQUESTS.into_response(),
        }
    }

    async fn bitbucket_pipeline(Path(id): Path<String>) -> Response {
        assert_eq!(id, "{0f6f8e5c-1d1a-4c5e-9a7e-2b3c4d5e6f70}");
        axum::Json(json!({"uuid": id, "build_number": 31,
            "state": {"name": "COMPLETED", "result": {"name": "SUCCESSFUL"}},
            "target": {"ref_name": "main", "commit": {"hash": "e".repeat(40)}},
            "trigger": {"name": "PUSH"}}))
        .into_response()
    }

    async fn mock() -> Forge {
        let addr = serve_mock().await;
        Forge::with_bases(&format!("http://{addr}/gh"), &format!("http://{addr}/bb")).unwrap()
    }

    async fn serve_mock() -> std::net::SocketAddr {
        let app = axum::Router::new()
            .route("/gh/repos/acme/shop/pulls", get(github_pulls))
            .route("/gh/repos/acme/shop/pulls/{n}", get(github_pull_one))
            .route("/gh/repos/acme/shop/issues", get(github_issues))
            .route("/gh/repos/acme/shop/issues/{n}", get(github_issue_one))
            .route("/gh/repos/acme/shop/actions/runs", get(github_runs))
            .route("/gh/repos/acme/moved/pulls", get(moved))
            .route(
                "/bb/repositories/acme/shop/pullrequests",
                get(bitbucket_pulls),
            )
            .route("/bb/repositories/acme/shop/issues", get(bitbucket_issues))
            .route(
                "/bb/repositories/acme/shop/pipelines",
                get(bitbucket_pipelines),
            )
            .route("/gh/repos/acme/{repo}/issues", get(refused))
            .route(
                "/bb/repositories/acme/shop/pipelines/{id}",
                get(bitbucket_pipeline),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    }

    fn target(provider: Provider, repo: &str, token: Option<&str>) -> Target {
        Target {
            name: "shop-app".into(),
            provider,
            owner: "acme".into(),
            repo: repo.into(),
            token: token.map(str::to_string),
        }
    }

    #[tokio::test]
    async fn github_pull_requests_page_and_read_with_a_cut_body() {
        let forge = mock().await;
        let t = target(Provider::Github, "shop", Some(TOKEN));
        let page = forge
            .list_pull_requests(&t, State::Closed, PageRequest::new(None, Some(2)).unwrap())
            .await
            .unwrap();
        assert!(page.has_more);
        assert_eq!(page.repo, "shop-app");
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].state, "merged");
        assert_eq!(page.items[1].state, "open");
        assert!(page.items[0].body.is_none(), "lists carry no body");
        let one = forge.read_pull_request(&t, 7).await.unwrap();
        assert_eq!(one.body.as_ref().unwrap().len(), MAX_BODY_BYTES);
        assert!(one.body_truncated);
        assert_eq!(one.merge_commit.as_deref(), Some("b".repeat(40).as_str()));
        let all = serde_json::to_string(&(page, one)).unwrap();
        assert!(!all.contains(TOKEN));
    }

    #[tokio::test]
    async fn github_issues_leave_pull_requests_out() {
        let forge = mock().await;
        let t = target(Provider::Github, "shop", Some(TOKEN));
        let page = forge
            .list_issues(&t, State::Open, PageRequest::new(None, None).unwrap())
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].labels, ["bug"]);
        assert!(!page.has_more);
        let err = forge.read_issue(&t, 4).await.unwrap_err().to_string();
        assert!(err.contains("read_pull_request"), "{err}");
        assert_eq!(
            forge.read_issue(&t, 3).await.unwrap().body.as_deref(),
            Some("text")
        );
    }

    #[tokio::test]
    async fn github_runs_filter_by_branch() {
        let forge = mock().await;
        let t = target(Provider::Github, "shop", Some(TOKEN));
        let page = forge
            .list_ci_runs(&t, Some("main"), PageRequest::new(None, None).unwrap())
            .await
            .unwrap();
        assert_eq!(page.items[0].id, "99");
        assert_eq!(page.items[0].conclusion.as_deref(), Some("failure"));
        let err = forge
            .read_ci_run(&t, "../pulls")
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("a number"), "{err}");
    }

    #[tokio::test]
    async fn bitbucket_lists_closed_states_and_reads_a_pipeline() {
        let forge = mock().await;
        let t = target(Provider::Bitbucket, "shop", Some(TOKEN));
        let page = forge
            .list_pull_requests(&t, State::Closed, PageRequest::new(None, None).unwrap())
            .await
            .unwrap();
        assert!(page.has_more);
        assert_eq!(page.items[0].state, "merged");
        assert_eq!(page.items[0].target_branch.as_deref(), Some("main"));
        let run = forge
            .read_ci_run(&t, "{0f6f8e5c-1d1a-4c5e-9a7e-2b3c4d5e6f70}")
            .await
            .unwrap();
        assert_eq!(run.number, Some(31));
        assert_eq!(run.conclusion.as_deref(), Some("successful"));
        let err = forge
            .list_ci_runs(&t, Some("main"), PageRequest::new(None, None).unwrap())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("GitHub only"), "{err}");
    }

    #[tokio::test]
    async fn refusals_say_why_and_never_show_the_token() {
        let forge = mock().await;
        let wrong = target(Provider::Github, "shop", Some("acme-wrong-token"));
        let err = forge
            .list_pull_requests(&wrong, State::Open, PageRequest::new(None, None).unwrap())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("401") && !err.contains("acme-wrong-token"),
            "{err}"
        );
        let t = target(Provider::Github, "shop", Some(TOKEN));
        let err = forge
            .read_pull_request(&t, 404)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("404"), "{err}");
        let err = forge
            .list_pull_requests(
                &target(Provider::Github, "moved", Some(TOKEN)),
                State::Open,
                PageRequest::new(None, None).unwrap(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("redirect"), "{err}");
        let bb = target(Provider::Bitbucket, "shop", Some(TOKEN));
        let err = forge
            .list_issues(&bb, State::Open, PageRequest::new(None, None).unwrap())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("cannot read issues"), "{err}");
        let generic = target(Provider::Git, "shop", None);
        let err = forge
            .list_issues(&generic, State::Open, PageRequest::new(None, None).unwrap())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("no forge API"), "{err}");
    }

    #[tokio::test]
    async fn forbidden_and_rate_limited_are_told_apart() {
        let forge = mock().await;
        let page = PageRequest::new(None, None).unwrap();
        for (repo, expected) in [
            ("forbidden", "lacks a read permission"),
            ("primary", "rate limit"),
            ("secondary", "rate limit"),
            ("busy", "rate limit"),
        ] {
            let t = target(Provider::Github, repo, Some(TOKEN));
            let err = forge
                .list_issues(&t, State::Open, page)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains(expected), "{repo}: {err}");
        }
    }

    #[tokio::test]
    async fn bitbucket_closed_issues_and_pipeline_pages() {
        let forge = mock().await;
        let t = target(Provider::Bitbucket, "shop", Some(TOKEN));
        let closed = forge
            .list_issues(&t, State::Closed, PageRequest::new(None, None).unwrap())
            .await
            .unwrap();
        assert_eq!(closed.items[0].state, "resolved");
        // 45 runs: page 2 of 20 has more, page 3 does not.
        let runs = forge
            .list_ci_runs(&t, None, PageRequest::new(Some(2), None).unwrap())
            .await
            .unwrap();
        assert!(runs.has_more);
        assert_eq!(runs.items[0].status.as_deref(), Some("in_progress"));
        let last = forge
            .list_ci_runs(&t, None, PageRequest::new(Some(3), None).unwrap())
            .await
            .unwrap();
        assert!(!last.has_more);
    }

    #[tokio::test]
    async fn the_real_client_speaks_https_only() {
        // The same server that answers the test client is refused over
        // plain HTTP by the client production uses.
        let addr = serve_mock().await;
        let (gh, bb) = (format!("http://{addr}/gh"), format!("http://{addr}/bb"));
        let t = target(Provider::Github, "shop", Some(TOKEN));
        let test_client = Forge::build(&gh, &bb, false).unwrap();
        assert!(
            test_client
                .list_pull_requests(&t, State::Closed, PageRequest::new(None, Some(2)).unwrap())
                .await
                .is_ok()
        );
        let forge = Forge::build(&gh, &bb, true).unwrap();
        let err = forge
            .list_pull_requests(&t, State::Closed, PageRequest::new(None, Some(2)).unwrap())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("could not be reached") && !err.contains(TOKEN),
            "{err}"
        );
    }

    #[test]
    fn pages_and_states_are_capped() {
        assert!(PageRequest::new(None, Some(51)).is_err());
        assert!(PageRequest::new(Some(0), None).is_err());
        assert!(PageRequest::new(Some(1001), None).is_err());
        assert_eq!(PageRequest::new(None, None).unwrap().per_page, 20);
        assert!(State::parse(Some("merged")).is_err());
        assert_eq!(State::parse(None).unwrap(), State::Open);
    }

    #[test]
    fn a_body_is_cut_on_a_character_boundary() {
        let text = "ñ".repeat(MAX_BODY_BYTES);
        let (cut, truncated) = body(Some(text));
        assert!(truncated);
        let cut = cut.unwrap();
        assert!(cut.len() <= MAX_BODY_BYTES && cut.len() >= MAX_BODY_BYTES - 1);
    }
}
