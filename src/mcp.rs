//! MCP server: the catalog's tools for AI agents, over stdio or streamable HTTP.
//!
//! Tools read the catalog and write only catalog metadata (proposed
//! descriptions, notes, sample queries). No tool connects to a source
//! database, runs SQL against one, or returns a connection string.

use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use axum::response::IntoResponse;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ErrorData, ServerHandler, schemars, tool, tool_handler, tool_router};
use serde::{Deserialize, Serialize};

use crate::joinpath;
use crate::store::Store;
use crate::sync::lock;

const INSTRUCTIONS: &str = "schemacard is a catalog of the organization's databases: structure \
(tables, columns, keys, relationships) and meaning (descriptions, glossary, notes, sample queries). \
Start with search_catalog or list_databases, then describe_table. Use find_join_path before writing \
joins and glossary_lookup for business terms. Objects are referenced as table, schema.table or \
source:schema.table; pass source when a name exists in more than one database. You cannot run SQL \
here. Share what you learn with propose_description, record_note and add_sample_query.";

#[derive(Clone)]
pub struct CatalogServer {
    store: Arc<Mutex<Store>>,
    tool_router: ToolRouter<Self>,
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
    #[schemars(description = "Who proposes it, such as the agent or model name")]
    pub author: String,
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
    #[schemars(description = "Who writes it (default: agent)")]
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
    #[schemars(description = "Who adds it (default: agent)")]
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
            tool_router: Self::tool_router(),
        }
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
        description = "Find the shortest join paths between two tables of one database, following foreign keys in either direction. Returns each hop with its join condition and a FROM/JOIN clause.",
        annotations(read_only_hint = true)
    )]
    fn find_join_path(
        &self,
        Parameters(p): Parameters<JoinPathParams>,
    ) -> Result<CallToolResult, ErrorData> {
        respond(lock(&self.store).and_then(|s| {
            let from = s.resolve_table(p.source.as_deref(), &p.from_table)?;
            let to = s.resolve_table(
                Some(p.source.as_deref().unwrap_or(&from.source)),
                &p.to_table,
            )?;
            if from.source != to.source {
                bail!(
                    "{} and {} are in different sources",
                    from.reference(),
                    to.reference()
                );
            }
            let keys = s.foreign_keys(from.source_id)?;
            let paths = joinpath::find_paths(
                &keys,
                &from.qualified_table(),
                &to.qualified_table(),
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
        respond(lock(&self.store).and_then(|mut s| {
            let object =
                s.resolve_target(p.source.as_deref(), p.table.as_deref(), p.column.as_deref())?;
            let id = s.propose_description(object.id, &p.description, &p.author)?;
            Ok(Written {
                id,
                reference: object.reference(),
                status: "proposed",
            })
        }))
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
            let id = s.add_note(object.id, &p.note, p.author.as_deref().unwrap_or("agent"))?;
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
                p.author.as_deref().unwrap_or("agent"),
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
pub async fn serve_stdio(store: Arc<Mutex<Store>>) -> Result<()> {
    use rmcp::ServiceExt;
    let service = CatalogServer::new(store)
        .serve(rmcp::transport::stdio())
        .await?;
    service.waiting().await?;
    Ok(())
}

/// Options for the streamable HTTP transport.
pub struct HttpOptions {
    pub addr: std::net::SocketAddr,
    /// Host header values accepted, guarding against DNS rebinding.
    pub allowed_hosts: Vec<String>,
    /// When set, every request needs `Authorization: Bearer <token>`.
    pub token: Option<String>,
}

/// Serves the tools over streamable HTTP at `/mcp` until Ctrl-C.
pub async fn serve_http(store: Arc<Mutex<Store>>, options: HttpOptions) -> Result<()> {
    use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
    use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};

    let ct = tokio_util::sync::CancellationToken::new();
    let server = CatalogServer::new(store);
    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(options.allowed_hosts)
        .with_cancellation_token(ct.clone());
    let service: StreamableHttpService<CatalogServer, LocalSessionManager> =
        StreamableHttpService::new(move || Ok(server.clone()), Default::default(), config);

    let mut router = axum::Router::new().route_service("/mcp", service);
    if let Some(token) = options.token {
        let expected = Arc::new(format!("Bearer {token}"));
        router = router.layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let expected = expected.clone();
                async move {
                    let authorized = request
                        .headers()
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|v| constant_time_eq(v.as_bytes(), expected.as_bytes()));
                    if authorized {
                        next.run(request).await
                    } else {
                        axum::http::StatusCode::UNAUTHORIZED.into_response()
                    }
                }
            },
        ));
    }

    let listener = tokio::net::TcpListener::bind(options.addr).await?;
    tracing::info!(
        "serving MCP over HTTP at http://{}/mcp",
        listener.local_addr()?
    );
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            ct.cancel();
        })
        .await?;
    Ok(())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
