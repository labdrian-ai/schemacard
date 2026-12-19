//! The `schemacard` command line.

use std::io::BufRead;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Parser, Subcommand};

use crate::crypto::Cipher;
use crate::store::Store;
use crate::sync::lock;
use crate::{config, drivers, joinpath, mcp};

/// Writes one line to stdout and returns its error to the caller, unlike
/// `println!`, which panics when the reader closed the pipe (`| head`).
macro_rules! outln {
    ($($arg:tt)*) => {
        write_stdout_line(format_args!($($arg)*))?
    };
}

mod repo;

/// The reader of stdout went away, as `| head` does. Only stdout writes
/// raise it, so a broken pipe anywhere else (such as an MCP transport)
/// stays an ordinary error.
#[derive(Debug)]
struct StdoutClosed;

impl std::fmt::Display for StdoutClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stdout was closed")
    }
}

impl std::error::Error for StdoutClosed {}

fn write_stdout_line(line: std::fmt::Arguments<'_>) -> Result<()> {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    match writeln!(out, "{line}") {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Err(StdoutClosed.into()),
        other => Ok(other?),
    }
}

#[derive(Parser)]
#[command(
    name = "schemacard",
    version,
    about = "A self-hosted knowledge service for your databases, served to AI agents over MCP"
)]
struct Cli {
    /// Catalog store [default: ~/.local/share/schemacard/schemacard.db]
    #[arg(long, global = true, env = "SCHEMACARD_DB")]
    db: Option<PathBuf>,
    /// Key that encrypts connection strings [default: ~/.config/schemacard/key]
    #[arg(long, global = true, env = "SCHEMACARD_KEY_FILE")]
    key_file: Option<PathBuf>,
    /// Where repository clones are kept [default: repos/ beside the store]
    #[arg(long, global = true, env = "SCHEMACARD_REPOS_DIR")]
    repos_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create the store and the key file
    Init,
    /// Register, list or remove source databases
    #[command(subcommand)]
    Source(SourceCommand),
    /// Register, test and check code repositories (GitHub, Bitbucket, Git over HTTPS)
    #[command(subcommand)]
    Repo(repo::RepoCommand),
    /// Introspect one source, or every source, and update the catalog
    Sync {
        /// Source to sync; all when omitted
        name: Option<String>,
    },
    /// Full-text search over the catalog
    Search {
        /// Words to look for
        #[arg(required = true)]
        query: Vec<String>,
        #[arg(long)]
        source: Option<String>,
        /// Maximum hits, 1-100
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u16).range(1..=100))]
        limit: u16,
    },
    /// Show a table or view with its columns, keys and meaning
    Describe {
        /// table, schema.table or source:schema.table
        table: String,
        #[arg(long)]
        source: Option<String>,
        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Shortest join paths between two tables
    Join {
        from: String,
        to: String,
        #[arg(long)]
        source: Option<String>,
        /// Maximum number of equally short paths, 1-10
        #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u8).range(1..=10))]
        max_paths: u8,
    },
    /// Set the description of a database, table or column (approved at once)
    Annotate {
        #[command(flatten)]
        target: Target,
        /// The description
        text: String,
        #[arg(long)]
        author: Option<String>,
    },
    /// Attach a note to a database, table or column
    Note {
        #[command(flatten)]
        target: Target,
        /// The note
        text: String,
        #[arg(long)]
        author: Option<String>,
    },
    /// Manage the business glossary
    #[command(subcommand)]
    Glossary(GlossaryCommand),
    /// Review descriptions proposed by agents
    #[command(subcommand)]
    Review(ReviewCommand),
    /// Import descriptions from a dbt project
    #[command(subcommand)]
    Dbt(DbtCommand),
    /// Serve the MCP tools to agents
    Serve(ServeArgs),
}

#[derive(Args)]
struct Target {
    /// table, schema.table, table.column or source:...; '' with --source for the database
    target: String,
    #[arg(long)]
    source: Option<String>,
    /// Column of the target table
    #[arg(long)]
    column: Option<String>,
}

#[derive(Subcommand)]
enum SourceCommand {
    /// Register a source; its connection string is encrypted before it is stored
    Add {
        name: String,
        #[arg(long, value_parser = drivers::NAMES.to_vec())]
        driver: String,
        /// Connection string (a file path for sqlite). Pass '-' to read it from stdin,
        /// which keeps it out of shell history and the process list.
        #[arg(long)]
        dsn: String,
    },
    /// List sources (connection strings are never shown)
    List,
    /// Remove a source and everything the catalog holds about it
    Remove { name: String },
}

#[derive(Subcommand)]
enum GlossaryCommand {
    /// Add a term, or update its definition
    Add {
        term: String,
        definition: String,
        /// Object to link, such as shop:main.orders or orders.total_cents (repeatable)
        #[arg(long = "link")]
        links: Vec<String>,
        #[arg(long)]
        author: Option<String>,
    },
    /// Look a term up
    Show { term: String },
}

#[derive(Subcommand)]
enum ReviewCommand {
    /// List proposals, code links and inferred relations waiting for review
    List,
    /// Approve a proposal (it becomes the description), or confirm a link (L<id>) or a relation (R<id>)
    Approve { id: String },
    /// Reject a proposal, or discard a link (L<id>) or a relation (R<id>)
    Reject { id: String },
}

