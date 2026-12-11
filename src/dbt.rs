//! Importing a dbt project: model and column descriptions become proposed
//! descriptions of the matching catalog tables, with the dbt node as
//! evidence.
//!
//! `target/manifest.json` is read when the project has one, since it holds
//! each model's schema and alias; otherwise the `models:` entries of the
//! project's `.yml` and `.yaml` files. Every file is read without following
//! links, within size and count limits, since a project may come from a
//! repository.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use serde_json::Value;

use crate::store::{ImportWrite, NewEvidence, ObjectRow, Store};

/// The author of imported descriptions.
pub const AUTHOR: &str = "dbt";
/// The manifest, relative to the project root.
pub const MANIFEST: &str = "target/manifest.json";
/// The largest manifest read.
const MAX_MANIFEST_BYTES: u64 = 128 * 1024 * 1024;
/// The largest YAML file read; a larger one is skipped and reported.
const MAX_YAML_BYTES: u64 = 1024 * 1024;
/// At most this many YAML files are read.
const MAX_YAML_FILES: usize = 5000;
/// At most this many files and folders are listed.
const MAX_ENTRIES: usize = 100_000;
/// The longest description imported, in characters, as for notes.
const MAX_DESCRIPTION_CHARS: usize = 4000;
/// Folders are walked at most this deep.
const MAX_DEPTH: usize = 32;
/// Folders that hold no project models of their own.
const SKIPPED_FOLDERS: &[&str] = &[
    "target",
    "dbt_packages",
    "dbt_modules",
    "logs",
    "node_modules",
];

/// Where the models were read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Input {
    Manifest,
    Yaml,
}

/// A dbt model as the project describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    /// The manifest's unique id, or `model.<name>` from YAML.
    pub node: String,
    pub name: String,
    /// The relation name when it differs from the model name.
    pub alias: Option<String>,
    /// Known from the manifest only.
    pub schema: Option<String>,
    pub database: Option<String>,
    pub description: String,
    pub columns: Vec<ModelColumn>,
    /// The file the description was read from, relative to the project.
    pub file: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelColumn {
    pub name: String,
    pub description: String,
}

/// A file that was not read, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedFile {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    pub input: Input,
    pub models: Vec<Model>,
    pub skipped: Vec<SkippedFile>,
}

/// Reads the models of the dbt project at `root`.
pub fn read_project(root: &Path) -> Result<Project> {
    let meta = std::fs::symlink_metadata(root)
        .with_context(|| format!("cannot read the dbt project {}", root.display()))?;
    if !meta.is_dir() {
        bail!("{} is not a folder", root.display());
    }
    if !has_manifest(root)? {
        return yaml_project(root);
    }
    let text = read_limited(&root.join(MANIFEST), MAX_MANIFEST_BYTES)
        .with_context(|| format!("cannot read {MANIFEST}"))?;
    let json: Value =
        serde_json::from_slice(&text).with_context(|| format!("{MANIFEST} is not JSON"))?;
    let (models, skipped) = manifest_models(&json)?;
    Ok(Project {
        input: Input::Manifest,
        models,
        skipped,
    })
}

/// Whether the project has a manifest, checking each part of its path
/// without following a link: a link there is refused, not followed.
fn has_manifest(root: &Path) -> Result<bool> {
    let mut path = root.to_path_buf();
    let parts: Vec<&str> = MANIFEST.split('/').collect();
    for (i, part) in parts.iter().enumerate() {
        path.push(part);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e).with_context(|| format!("cannot read {MANIFEST}")),
        };
        if meta.file_type().is_symlink() {
            bail!(
                "{} is a link; links are not followed",
                parts[..=i].join("/")
            );
        }
        let last = i + 1 == parts.len();
        if last && !meta.is_file() {
            bail!("{MANIFEST} is not a regular file");
        }
        if !last && !meta.is_dir() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Reads a regular file of at most `limit` bytes, refusing a link at the
/// file itself even if one replaced it after the folder was listed.
fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>> {
    use std::io::Read as _;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        bail!("not a regular file");
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        bail!("larger than {}", size(limit));
    }
    Ok(bytes)
}

fn size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{} MiB", bytes / 1024 / 1024)
    } else {
        format!("{} KiB", bytes / 1024)
    }
}

