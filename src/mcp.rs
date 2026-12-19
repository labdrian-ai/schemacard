//! MCP server: the catalog's tools for AI agents, over stdio or streamable HTTP.
//!
//! Tools read the catalog and write only catalog metadata (proposed
//! descriptions, notes, sample queries). No tool connects to a source
//! database, runs SQL against one, or returns a connection string. The
//! repository tools clone registered repositories read-only and read their
//! files; they never return a token or a path on the server's disk.

use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use axum::response::IntoResponse;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ErrorData, ServerHandler, schemars, tool, tool_handler, tool_router};
use serde::{Deserialize, Serialize};

use crate::joinpath;
use crate::repos::service::Repos;
use crate::repos::{files, forge};
use crate::store::Store;
use crate::sync::lock;

const INSTRUCTIONS: &str = "schemacard is a catalog of the organization's databases: structure \
(tables, columns, keys, relationships) and meaning (descriptions, glossary, notes, sample queries). \
Start with search_catalog or list_databases, then describe_table. Use find_join_path before writing \
joins and glossary_lookup for business terms. Objects are referenced as table, schema.table or \
source:schema.table; pass source when a name exists in more than one database. You cannot run SQL \
here. Share what you learn with propose_description, record_note and add_sample_query. \
Code repositories: list_repos, clone_repo, then list_repo_folder, read_repo_file and \
search_repo_code; mark_repo_studied when you have studied one. For GitHub and Bitbucket repositories, \
follow development with list_pull_requests, list_issues and list_ci_runs (read-only).";