#[derive(Subcommand)]
enum DbtCommand {
    /// Propose a dbt project's model and column descriptions for a source's tables
    Import {
        /// The source whose tables the models describe
        #[arg(long)]
        source: String,
        /// The dbt project folder (target/manifest.json is read when present)
        #[arg(long, required_unless_present = "repo", conflicts_with = "repo")]
        path: Option<PathBuf>,
        /// A registered repository holding the dbt project, cloned fresh
        #[arg(long)]
        repo: Option<String>,
        /// The project's folder inside the repository [default: its root]
        #[arg(long, requires = "repo")]
        folder: Option<String>,
        /// Schema of the models, for YAML input, which names none
        #[arg(long)]
        schema: Option<String>,
        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
    },
}

/// A review id: `12` or `#12` for a description proposal, `L3` for a link.
pub(crate) enum ReviewId {
    Description(i64),
    Link(i64),
    Relation(i64),
}

pub(crate) fn review_id(text: &str) -> Result<ReviewId> {
    let text = text.trim();
    let (kind, number): (fn(i64) -> ReviewId, &str) =
        if let Some(rest) = text.strip_prefix(['L', 'l']) {
            (ReviewId::Link, rest)
        } else if let Some(rest) = text.strip_prefix(['R', 'r']) {
            (ReviewId::Relation, rest)
        } else {
            (
                ReviewId::Description,
                text.strip_prefix('#').unwrap_or(text),
            )
        };
    let id: i64 = number.parse().map_err(|_| {
        anyhow!(
            "{text:?} is not a review id: use 12 for a proposal, L3 for a link or R4 for a relation"
        )
    })?;
    Ok(kind(id))
}

#[derive(Args)]
#[group(required = true, multiple = false)]
struct Transport {
    /// Serve over stdin and stdout
    #[arg(long)]
    stdio: bool,
    /// Serve streamable HTTP at ADDR, an IP address and port (such as :8080 or 0.0.0.0:8080); the endpoint is /mcp
    #[arg(long, value_name = "ADDR")]
    http: Option<String>,
}

#[derive(Args)]
struct ServeArgs {
    #[command(flatten)]
    transport: Transport,
    /// Host header value to accept over HTTP (repeatable) [default: localhost, 127.0.0.1, ::1]
    #[arg(long = "allowed-host", conflicts_with = "stdio")]
    allowed_hosts: Vec<String>,
    /// File holding the token that HTTP clients must send as
    /// 'Authorization: Bearer <token>'. SCHEMACARD_HTTP_TOKEN works too. There
    /// is no flag taking the token itself, so it stays out of the process list.
    #[arg(long, value_name = "PATH", conflicts_with = "stdio")]
    token_file: Option<PathBuf>,
    /// Allow serving a non-loopback address with no token. Without it such a
    /// bind is refused, so a missing secret never opens the catalog.
    #[arg(long, conflicts_with = "stdio")]
    insecure_no_auth: bool,
}

/// Name of the variable that may hold the HTTP token.
const TOKEN_ENV: &str = "SCHEMACARD_HTTP_TOKEN";

/// Entry point of the binary.
pub fn main() -> ExitCode {
    let cli = Cli::parse();
    let default_level = match &cli.command {
        Command::Serve(_) => "info",
        _ => "warn",
    };
    let filter = match std::env::var("SCHEMACARD_LOG") {
        Ok(spec) => tracing_subscriber::EnvFilter::try_new(&spec).unwrap_or_else(|e| {
            eprintln!("warning: ignoring SCHEMACARD_LOG ({e}); using {default_level}");
            tracing_subscriber::EnvFilter::new(default_level)
        }),
        Err(_) => tracing_subscriber::EnvFilter::new(default_level),
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_env_filter(filter)
        .init();
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        // The reader of our output went away, as `| head` does: what it
        // wanted was printed, so stop quietly.
        Err(e) if is_broken_pipe(&e) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn is_broken_pipe(e: &anyhow::Error) -> bool {
    e.is::<StdoutClosed>()
}

/// Runs `work` until it ends or the process is asked to stop (Ctrl-C,
/// SIGTERM, SIGHUP). On a stop the work is dropped, which kills the git
/// commands it started: they run in process groups of their own, so the
/// terminal's signal does not reach them.
async fn until_interrupted<T>(work: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{Signal, SignalKind, signal};
        // Registered before the work starts, and only for signals not
        // inherited as ignored (nohup, a background job), so those keep
        // being ignored.
        let listen = |kind: SignalKind, number: libc::c_int| -> Result<Option<Signal>> {
            if inherited_as_ignored(number) {
                Ok(None)
            } else {
                Ok(Some(signal(kind)?))
            }
        };
        async fn received(signal: &mut Option<Signal>) {
            match signal {
                Some(signal) => {
                    signal.recv().await;
                }
                None => std::future::pending().await,
            }
        }
        let mut interrupt = listen(SignalKind::interrupt(), libc::SIGINT)?;
        let mut term = listen(SignalKind::terminate(), libc::SIGTERM)?;
        let mut hangup = listen(SignalKind::hangup(), libc::SIGHUP)?;
        let mut quit = listen(SignalKind::quit(), libc::SIGQUIT)?;
        let mut work = Box::pin(work);
        let (number, what) = tokio::select! {
            result = &mut work => return result,
            _ = received(&mut interrupt) => (libc::SIGINT, "interrupted"),
            _ = received(&mut term) => (libc::SIGTERM, "terminated"),
            _ = received(&mut hangup) => (libc::SIGHUP, "hung up"),
            _ = received(&mut quit) => (libc::SIGQUIT, "quit"),
        };
        stop_after_signal(work, number, what)
    }
    #[cfg(not(unix))]
    {
        let mut work = Box::pin(work);
        tokio::select! {
            result = &mut work => return result,
            _ = tokio::signal::ctrl_c() => {}
        }
        stop_after_signal(work, 2, "interrupted")
    }
}

/// Drops the work, which kills the git commands it runs, then exits as a
/// shell expects of a process stopped by a signal (128 + its number), so a
/// script looping over repositories stops too. Exiting here also spares
/// the wait for a blocking stdin read when the runtime is dropped.
fn stop_after_signal<W>(work: W, number: i32, what: &str) -> ! {
    drop(work);
    // Tool calls of a server run on tasks of their own, which exit() does
    // not drop: kill every git command still running.
    crate::repos::git::kill_running_commands();
    eprintln!("error: {what}");
    std::process::exit(128 + number)
}

/// True when the process started with `number` ignored, as `nohup` does
/// for SIGHUP and a shell does for SIGINT in a background job.
#[cfg(unix)]
fn inherited_as_ignored(number: libc::c_int) -> bool {
    // SAFETY: sigaction with a null new action only reads the current one
    // into `old`, a zeroed plain C struct owned here.
    unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(number, std::ptr::null(), &mut old) == 0
            && old.sa_sigaction == libc::SIG_IGN
    }
}

