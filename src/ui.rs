//! The web GUI under `/ui`: server-rendered pages and one embedded
//! stylesheet. No JavaScript, no external resource.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use askama::Template;
use axum::{
    Router,
    body::Bytes,
    extract::{Query, Request, State, rejection::QueryRejection},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};

use serde::Deserialize;

use crate::store::{
    Description, DescriptionSave, ForeignKeyView, ObjectRow, SourceSummary, Store, TableDescription,
};

const STYLE: &str = include_str!("ui/style.css");

/// No `script-src`: with `default-src 'none'` no script can run at all.
const CSP: &str = "default-src 'none'; style-src 'self'; img-src 'self'; form-action 'self'; \
                   frame-ancestors 'none'; base-uri 'none'";

/// The left column every page shares: all sources, and the selected one
/// opened into its schemas and tables.
struct Nav {
    /// Whether to show the logout button (only when a token is set).
    logout: bool,
    /// What the search field holds: the query on the results page.
    query: String,
    /// The source a results page is limited to: the search field carries it
    /// on, so a new search stays in that source.
    source_filter: Option<String>,
    sources: Vec<NavSource>,
}

struct NavSource {
    name: String,
    href: String,
    /// The selected source: its schemas are listed below it.
    open: bool,
    schemas: Vec<NavSchema>,
}

struct NavSchema {
    name: String,
    tables: Vec<NavTable>,
}

struct NavTable {
    name: String,
    kind: String,
    href: String,
}

/// The query value of a link: the form encoding, which axum's `Query` reads.
fn encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn source_href(source: &str) -> String {
    format!("/ui?source={}", encode(source))
}

/// The link to a table or view: by its object id, so a name with blanks,
/// dots or another case opens exactly that object.
fn table_href(id: i64) -> String {
    format!("/ui/table?id={id}")
}

fn build_nav(store: &Store, logout: bool, selected: Option<&str>) -> Result<Nav> {
    let mut sources = Vec::new();
    for name in store.source_names()? {
        let open = selected == Some(name.as_str());
        let mut schemas: Vec<NavSchema> = Vec::new();
        if open {
            for t in store.live_tables(&name)? {
                if schemas.last().is_none_or(|s| s.name != t.schema) {
                    schemas.push(NavSchema {
                        name: t.schema.clone(),
                        tables: Vec::new(),
                    });
                }
                if let Some(schema) = schemas.last_mut() {
                    schema.tables.push(NavTable {
                        href: table_href(t.id),
                        name: t.name,
                        kind: t.kind,
                    });
                }
            }
        }
        sources.push(NavSource {
            href: source_href(&name),
            name,
            open,
            schemas,
        });
    }
    Ok(Nav {
        logout,
        query: String::new(),
        source_filter: None,
        sources,
    })
}

#[derive(Template)]
#[template(path = "search.html")]
struct SearchPage {
    nav: Nav,
    source: Option<String>,
    hits: Vec<HitView>,
    /// The `search` error (no word, unknown source), shown in place of hits.
    error: Option<String>,
}

struct HitView {
    kind: String,
    reference: String,
    href: Option<String>,
    parts: Vec<SnippetPart>,
}

/// A run of snippet text, a matched word or not. The template escapes it.
#[derive(Debug, PartialEq, Eq)]
struct SnippetPart {
    text: String,
    mark: bool,
}

/// Splits a snippet on the markers the search was given. The markers carry a
/// random nonce, so catalog text holding `[` or `]` (or any marker-like text)
/// is never read as a highlight.
fn snippet_parts(snippet: &str, open: &str, close: &str) -> Vec<SnippetPart> {
    let mut parts = Vec::new();
    let mut rest = snippet;
    while !rest.is_empty() {
        let Some(start) = rest.find(open) else {
            break;
        };
        let after = &rest[start + open.len()..];
        let Some(end) = after.find(close) else {
            break;
        };
        if start > 0 {
            parts.push(SnippetPart {
                text: rest[..start].to_string(),
                mark: false,
            });
        }
        parts.push(SnippetPart {
            text: after[..end].to_string(),
            mark: true,
        });
        rest = &after[end + close.len()..];
    }
    if !rest.is_empty() {
        parts.push(SnippetPart {
            text: rest.to_string(),
            mark: false,
        });
    }
    parts
}

/// How many hits the results page shows.
const SEARCH_LIMIT: usize = 50;

#[derive(Template)]
#[template(path = "index.html")]
struct IndexPage {
    nav: Nav,
}

#[derive(Template)]
#[template(path = "source.html")]
struct SourcePage {
    nav: Nav,
    source: SourceSummary,
    tables: Vec<TableRow>,
}

struct TableRow {
    schema: String,
    name: String,
    kind: String,
    href: String,
}

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage {
    nav: Nav,
    message: String,
}

#[derive(Template)]
#[template(path = "table.html")]
struct TablePage {
    nav: Nav,
    /// The table's object id, for its edit link.
    table_id: i64,
    d: TableDescription,
    properties: Vec<(String, String)>,
    columns: Vec<ColumnView>,
    keys_out: Vec<KeyView>,
    keys_in: Vec<KeyView>,
}

struct ColumnView {
    id: i64,
    name: String,
    data_type: String,
    nullable: bool,
    default: Option<String>,
    primary_key: bool,
    description: Option<String>,
    dropped: bool,
    properties: String,
}

/// A foreign key seen from the open table: the table at its other end,
/// linked when the catalog holds it, and the two column lists.
struct KeyView {
    name: String,
    other: String,
    href: Option<String>,
    from_columns: String,
    to_columns: String,
}