#[derive(Clone)]
pub struct CatalogServer {
    store: Arc<Mutex<Store>>,
    repos: Option<Arc<Repos>>,
    tool_router: ToolRouter<Self>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RepoParams {
    #[schemars(description = "Repository name, as list_repos gives it")]
    pub repo: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CloneParams {
    #[schemars(description = "Repository name, as list_repos gives it")]
    pub repo: String,
    #[schemars(
        description = "True to make a fresh clone of the branch even when one exists (default false: reuse the current clone)"
    )]
    pub refresh: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RepoPathParams {
    #[schemars(description = "Repository name, as list_repos gives it")]
    pub repo: String,
    #[schemars(description = "Path relative to the repository root; omit or '.' for the root")]
    pub path: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RepoFileParams {
    #[schemars(description = "Repository name, as list_repos gives it")]
    pub repo: String,
    #[schemars(description = "File path relative to the repository root")]
    pub path: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RepoSearchParams {
    #[schemars(description = "Repository name, as list_repos gives it")]
    pub repo: String,
    #[schemars(description = "Literal text to find, case ignored, at most 200 characters")]
    pub query: String,
    #[schemars(description = "Only search under this folder, relative to the root")]
    pub path: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DocsFolderParams {
    #[schemars(description = "Repository name, as list_repos gives it")]
    pub repo: String,
    #[schemars(
        description = "The docs folder, relative to the repository root, such as docs ('.' for the root)"
    )]
    pub folder: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DocsPathParams {
    #[schemars(description = "Repository name, as list_repos gives it")]
    pub repo: String,
    #[schemars(
        description = "Path relative to the docs folder; omit or '.' for the folder itself"
    )]
    pub path: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DocParams {
    #[schemars(description = "Repository name, as list_repos gives it")]
    pub repo: String,
    #[schemars(description = "File path relative to the docs folder")]
    pub path: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ForgeListParams {
    #[schemars(description = "Repository name, as list_repos gives it (GitHub or Bitbucket)")]
    pub repo: String,
    #[schemars(description = "open (default), closed or all")]
    pub state: Option<String>,
    #[schemars(description = "Page number from 1 (default 1, at most 1000)")]
    pub page: Option<u32>,
    #[schemars(description = "Items per page, 1-50 (default 20)")]
    pub per_page: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ForgeItemParams {
    #[schemars(description = "Repository name, as list_repos gives it (GitHub or Bitbucket)")]
    pub repo: String,
    #[schemars(description = "The pull request's or issue's number")]
    pub number: u64,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RunListParams {
    #[schemars(description = "Repository name, as list_repos gives it (GitHub or Bitbucket)")]
    pub repo: String,
    #[schemars(description = "Only runs of this branch (GitHub only)")]
    pub branch: Option<String>,
    #[schemars(description = "Page number from 1 (default 1, at most 1000)")]
    pub page: Option<u32>,
    #[schemars(description = "Items per page, 1-50 (default 20)")]
    pub per_page: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RunParams {
    #[schemars(description = "Repository name, as list_repos gives it (GitHub or Bitbucket)")]
    pub repo: String,
    #[schemars(
        description = "The run's id as list_ci_runs gives it: a number on GitHub, a {uuid} on Bitbucket"
    )]
    pub id: String,
}

/// A clone's reply carries the commit it was read at.
#[derive(Serialize)]
struct AtCommit<T> {
    repo: String,
    commit: String,
    #[serde(flatten)]
    body: T,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SearchParams {
    #[schemars(description = "Words to look for in names, descriptions, notes and the glossary")]
    pub query: String,
    #[schemars(description = "Only search this source (glossary terms are always included)")]
    pub source: Option<String>,
    #[schemars(description = "Maximum hits, 1-100 (default 20)")]
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DescribeParams {
    #[schemars(description = "Table or view: table, schema.table or source:schema.table")]
    pub table: String,
    #[schemars(description = "Source name, when the table name is ambiguous")]
    pub source: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct JoinPathParams {
    #[schemars(description = "Starting table: table, schema.table or source:schema.table")]
    pub from_table: String,
    #[schemars(description = "Target table, in the same source")]
    pub to_table: String,
    #[schemars(description = "Source name, when a table name is ambiguous")]
    pub source: Option<String>,
    #[schemars(description = "Maximum number of equally short paths, 1-10 (default 3)")]
    pub max_paths: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GlossaryParams {
    #[schemars(description = "Business term to look up, such as 'active customer'")]
    pub term: String,
    #[schemars(description = "Maximum entries, 1-100 (default 10)")]
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ProposeParams {
    #[schemars(
        description = "Table or view; omit (with source set) to describe the whole database"
    )]
    pub table: Option<String>,
    #[schemars(description = "Column of the table, to describe a column")]
    pub column: Option<String>,
    #[schemars(description = "Source name")]
    pub source: Option<String>,
    #[schemars(description = "The proposed description, plain text")]
    pub description: String,
    #[schemars(
        description = "Who proposes it, such as the agent or model name; stored as agent:<name>"
    )]
    pub author: String,
    #[schemars(
        description = "Optional evidence for the description; needed to propose again a text that was rejected"
    )]
    pub evidence: Option<Vec<EvidenceParam>>,
}

/// One piece of evidence: a repository line, a catalog table, or a note.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EvidenceParam {
    #[schemars(description = "Repository name, with path and line, for code evidence")]
    pub repo: Option<String>,
    #[schemars(description = "File path in the repository's current clone")]
    pub path: Option<String>,
    #[schemars(description = "Line number in that file, from 1")]
    pub line: Option<u32>,
    #[schemars(description = "A catalog table or column ref, such as shop:main.orders")]
    pub table: Option<String>,
    #[schemars(description = "A free-text note explaining what you saw")]
    pub note: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct LinkParams {
    #[schemars(description = "Repository name, as list_repos gives it")]
    pub repo: String,
    #[schemars(description = "File or folder in the repository's current clone")]
    pub path: String,
    #[schemars(description = "Table or view the code uses")]
    pub table: String,
    #[schemars(description = "Column of the table, to link a column")]
    pub column: Option<String>,
    #[schemars(description = "Source name")]
    pub source: Option<String>,
    #[schemars(description = "What the code does with the table or column, plain text")]
    pub explanation: String,
    #[schemars(description = "Who writes it, such as the agent or model name")]
    pub author: String,
    #[schemars(
        description = "At least one: {repo, path, line} from the current clone, {table}, or {note}"
    )]
    pub evidence: Vec<EvidenceParam>,
}

#[derive(Debug, Serialize)]
struct LinkWritten {
    id: String,
    #[serde(rename = "ref")]
    reference: String,
    result: crate::store::LinkWrite,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct NoteParams {
    #[schemars(description = "Table or view; omit (with source set) for the whole database")]
    pub table: Option<String>,
    #[schemars(description = "Column of the table, to attach the note to a column")]
    pub column: Option<String>,
    #[schemars(description = "Source name")]
    pub source: Option<String>,
    #[schemars(description = "The note, plain text")]
    pub note: String,
    #[schemars(description = "Who writes it; stored as agent:<name> (default: agent)")]
    pub author: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SampleQueryParams {
    #[schemars(description = "Table or view the query is about")]
    pub table: String,
    #[schemars(description = "Column, when the query is about one column")]
    pub column: Option<String>,
    #[schemars(description = "Source name")]
    pub source: Option<String>,
    #[schemars(description = "What the query answers, such as 'Revenue per month'")]
    pub title: String,
    #[schemars(description = "The SQL text. It is stored, never executed")]
    pub sql: String,
    #[schemars(description = "Who adds it; stored as agent:<name> (default: agent)")]
    pub author: Option<String>,
    #[schemars(description = "True only if you ran the query and checked its result")]
    pub verified: Option<bool>,
}

#[derive(Serialize)]
struct Written {
    id: i64,
    #[serde(rename = "ref")]
    reference: String,
    status: &'static str,
}

#[derive(Serialize)]
struct JoinPaths {
    source: String,
    from: String,
    to: String,
    paths: Vec<joinpath::JoinPath>,
}

#[tool_router]
impl CatalogServer {
    pub fn new(store: Arc<Mutex<Store>>) -> Self {
        Self {
            store,
            repos: None,
            tool_router: Self::tool_router(),
        }
    }

    /// The store the tools read, shared with the web GUI.
    pub(crate) fn store(&self) -> Arc<Mutex<Store>> {
        self.store.clone()
    }

    /// The code repositories the repository tools read.
    pub fn with_repos(mut self, repos: Arc<Repos>) -> Self {
        self.repos = Some(repos);
        self
    }

    fn repos(&self) -> Result<Arc<Repos>> {
        self.repos
            .clone()
            .ok_or_else(|| anyhow::anyhow!("code repositories are not available in this server"))
    }

    /// Like `respond`, for the repository tools: an error never shows the
    /// server's repos folder (an IO error, or git's own message, can name
    /// it); it reads `<repos folder>` instead.
    fn respond_repo<T: Serialize>(&self, result: Result<T>) -> Result<CallToolResult, ErrorData> {
        let Err(e) = result else {
            return respond(result);
        };
        let mut text = format!("{e:#}");
        if let Some(repos) = &self.repos {
            let dir = repos.clones_dir();
            let mut spellings = vec![dir.to_string_lossy().into_owned()];
            if let Ok(real) = dir.canonicalize() {
                spellings.push(real.to_string_lossy().into_owned());
            }
            // Longest first, so a spelling inside another is not left half done.
            spellings.sort_by_key(|s| std::cmp::Reverse(s.len()));
            for spelling in spellings.iter().filter(|s| !s.is_empty()) {
                text = text.replace(spelling.as_str(), "<repos folder>");
            }
        }
        Ok(CallToolResult::error(vec![ContentBlock::text(text)]))
    }

    /// Runs a read of the current clone off the async threads.
    async fn read_clone<T: Serialize + Send + 'static>(
        &self,
        repo: String,
        read: impl FnOnce(&std::path::Path) -> Result<T> + Send + 'static,
    ) -> Result<AtCommit<T>> {
        let repos = self.repos()?;
        tokio::task::spawn_blocking(move || {
            let (record, clone) = repos.current_clone(&repo)?;
            let body = read(std::path::Path::new(&clone.path))?;
            Ok(AtCommit {
                repo: record.name,
                commit: clone.commit,
                body,
            })
        })
        .await?
    }

    #[tool(
        description = "List the code repositories with their branch, clone state and study state. needs_study is true when the repository was never studied or its branch moved past the studied commit.",
        annotations(read_only_hint = true)
    )]
    fn list_repos(&self) -> Result<CallToolResult, ErrorData> {
        respond(lock(&self.store).and_then(|s| s.repos()))
    }