struct Paths {
    db: PathBuf,
    /// The --key-file override; the default is resolved only when a command
    /// needs the key.
    key_override: Option<PathBuf>,
    repos_override: Option<PathBuf>,
}

impl Paths {
    fn from(cli: &Cli) -> Result<Self> {
        Ok(Self {
            db: match &cli.db {
                Some(p) => p.clone(),
                None => config::default_store_path()?,
            },
            key_override: cli.key_file.clone(),
            repos_override: cli.repos_dir.clone(),
        })
    }

    /// Where clones live: `--repos-dir`, else `repos/` beside the store.
    fn repos_dir(&self) -> PathBuf {
        match &self.repos_override {
            Some(dir) => dir.clone(),
            None => self
                .db
                .parent()
                .unwrap_or(std::path::Path::new("."))
                .join("repos"),
        }
    }

    /// The key when its file exists; repositories without a token need none.
    fn optional_cipher(&self) -> Result<Option<Cipher>> {
        let key = self.key()?;
        if key.exists() {
            Ok(Some(Cipher::load(&key)?))
        } else {
            Ok(None)
        }
    }

    /// The repositories of the store, ready to test, check and clone.
    fn repos(&self, store: Arc<Mutex<Store>>) -> Result<crate::repos::service::Repos> {
        let cipher = self.optional_cipher()?.map(Arc::new);
        Ok(self.repos_with(store, cipher))
    }

    /// Without the key, for what never opens a token (removal), so a
    /// damaged key file cannot stop it.
    fn repos_with(
        &self,
        store: Arc<Mutex<Store>>,
        cipher: Option<Arc<Cipher>>,
    ) -> crate::repos::service::Repos {
        let dir = self.repos_dir();
        crate::repos::service::Repos::new(
            store,
            cipher,
            crate::repos::git::Git::new(&dir.join(crate::repos::service::GIT_SETTINGS_DIR)),
            dir,
        )
    }

    fn key(&self) -> Result<PathBuf> {
        match &self.key_override {
            Some(p) => Ok(p.clone()),
            None => config::default_key_path(),
        }
    }

    fn store(&self) -> Result<Store> {
        Store::open(&self.db)
    }

    /// The key, created on first use. For commands that seal new secrets.
    fn cipher_or_create(&self) -> Result<Cipher> {
        let key = self.key()?;
        let (cipher, created) = Cipher::load_or_create(&key)?;
        if created {
            eprintln!(
                "created key file {} (back it up; without it stored connection strings cannot be read)",
                key.display()
            );
        }
        Ok(cipher)
    }

    /// The key of the secrets already sealed in the store (connection
    /// strings and repository tokens), checked against one of them; `None`
    /// when there is none yet. A new secret must use it, or the store would
    /// be split between two keys.
    fn key_of_sealed_secrets(&self, store: &Store) -> Result<Option<Cipher>> {
        let Some((context, sealed)) = store.any_sealed_secret()? else {
            return Ok(None);
        };
        let cipher = self.existing_cipher()?;
        cipher.open(&context, &sealed).map_err(|_| {
            anyhow!(
                "this key did not seal the secrets already in the store; pass the key they were added with"
            )
        })?;
        Ok(Some(cipher))
    }

    /// The key for a new secret: the store's key when it holds secrets,
    /// else the key file, created when missing.
    fn cipher_for_new_secret(&self, sealed_with: Option<Cipher>) -> Result<Cipher> {
        match sealed_with {
            Some(cipher) => Ok(cipher),
            None => self.cipher_or_create(),
        }
    }

    /// The existing key. For commands that only decrypt: a missing key file
    /// is an error, never a new unrelated key.
    fn existing_cipher(&self) -> Result<Cipher> {
        let key = self.key()?;
        if !key.exists() {
            bail!(
                "key file {} not found; pass the key that sealed the stored secrets with --key-file",
                key.display()
            );
        }
        Cipher::load(&key)
    }
}