fn text_of(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

fn manifest_models(json: &Value) -> Result<(Vec<Model>, Vec<SkippedFile>)> {
    let nodes = json
        .get("nodes")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("{MANIFEST} has no nodes"))?;
    let mut models = Vec::new();
    let mut unnamed = Vec::new();
    for (id, node) in nodes {
        if node.get("resource_type").and_then(Value::as_str) != Some("model") {
            continue;
        }
        let name = text_of(node.get("name"));
        if name.is_empty() {
            unnamed.push(SkippedFile {
                path: MANIFEST.to_string(),
                reason: format!("model node {id} has no name"),
            });
            continue;
        }
        let columns = node
            .get("columns")
            .and_then(Value::as_object)
            .map(|columns| {
                columns
                    .iter()
                    .map(|(key, column)| ModelColumn {
                        name: match text_of(column.get("name")) {
                            n if n.is_empty() => key.clone(),
                            n => n,
                        },
                        description: text_of(column.get("description")),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let optional = |key: &str| Some(text_of(node.get(key))).filter(|v| !v.is_empty());
        models.push(Model {
            node: id.clone(),
            alias: optional("alias").filter(|alias| *alias != name),
            name,
            schema: optional("schema"),
            database: optional("database"),
            description: text_of(node.get("description")),
            columns,
            file: MANIFEST.to_string(),
        });
    }
    Ok((models, unnamed))
}

fn yaml_project(root: &Path) -> Result<Project> {
    let mut walked = Walk::default();
    walk(root, root, 0, &mut walked)?;
    let Walk {
        mut files,
        mut skipped,
        ..
    } = walked;
    files.sort();
    let mut models: Vec<Model> = Vec::new();
    let mut seen: HashMap<String, String> = HashMap::new();
    for path in files {
        let relative = relative(root, &path);
        let text = match read_limited(&path, MAX_YAML_BYTES)
            .and_then(|bytes| String::from_utf8(bytes).map_err(|_| anyhow!("not UTF-8 text")))
        {
            Ok(text) => text,
            Err(e) => {
                skipped.push(SkippedFile {
                    path: relative,
                    reason: format!("cannot be read: {e}"),
                });
                continue;
            }
        };
        let doc: Value = match serde_saphyr::from_str(&text) {
            Ok(doc) => doc,
            Err(e) => {
                skipped.push(SkippedFile {
                    path: relative,
                    reason: format!(
                        "is not YAML that schemacard reads: {}",
                        first_line(&e.to_string())
                    ),
                });
                continue;
            }
        };
        // dbt_project.yml holds `models:` as a map of settings; only a
        // list of models describes them.
        let Some(entries) = doc.get("models").and_then(Value::as_array) else {
            continue;
        };
        for entry in entries {
            let name = text_of(entry.get("name"));
            if name.is_empty() {
                skipped.push(SkippedFile {
                    path: relative.clone(),
                    reason: "a model entry has no name".into(),
                });
                continue;
            }
            let key = name.to_lowercase();
            if let Some(first) = seen.get(&key) {
                skipped.push(SkippedFile {
                    path: relative.clone(),
                    reason: format!("model {name} is already described in {first}"),
                });
                continue;
            }
            seen.insert(key, relative.clone());
            let columns = entry
                .get("columns")
                .and_then(Value::as_array)
                .map(|columns| {
                    columns
                        .iter()
                        .filter_map(|column| {
                            let name = text_of(column.get("name"));
                            (!name.is_empty()).then(|| ModelColumn {
                                name,
                                description: text_of(column.get("description")),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let alias = entry
                .get("config")
                .and_then(|config| config.get("alias"))
                .map(|alias| text_of(Some(alias)))
                .filter(|alias| !alias.is_empty() && *alias != name);
            models.push(Model {
                node: format!("model.{name}"),
                name,
                alias,
                schema: None,
                database: None,
                description: text_of(entry.get("description")),
                columns,
                file: relative.clone(),
            });
        }
    }
    Ok(Project {
        input: Input::Yaml,
        models,
        skipped,
    })
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("")
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

#[derive(Default)]
struct Walk {
    files: Vec<PathBuf>,
    skipped: Vec<SkippedFile>,
    /// Entries listed so far, files and folders alike.
    entries: usize,
}

/// Collects `.yml` and `.yaml` files, without following links and leaving
/// out hidden folders and dbt's own output and packages. A folder or entry
/// that cannot be read is reported and the walk goes on.
fn walk(root: &Path, folder: &Path, depth: usize, walked: &mut Walk) -> Result<()> {
    let skip = |walked: &mut Walk, path: &Path, reason: String| {
        walked.skipped.push(SkippedFile {
            path: relative(root, path),
            reason,
        })
    };
    if depth > MAX_DEPTH {
        skip(
            walked,
            folder,
            format!("is nested deeper than {MAX_DEPTH} folders"),
        );
        return Ok(());
    }
    let listed =
        std::fs::read_dir(folder).and_then(|entries| entries.collect::<std::io::Result<Vec<_>>>());
    let mut entries = match listed {
        Ok(entries) => entries,
        Err(e) => {
            skip(walked, folder, format!("cannot be listed: {e}"));
            return Ok(());
        }
    };
    walked.entries += entries.len();
    if walked.entries > MAX_ENTRIES {
        bail!("the project has more than {MAX_ENTRIES} files and folders");
    }
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            skip(walked, &path, "has a name that is not UTF-8".into());
            continue;
        };
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(e) => {
                skip(walked, &path, format!("cannot be read: {e}"));
                continue;
            }
        };
        if kind.is_dir() {
            if name.starts_with('.') || (depth == 0 && SKIPPED_FOLDERS.contains(&name.as_str())) {
                continue;
            }
            walk(root, &path, depth + 1, walked)?;
        } else if kind.is_file() && (name.ends_with(".yml") || name.ends_with(".yaml")) {
            if walked.files.len() >= MAX_YAML_FILES {
                bail!("the project has more than {MAX_YAML_FILES} YAML files");
            }
            match entry.metadata() {
                Ok(meta) if meta.len() > MAX_YAML_BYTES => {
                    skip(
                        walked,
                        &path,
                        format!("is larger than {}", size(MAX_YAML_BYTES)),
                    );
                }
                Ok(_) => walked.files.push(path),
                Err(e) => skip(walked, &path, format!("cannot be read: {e}")),
            }
        }
    }
    Ok(())
}

/// A model or column mapped to a catalog object.
#[derive(Debug, Clone, Serialize)]
pub struct Matched {
    pub node: String,
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
}

/// A model or column with no catalog object, and why.
#[derive(Debug, Clone, Serialize)]
pub struct Unmatched {
    pub node: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportReport {
    pub source: String,
    pub input: Input,
    pub matched: Vec<Matched>,
    pub unmatched: Vec<Unmatched>,
    pub skipped_files: Vec<SkippedFile>,
    /// Descriptions proposed for review.
    pub proposed: usize,
    /// Texts the catalog already had for their object.
    pub already_known: usize,
    /// Objects whose confirmed description was kept.
    pub confirmed_kept: usize,
}

/// Imports the project's descriptions into `source`. `schema` narrows
/// YAML models, which carry no schema; a manifest names each model's.
pub fn import(
    store: &mut Store,
    source: &str,
    project: &Project,
    schema: Option<&str>,
) -> Result<ImportReport> {
    let record = store
        .source(source)?
        .ok_or_else(|| anyhow!("no source named {source}"))?;
    let schema = schema.map(str::trim).filter(|s| !s.is_empty());
    if schema.is_some() && project.input == Input::Manifest {
        bail!("--schema narrows YAML models; {MANIFEST} names each model's schema");
    }
    let mut report = ImportReport {
        source: source.to_string(),
        input: project.input,
        matched: Vec::new(),
        unmatched: Vec::new(),
        skipped_files: project.skipped.clone(),
        proposed: 0,
        already_known: 0,
        confirmed_kept: 0,
    };
    for model in &project.models {
        let table = match find_table(store, record.id, source, model, schema)? {
            Ok(table) => table,
            Err(reason) => {
                report.unmatched.push(Unmatched {
                    node: model.node.clone(),
                    column: None,
                    reason,
                });
                continue;
            }
        };
        report.matched.push(Matched {
            node: model.node.clone(),
            reference: table.reference(),
            database: model.database.clone(),
        });
        let evidence = [NewEvidence::Dbt {
            path: model.file.clone(),
            node: model.node.clone(),
        }];
        let too_long = |text: &str| text.chars().count() > MAX_DESCRIPTION_CHARS;
        let long_reason =
            format!("the description is longer than {MAX_DESCRIPTION_CHARS} characters");
        let mut writes = Vec::new();
        if too_long(&model.description) {
            report.unmatched.push(Unmatched {
                node: model.node.clone(),
                column: None,
                reason: long_reason.clone(),
            });
        } else if !model.description.is_empty() {
            writes.push(store.import_description(
                table.id,
                &model.description,
                AUTHOR,
                &evidence,
            )?);
        }
        for column in &model.columns {
            if column.description.is_empty() {
                continue;
            }
            if too_long(&column.description) {
                report.unmatched.push(Unmatched {
                    node: model.node.clone(),
                    column: Some(column.name.clone()),
                    reason: long_reason.clone(),
                });
                continue;
            }
            let found = pick(
                store.columns_named(&table, &column.name)?,
                &column.name,
                |o| &o.column,
            );
            match found {
                Some(object) => writes.push(store.import_description(
                    object.id,
                    &column.description,
                    AUTHOR,
                    &evidence,
                )?),
                None => report.unmatched.push(Unmatched {
                    node: model.node.clone(),
                    column: Some(column.name.clone()),
                    reason: format!("no column {} in {}", column.name, table.reference()),
                }),
            }
        }
        for write in writes {
            match write {
                ImportWrite::Proposed => report.proposed += 1,
                ImportWrite::AlreadyKnown => report.already_known += 1,
                ImportWrite::ConfirmedKept => report.confirmed_kept += 1,
            }
        }
    }
    Ok(report)
}

/// The one object whose name is exactly `name`, else the only one, else
/// none: two names that differ only in case are not guessed between.
fn pick(
    found: Vec<ObjectRow>,
    name: &str,
    of: impl Fn(&ObjectRow) -> &String,
) -> Option<ObjectRow> {
    let present: Vec<ObjectRow> = found.into_iter().filter(|o| !o.dropped).collect();
    if let Some(exact) = present.iter().find(|o| of(o) == name) {
        return Some(exact.clone());
    }
    match present.as_slice() {
        [only] => Some(only.clone()),
        _ => None,
    }
}

/// The catalog table of a model, or why there is none.
fn find_table(
    store: &Store,
    source_id: i64,
    source: &str,
    model: &Model,
    narrow: Option<&str>,
) -> Result<std::result::Result<ObjectRow, String>> {
    let name = model.alias.as_deref().unwrap_or(&model.name);
    let schema = model.schema.as_deref().or(narrow);
    let found = store.tables_named(source_id, schema, name)?;
    let wanted = match schema {
        Some(schema) => format!("{schema}.{name}"),
        None => name.to_string(),
    };
    if found.is_empty() {
        return Ok(Err(format!("no table {wanted} in source {source}")));
    }
    if found.iter().all(|o| o.dropped) {
        return Ok(Err(format!("{wanted} was dropped from source {source}")));
    }
    let mut schemas: BTreeSet<&str> = BTreeSet::new();
    for object in found.iter().filter(|o| !o.dropped) {
        schemas.insert(&object.schema);
    }
    if schemas.len() > 1 {
        let names: Vec<&str> = schemas.into_iter().collect();
        return Ok(Err(format!(
            "{name} is in several schemas ({}); pass --schema",
            names.join(", ")
        )));
    }
    Ok(pick(found, name, |o| &o.table)
        .ok_or_else(|| format!("several tables match {wanted} when case is ignored")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Column, Snapshot, Table, TableKind};

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/dbt")
            .join(name)
    }

    fn table(schema: &str, name: &str, columns: &[&str]) -> Table {
        Table {
            schema: schema.into(),
            name: name.into(),
            kind: TableKind::Table,
            columns: columns
                .iter()
                .enumerate()
                .map(|(i, c)| Column {
                    name: (*c).into(),
                    data_type: "INTEGER".into(),
                    nullable: true,
                    default: None,
                    ordinal: i as i64 + 1,
                })
                .collect(),
            primary_key: vec!["id".into()],
            row_estimate: None,
        }
    }

    /// The acme shop: products is in two schemas.
    fn shop() -> Store {
        let mut store = Store::open_in_memory().unwrap();
        let id = store.add_source("shop", "sqlite", b"sealed").unwrap();
        let generation = store.source("shop").unwrap().unwrap().sync_generation;
        let snapshot = Snapshot {
            tables: vec![
                table("main", "customers", &["id", "email"]),
                table("main", "orders", &["id", "customer_id", "total_cents"]),
                table("main", "products", &["id"]),
                table("marts", "products", &["id"]),
            ],
            foreign_keys: Vec::new(),
        };
        store.apply_snapshot(id, generation, &snapshot).unwrap();
        store
    }

    fn proposals(store: &Store) -> Vec<(String, String)> {
        store
            .pending_proposals()
            .unwrap()
            .into_iter()
            .map(|p| (p.reference, p.text))
            .collect()
    }

    #[test]
    fn yaml_models_are_proposed_with_their_file_as_evidence() {
        let project = read_project(&fixture("acme_shop")).unwrap();
        assert_eq!(project.input, Input::Yaml);
        let skipped: Vec<&str> = project.skipped.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(
            skipped,
            ["models/staging/again.yaml", "models/staging/broken.yml"],
            "{:?}",
            project.skipped
        );
        assert!(
            project.skipped[0]
                .reason
                .contains("already described in models/schema.yml")
        );

        let mut store = shop();
        let report = import(&mut store, "shop", &project, None).unwrap();
        let matched: Vec<&str> = report
            .matched
            .iter()
            .map(|m| m.reference.as_str())
            .collect();
        assert_eq!(matched, ["shop:main.customers", "shop:main.orders"]);
        let unmatched: Vec<(&str, Option<&str>, &str)> = report
            .unmatched
            .iter()
            .map(|u| (u.node.as_str(), u.column.as_deref(), u.reason.as_str()))
            .collect();
        assert_eq!(
            unmatched,
            [
                (
                    "model.orders",
                    Some("legacy_code"),
                    "no column legacy_code in shop:main.orders"
                ),
                (
                    "model.products",
                    None,
                    "products is in several schemas (main, marts); pass --schema"
                ),
                ("model.refunds", None, "no table refunds in source shop"),
            ]
        );
        assert_eq!(report.proposed, 6);
        let pending = proposals(&store);
        assert!(pending.contains(&(
            "shop:main.orders.customer_id".into(),
            "The customer who placed the order.".into()
        )));
        let first = store.pending_proposals().unwrap()[0].clone();
        assert_eq!(first.author, AUTHOR);
        let evidence = store.description_evidence(first.id).unwrap();
        assert_eq!(evidence.len(), 1);
        assert_eq!(evidence[0].kind, "dbt");
        assert_eq!(evidence[0].path.as_deref(), Some("models/schema.yml"));
        assert_eq!(evidence[0].table.as_deref(), Some("model.customers"));

        // A second import changes nothing.
        let again = import(&mut store, "shop", &project, None).unwrap();
        assert_eq!((again.proposed, again.already_known), (0, 6));
        assert_eq!(proposals(&store), pending);

        // --schema settles a model found in several schemas.
        let narrowed = import(&mut store, "shop", &project, Some("marts")).unwrap();
        assert!(
            narrowed
                .matched
                .iter()
                .any(|m| m.reference == "shop:marts.products")
        );
        assert_eq!(narrowed.proposed, 1);
    }

    #[test]
    fn a_confirmed_or_rejected_description_is_never_proposed_over() {
        let project = read_project(&fixture("acme_shop")).unwrap();
        let mut store = shop();
        let email = store
            .resolve_target(Some("shop"), Some("main.customers"), Some("email"))
            .unwrap();
        store
            .set_description(email.id, "The login address.", "ana")
            .unwrap();
        let orders = store.resolve_table(Some("shop"), "main.orders").unwrap();
        let rejected = store
            .propose_description(orders.id, "one row per  CHECKOUT.", "agent:x")
            .unwrap();
        store.review(rejected, false).unwrap();

        let report = import(&mut store, "shop", &project, None).unwrap();
        assert_eq!(report.confirmed_kept, 1);
        assert_eq!(report.already_known, 1);
        assert_eq!(
            store.current_description(email.id).unwrap().unwrap().text,
            "The login address."
        );
        let pending = proposals(&store);
        assert!(
            !pending
                .iter()
                .any(|(r, _)| r == "shop:main.customers.email")
        );
        assert!(!pending.iter().any(|(r, _)| r == "shop:main.orders"));
    }

    #[test]
    fn the_manifest_wins_and_names_schema_and_alias() {
        let project = read_project(&fixture("acme_manifest")).unwrap();
        assert_eq!(project.input, Input::Manifest);
        let mut store = shop();
        let report = import(&mut store, "shop", &project, None).unwrap();
        let matched: Vec<(&str, &str)> = report
            .matched
            .iter()
            .map(|m| (m.node.as_str(), m.reference.as_str()))
            .collect();
        assert_eq!(
            matched,
            [
                ("model.acme_shop.customers", "shop:main.customers"),
                ("model.acme_shop.products", "shop:marts.products"),
                ("model.acme_shop.stg_orders", "shop:main.orders"),
            ]
        );
        assert_eq!(report.matched[0].database.as_deref(), Some("acme"));
        assert!(report.unmatched.is_empty(), "{:?}", report.unmatched);
        // Two models and one column; an empty description is not proposed.
        assert_eq!(report.proposed, 4);
        assert!(proposals(&store).contains(&(
            "shop:main.orders.total_cents".into(),
            "Order total in cents.".into()
        )));
        let first = store.pending_proposals().unwrap()[0].clone();
        let evidence = store.description_evidence(first.id).unwrap();
        assert_eq!(evidence[0].path.as_deref(), Some(MANIFEST));

        let err = import(&mut store, "shop", &project, Some("main")).unwrap_err();
        assert!(err.to_string().contains("--schema"), "{err}");
        let err = import(&mut store, "nowhere", &project, None).unwrap_err();
        assert!(err.to_string().contains("no source named nowhere"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_followed() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(
            outside.path().join("secret.yml"),
            "models:\n  - name: customers\n    description: read through a link\n",
        )
        .unwrap();
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join("models")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.yml"),
            project.path().join("models/linked.yml"),
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path(), project.path().join("models/linked")).unwrap();
        let read = read_project(project.path()).unwrap();
        assert!(read.models.is_empty(), "{:?}", read.models);

        std::fs::create_dir(project.path().join("target")).unwrap();
        std::fs::write(outside.path().join("manifest.json"), "{\"nodes\": {}}").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("manifest.json"),
            project.path().join(MANIFEST),
        )
        .unwrap();
        let err = read_project(project.path()).unwrap_err();
        assert!(
            err.to_string().contains("target/manifest.json is a link"),
            "{err}"
        );

        // A link at the target folder is refused too, not followed.
        let linked = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), linked.path().join("target")).unwrap();
        let err = read_project(linked.path()).unwrap_err();
        assert!(err.to_string().contains("target is a link"), "{err}");
        assert!(read_limited(&linked.path().join("target/manifest.json"), 1024).is_ok());
        assert!(read_limited(&project.path().join(MANIFEST), 1024).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_folder_is_reported_and_the_rest_is_read() {
        use std::os::unix::fs::PermissionsExt as _;
        let project = tempfile::tempdir().unwrap();
        let locked = project.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(
            project.path().join("schema.yml"),
            "models:\n  - name: customers\n    description: ok\n  - description: no name\n",
        )
        .unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let read = read_project(project.path());
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let read = read.unwrap();
        assert_eq!(read.models.len(), 1);
        let reasons: Vec<(&str, &str)> = read
            .skipped
            .iter()
            .map(|s| (s.path.as_str(), s.reason.as_str()))
            .collect();
        assert!(
            reasons.contains(&("schema.yml", "a model entry has no name")),
            "{reasons:?}"
        );
        // Root can list any folder; elsewhere the locked one is reported.
        let root = unsafe { libc::geteuid() } == 0;
        assert_eq!(
            reasons
                .iter()
                .any(|(p, r)| *p == "locked" && r.starts_with("cannot be listed")),
            !root,
            "{reasons:?}"
        );
    }

    #[test]
    fn a_description_too_long_is_reported_not_imported() {
        let project = tempfile::tempdir().unwrap();
        std::fs::write(
            project.path().join("schema.yml"),
            format!(
                "models:\n  - name: customers\n    description: \"{}\"\n",
                "x".repeat(MAX_DESCRIPTION_CHARS + 1)
            ),
        )
        .unwrap();
        let read = read_project(project.path()).unwrap();
        let mut store = shop();
        let report = import(&mut store, "shop", &read, None).unwrap();
        assert_eq!(report.proposed, 0);
        assert!(
            report.unmatched[0]
                .reason
                .contains("longer than 4000 characters"),
            "{:?}",
            report.unmatched
        );
    }

    #[test]
    fn a_large_yaml_file_is_skipped_and_reported() {
        let project = tempfile::tempdir().unwrap();
        let big = format!(
            "models:\n  - name: customers\n    description: \"{}\"\n",
            "x".repeat(MAX_YAML_BYTES as usize)
        );
        std::fs::write(project.path().join("big.yml"), big).unwrap();
        let read = read_project(project.path()).unwrap();
        assert!(read.models.is_empty());
        assert_eq!(read.skipped[0].path, "big.yml");
        assert!(read.skipped[0].reason.contains("larger than"));
        assert!(read_project(&project.path().join("big.yml")).is_err());
    }
}