fn properties_rows(properties: Option<&crate::model::Properties>) -> Vec<(String, String)> {
    properties
        .map(|map| {
            map.iter()
                .map(|(k, v)| match v {
                    serde_json::Value::String(s) => (k.clone(), s.clone()),
                    other => (k.clone(), other.to_string()),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The foreign keys `describe_table` found out of and into a table, each
/// linked by id to the table at its other end, matched by exact schema and
/// name, never through the reference resolver.
fn keys_of(
    store: &Store,
    d: &TableDescription,
    source_id: i64,
) -> Result<(Vec<KeyView>, Vec<KeyView>)> {
    let view = |fk: &ForeignKeyView, (schema, name): &(String, String)| -> Result<KeyView> {
        Ok(KeyView {
            name: fk.name.clone(),
            other: format!("{schema}.{name}"),
            href: store.table_id(source_id, schema, name)?.map(table_href),
            from_columns: fk.from_columns.join(", "),
            to_columns: fk.to_columns.join(", "),
        })
    };
    let out = d.foreign_keys_out.iter().map(|k| view(k, &k.to_end));
    let into = d.foreign_keys_in.iter().map(|k| view(k, &k.from_end));
    Ok((out.collect::<Result<_>>()?, into.collect::<Result<_>>()?))
}

fn table_page(
    nav: Nav,
    table_id: i64,
    d: TableDescription,
    (keys_out, keys_in): (Vec<KeyView>, Vec<KeyView>),
) -> TablePage {
    let columns = d
        .columns
        .iter()
        .map(|c| ColumnView {
            id: c.id,
            name: c.name.clone(),
            data_type: c.data_type.clone(),
            nullable: c.nullable,
            default: c.default.clone(),
            primary_key: c.primary_key,
            description: c.description.clone(),
            dropped: c.dropped,
            properties: properties_rows(c.properties.as_ref())
                .into_iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(", "),
        })
        .collect();
    TablePage {
        properties: properties_rows(d.properties.as_ref()),
        nav,
        table_id,
        d,
        columns,
        keys_out,
        keys_in,
    }
}

/// A host (lowercase, no brackets) and an optional port, as rmcp compares them.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Authority {
    host: String,
    port: Option<u16>,
}

impl Authority {
    fn new(host: &str, port: Option<u16>) -> Self {
        Self {
            host: host
                .trim_matches('[')
                .trim_matches(']')
                .to_ascii_lowercase(),
            port,
        }
    }

    fn parse(value: &str) -> Option<Self> {
        // No trim: rmcp refuses a Host with surrounding blanks, so /ui does too.
        let a = axum::http::uri::Authority::try_from(value).ok()?;
        Some(Self::new(a.host(), a.port_u16()))
    }

    /// An allowed entry with a port matches only that port; one without
    /// matches any port.
    fn allows(&self, request: &Authority) -> bool {
        self.host == request.host && self.port.is_none_or(|p| request.port == Some(p))
    }
}

/// The authority of a request: the `Host` header, else the URI's own
/// authority. `None` when there is neither or the header is malformed.
fn authority_of(uri: &axum::http::Uri, headers: &axum::http::HeaderMap) -> Option<Authority> {
    match headers.get(header::HOST) {
        Some(value) => Authority::parse(value.to_str().ok()?),
        None => uri
            .authority()
            .map(|a| Authority::new(a.host(), a.port_u16())),
    }
}

/// Whether a request path belongs to the GUI.
pub(crate) fn is_ui_path(path: &str) -> bool {
    path == "/ui" || path.starts_with("/ui/")
}

/// The allowed entries as authorities. Entries are trimmed, as rmcp does
/// (the Host header is not); a bare IPv6 address is no valid authority, so
/// it is kept whole with no port.
fn allowed(entries: &[String]) -> Vec<Authority> {
    entries
        .iter()
        .map(|h| {
            let h = h.trim();
            Authority::parse(h).unwrap_or_else(|| Authority::new(h, None))
        })
        .collect()
}

/// The authority of an `Origin` header: `http://` or `https://` plus an
/// authority and nothing else (no path, userinfo or blank). `null`, a bare
/// host or any other scheme is no authority.
fn origin_authority(value: &str) -> Option<Authority> {
    let rest = ["http://", "https://"].iter().find_map(|scheme| {
        let head = value.get(..scheme.len())?;
        head.eq_ignore_ascii_case(scheme)
            .then(|| &value[scheme.len()..])
    })?;
    if rest.is_empty() || rest.contains(['/', '?', '#', '@']) || rest.contains(char::is_whitespace)
    {
        return None;
    }
    // An empty port is no authority, not "any port".
    if rest.ends_with(':') {
        return None;
    }
    let a = axum::http::uri::Authority::try_from(rest).ok()?;
    // A port that is no number is no authority, not "any port".
    let (_, tail) = rest.rsplit_once(':').unwrap_or(("", ""));
    if !tail.is_empty() && !tail.contains(']') && a.port_u16().is_none() {
        return None;
    }
    Some(Authority::new(a.host(), a.port_u16()))
}

/// The name of the session cookie.
const COOKIE: &str = "schemacard_session";

/// What the `/ui` handlers and guards share.
#[derive(Clone)]
struct Gui {
    store: Arc<Mutex<Store>>,
    hosts: Arc<Vec<Authority>>,
    /// The configured token, trimmed; `None` opens the GUI with no login.
    token: Option<Arc<String>>,
    /// The ids of the live sessions; gone on logout or restart.
    sessions: Arc<Mutex<HashSet<String>>>,
}

impl Gui {
    fn sessions(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the request's `Origin` is an allowed authority.
    fn origin_allowed(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .and_then(origin_authority)
            .is_some_and(|got| self.hosts.iter().any(|a| a.allows(&got)))
    }

    /// The session id the request's cookies carry, if it is a live one.
    fn session_of(&self, headers: &HeaderMap) -> Option<String> {
        let sessions = self.sessions();
        headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .find(|(name, id)| *name == COOKIE && sessions.contains(*id))
            .map(|(_, id)| id.to_string())
    }
}

/// The `/ui` routes. `allowed_hosts` is the list already normalised by the
/// caller (never empty); `token` is the trimmed `serve` token, if any. A
/// request whose authority is not allowed gets a 403, one with no usable
/// authority a 400, as `/mcp` does. The layers also wrap this router's
/// fallback, which the merged app keeps (axum 0.8): every path that matches
/// no route, under `/ui` or not, gets its 404 through the Host check and the
/// headers; the Origin and session checks skip paths outside `/ui`. Inside
/// the Host check, a write needs an allowed `Origin`, and with a token every
/// page but the login form and the stylesheet needs a session cookie from
/// that form.
pub(crate) fn router(
    store: Arc<Mutex<Store>>,
    allowed_hosts: &[String],
    token: Option<String>,
) -> Router {
    let gui = Gui {
        store,
        hosts: Arc::new(allowed(allowed_hosts)),
        token: token.map(Arc::new),
        sessions: Arc::default(),
    };
    let hosts = gui.hosts.clone();
    Router::new()
        .route("/ui", get(index))
        .route("/ui/table", get(table))
        .route("/ui/describe", get(describe_page).post(describe))
        .route("/ui/note", get(note_page).post(note))
        .route("/ui/review", get(review_page).post(review))
        .route("/ui/search", get(search))
        .route("/ui/glossary", get(glossary_page))
        .route(
            "/ui/glossary/add",
            get(glossary_add_page).post(glossary_add),
        )
        .route("/ui/glossary/term", get(glossary_term_page))
        .route("/ui/style.css", get(style))
        .route("/ui/login", get(login_page).post(login))
        .route("/ui/logout", post(logout))
        .with_state(gui.clone())
        .layer(middleware::from_fn_with_state(gui, guard))
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let hosts = hosts.clone();
            async move {
                let mut response = match authority_of(request.uri(), request.headers()) {
                    None => StatusCode::BAD_REQUEST.into_response(),
                    Some(got) if hosts.iter().any(|a| a.allows(&got)) => next.run(request).await,
                    Some(_) => StatusCode::FORBIDDEN.into_response(),
                };
                security_headers(&mut response);
                response
            }
        }))
}

/// The Origin check on writes, then the session check when a token is set.
async fn guard(State(gui): State<Gui>, request: Request, next: Next) -> Response {
    // The merged app's fallback runs this layer too: paths outside the GUI
    // are not ours to check.
    if !is_ui_path(request.uri().path()) {
        return next.run(request).await;
    }
    let read = matches!(*request.method(), Method::GET | Method::HEAD);
    if !read && !gui.origin_allowed(request.headers()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if gui.token.is_some() {
        let path = request.uri().path();
        let open = path == "/ui/login" || path == "/ui/style.css";
        if !open && gui.session_of(request.headers()).is_none() {
            return if read {
                see_other("/ui/login")
            } else {
                StatusCode::UNAUTHORIZED.into_response()
            };
        }
    }
    next.run(request).await
}

/// A 303 to a path of the GUI.
fn see_other(to: &str) -> Response {
    let Ok(location) = HeaderValue::from_str(to) else {
        return failed();
    };
    (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, location),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
    )
        .into_response()
}

/// The login form.
#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage {
    wrong: bool,
}

fn login_form(status: StatusCode, wrong: bool) -> Response {
    match (LoginPage { wrong }).render() {
        Ok(body) => (
            status,
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            Html(body),
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn login_page(State(gui): State<Gui>) -> Response {
    if gui.token.is_none() {
        return see_other("/ui");
    }
    login_form(StatusCode::OK, false)
}

/// A new session id: 32 random bytes in hex.
fn new_session_id() -> String {
    use rand::Rng;
    use std::fmt::Write;
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes);
    bytes.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

async fn login(State(gui): State<Gui>, body: Bytes) -> Response {
    let Some(expected) = &gui.token else {
        return see_other("/ui");
    };
    let given = url::form_urlencoded::parse(&body)
        .find(|(name, _)| name == "token")
        .map(|(_, value)| value.trim().to_string())
        .unwrap_or_default();
    if !crate::mcp::constant_time_eq(given.as_bytes(), expected.as_bytes()) {
        return login_form(StatusCode::UNAUTHORIZED, true);
    }
    let id = new_session_id();
    gui.sessions().insert(id.clone());
    let mut response = see_other("/ui");
    if let Ok(cookie) = HeaderValue::from_str(&format!(
        "{COOKIE}={id}; Path=/ui; HttpOnly; SameSite=Strict"
    )) {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    response
}

async fn logout(State(gui): State<Gui>, headers: HeaderMap) -> Response {
    if gui.token.is_none() {
        return see_other("/ui");
    }
    if let Some(id) = gui.session_of(&headers) {
        gui.sessions().remove(&id);
    }
    let mut response = see_other("/ui/login");
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static(
            "schemacard_session=; Path=/ui; HttpOnly; SameSite=Strict; Max-Age=0",
        ),
    );
    response
}

/// The headers every `/ui` response carries, errors included.
pub(crate) fn security_headers(response: &mut Response) {
    let headers = response.headers_mut();
    for (name, value) in [
        ("content-security-policy", CSP),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("x-frame-options", "DENY"),
    ] {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
}

/// A page read from the store, rendered once the lock is gone.
enum Page {
    Index(IndexPage),
    Source(SourcePage),
    Table(Box<TablePage>),
    /// A 404 with the full layout.
    Missing(ErrorPage),
    /// The results, or the `search` error as a 400 with the full layout.
    Search(Box<SearchPage>),
    /// The edit form, or as a 400 the same form with the store's error.
    Describe(Box<DescribePage>),
    /// The add-note form, or as a 400 the same form with the store's error.
    Note(Box<NotePage>),
    /// The review queue, its status says whether a review failed and how.
    Review(Box<ReviewPage>),
    /// The glossary list.
    Glossary(Box<GlossaryPage>),
    /// One glossary term.
    Term(Box<TermPage>),
    /// The add-term form: empty, a 400 with an error, or a 409 when the term exists.
    GlossaryAdd(Box<GlossaryAddPage>),
    /// A 303 to a path of the GUI.
    Redirect(String),
}

impl Page {
    fn respond(self) -> Response {
        match self {
            Page::Index(p) => html(StatusCode::OK, &p),
            Page::Source(p) => html(StatusCode::OK, &p),
            Page::Table(p) => html(StatusCode::OK, &*p),
            Page::Missing(p) => html(StatusCode::NOT_FOUND, &p),
            Page::Search(p) if p.error.is_some() => html(StatusCode::BAD_REQUEST, &*p),
            Page::Search(p) => html(StatusCode::OK, &*p),
            Page::Describe(p) if p.conflict => html(StatusCode::CONFLICT, &*p),
            Page::Describe(p) if p.error.is_some() => html(StatusCode::BAD_REQUEST, &*p),
            Page::Describe(p) => html(StatusCode::OK, &*p),
            Page::Note(p) if p.error.is_some() => html(StatusCode::BAD_REQUEST, &*p),
            Page::Note(p) => html(StatusCode::OK, &*p),
            Page::Review(p) => html(p.status, &*p),
            Page::Glossary(p) => html(StatusCode::OK, &*p),
            Page::Term(p) => html(StatusCode::OK, &*p),
            Page::GlossaryAdd(p) if p.existing.is_some() => html(StatusCode::CONFLICT, &*p),
            Page::GlossaryAdd(p) if p.error.is_some() => html(StatusCode::BAD_REQUEST, &*p),
            Page::GlossaryAdd(p) => html(StatusCode::OK, &*p),
            Page::Redirect(to) => see_other(&to),
        }
    }
}

fn html(status: StatusCode, page: &impl Template) -> Response {
    match page.render() {
        Ok(body) => (
            status,
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            Html(body),
        )
            .into_response(),
        Err(_) => failed(),
    }
}

/// A 500 that says nothing about what went wrong.
fn failed() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
    )
        .into_response()
}

impl Gui {
    /// Reads a page under the store lock, which is gone before any render or
    /// `.await`. A store error gives a bare 500.
    fn read(&self, load: impl FnOnce(&Store) -> Result<Page>) -> Response {
        let page = crate::sync::lock(&self.store).and_then(|store| load(&store));
        match page {
            Ok(page) => page.respond(),
            Err(_) => failed(),
        }
    }

    /// Like `read`, for a write: the lock is gone before any render too.
    fn write(&self, change: impl FnOnce(&mut Store) -> Result<Page>) -> Response {
        let page = crate::sync::lock(&self.store).and_then(|mut store| change(&mut store));
        match page {
            Ok(page) => page.respond(),
            Err(_) => failed(),
        }
    }

    fn missing(&self, store: &Store, message: String) -> Result<Page> {
        Ok(Page::Missing(ErrorPage {
            nav: build_nav(store, self.token.is_some(), None)?,
            message,
        }))
    }
}

/// Whether a lookup failed in the database, not because the name matched
/// nothing.
fn is_store_error(error: &anyhow::Error) -> bool {
    error.chain().any(|c| c.is::<rusqlite::Error>())
}

#[derive(Deserialize, Default)]
struct SourceQuery {
    source: Option<String>,
}

/// The query a request carries, or none when it cannot be read (a repeated
/// key, say): the page then shows as if no parameter was given, not axum's
/// plain-text rejection.
fn query_or_none<T: Default>(query: Result<Query<T>, QueryRejection>) -> T {
    query.map(|Query(q)| q).unwrap_or_default()
}

async fn index(
    State(gui): State<Gui>,
    query: Result<Query<SourceQuery>, QueryRejection>,
) -> Response {
    let selected = query_or_none(query).source.filter(|s| !s.is_empty());
    gui.read(|store| {
        let logout = gui.token.is_some();
        let Some(name) = selected else {
            let nav = build_nav(store, logout, None)?;
            return Ok(Page::Index(IndexPage { nav }));
        };
        let Some(source) = store.sources()?.into_iter().find(|s| s.name == name) else {
            return gui.missing(store, format!("no source named {name}"));
        };
        let tables = store
            .live_tables(&name)?
            .into_iter()
            .map(|t| TableRow {
                href: table_href(t.id),
                schema: t.schema,
                name: t.name,
                kind: t.kind,
            })
            .collect();
        let nav = build_nav(store, logout, Some(&name))?;
        Ok(Page::Source(SourcePage {
            nav,
            source,
            tables,
        }))
    })
}

/// `id` is the object id the GUI's own links carry; `ref` is a typed
/// `source:schema.table`. With both, the id wins. The id stays text so a
/// value that is no number is a 404, not a rejected request.
#[derive(Deserialize, Default)]
struct TableQuery {
    id: Option<String>,
    r#ref: Option<String>,
}

async fn table(
    State(gui): State<Gui>,
    query: Result<Query<TableQuery>, QueryRejection>,
) -> Response {
    let query = query_or_none(query);
    gui.read(|store| {
        let object = match (&query.id, &query.r#ref) {
            (Some(id), _) => match id.parse::<i64>().map(|id| store.object_by_id(id)) {
                Ok(Ok(object)) if object.is_table() => object,
                Ok(Err(e)) if is_store_error(&e) => return Err(e),
                _ => return gui.missing(store, format!("no table with id {id:?}")),
            },
            (None, reference) => {
                let reference = reference.as_deref().unwrap_or_default();
                match store.resolve_table(None, reference) {
                    Ok(object) => object,
                    Err(e) if is_store_error(&e) => return Err(e),
                    Err(_) => return gui.missing(store, format!("no table matches {reference:?}")),
                }
            }
        };
        let d = store.describe_table(&object)?;
        let keys = keys_of(store, &d, object.source_id)?;
        let nav = build_nav(store, gui.token.is_some(), Some(&d.source))?;
        Ok(Page::Table(Box::new(table_page(nav, object.id, d, keys))))
    })
}

/// The link to a glossary term's page: by its text, which is unique.
fn term_href(term: &str) -> String {
    format!("/ui/glossary/term?term={}", encode(term))
}

#[derive(Template)]
#[template(path = "glossary.html")]
struct GlossaryPage {
    nav: Nav,
    terms: Vec<TermRow>,
}

struct TermRow {
    term: String,
    href: String,
    definition: String,
    author: String,
    updated_at: String,
}

#[derive(Template)]
#[template(path = "glossary_term.html")]
struct TermPage {
    nav: Nav,
    term: String,
    definition: String,
    author: String,
    updated_at: String,
    linked: Vec<LinkedObject>,
}

struct LinkedObject {
    reference: String,
    href: Option<String>,
    dropped: bool,
}

async fn glossary_page(State(gui): State<Gui>) -> Response {
    gui.read(|store| {
        let terms = store
            .glossary_terms()?
            .into_iter()
            .map(|t| TermRow {
                href: term_href(&t.term),
                term: t.term,
                definition: t.definition,
                author: t.author,
                updated_at: t.updated_at,
            })
            .collect();
        Ok(Page::Glossary(Box::new(GlossaryPage {
            nav: build_nav(store, gui.token.is_some(), None)?,
            terms,
        })))
    })
}

/// The add-term form: empty, or with what was typed and why it failed.
#[derive(Template)]
#[template(path = "glossary_add.html")]
struct GlossaryAddPage {
    nav: Nav,
    term: String,
    definition: String,
    /// One object reference per line, as typed.
    links: String,
    error: Option<String>,
    /// The page of the term that already exists (a 409).
    existing: Option<String>,
}

async fn glossary_add_page(State(gui): State<Gui>) -> Response {
    gui.read(|store| {
        Ok(Page::GlossaryAdd(Box::new(GlossaryAddPage {
            nav: build_nav(store, gui.token.is_some(), None)?,
            term: String::new(),
            definition: String::new(),
            links: String::new(),
            error: None,
            existing: None,
        })))
    })
}

/// Adds a term as `glossary add` does, with its author, but never
/// overwrites: every link is resolved first, then the store adds the term
/// only when no term of that text exists, ignoring case (a 409 with a link to
/// it otherwise). A blank field or a link that does not resolve is a 400.
/// All three show the form again with the typed text and write nothing.
async fn glossary_add(State(gui): State<Gui>, body: Bytes) -> Response {
    let term = form_field(&body, "term").unwrap_or_default();
    let definition = normalize_newlines(&form_field(&body, "definition").unwrap_or_default());
    let links = normalize_newlines(&form_field(&body, "links").unwrap_or_default());
    gui.write(|store| {
        let form = |store: &Store, error: String, existing: Option<String>| {
            Ok(Page::GlossaryAdd(Box::new(GlossaryAddPage {
                nav: build_nav(store, gui.token.is_some(), None)?,
                term: term.clone(),
                definition: definition.clone(),
                links: links.clone(),
                error: Some(error),
                existing,
            })))
        };
        let mut ids = Vec::new();
        for line in links.lines().map(str::trim).filter(|l| !l.is_empty()) {
            match store.resolve(None, line) {
                Ok(o) => ids.push(o.id),
                Err(e) if is_store_error(&e) => return Err(e),
                Err(e) => return form(store, e.to_string(), None),
            }
        }
        let author = crate::cli::author_or_user(None);
        match store.glossary_add(&term, &definition, &author, &ids) {
            Ok(Some(_)) => Ok(Page::Redirect(term_href(term.trim()))),
            Ok(None) => {
                let href = match store.glossary_term(term.trim())? {
                    Some(t) => term_href(&t.term),
                    None => term_href(term.trim()),
                };
                form(
                    store,
                    format!("a term {:?} already exists", term.trim()),
                    Some(href),
                )
            }
            Err(e) if is_store_error(&e) => Err(e),
            Err(e) => form(store, e.to_string(), None),
        }
    })
}

#[derive(Deserialize, Default)]
struct TermQuery {
    term: Option<String>,
}

/// One term, opened by its text matched exactly ignoring case. Each linked
/// object links to its table view by id (a column to its table's).
async fn glossary_term_page(
    State(gui): State<Gui>,
    query: Result<Query<TermQuery>, QueryRejection>,
) -> Response {
    let text = query_or_none(query).term.unwrap_or_default();
    gui.read(|store| {
        let found = if text.trim().is_empty() {
            None
        } else {
            store.glossary_term(&text)?
        };
        let Some(t) = found else {
            return gui.missing(store, format!("no glossary term {text:?}"));
        };
        let mut linked = Vec::new();
        for o in store.glossary_linked(t.id)? {
            let href = match o.kind.as_str() {
                "table" | "view" => Some(table_href(o.id)),
                "column" => store
                    .table_id(o.source_id, &o.schema, &o.table)?
                    .map(table_href),
                _ => Some(source_href(&o.source)),
            };
            linked.push(LinkedObject {
                reference: o.reference(),
                href,
                dropped: o.dropped,
            });
        }
        Ok(Page::Term(Box::new(TermPage {
            nav: build_nav(store, gui.token.is_some(), None)?,
            term: t.term,
            definition: t.definition,
            author: t.author,
            updated_at: t.updated_at,
            linked,
        })))
    })
}

#[derive(Deserialize, Default)]
struct SearchParams {
    q: Option<String>,
    source: Option<String>,
}

/// The link of a hit: a table or view opens by its id, a column opens its
/// table (found by exact schema and name), a source opens its page (by the
/// name of its object), a glossary term opens its page by its text (the
/// hit's title), since a term hit has no object id.
fn hit_href(store: &Store, kind: &str, id: Option<i64>, title: &str) -> Result<Option<String>> {
    if kind == "term" {
        return Ok(Some(term_href(title)));
    }
    let Some(id) = id else {
        return Ok(None);
    };
    match kind {
        "table" | "view" => Ok(Some(table_href(id))),
        "database" => match store.object_by_id(id) {
            Ok(o) => Ok(Some(source_href(&o.source))),
            Err(e) if is_store_error(&e) => Err(e),
            Err(_) => Ok(None),
        },
        "column" => match store.object_by_id(id) {
            Ok(o) => Ok(store
                .table_id(o.source_id, &o.schema, &o.table)?
                .map(table_href)),
            Err(e) if is_store_error(&e) => Err(e),
            Err(_) => Ok(None),
        },
        _ => Ok(None),
    }
}

async fn search(
    State(gui): State<Gui>,
    query: Result<Query<SearchParams>, QueryRejection>,
) -> Response {
    let params = query_or_none(query);
    let text = params.q.unwrap_or_default();
    // Trimmed once: the filter, the left column, the caption and the search
    // field all see the same name.
    let source = params
        .source
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    gui.read(|store| {
        // Markers no catalog text can hold: a nonce nobody can predict.
        let nonce = &new_session_id()[..16];
        let open = format!("\u{1}{nonce}\u{2}");
        let close = format!("\u{3}{nonce}\u{4}");
        let mut nav = build_nav(store, gui.token.is_some(), source.as_deref())?;
        nav.query = text.clone();
        let found = store.search_marked(&text, source.as_deref(), SEARCH_LIMIT, &open, &close);
        let (hits, error) = match found {
            Ok(found) => {
                let mut hits = Vec::with_capacity(found.len());
                for h in found {
                    hits.push(HitView {
                        href: hit_href(store, &h.kind, h.id, &h.title)?,
                        parts: snippet_parts(&h.snippet, &open, &close),
                        kind: h.kind,
                        reference: h.reference,
                    });
                }
                // The filter applied: the search field keeps it.
                nav.source_filter = source.clone();
                (hits, None)
            }
            Err(e) if is_store_error(&e) => return Err(e),
            Err(e) => {
                // A known source stays in the field on an error page; an
                // unknown one is dropped.
                if let Some(name) = source.as_deref()
                    && store.source(name)?.is_some()
                {
                    nav.source_filter = source.clone();
                }
                (Vec::new(), Some(e.to_string()))
            }
        };
        Ok(Page::Search(Box::new(SearchPage {
            nav,
            source,
            hits,
            error,
        })))
    })
}

#[derive(Template)]
#[template(path = "describe.html")]
struct DescribePage {
    nav: Nav,
    id: i64,
    reference: String,
    /// The approved description, or what was typed when the save failed.
    text: String,
    /// The table view to go back to.
    back: String,
    error: Option<String>,
    /// The id of the approved description the form shows, empty for none.
    version: String,
    /// On a conflict, the approved description saved meanwhile.
    newer: Option<String>,
    /// The form was posted over a description that changed: a 409.
    conflict: bool,
}

/// The object an edit form is for, a table, a view or a column, and the id of
/// the table to go back to. `None` for an id that is no number, no object, or
/// an object of another kind (a source).
fn describable(store: &Store, id: Option<&str>) -> Result<Option<(ObjectRow, i64)>> {
    let Some(Ok(id)) = id.map(str::parse::<i64>) else {
        return Ok(None);
    };
    describable_id(store, id)
}

/// `describable` for an id already read as a number.
fn describable_id(store: &Store, id: i64) -> Result<Option<(ObjectRow, i64)>> {
    let object = match store.object_by_id(id) {
        Ok(object) => object,
        Err(e) if is_store_error(&e) => return Err(e),
        Err(_) => return Ok(None),
    };
    let table = if object.is_table() {
        Some(object.id)
    } else if object.kind == "column" {
        store.table_id(object.source_id, &object.schema, &object.table)?
    } else {
        None
    };
    Ok(table.map(|table| (object, table)))
}

fn describe_form(
    gui: &Gui,
    store: &Store,
    (object, table): (ObjectRow, i64),
    text: String,
    error: Option<String>,
) -> Result<Page> {
    let version = version_string(store.current_description(object.id)?.as_ref());
    describe_form_at(gui, store, (object, table), text, error, version)
}

/// The edit form with the version it carries given, not read.
fn describe_form_at(
    gui: &Gui,
    store: &Store,
    (object, table): (ObjectRow, i64),
    text: String,
    error: Option<String>,
    version: String,
) -> Result<Page> {
    Ok(Page::Describe(Box::new(DescribePage {
        nav: build_nav(store, gui.token.is_some(), Some(&object.source))?,
        id: object.id,
        reference: object.reference(),
        text,
        back: table_href(table),
        error,
        version,
        newer: None,
        conflict: false,
    })))
}

/// The version an edit form carries: the id of the approved description.
fn version_string(current: Option<&Description>) -> String {
    current.map(|d| d.id.to_string()).unwrap_or_default()
}

/// Line breaks as `annotate` gets them from a terminal: a browser sends a
/// textarea's newlines as CRLF, and an old one may send a lone CR.
fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// The value of a form field that appears exactly once; a missing or
/// repeated field is none.
fn form_field(body: &[u8], name: &str) -> Option<String> {
    let mut found = url::form_urlencoded::parse(body).filter(|(n, _)| n == name);
    let (_, value) = found.next()?;
    found.next().is_none().then(|| value.into_owned())
}

#[derive(Deserialize, Default)]
struct IdQuery {
    id: Option<String>,
}

async fn describe_page(
    State(gui): State<Gui>,
    query: Result<Query<IdQuery>, QueryRejection>,
) -> Response {
    let id = query_or_none(query).id;
    gui.read(|store| {
        let Some(target) = describable(store, id.as_deref())? else {
            return gui.missing(store, no_such_object(id.as_deref()));
        };
        let text = store
            .current_description(target.0.id)?
            .map(|d| d.text)
            .unwrap_or_default();
        describe_form(&gui, store, target, text, None)
    })
}

fn no_such_object(id: Option<&str>) -> String {
    format!("no table or column with id {:?}", id.unwrap_or_default())
}

/// Saves a description as `annotate` does, by `$USER` of this process, if the
/// description is still the one the form showed (409 with the form and the
/// newer text if not). The same text as the current one writes nothing. A
/// blank text shows the form again with the store's error and the typed text.
async fn describe(State(gui): State<Gui>, body: Bytes) -> Response {
    let id = form_field(&body, "id");
    let expected = expected_version(form_field(&body, "version").as_deref());
    let text = normalize_newlines(&form_field(&body, "text").unwrap_or_default());
    gui.write(|store| {
        describe_in(
            &gui,
            store,
            id.as_deref(),
            expected,
            text,
            Store::set_description_if_current,
        )
    })
}

/// What `describe` does under the store lock; `save` is the save step, so a
/// test can give it a save that found another description.
fn describe_in(
    gui: &Gui,
    store: &mut Store,
    id: Option<&str>,
    expected: Option<i64>,
    text: String,
    save: impl FnOnce(&mut Store, i64, Option<i64>, &str, &str) -> Result<DescriptionSave>,
) -> Result<Page> {
    let Some(target) = describable(store, id)? else {
        return gui.missing(store, no_such_object(id));
    };
    let author = crate::cli::author_or_user(None);
    match save(store, target.0.id, expected, &text, &author) {
        Ok(DescriptionSave::Saved(_) | DescriptionSave::Unchanged) => {
            Ok(Page::Redirect(table_href(target.1)))
        }
        Ok(DescriptionSave::Stale(found)) => conflict_page(gui, store, target, text, found),
        Err(e) if is_store_error(&e) => Err(e),
        Err(e) => describe_form(gui, store, target, text, Some(e.to_string())),
    }
}

/// The 409 page of a save over a description that changed. The text shown and
/// the version carried both come from `found`, the approved description the
/// save's transaction found: this reads no description again.
fn conflict_page(
    gui: &Gui,
    store: &Store,
    target: (ObjectRow, i64),
    text: String,
    found: Option<Description>,
) -> Result<Page> {
    let version = version_string(found.as_ref());
    let newer = found.map(|d| d.text);
    let page = describe_form_at(
        gui,
        store,
        target,
        text,
        Some("the description changed since the form was opened; save again to replace it".into()),
        version,
    )?;
    Ok(match page {
        Page::Describe(mut p) => {
            p.newer = newer;
            p.conflict = true;
            Page::Describe(p)
        }
        other => other,
    })
}

#[derive(Template)]
#[template(path = "note.html")]
struct NotePage {
    nav: Nav,
    id: i64,
    reference: String,
    /// Empty, or what was typed when the add failed.
    text: String,
    /// The table view to go back to.
    back: String,
    error: Option<String>,
}

fn note_form(
    gui: &Gui,
    store: &Store,
    (object, table): (ObjectRow, i64),
    text: String,
    error: Option<String>,
) -> Result<Page> {
    Ok(Page::Note(Box::new(NotePage {
        nav: build_nav(store, gui.token.is_some(), Some(&object.source))?,
        id: object.id,
        reference: object.reference(),
        text,
        back: table_href(table),
        error,
    })))
}

async fn note_page(
    State(gui): State<Gui>,
    query: Result<Query<IdQuery>, QueryRejection>,
) -> Response {
    let id = query_or_none(query).id;
    gui.read(|store| match describable(store, id.as_deref())? {
        Some(target) => note_form(&gui, store, target, String::new(), None),
        None => gui.missing(store, no_such_object(id.as_deref())),
    })
}

/// Adds a note as `note` does, by `$USER` of this process. A note only
/// appends, so there is no version to check. A blank text shows the form
/// again with the store's error and the typed text.
async fn note(State(gui): State<Gui>, body: Bytes) -> Response {
    let id = form_field(&body, "id");
    let text = normalize_newlines(&form_field(&body, "text").unwrap_or_default());
    gui.write(|store| {
        let Some(target) = describable(store, id.as_deref())? else {
            return gui.missing(store, no_such_object(id.as_deref()));
        };
        let author = crate::cli::author_or_user(None);
        match store.add_note(target.0.id, &text, &author) {
            Ok(_) => Ok(Page::Redirect(table_href(target.1))),
            Err(e) if is_store_error(&e) => Err(e),
            Err(e) => note_form(&gui, store, target, text, Some(e.to_string())),
        }
    })
}

#[derive(Template)]
#[template(path = "review.html")]
struct ReviewPage {
    nav: Nav,
    rows: Vec<ProposalRow>,
    links: Vec<LinkRow>,
    relations: Vec<RelationRow>,
    /// Why the last review failed, shown above the queue.
    error: Option<String>,
    /// 200, or the status of the failed review.
    status: StatusCode,
}

struct ProposalRow {
    id: i64,
    reference: String,
    /// The table view of the object (of its table, for a column), if any.
    href: Option<String>,
    author: String,
    created_at: String,
    text: String,
    evidence: Vec<String>,
}

/// A code link waiting for review: an inferred one, or a confirmed one with a
/// newer text waiting.
struct LinkRow {
    /// `L<n>`, the id the buttons post.
    id: String,
    reference: String,
    href: Option<String>,
    repo: String,
    path: String,
    status: String,
    author: String,
    updated_at: String,
    text: String,
    /// The SHA-256 (lowercase hex) of the text the buttons stand for: the
    /// waiting proposal's, else the link's.
    hash: String,
    evidence: Vec<String>,
    proposal: Option<LinkProposal>,
}

struct LinkProposal {
    author: String,
    text: String,
    evidence: Vec<String>,
}

/// The pending links, oldest first, each with its object's table view.
fn link_rows(store: &Store) -> Result<Vec<LinkRow>> {
    let lines = |list: &[crate::store::EvidenceView]| -> Vec<String> {
        list.iter().map(crate::cli::evidence_line).collect()
    };
    let mut rows = Vec::new();
    for l in store.pending_links()? {
        let object = match l.id.strip_prefix('L').and_then(|n| n.parse::<i64>().ok()) {
            Some(n) => store.link_object_id(n)?,
            None => None,
        };
        let href = match object {
            Some(object) => describable_id(store, object)?.map(|(_, table)| table_href(table)),
            None => None,
        };
        let hash = crate::store::text_hash(l.pending_proposal.as_deref().unwrap_or(&l.explanation));
        rows.push(LinkRow {
            href,
            hash,
            repo: l.repo,
            path: l.path,
            status: l.status,
            author: l.author,
            updated_at: l.updated_at,
            text: l.explanation,
            evidence: lines(&l.evidence),
            proposal: l.pending_proposal.map(|text| LinkProposal {
                author: l.proposal_author.unwrap_or_default(),
                text,
                evidence: lines(&l.proposal_evidence),
            }),
            id: l.id,
            reference: l.reference,
        });
    }
    Ok(rows)
}

/// An inferred relation waiting for review.
struct RelationRow {
    /// `R<n>`, the id the buttons post.
    id: String,
    /// The hash of the row, which the buttons post with the id.
    hash: String,
    source: String,
    from: String,
    /// The table view of each end, if its table is in the catalog.
    from_href: Option<String>,
    to: String,
    to_href: Option<String>,
    author: String,
    evidence_path: String,
    evidence_node: String,
}

/// The pending relations, oldest first, each end with its table view.
fn relation_rows(store: &Store) -> Result<Vec<RelationRow>> {
    let mut rows = Vec::new();
    for r in store.pending_relations()? {
        let tables = match r.id.strip_prefix('R').and_then(|n| n.parse::<i64>().ok()) {
            Some(n) => store.relation_tables(n)?,
            None => None,
        };
        let (from, to) = tables.unwrap_or((None, None));
        rows.push(RelationRow {
            hash: crate::store::relation_hash(&r),
            id: r.id,
            source: r.source,
            from: r.from,
            from_href: from.map(table_href),
            to: r.to,
            to_href: to.map(table_href),
            author: r.author,
            evidence_path: r.evidence_path,
            evidence_node: r.evidence_node,
        });
    }
    Ok(rows)
}

/// The queue of pending description proposals, code links and inferred
/// relations, oldest first.
/// `failure` is the status and message of a review that did not happen.
fn review_queue(gui: &Gui, store: &Store, failure: Option<(StatusCode, String)>) -> Result<Page> {
    let mut rows = Vec::new();
    for p in store.pending_proposals()? {
        let href = match store.description_object_id(p.id)? {
            Some(object) => describable_id(store, object)?.map(|(_, table)| table_href(table)),
            None => None,
        };
        rows.push(ProposalRow {
            id: p.id,
            reference: p.reference,
            href,
            author: p.author,
            created_at: p.created_at,
            text: p.text,
            evidence: store
                .description_evidence(p.id)?
                .iter()
                .map(crate::cli::evidence_line)
                .collect(),
        });
    }
    let (status, error) = match failure {
        Some((status, message)) => (status, Some(message)),
        None => (StatusCode::OK, None),
    };
    Ok(Page::Review(Box::new(ReviewPage {
        nav: build_nav(store, gui.token.is_some(), None)?,
        rows,
        links: link_rows(store)?,
        relations: relation_rows(store)?,
        error,
        status,
    })))
}

async fn review_page(State(gui): State<Gui>) -> Response {
    gui.read(|store| review_queue(&gui, store, None))
}

/// Approves or rejects a proposal as `review approve` and `review reject`
/// do. A review that does not happen shows the queue again with the store's
/// error: 400 for another action, 404 for a proposal that is not there, 409
/// for one already reviewed.
async fn review(State(gui): State<Gui>, body: Bytes) -> Response {
    let id = form_field(&body, "id");
    let action = form_field(&body, "action");
    let hash = form_field(&body, "hash");
    gui.write(|store| {
        let approve = match action.as_deref() {
            Some("approve") => true,
            Some("reject") => false,
            _ => {
                let message = "action must be approve or reject".to_string();
                return review_queue(&gui, store, Some((StatusCode::BAD_REQUEST, message)));
            }
        };
        let parsed = id.as_deref().map(crate::cli::review_id);
        let parsed = match parsed {
            Some(Ok(parsed)) => parsed,
            Some(Err(e)) => {
                return review_queue(&gui, store, Some((StatusCode::NOT_FOUND, e.to_string())));
            }
            None => {
                let message = "no proposal with id \"\"".to_string();
                return review_queue(&gui, store, Some((StatusCode::NOT_FOUND, message)));
            }
        };
        let proposal = match parsed {
            crate::cli::ReviewId::Description(proposal) => proposal,
            crate::cli::ReviewId::Link(link) => {
                return match store.review_link_if_current(link, approve, hash.as_deref()) {
                    Ok(true) => Ok(Page::Redirect("/ui/review".into())),
                    Ok(false) => {
                        let message =
                            format!("L{link} changed since the page was loaded; review it again");
                        review_queue(&gui, store, Some((StatusCode::CONFLICT, message)))
                    }
                    Err(e) if is_store_error(&e) => Err(e),
                    Err(e) => {
                        let status = if store.link_object_id(link)?.is_some() {
                            StatusCode::CONFLICT
                        } else {
                            StatusCode::NOT_FOUND
                        };
                        review_queue(&gui, store, Some((status, e.to_string())))
                    }
                };
            }
            crate::cli::ReviewId::Relation(relation) => {
                return match store.review_relation_if_current(relation, approve, hash.as_deref()) {
                    Ok(true) => Ok(Page::Redirect("/ui/review".into())),
                    Ok(false) => {
                        let message = format!(
                            "R{relation} changed since the page was loaded; review it again"
                        );
                        review_queue(&gui, store, Some((StatusCode::CONFLICT, message)))
                    }
                    Err(e) if is_store_error(&e) => Err(e),
                    Err(e) => {
                        let status = if store.relation_tables(relation)?.is_some() {
                            StatusCode::CONFLICT
                        } else {
                            StatusCode::NOT_FOUND
                        };
                        review_queue(&gui, store, Some((status, e.to_string())))
                    }
                };
            }
        };
        match store.review(proposal, approve) {
            Ok(()) => Ok(Page::Redirect("/ui/review".into())),
            Err(e) if is_store_error(&e) => Err(e),
            Err(e) => {
                let status = if store.description_object_id(proposal)?.is_some() {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::NOT_FOUND
                };
                review_queue(&gui, store, Some((status, e.to_string())))
            }
        }
    })
}

/// The approved description id a posted version names: none for an empty
/// one, and -1 (no description has it, so it is always stale) for a missing
/// or malformed one.
fn expected_version(version: Option<&str>) -> Option<i64> {
    match version {
        Some("") => None,
        Some(v) => v
            .parse::<i64>()
            .ok()
            .filter(|n| n.to_string() == v)
            .or(Some(-1)),
        None => Some(-1),
    }
}

async fn style() -> Response {
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/css; charset=utf-8"),
        )],
        STYLE,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::{
        Authority, SnippetPart, allowed, authority_of, is_store_error, origin_authority,
        snippet_parts,
    };

    #[test]
    fn a_snippet_splits_on_its_own_markers_only() {
        let part = |text: &str, mark| SnippetPart {
            text: text.into(),
            mark,
        };
        assert_eq!(
            snippet_parts("a [x] <<b>> c", "<<", ">>"),
            [part("a [x] ", false), part("b", true), part(" c", false)]
        );
        assert_eq!(
            snippet_parts("<<a>><<b>>", "<<", ">>"),
            [part("a", true), part("b", true)]
        );
        assert_eq!(snippet_parts("[a]", "<<", ">>"), [part("[a]", false)]);
        // An open marker with no close stays text.
        assert_eq!(snippet_parts("x <<y", "<<", ">>"), [part("x <<y", false)]);
        assert!(snippet_parts("", "<<", ">>").is_empty());
    }

    #[test]
    fn a_database_error_in_the_chain_is_a_store_error() {
        use anyhow::Context;
        let db = rusqlite::Error::QueryReturnedNoRows;
        assert!(is_store_error(&anyhow::Error::new(db)));
        let wrapped = Err::<(), _>(rusqlite::Error::InvalidQuery)
            .context("reading the table")
            .context("loading the page")
            .unwrap_err();
        assert!(is_store_error(&wrapped));
        assert!(!is_store_error(&anyhow::anyhow!("no table matches")));
        assert!(!is_store_error(
            &anyhow::anyhow!("not found").context("loading the page")
        ));
    }

    #[test]
    fn an_origin_is_a_scheme_and_an_authority() {
        assert_eq!(
            origin_authority("http://Catalog.Example:8443"),
            Some(Authority::new("catalog.example", Some(8443)))
        );
        assert_eq!(
            origin_authority("https://localhost"),
            Some(Authority::new("localhost", None))
        );
        assert_eq!(
            origin_authority("http://[::1]:80"),
            Some(Authority::new("::1", Some(80)))
        );
    }

    #[test]
    fn anything_else_is_no_origin() {
        for value in [
            "",
            "null",
            "localhost",
            "//localhost",
            "ftp://localhost",
            "http://",
            "https://",
            "http://local host",
            "http://localhost/",
            "http://localhost/x",
            "http://user@localhost",
            "http://localhost?x",
            "http://localhost:notaport",
            "http://localhost:",
            "http://[::1]:",
            " http://localhost",
        ] {
            assert_eq!(origin_authority(value), None, "{value:?}");
        }
    }

    #[test]
    fn allowed_entries_are_trimmed_and_keep_their_port() {
        let entries = [" catalog.example:8443 ".to_string(), " ::1 ".to_string()];
        assert_eq!(
            allowed(&entries),
            [
                Authority::new("catalog.example", Some(8443)),
                Authority::new("::1", None)
            ]
        );
    }

    #[test]
    fn the_409_page_shows_the_found_description_and_reads_no_other() {
        use super::{Gui, Page, conflict_page, describable};
        use crate::model::{Snapshot, Table, TableKind};
        use crate::store::{Description, Store};
        use askama::Template;
        use std::collections::HashSet;
        use std::sync::{Arc, Mutex};

        let mut store = Store::open_in_memory().unwrap();
        let source = store.add_source("shop", "sqlite", b"sealed").unwrap();
        let snapshot = Snapshot {
            tables: vec![Table {
                schema: "main".into(),
                name: "orders".into(),
                kind: TableKind::Table,
                columns: vec![],
                primary_key: vec![],
                row_estimate: None,
                properties: Default::default(),
            }],
            foreign_keys: vec![],
        };
        store.apply_snapshot(source, 0, &snapshot).unwrap();
        let table = store.table_id(source, "main", "orders").unwrap().unwrap();
        // X: the approved description in the store.
        let x = store
            .set_description(table, "text of the stored one", "ana")
            .unwrap();
        // Y: what the save's transaction found, which is not X.
        let y = x + 1000;
        let found = Description {
            id: y,
            text: "text of the found one".into(),
            author: "bo".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
        };
        let target = describable(&store, Some(&table.to_string()))
            .unwrap()
            .unwrap();
        let gui = Gui {
            store: Arc::new(Mutex::new(Store::open_in_memory().unwrap())),
            hosts: Arc::new(vec![]),
            token: None,
            sessions: Arc::new(Mutex::new(HashSet::new())),
        };
        let page = conflict_page(&gui, &store, target, "typed".into(), Some(found)).unwrap();
        let Page::Describe(page) = page else {
            panic!("not the edit form");
        };
        assert!(page.conflict);
        let html = page.render().unwrap();
        assert!(html.contains("text of the found one"), "{html}");
        assert!(
            html.contains(&format!("name=\"version\" value=\"{y}\"")),
            "{html}"
        );
        assert!(!html.contains("text of the stored one"), "{html}");
        assert!(
            !html.contains(&format!("name=\"version\" value=\"{x}\"")),
            "{html}"
        );
    }

    /// The page `describe_in` builds when the save finds `found` (None: no
    /// approved description) on a table whose approved description is X:
    /// the page's status, its html, X's text and X's id.
    fn stale_page(found: Option<&str>) -> (axum::http::StatusCode, String, String, i64) {
        use super::{Gui, Page, describe_in};
        use crate::model::{Snapshot, Table, TableKind};
        use crate::store::{Description, DescriptionSave, Store};
        use askama::Template;
        use std::collections::HashSet;
        use std::sync::{Arc, Mutex};

        let mut store = Store::open_in_memory().unwrap();
        let source = store.add_source("shop", "sqlite", b"sealed").unwrap();
        let snapshot = Snapshot {
            tables: vec![Table {
                schema: "main".into(),
                name: "orders".into(),
                kind: TableKind::Table,
                columns: vec![],
                primary_key: vec![],
                row_estimate: None,
                properties: Default::default(),
            }],
            foreign_keys: vec![],
        };
        store.apply_snapshot(source, 0, &snapshot).unwrap();
        let table = store.table_id(source, "main", "orders").unwrap().unwrap();
        let x_text = "text of the stored one";
        let x = store.set_description(table, x_text, "ana").unwrap();
        let found = found.map(|text| Description {
            id: x + 1000,
            text: text.into(),
            author: "bo".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
        });
        let gui = Gui {
            store: Arc::new(Mutex::new(Store::open_in_memory().unwrap())),
            hosts: Arc::new(vec![]),
            token: None,
            sessions: Arc::new(Mutex::new(HashSet::new())),
        };
        let page = describe_in(
            &gui,
            &mut store,
            Some(&table.to_string()),
            Some(x),
            "typed".into(),
            |_, _, _, _, _| Ok(DescriptionSave::Stale(found)),
        )
        .unwrap();
        let Page::Describe(form) = &page else {
            panic!("not the edit form");
        };
        let html = form.render().unwrap();
        (page.respond().status(), html, x_text.into(), x)
    }

    #[test]
    fn a_save_that_finds_another_description_gives_the_409_of_the_found_one() {
        let (status, html, x_text, x) = stale_page(Some("text of the found one"));
        let y = x + 1000;
        assert_eq!(status, axum::http::StatusCode::CONFLICT);
        assert!(html.contains("the description changed since"), "{html}");
        assert!(html.contains("text of the found one"), "{html}");
        assert!(
            html.contains(&format!("name=\"version\" value=\"{y}\"")),
            "{html}"
        );
        assert!(!html.contains(&x_text), "{html}");
        assert!(
            !html.contains(&format!("name=\"version\" value=\"{x}\"")),
            "{html}"
        );
    }

    #[test]
    fn a_save_that_finds_no_description_gives_the_409_with_an_empty_version() {
        let (status, html, x_text, x) = stale_page(None);
        assert_eq!(status, axum::http::StatusCode::CONFLICT);
        assert!(html.contains("the description changed since"), "{html}");
        assert!(html.contains("name=\"version\" value=\"\""), "{html}");
        assert!(!html.contains("the description now saved"), "{html}");
        assert!(!html.contains(&x_text), "{html}");
        assert!(
            !html.contains(&format!("name=\"version\" value=\"{x}\"")),
            "{html}"
        );
    }

    use axum::http::{HeaderMap, HeaderValue, Uri, header};

    fn host(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_str(value).unwrap());
        h
    }

    #[test]
    fn the_host_header_is_normalised() {
        let uri = Uri::from_static("/ui");
        let got = authority_of(&uri, &host("LocalHost:80")).unwrap();
        assert_eq!(got, Authority::new("localhost", Some(80)));
        let got = authority_of(&uri, &host("[::1]:8080")).unwrap();
        assert_eq!(got, Authority::new("::1", Some(8080)));
    }

    #[test]
    fn without_a_host_the_uri_authority_is_used() {
        let uri = Uri::from_static("http://Catalog.Example:8443/ui");
        let got = authority_of(&uri, &HeaderMap::new()).unwrap();
        assert_eq!(got, Authority::new("catalog.example", Some(8443)));
    }

    #[test]
    fn with_neither_there_is_no_authority() {
        let uri = Uri::from_static("/ui");
        assert!(authority_of(&uri, &HeaderMap::new()).is_none());
    }

    #[test]
    fn a_malformed_host_is_no_authority() {
        let uri = Uri::from_static("http://localhost/ui");
        assert!(authority_of(&uri, &host("bad host")).is_none());
    }
}