async fn run(cli: Cli) -> Result<()> {
    let paths = Paths::from(&cli)?;
    match cli.command {
        Command::Init => {
            paths.store()?;
            paths.cipher_or_create()?;
            outln!(
                "store: {}\nkey:   {}",
                paths.db.display(),
                paths.key()?.display()
            );
        }
        Command::Source(cmd) => source(&paths, cmd)?,
        // Only the commands that run git: `repo add` may wait at a token
        // prompt, where a signal must keep its default effect.
        Command::Repo(cmd) if cmd.runs_git() => until_interrupted(repo::run(&paths, cmd)).await?,
        Command::Repo(cmd) => repo::run(&paths, cmd).await?,
        Command::Sync { name } => sync(&paths, name).await?,
        Command::Search {
            query,
            source,
            limit,
        } => {
            let text = query.join(" ");
            if text.trim().is_empty() {
                bail!("give some words to search for");
            }
            let store = paths.store()?;
            if let Some(name) = &source
                && store.source(name)?.is_none()
            {
                bail!("no source named {name}");
            }
            let hits = store.search(&text, source.as_deref(), limit.into())?;
            if hits.is_empty() {
                outln!("no match");
            }
            for hit in hits {
                outln!(
                    "{:<7} {}\n        {}",
                    hit.kind,
                    shown(&hit.reference),
                    shown(&hit.snippet)
                );
            }
        }
        Command::Describe {
            table,
            source,
            json,
        } => {
            let store = paths.store()?;
            let object = store.resolve_table(source.as_deref(), &table)?;
            let description = store.describe_table(&object)?;
            if json {
                outln!("{}", serde_json::to_string_pretty(&description)?);
            } else {
                print_table(&description)?;
            }
        }
        Command::Join {
            from,
            to,
            source,
            max_paths,
        } => {
            let store = paths.store()?;
            let from = store.resolve_table(source.as_deref(), &from)?;
            let to = store.resolve_join_target(source.as_deref(), &from, &to)?;
            let (keys, inferred) = store.join_keys(from.source_id)?;
            let found = joinpath::find_paths_marked(
                &keys,
                &inferred,
                store.join_dialect(&from)?,
                (&from.schema, &from.table),
                (&to.schema, &to.table),
                max_paths.into(),
            );
            if found.is_empty() {
                outln!(
                    "no join path between {} and {}",
                    shown(&from.reference()),
                    shown(&to.reference())
                );
            }
            for (i, path) in found.iter().enumerate() {
                outln!("-- path {} ({} hops)\n{}\n", i + 1, path.hops, path.sql);
            }
        }
        Command::Annotate {
            target,
            text,
            author,
        } => {
            let mut store = paths.store()?;
            let object = resolve_target(&store, &target)?;
            store.set_description(object.id, &text, &author_or_user(author))?;
            outln!("described {}", shown(&object.reference()));
        }
        Command::Note {
            target,
            text,
            author,
        } => {
            let mut store = paths.store()?;
            let object = resolve_target(&store, &target)?;
            store.add_note(object.id, &text, &author_or_user(author))?;
            outln!("noted {}", shown(&object.reference()));
        }
        Command::Glossary(GlossaryCommand::Add {
            term,
            definition,
            links,
            author,
        }) => {
            let mut store = paths.store()?;
            let ids = links
                .iter()
                .map(|link| {
                    if link.trim().is_empty() {
                        bail!("--link must name an object, such as shop:main.orders");
                    }
                    store.resolve(None, link).map(|o| o.id)
                })
                .collect::<Result<Vec<_>>>()?;
            store.glossary_upsert(&term, &definition, &author_or_user(author), &ids)?;
            outln!("saved term {term}");
        }
        Command::Glossary(GlossaryCommand::Show { term }) => {
            let entries = paths.store()?.glossary_lookup(&term, 10)?;
            if entries.is_empty() {
                outln!("no term matches {term:?}");
            }
            for entry in entries {
                outln!(
                    "{} ({})\n  {}",
                    entry.term,
                    entry.match_kind,
                    entry.definition
                );
                for link in entry.linked_objects {
                    outln!("  -> {link}");
                }
            }
        }
        Command::Review(cmd) => review(&paths, cmd)?,
        // A repository input clones with git, which a signal must stop.
        Command::Dbt(cmd) => until_interrupted(dbt(&paths, cmd)).await?,
        Command::Serve(args) => serve(&paths, args).await?,
    }
    Ok(())
}

async fn dbt(paths: &Paths, cmd: DbtCommand) -> Result<()> {
    let DbtCommand::Import {
        source,
        path,
        repo,
        folder,
        schema,
        json,
    } = cmd;
    let store = Arc::new(Mutex::new(paths.store()?));
    let project = match (path, repo) {
        (Some(path), None) => crate::dbt::read_project(&path)?,
        (None, Some(repo)) => {
            let repos = paths.repos(store.clone())?;
            let (project, clone) =
                crate::dbt::read_repository(&repos, &repo, folder.as_deref().unwrap_or("")).await?;
            if !json {
                outln!("{repo}: read {} at {}", clone.branch, clone.commit);
            }
            project
        }
        _ => bail!("give --path or --repo"),
    };
    let report = crate::dbt::import(&mut *lock(&store)?, &source, &project, schema.as_deref())?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_dbt_report(&report)?;
    }
    Ok(())
}

fn print_dbt_report(report: &crate::dbt::ImportReport) -> Result<()> {
    let input = match report.input {
        crate::dbt::Input::Manifest => crate::dbt::MANIFEST,
        crate::dbt::Input::Yaml => "the project's YAML files",
    };
    outln!("read {input}");
    for m in &report.matched {
        outln!("matched   {} -> {}", shown(&m.node), shown(&m.reference));
    }
    for u in &report.unmatched {
        match &u.column {
            Some(column) => outln!(
                "unmatched {} column {}: {}",
                shown(&u.node),
                shown(column),
                shown(&u.reason)
            ),
            None => outln!("unmatched {}: {}", shown(&u.node), shown(&u.reason)),
        }
    }
    for s in &report.skipped_files {
        outln!("skipped   {}: {}", shown(&s.path), shown(&s.reason));
    }
    outln!(
        "proposed {}, already known {}, confirmed kept {}; relations added {}, already stored {}; review them with `schemacard review list`",
        report.proposed,
        report.already_known,
        report.confirmed_kept,
        report.relations_added,
        report.relations_known
    );
    Ok(())
}