    #[tool(
        description = "Clone a repository's branch (shallow) so its files can be read, or with refresh make a fresh clone and swap it in. Reuses the current clone by default. Can take minutes; limited to 5 minutes and 1 GiB.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn clone_repo(
        &self,
        Parameters(p): Parameters<CloneParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let result = async {
            let repos = self.repos()?;
            let max_age = if p.refresh.unwrap_or(false) {
                None
            } else {
                Some(std::time::Duration::MAX)
            };
            repos.clone_repo(&p.repo, max_age).await
        };
        self.respond_repo(result.await)
    }

    #[tool(
        description = "List a folder of a cloned repository: folders first, then files, with paths relative to the root (at most 1000 entries; truncated says when there were more). Clone it first with clone_repo.",
        annotations(read_only_hint = true)
    )]
    async fn list_repo_folder(
        &self,
        Parameters(p): Parameters<RepoPathParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let path = p.path.unwrap_or_default();
        self.respond_repo(
            self.read_clone(p.repo, move |root| files::list_folder(root, &path))
                .await,
        )
    }

    #[tool(
        description = "Read a UTF-8 text file of a cloned repository (at most 256 KiB), with the commit it was read at. Cite repo, path and line when you link code to tables.",
        annotations(read_only_hint = true)
    )]
    async fn read_repo_file(
        &self,
        Parameters(p): Parameters<RepoFileParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let path = p.path;
        self.respond_repo(
            self.read_clone(p.repo, move |root| files::read_file(root, &path))
                .await,
        )
    }

    #[tool(
        description = "Search a cloned repository for a literal text, case ignored: returns path, line and the line's text (at most 200 matches over 5000 files; matches_capped and files_capped say when the search was cut). Binary files, links and files over 256 KiB are skipped.",
        annotations(read_only_hint = true)
    )]
    async fn search_repo_code(
        &self,
        Parameters(p): Parameters<RepoSearchParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let path = p.path.unwrap_or_default();
        let query = p.query;
        self.respond_repo(
            self.read_clone(p.repo, move |root| files::search(root, &path, &query))
                .await,
        )
    }

    #[tool(
        description = "Record that you studied the repository at its current clone's commit, which clears needs_study until the branch moves. Refused without a clone, or when the clone was made from another URL or branch.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    fn mark_repo_studied(
        &self,
        Parameters(p): Parameters<RepoParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.respond_repo(self.repos().and_then(|r| r.mark_studied(&p.repo)))
    }

    #[tool(
        description = "Set a repository's docs folder, the folder where its team keeps documentation: a path relative to the root ('.' for the root). It is checked on a fresh clone of the branch before it is saved.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn set_docs_folder(
        &self,
        Parameters(p): Parameters<DocsFolderParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let result = async { self.repos()?.set_docs(&p.repo, Some(&p.folder)).await };
        self.respond_repo(result.await)
    }

    #[tool(
        description = "List a folder inside a repository's docs folder, with paths relative to the docs folder (at most 1000 entries). Uses a clone at most 5 minutes old, cloning again when it is older; that fresh clone is the one the code tools read too.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_docs(
        &self,
        Parameters(p): Parameters<DocsPathParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let path = p.path.unwrap_or_default();
        let result = async {
            let (repo, commit, docs) = self.repos()?.docs(&p.repo).await?;
            let body =
                tokio::task::spawn_blocking(move || files::list_folder(&docs, &path)).await??;
            Ok(AtCommit { repo, commit, body })
        };
        self.respond_repo(result.await)
    }

    #[tool(
        description = "Read a UTF-8 text file inside a repository's docs folder (at most 256 KiB), with the commit it was read at. Paths never leave the docs folder. Uses a clone at most 5 minutes old, cloning again when it is older.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn read_doc(
        &self,
        Parameters(p): Parameters<DocParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let path = p.path;
        let result = async {
            let (repo, commit, docs) = self.repos()?.docs(&p.repo).await?;
            let body =
                tokio::task::spawn_blocking(move || files::read_file(&docs, &path)).await??;
            Ok(AtCommit { repo, commit, body })
        };
        self.respond_repo(result.await)
    }

    #[tool(
        description = "List a GitHub or Bitbucket repository's pull requests, newest first, one page at a time (has_more says whether another page exists): number, title, state, author, branches and times. Read one with read_pull_request.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_pull_requests(
        &self,
        Parameters(p): Parameters<ForgeListParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let result = async {
            let state = forge::State::parse(p.state.as_deref())?;
            let page = forge::PageRequest::new(p.page, p.per_page)?;
            let (forge, target) = self.repos()?.forge_target(&p.repo)?;
            forge.list_pull_requests(&target, state, page).await
        };
        self.respond_repo(result.await)
    }

    #[tool(
        description = "Read one pull request of a GitHub or Bitbucket repository, with its description (cut at 16 KiB; body_truncated says so), branches and commits.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn read_pull_request(
        &self,
        Parameters(p): Parameters<ForgeItemParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let result = async {
            let (forge, target) = self.repos()?.forge_target(&p.repo)?;
            forge.read_pull_request(&target, p.number).await
        };
        self.respond_repo(result.await)
    }

    #[tool(
        description = "List a GitHub or Bitbucket repository's issues, one page at a time (has_more says whether another page exists). On GitHub pull requests are left out, so a page can hold fewer items. Read one with read_issue.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_issues(
        &self,
        Parameters(p): Parameters<ForgeListParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let result = async {
            let state = forge::State::parse(p.state.as_deref())?;
            let page = forge::PageRequest::new(p.page, p.per_page)?;
            let (forge, target) = self.repos()?.forge_target(&p.repo)?;
            forge.list_issues(&target, state, page).await
        };
        self.respond_repo(result.await)
    }

    #[tool(
        description = "Read one issue of a GitHub or Bitbucket repository, with its text (cut at 16 KiB; body_truncated says so).",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn read_issue(
        &self,
        Parameters(p): Parameters<ForgeItemParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let result = async {
            let (forge, target) = self.repos()?.forge_target(&p.repo)?;
            forge.read_issue(&target, p.number).await
        };
        self.respond_repo(result.await)
    }

    #[tool(
        description = "List a repository's CI runs, newest first, one page at a time: GitHub Actions workflow runs or Bitbucket Pipelines, with status, conclusion, branch and commit.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_ci_runs(
        &self,
        Parameters(p): Parameters<RunListParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let result = async {
            let page = forge::PageRequest::new(p.page, p.per_page)?;
            let (forge, target) = self.repos()?.forge_target(&p.repo)?;
            forge.list_ci_runs(&target, p.branch.as_deref(), page).await
        };
        self.respond_repo(result.await)
    }

    #[tool(
        description = "Read one CI run of a GitHub or Bitbucket repository by the id list_ci_runs gives. Logs and artifacts are not read.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn read_ci_run(
        &self,
        Parameters(p): Parameters<RunParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let result = async {
            let (forge, target) = self.repos()?.forge_target(&p.repo)?;
            forge.read_ci_run(&target, &p.id).await
        };
        self.respond_repo(result.await)
    }

    #[tool(
        description = "List registered databases with their driver, last sync time and object counts.",
        annotations(read_only_hint = true)
    )]
    fn list_databases(&self) -> Result<CallToolResult, ErrorData> {
        respond(lock(&self.store).and_then(|s| s.sources()))
    }

    #[tool(
        description = "Full-text search over table, view and column names, descriptions, notes, sample query titles and glossary terms. Returns ranked hits with a ref to pass to describe_table.",
        annotations(read_only_hint = true)
    )]
    fn search_catalog(
        &self,
        Parameters(p): Parameters<SearchParams>,
    ) -> Result<CallToolResult, ErrorData> {
        respond(
            lock(&self.store)
                .and_then(|s| s.search(&p.query, p.source.as_deref(), clamp(p.limit, 20, 100))),
        )
    }

    #[tool(
        description = "Describe a table or view: columns (type, nullability, default, primary key, description), foreign keys in and out, notes, sample queries, glossary terms and pending description proposals.",
        annotations(read_only_hint = true)
    )]
    fn describe_table(
        &self,
        Parameters(p): Parameters<DescribeParams>,
    ) -> Result<CallToolResult, ErrorData> {
        respond(lock(&self.store).and_then(|s| {
            let table = s.resolve_table(p.source.as_deref(), &p.table)?;
            s.describe_table(&table)
        }))
    }

    #[tool(
        description = "Find the shortest join paths between two tables of one database, following foreign keys, and relations inferred from dbt tests or confirmed by a person, in either direction. Returns each hop with its join condition and a FROM/JOIN clause; every schema, table and column name in the SQL and the conditions is quoted in the source's dialect. A hop on a relation only inferred has inferred: true and is marked in the SQL.",
        annotations(read_only_hint = true)
    )]
    fn find_join_path(
        &self,
        Parameters(p): Parameters<JoinPathParams>,
    ) -> Result<CallToolResult, ErrorData> {
        respond(lock(&self.store).and_then(|s| {
            let from = s.resolve_table(p.source.as_deref(), &p.from_table)?;
            let to = s.resolve_join_target(p.source.as_deref(), &from, &p.to_table)?;
            let (keys, inferred) = s.join_keys(from.source_id)?;
            let paths = joinpath::find_paths_marked(
                &keys,
                &inferred,
                s.join_dialect(&from)?,
                (&from.schema, &from.table),
                (&to.schema, &to.table),
                clamp(p.max_paths, 3, 10),
            );
            Ok(JoinPaths {
                source: from.source.clone(),
                from: from.qualified_table(),
                to: to.qualified_table(),
                paths,
            })
        }))
    }

    #[tool(
        description = "Look up a business term in the glossary: exact matches first, then fuzzy ones, each with its definition and linked tables and columns.",
        annotations(read_only_hint = true)
    )]
    fn glossary_lookup(
        &self,
        Parameters(p): Parameters<GlossaryParams>,
    ) -> Result<CallToolResult, ErrorData> {
        respond(lock(&self.store).and_then(|s| s.glossary_lookup(&p.term, clamp(p.limit, 10, 100))))
    }

    #[tool(
        description = "Propose a description for a database, table or column. It is stored as 'proposed' with its author and becomes the description only after a person approves it.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    fn propose_description(
        &self,
        Parameters(p): Parameters<ProposeParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let result = self
            .evidence(p.evidence.as_deref().unwrap_or_default())
            .and_then(|evidence| {
                let mut s = lock(&self.store)?;
                let object =
                    s.resolve_target(p.source.as_deref(), p.table.as_deref(), p.column.as_deref())?;
                let id = s.propose_description_with_evidence(
                    object.id,
                    &p.description,
                    &agent_author(Some(&p.author)),
                    &evidence,
                )?;
                Ok(Written {
                    id,
                    reference: object.reference(),
                    status: "proposed",
                })
            });
        self.respond_repo(result)
    }

    #[tool(
        description = "Link a file or folder of a repository to the table or column it uses, with evidence (required): a line of the current clone, a catalog table, or a note. Stored as inferred until a person reviews it; a confirmed link is kept and your text waits as a proposal; a discarded link needs new evidence.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    fn link_code(
        &self,
        Parameters(p): Parameters<LinkParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let result = (|| {
            let evidence = self.evidence(&p.evidence)?;
            let (repo, clone) = self.repos()?.current_clone(&p.repo)?;
            let inside = files::resolve(std::path::Path::new(&clone.path), &p.path)?;
            let mut s = lock(&self.store)?;
            let object =
                s.resolve_target(p.source.as_deref(), Some(&p.table), p.column.as_deref())?;
            let (id, result) = s.link_code(
                object.id,
                repo.id,
                &inside.relative,
                &p.explanation,
                &agent_author(Some(&p.author)),
                &evidence,
            )?;
            Ok(LinkWritten {
                id: format!("L{id}"),
                reference: object.reference(),
                result,
            })
        })();
        self.respond_repo(result)
    }

    /// Checks each piece of evidence: a code line must exist in the current
    /// clone (its commit is kept with it), a table must be in the catalog.
    fn evidence(&self, items: &[EvidenceParam]) -> Result<Vec<crate::store::NewEvidence>> {
        use crate::store::NewEvidence;
        // Before any clone is read: a long list is refused at once.
        if items.len() > crate::store::MAX_EVIDENCE {
            anyhow::bail!("at most {} evidence items", crate::store::MAX_EVIDENCE);
        }
        items
            .iter()
            .map(
                |item| match (&item.repo, &item.path, item.line, &item.table, &item.note) {
                    (Some(repo), Some(path), Some(line), None, None) => {
                        let (record, clone) = self.repos()?.current_clone(repo)?;
                        let file = files::read_file(std::path::Path::new(&clone.path), path)?;
                        if line == 0 || line as usize > file.lines {
                            anyhow::bail!(
                                "{} has {} lines; line {line} is not in it",
                                file.path,
                                file.lines
                            );
                        }
                        Ok(NewEvidence::Code {
                            repo: record.name,
                            path: file.path,
                            line,
                            commit: clone.commit,
                        })
                    }
                    (None, None, None, Some(table), None) => {
                        let object = lock(&self.store)?.resolve(None, table)?;
                        Ok(NewEvidence::Table {
                            reference: object.reference(),
                        })
                    }
                    (None, None, None, None, Some(note)) => {
                        Ok(NewEvidence::Note { text: note.clone() })
                    }
                    _ => anyhow::bail!(
                        "each evidence item is one of {{repo, path, line}}, {{table}} or {{note}}"
                    ),
                },
            )
            .collect()
    }

    #[tool(
        description = "Attach a free-form note to a database, table or column, such as a caveat or how a field is used.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    fn record_note(
        &self,
        Parameters(p): Parameters<NoteParams>,
    ) -> Result<CallToolResult, ErrorData> {
        respond(lock(&self.store).and_then(|mut s| {
            let object =
                s.resolve_target(p.source.as_deref(), p.table.as_deref(), p.column.as_deref())?;
            let id = s.add_note(object.id, &p.note, &agent_author(p.author.as_deref()))?;
            Ok(Written {
                id,
                reference: object.reference(),
                status: "recorded",
            })
        }))
    }

    #[tool(
        description = "Attach a sample SQL query to a table or column. The SQL is stored for reference and never executed.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    fn add_sample_query(
        &self,
        Parameters(p): Parameters<SampleQueryParams>,
    ) -> Result<CallToolResult, ErrorData> {
        respond(lock(&self.store).and_then(|mut s| {
            let object =
                s.resolve_target(p.source.as_deref(), Some(&p.table), p.column.as_deref())?;
            let id = s.add_sample_query(
                object.id,
                &p.title,
                &p.sql,
                &agent_author(p.author.as_deref()),
                p.verified.unwrap_or(false),
            )?;
            Ok(Written {
                id,
                reference: object.reference(),
                status: "recorded",
            })
        }))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for CatalogServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("schemacard", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}

/// What an agent writes is attributed as `agent:<name>`, so the catalog
/// never shows it as a person's words, whatever name the agent gives.
fn agent_author(name: Option<&str>) -> String {
    let name = name.map(str::trim).unwrap_or("");
    let name = name.strip_prefix("agent:").unwrap_or(name).trim();
    if name.is_empty() {
        "agent".to_string()
    } else {
        format!("agent:{name}")
    }
}

fn clamp(value: Option<u32>, default: usize, max: usize) -> usize {
    value.map_or(default, |v| (v as usize).clamp(1, max))
}

/// Turns a result into a tool reply: JSON text on success, a tool error the
/// agent can read on failure.
fn respond<T: Serialize>(result: Result<T>) -> Result<CallToolResult, ErrorData> {
    match result {
        Ok(value) => {
            let text = serde_json::to_string_pretty(&value)
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
            Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
        }
        Err(e) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
            "{e:#}"
        ))])),
    }
}