fn source(paths: &Paths, cmd: SourceCommand) -> Result<()> {
    match cmd {
        SourceCommand::Add { name, driver, dsn } => {
            let driver =
                drivers::by_name(&driver).ok_or_else(|| anyhow!("unknown driver {driver}"))?;
            // Everything that can fail without the secret is checked before
            // it is read, and a key file is created only after it passed.
            driver.available()?;
            crate::store::validate_source_name(&name)?;
            let mut store = paths.store()?;
            if store.source(&name)?.is_some() {
                bail!("a source named {name} already exists");
            }
            let sealed_with = paths.key_of_sealed_secrets(&store)?;
            let dsn = if dsn == "-" {
                let stdin = std::io::stdin();
                if std::io::IsTerminal::is_terminal(&stdin) {
                    eprintln!("connection string (shown as you type; prefer piping it in):");
                }
                read_secret_line(&mut stdin.lock(), "connection string")?
            } else {
                dsn
            };
            if dsn.trim().is_empty() {
                bail!("the connection string is empty");
            }
            let dsn = driver.normalize_dsn(&dsn)?;
            let cipher = paths.cipher_for_new_secret(sealed_with)?;
            let sealed = cipher.seal(&name, dsn.as_bytes())?;
            store.add_source(&name, driver.name(), &sealed)?;
            outln!(
                "added source {name} ({}); run: schemacard sync {name}",
                driver.name()
            );
        }
        SourceCommand::List => {
            let sources = paths.store()?.sources()?;
            if sources.is_empty() {
                outln!(
                    "no sources; add one with: schemacard source add <name> --driver sqlite --dsn <path>"
                );
            }
            for s in sources {
                outln!(
                    "{:<16} {:<9} tables={} views={} columns={} fks={} dropped={} last_sync={}",
                    s.name,
                    s.driver,
                    s.tables,
                    s.views,
                    s.columns,
                    s.foreign_keys,
                    s.dropped_objects,
                    s.last_synced_at.as_deref().unwrap_or("never")
                );
            }
        }
        SourceCommand::Remove { name } => {
            if !paths.store()?.remove_source(&name)? {
                bail!("no source named {name}");
            }
            outln!("removed source {name}");
        }
    }
    Ok(())
}

async fn sync(paths: &Paths, name: Option<String>) -> Result<()> {
    let store = Arc::new(Mutex::new(paths.store()?));
    let names = match name {
        Some(name) => vec![name],
        None => lock(&store)?.source_names()?,
    };
    if names.is_empty() {
        bail!("no sources to sync");
    }
    let cipher = paths.existing_cipher()?;
    let mut failed = 0;
    for name in names {
        match crate::sync::sync_source(&store, &cipher, &name).await {
            // A closed stdout must not stop the other syncs nor hide a
            // failed one, so it is ignored here and the exit status below
            // still reports failures.
            Ok(r) => match write_stdout_line(format_args!(
                "synced {name}: {} tables, {} views, {} columns, {} foreign keys ({} new, {} restored, {} dropped){}",
                r.tables,
                r.views,
                r.columns,
                r.foreign_keys,
                r.added,
                r.restored,
                r.dropped,
                if r.unreadable > 0 {
                    format!(
                        "; {} could not be read (their error is in describe)",
                        r.unreadable
                    )
                } else {
                    String::new()
                }
            )) {
                Err(e) if !e.is::<StdoutClosed>() => return Err(e),
                _ => {}
            },
            Err(e) => {
                failed += 1;
                eprintln!("error: {e:#}");
            }
        }
    }
    if failed > 0 {
        bail!("{failed} source(s) failed to sync");
    }
    Ok(())
}

fn review(paths: &Paths, cmd: ReviewCommand) -> Result<()> {
    let mut store = paths.store()?;
    match cmd {
        ReviewCommand::List => {
            let proposals = store.pending_proposals()?;
            let links = store.pending_links()?;
            let relations = store.pending_relations()?;
            if proposals.is_empty() && links.is_empty() && relations.is_empty() {
                outln!("nothing to review");
            }
            for r in &relations {
                outln!(
                    "{} {}:{} -> {} (inferred by {})\n    evidence: dbt {} {}",
                    r.id,
                    shown(&r.source),
                    shown(&r.from),
                    shown(&r.to),
                    shown(&r.author),
                    shown(&r.evidence_path),
                    shown(&r.evidence_node)
                );
            }
            // Agents wrote these texts: control characters are shown as
            // spaces so none can move the cursor or recolor the terminal.
            for p in proposals {
                outln!(
                    "#{} {} (by {}, {})\n    {}",
                    p.id,
                    shown(&p.reference),
                    shown(&p.author),
                    shown(&p.created_at),
                    shown(&p.text)
                );
                for e in store.description_evidence(p.id)? {
                    outln!("    evidence: {}", shown(&evidence_line(&e)));
                }
            }
            for l in links {
                match &l.pending_proposal {
                    Some(proposal) => outln!(
                        "{} {} <- {}:{} (confirmed; new text proposed by {})\n    now: {}\n    proposed: {}",
                        l.id,
                        shown(&l.reference),
                        shown(&l.repo),
                        shown(&l.path),
                        shown(l.proposal_author.as_deref().unwrap_or("")),
                        shown(&l.explanation),
                        shown(proposal)
                    ),
                    None => outln!(
                        "{} {} <- {}:{} (by {}, {})\n    {}",
                        l.id,
                        shown(&l.reference),
                        shown(&l.repo),
                        shown(&l.path),
                        shown(&l.author),
                        shown(&l.updated_at),
                        shown(&l.explanation)
                    ),
                }
                for e in &l.evidence {
                    outln!("    evidence: {}", shown(&evidence_line(e)));
                }
                for e in &l.proposal_evidence {
                    outln!("    proposed evidence: {}", shown(&evidence_line(e)));
                }
            }
        }
        ReviewCommand::Approve { id } => match review_id(&id)? {
            ReviewId::Description(id) => {
                store.review(id, true)?;
                outln!("approved #{id}");
            }
            ReviewId::Link(id) => {
                store.review_link(id, true)?;
                outln!("confirmed L{id}");
            }
            ReviewId::Relation(id) => {
                store.review_relation(id, true)?;
                outln!("confirmed R{id}");
            }
        },
        ReviewCommand::Reject { id } => match review_id(&id)? {
            ReviewId::Description(id) => {
                store.review(id, false)?;
                outln!("rejected #{id}");
            }
            ReviewId::Link(id) => {
                store.review_link(id, false)?;
                outln!("discarded L{id}");
            }
            ReviewId::Relation(id) => {
                store.review_relation(id, false)?;
                outln!("discarded R{id}");
            }
        },
    }
    Ok(())
}

/// Agent-written text, one line, with control characters (escape
/// sequences, line breaks) shown as spaces.
fn shown(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() || is_format(c) {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Invisible characters that hide text or change how text around them is
/// shown: the format characters (Unicode category Cf: bidi controls,
/// zero-width characters, the byte-order mark, the tag characters that can
/// carry hidden ASCII), line and paragraph separators, variation
/// selectors, and blank-looking fillers.
fn is_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{115F}'..='\u{1160}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

pub(crate) fn evidence_line(e: &crate::store::EvidenceView) -> String {
    match e.kind.as_str() {
        "code" => format!(
            "{}:{}:{} at {}",
            e.repo.as_deref().unwrap_or(""),
            e.path.as_deref().unwrap_or(""),
            e.line.unwrap_or(0),
            e.commit
                .as_deref()
                .map(|c| &c[..c.len().min(12)])
                .unwrap_or("")
        ),
        "table" => format!("table {}", e.table.as_deref().unwrap_or("")),
        "dbt" => format!(
            "dbt {} in {}",
            e.table.as_deref().unwrap_or(""),
            e.path.as_deref().unwrap_or("")
        ),
        _ => format!("note: {}", e.note.as_deref().unwrap_or("")),
    }
}

async fn serve(paths: &Paths, args: ServeArgs) -> Result<()> {
    let store = Arc::new(Mutex::new(paths.store()?));
    // The catalog tools need no key: a missing or damaged key only stops
    // the repositories that have a token, with a clear error when used.
    let cipher = match paths.optional_cipher() {
        Ok(cipher) => cipher.map(Arc::new),
        Err(e) => {
            tracing::warn!("repository tokens cannot be opened: {e:#}");
            None
        }
    };
    let repos = Arc::new(paths.repos_with(store.clone(), cipher));
    // Clones not used for 24 h are removed while the server runs.
    let sweeper = repos.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(std::time::Duration::from_secs(60 * 60));
        loop {
            every.tick().await;
            if let Err(e) = sweeper.remove_idle(crate::repos::service::CLONE_IDLE).await {
                tracing::warn!("removing idle clones: {e:#}");
            }
        }
    });
    let server = mcp::CatalogServer::new(store).with_repos(repos);
    if args.transport.stdio {
        // Ctrl-C drops the session, which stops the git commands it runs.
        return until_interrupted(mcp::serve_stdio(server)).await;
    }
    let addr = parse_addr(args.transport.http.as_deref().unwrap_or(":8080"))?;
    // An empty list means the loopback defaults (see mcp::http_router).
    let allowed_hosts = args.allowed_hosts;
    if allowed_hosts.is_empty() && !addr.ip().is_loopback() {
        tracing::warn!(
            "only Host headers {} are accepted; pass --allowed-host with the name or address remote clients use",
            mcp::DEFAULT_ALLOWED_HOSTS.join(", ")
        );
    }
    let from_file = match &args.token_file {
        Some(path) => {
            crate::crypto::warn_if_readable_by_others(path, "token file");
            Some(
                std::fs::read_to_string(path)
                    .with_context(|| format!("reading token file {}", path.display()))?,
            )
        }
        None => None,
    };
    // The file wins, so the variable is only read when there is no file.
    let from_env = match (&from_file, std::env::var(TOKEN_ENV)) {
        (Some(_), _) | (None, Err(std::env::VarError::NotPresent)) => None,
        (None, Ok(value)) => Some(value),
        (None, Err(std::env::VarError::NotUnicode(_))) => bail!("{TOKEN_ENV} is not valid UTF-8"),
    };
    let token = http_token(from_file, from_env)?;
    check_exposure(addr, token.is_some(), args.insecure_no_auth)?;
    // A signal stops the server at once and kills the git commands its
    // tool calls started; without this, SIGTERM would leave them running.
    until_interrupted(mcp::serve_http(
        server,
        mcp::HttpOptions {
            addr,
            allowed_hosts,
            token,
        },
    ))
    .await
}