/// Serves the tools over stdin and stdout until the client disconnects.
pub async fn serve_stdio(server: CatalogServer) -> Result<()> {
    use rmcp::ServiceExt;
    let service = server.serve(rmcp::transport::stdio()).await?;
    service.waiting().await?;
    Ok(())
}

/// Options for the streamable HTTP transport.
pub struct HttpOptions {
    pub addr: std::net::SocketAddr,
    /// Host header values accepted, guarding against DNS rebinding.
    pub allowed_hosts: Vec<String>,
    /// When set, `/mcp` needs `Authorization: Bearer <token>` and `/ui`
    /// needs a session from its login form.
    pub token: Option<String>,
}

/// Host header values accepted when none are given: loopback only.
pub const DEFAULT_ALLOWED_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

/// The HTTP app: the MCP endpoint at `/mcp`, the web GUI under `/ui` (its
/// own Host check, security headers and auth), the Host check, and the
/// bearer check when a token is set. The bearer check covers `/mcp` and
/// every path outside `/ui`; with a token the GUI is opened only by the
/// session cookie of its login form, never by the bearer, and the cookie
/// never opens `/mcp`. An empty host list means the loopback defaults,
/// never "any host"; a blank token is refused, never "no auth".
pub fn http_router(
    store: Arc<Mutex<Store>>,
    allowed_hosts: Vec<String>,
    token: Option<String>,
    ct: tokio_util::sync::CancellationToken,
) -> Result<axum::Router> {
    http_router_for(CatalogServer::new(store), allowed_hosts, token, ct)
}