/// Refuses a non-loopback bind with no token unless the operator opted out
/// with --insecure-no-auth, and warns when they did.
fn check_exposure(addr: SocketAddr, has_token: bool, insecure_no_auth: bool) -> Result<()> {
    if addr.ip().is_loopback() || has_token {
        return Ok(());
    }
    if !insecure_no_auth {
        bail!(
            "refusing to serve {addr} without a token: set {TOKEN_ENV} or --token-file, or pass --insecure-no-auth"
        );
    }
    tracing::warn!(
        "serving on {addr} without a token: anyone who can reach it can read the catalog and write notes"
    );
    Ok(())
}

/// Picks the HTTP token: the token file first, then the environment. A
/// source that is set but blank is an error, never "no token": an empty
/// secret from a broken deployment must not open the server.
fn http_token(from_file: Option<String>, from_env: Option<String>) -> Result<Option<String>> {
    let (raw, origin) = match (from_file, from_env) {
        (Some(file), _) => (file, "--token-file"),
        (None, Some(env)) => (env, TOKEN_ENV),
        (None, None) => return Ok(None),
    };
    let token = raw.trim();
    if token.is_empty() {
        bail!("{origin} is set but empty; give a token or unset it");
    }
    Ok(Some(token.to_string()))
}

/// Parses `:8080` (loopback), `ip:port` or `[::1]:8080`. Host names are not
/// accepted, so whether the bind is loopback is always known.
fn parse_addr(text: &str) -> Result<SocketAddr> {
    let full = if text.starts_with(':') {
        format!("127.0.0.1{text}")
    } else {
        text.to_string()
    };
    full.parse()
        .with_context(|| format!("cannot read address {text:?}; use :8080 or 127.0.0.1:8080"))
}

fn resolve_target(store: &Store, target: &Target) -> Result<crate::store::ObjectRow> {
    let table = (!target.target.is_empty()).then_some(target.target.as_str());
    store.resolve_target(target.source.as_deref(), table, target.column.as_deref())
}

pub(crate) fn author_or_user(author: Option<String>) -> String {
    pick_author(author, std::env::var("USER").ok())
}

/// The given author, else the login name, else "human"; blanks are skipped.
fn pick_author(author: Option<String>, user: Option<String>) -> String {
    author
        .into_iter()
        .chain(user)
        .map(|a| a.trim().to_string())
        .find(|a| !a.is_empty())
        .unwrap_or_else(|| "human".into())
}

/// Reads one line holding a secret; an empty line is an error.
fn read_secret_line(input: &mut impl BufRead, what: &str) -> Result<String> {
    let mut line = String::new();
    input.read_line(&mut line)?;
    let line = line.trim_end_matches(['\r', '\n']).to_string();
    if line.is_empty() {
        bail!("no {what} on stdin");
    }
    Ok(line)
}

/// A property as text: strings without quotes, anything else as JSON.
/// Properties hold text read from files and object keys, so control
/// characters and format characters are shown as spaces ([`shown`]) and
/// never reach the terminal.
fn property_text(value: &serde_json::Value) -> String {
    match value {
        // A tab delimiter would print as a blank: name it.
        serde_json::Value::String(s) if s == "\t" => "tab".to_string(),
        serde_json::Value::String(s) => shown(s),
        other => shown(&other.to_string()),
    }
}