/// `http_router` for a server already built, such as one with repositories.
/// It serves `/mcp` and the GUI under `/ui` the same way.
pub fn http_router_for(
    server: CatalogServer,
    allowed_hosts: Vec<String>,
    token: Option<String>,
    ct: tokio_util::sync::CancellationToken,
) -> Result<axum::Router> {
    use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
    use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};

    let mut allowed_hosts: Vec<String> = allowed_hosts
        .into_iter()
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .collect();
    if allowed_hosts.is_empty() {
        allowed_hosts = DEFAULT_ALLOWED_HOSTS.map(String::from).to_vec();
    }
    let token = match token {
        Some(t) if t.trim().is_empty() => bail!("the HTTP token is empty"),
        Some(t) => Some(t.trim().to_string()),
        None => None,
    };

    let allowed_hosts_ui = allowed_hosts.clone();
    let store_ui = server.store();
    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(allowed_hosts)
        .with_cancellation_token(ct);
    let service: StreamableHttpService<CatalogServer, LocalSessionManager> =
        StreamableHttpService::new(move || Ok(server.clone()), Default::default(), config);

    let mut router = axum::Router::new()
        .route_service("/mcp", service)
        .merge(crate::ui::router(
            store_ui,
            &allowed_hosts_ui,
            token.clone(),
        ));
    if let Some(token) = token {
        let expected = Arc::new(token);
        router = router.layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let expected = expected.clone();
                async move {
                    // The GUI does its own auth, by session cookie.
                    if crate::ui::is_ui_path(request.uri().path()) {
                        return next.run(request).await;
                    }
                    let authorized = request
                        .headers()
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .and_then(bearer_token)
                        .is_some_and(|given| {
                            constant_time_eq(given.as_bytes(), expected.as_bytes())
                        });
                    if authorized {
                        next.run(request).await
                    } else {
                        axum::http::StatusCode::UNAUTHORIZED.into_response()
                    }
                }
            },
        ));
    }
    Ok(router)
}

/// The credentials of an `Authorization: Bearer <token>` header; the scheme
/// name is case-insensitive (RFC 9110).
fn bearer_token(header: &str) -> Option<&str> {
    let (scheme, token) = header.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// Serves the tools over streamable HTTP at `/mcp` until the process is
/// stopped. Signals are the caller's: the CLI exits on them after killing
/// the git commands tool calls started, so no listener here races it.
pub async fn serve_http(server: CatalogServer, options: HttpOptions) -> Result<()> {
    let ct = tokio_util::sync::CancellationToken::new();
    let router = http_router_for(server, options.allowed_hosts, options.token, ct.clone())?;
    let listener = tokio::net::TcpListener::bind(options.addr).await?;
    tracing::info!(
        "serving MCP over HTTP at http://{}/mcp",
        listener.local_addr()?
    );
    // The token lives as long as the server, which ends with the process.
    let _ct = ct;
    axum::serve(listener, router).await?;
    Ok(())
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