/// Table and column names come from the source; for S3 they are object keys
/// and CSV header cells anyone with write access to the bucket chooses, so
/// they are printed through [`shown`] too.
fn print_table(d: &crate::store::TableDescription) -> Result<()> {
    let flag = if d.dropped { " [dropped]" } else { "" };
    outln!("{} ({}){flag}", shown(&d.reference), d.kind);
    if let Some(rows) = d.row_estimate {
        outln!("~{rows} rows");
    }
    if let Some(desc) = &d.description {
        outln!("{}", desc.text);
    }
    for (key, value) in d.properties.iter().flatten() {
        outln!("{}: {}", shown(key), property_text(value));
    }
    outln!("");
    for c in &d.columns {
        let mut tags = Vec::new();
        if c.primary_key {
            tags.push("pk".to_string());
        }
        if !c.nullable {
            tags.push("not null".to_string());
        }
        if let Some(default) = &c.default {
            tags.push(format!("default {default}"));
        }
        if c.dropped {
            tags.push("dropped".to_string());
        }
        outln!(
            "  {:<24} {:<18} {}",
            shown(&c.name),
            shown(&c.data_type),
            tags.join(", ")
        );
        if let Some(desc) = &c.description {
            outln!("  {:<24} {desc}", "");
        }
        if let Some(props) = c.properties.as_ref().filter(|p| !p.is_empty()) {
            let shown: Vec<String> = props
                .iter()
                .map(|(k, v)| format!("{}={}", shown(k), property_text(v)))
                .collect();
            outln!("  {:<24} {}", "", shown.join(" "));
        }
    }
    for fk in &d.foreign_keys_out {
        outln!(
            "  -> {} ({}) references {} ({})",
            fk.from,
            fk.from_columns.join(", "),
            fk.to,
            fk.to_columns.join(", ")
        );
    }
    for fk in &d.foreign_keys_in {
        outln!(
            "  <- {} ({}) references this ({})",
            fk.from,
            fk.from_columns.join(", "),
            fk.to_columns.join(", ")
        );
    }
    for r in &d.relations {
        outln!(
            "  ~> {} {} -> {} ({}, from {})",
            r.id,
            shown(&r.from),
            shown(&r.to),
            r.status,
            shown(&r.evidence_node)
        );
    }
    for n in &d.notes {
        outln!(
            "  note on {} by {}: {}",
            shown(&n.reference),
            shown(&n.author),
            shown(&n.text)
        );
    }
    for q in &d.sample_queries {
        let verified = if q.verified { "verified" } else { "unverified" };
        outln!(
            "  query \"{}\" ({verified}, by {}):\n    {}",
            q.title,
            q.author,
            q.sql.replace('\n', "\n    ")
        );
    }
    if !d.glossary_terms.is_empty() {
        outln!("  glossary: {}", d.glossary_terms.join(", "));
    }
    if !d.pending_proposals.is_empty() {
        outln!(
            "  {} proposal(s) waiting: schemacard review list",
            d.pending_proposals.len()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_text_is_shown_without_control_or_bidi_characters() {
        let text = "a\u{1b}[31mb\nc\u{202e}d\u{200b}e\u{feff}f\u{2066}g";
        assert_eq!(shown(text), "a [31mb c d e f g");
        assert_eq!(shown("orders · ñandú"), "orders · ñandú");
        // Tag characters spell hidden ASCII; variation selectors and
        // separators are invisible too.
        assert_eq!(shown("ok\u{E0041}\u{E0042}"), "ok  ");
        assert_eq!(shown("a\u{FE0F}b\u{2028}c\u{E0100}"), "a b c ");
    }

    #[test]
    fn addresses_default_to_loopback() {
        assert_eq!(parse_addr(":8080").unwrap().to_string(), "127.0.0.1:8080");
        assert_eq!(
            parse_addr("0.0.0.0:9000").unwrap().to_string(),
            "0.0.0.0:9000"
        );
        assert!(parse_addr("8080").is_err());
    }

    #[test]
    fn cli_definition_is_valid() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn a_blank_token_is_an_error_not_an_open_server() {
        assert!(http_token(None, Some(String::new())).is_err());
        assert!(http_token(Some(" \n".into()), None).is_err());
        assert_eq!(http_token(None, None).unwrap(), None);
        assert_eq!(
            http_token(Some("file-token\n".into()), Some("env-token".into())).unwrap(),
            Some("file-token".into())
        );
        assert_eq!(
            http_token(None, Some("env-token".into())).unwrap(),
            Some("env-token".into())
        );
        let err = http_token(None, Some(String::new()))
            .unwrap_err()
            .to_string();
        assert!(err.contains(TOKEN_ENV));
    }

    #[test]
    fn exposed_binds_need_a_token_or_an_explicit_opt_out() {
        let open = parse_addr("0.0.0.0:8080").unwrap();
        let local = parse_addr(":8080").unwrap();
        assert!(check_exposure(open, false, false).is_err());
        assert!(check_exposure(open, false, true).is_ok());
        assert!(check_exposure(open, true, false).is_ok());
        assert!(check_exposure(local, false, false).is_ok());
    }

    #[test]
    fn http_only_flags_need_http() {
        use clap::Parser;
        for flags in [
            &["--token-file", "t"][..],
            &["--allowed-host", "h"][..],
            &["--insecure-no-auth"][..],
        ] {
            let mut args = vec!["schemacard", "serve", "--stdio"];
            args.extend_from_slice(flags);
            assert!(Cli::try_parse_from(&args).is_err(), "{flags:?}");
        }
        assert!(
            Cli::try_parse_from([
                "schemacard",
                "serve",
                "--http",
                ":8080",
                "--token-file",
                "t"
            ])
            .is_ok()
        );
    }

    #[test]
    fn the_token_is_never_a_command_line_value() {
        use clap::CommandFactory;
        let serve = Cli::command().find_subcommand("serve").unwrap().clone();
        assert!(serve.get_arguments().all(|a| a.get_id() != "token"));
    }

    #[test]
    fn limits_outside_their_range_are_refused() {
        use clap::Parser;
        assert!(Cli::try_parse_from(["schemacard", "search", "x", "--limit", "0"]).is_err());
        assert!(Cli::try_parse_from(["schemacard", "search", "x", "--limit", "101"]).is_err());
        assert!(Cli::try_parse_from(["schemacard", "join", "a", "b", "--max-paths", "0"]).is_err());
        assert!(Cli::try_parse_from(["schemacard", "search", "x", "--limit", "5"]).is_ok());
    }

    #[test]
    fn secrets_are_read_from_one_line() {
        let mut input = std::io::Cursor::new("host=db password=x\nignored\n");
        assert_eq!(
            read_secret_line(&mut input, "secret").unwrap(),
            "host=db password=x"
        );
        assert!(read_secret_line(&mut std::io::Cursor::new("\n"), "secret").is_err());
        assert!(read_secret_line(&mut std::io::Cursor::new(""), "secret").is_err());
    }

    #[test]
    fn authors_skip_blank_values() {
        assert_eq!(pick_author(Some("ada".into()), Some("bob".into())), "ada");
        assert_eq!(pick_author(Some(" ".into()), Some("bob".into())), "bob");
        assert_eq!(pick_author(None, Some(String::new())), "human");
    }

    #[test]
    fn only_a_closed_stdout_counts_as_a_quiet_exit() {
        assert!(is_broken_pipe(&StdoutClosed.into()));
        let transport = std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        let wrapped = anyhow::Error::from(transport).context("serving over stdio");
        assert!(!is_broken_pipe(&wrapped));
    }

    #[test]
    fn sync_never_creates_a_key() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("missing-key");
        let paths = Paths {
            db: dir.path().join("store.db"),
            key_override: Some(key.clone()),
            repos_override: None,
        };
        let err = paths.existing_cipher().unwrap_err().to_string();
        assert!(err.contains("not found"));
        assert!(!key.exists());
        paths.cipher_or_create().unwrap();
        assert!(key.exists());
        paths.existing_cipher().unwrap();
    }
}
