//! The `bigquery` driver: the datasets of one Google Cloud project, read
//! through BigQuery's REST API v2.
//!
//! A sync lists the datasets (or takes the URL's `datasets`), lists each
//! one's tables, and reads every table's metadata with `tables.get`. A
//! dataset is a schema. Nothing else is called: no query, no job, no table
//! data.

use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::{BoxFuture, Driver};
use crate::bigquery::client::TooMany;
use crate::bigquery::{BigQueryClient, BigQueryConfig, config};
use crate::model::{Column, ForeignKey, Properties, Snapshot, Table, TableKind};

/// The most tables catalogued from one source.
pub const MAX_TABLES: usize = 2_000;
/// The most datasets listed in one project.
const MAX_DATASETS: usize = 10_000;
/// Table reads at the same time.
const PARALLEL_READS: usize = 8;
/// Deeper `RECORD` nesting than BigQuery allows (15) is refused.
const MAX_DEPTH: usize = 32;

pub struct BigQueryDriver;

impl Driver for BigQueryDriver {
    fn name(&self) -> &'static str {
        "bigquery"
    }

    fn introspect<'a>(&'a self, dsn: &'a str) -> BoxFuture<'a, Result<Snapshot>> {
        Box::pin(async move {
            let client = BigQueryClient::connect(BigQueryConfig::parse(dsn)?).await?;
            snapshot(Arc::new(client), MAX_TABLES).await
        })
    }

    /// Checks the URL and seals a `credentials_file` into it.
    fn normalize_dsn(&self, dsn: &str) -> Result<String> {
        config::normalize(dsn)
    }
}

/// Lists the datasets and their tables and reads each table.
pub async fn snapshot(client: Arc<BigQueryClient>, max_tables: usize) -> Result<Snapshot> {
    let project = client.config().project.clone();
    let datasets = if client.config().datasets.is_empty() {
        let found = client
            .list(
                &["datasets"],
                "datasets",
                MAX_DATASETS,
                &format!("project {project}"),
            )
            .await?;
        found
            .iter()
            .map(|d| {
                d.pointer("/datasetReference/datasetId")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .ok_or_else(|| anyhow!("BigQuery listed a dataset without its ID"))
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        client.config().datasets.clone()
    };

    let mut names: Vec<(String, String)> = Vec::new();
    for dataset in &datasets {
        let room = max_tables - names.len();
        let tables = client
            .list(
                &["datasets", dataset, "tables"],
                "tables",
                room,
                &format!("dataset {dataset}"),
            )
            .await
            .map_err(|e| {
                if e.downcast_ref::<TooMany>().is_some() {
                    anyhow!(
                        "project {project} holds more than the {max_tables} tables catalogued; register fewer datasets with datasets=A,B"
                    )
                } else {
                    e
                }
            })?;
        for t in tables {
            let id = t
                .pointer("/tableReference/tableId")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    anyhow!("BigQuery listed a table of dataset {dataset} without its ID")
                })?;
            names.push((dataset.clone(), id.to_string()));
        }
    }

    let permits = Arc::new(Semaphore::new(PARALLEL_READS));
    let mut reads = JoinSet::new();
    for (dataset, table) in names {
        let client = Arc::clone(&client);
        let permits = Arc::clone(&permits);
        reads.spawn(async move {
            let _permit = permits.acquire_owned().await;
            let what = format!("table {dataset}.{table}");
            let read = client
                .get(&["datasets", &dataset, "tables", &table], &[], &what)
                .await;
            (dataset, table, read)
        });
    }
    let mut tables = Vec::new();
    let mut foreign_keys = Vec::new();
    while let Some(done) = reads.join_next().await {
        let (dataset, name, read) = done?;
        let (table, fks) = table_from(&project, &dataset, &name, &read?)?;
        tables.push(table);
        foreign_keys.extend(fks);
    }
    tables.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
    foreign_keys.sort_by(|a, b| {
        (&a.from_schema, &a.from_table, &a.name).cmp(&(&b.from_schema, &b.from_table, &b.name))
    });
    Ok(Snapshot {
        tables,
        foreign_keys,
    })
}

fn text<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer).and_then(Value::as_str)
}

/// A number BigQuery sends as a JSON string (int64 and uint64 values).
fn number(v: &Value, pointer: &str) -> Option<i64> {
    match v.pointer(pointer)? {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_i64(),
        _ => None,
    }
}

/// One `tables.get` answer as a catalog table and its foreign keys.
pub fn table_from(
    project: &str,
    dataset: &str,
    name: &str,
    t: &Value,
) -> Result<(Table, Vec<ForeignKey>)> {
    let table_type = text(t, "/type").unwrap_or("TABLE");
    let kind = match table_type {
        "VIEW" | "MATERIALIZED_VIEW" => TableKind::View,
        _ => TableKind::Table,
    };
    let fields = match t.pointer("/schema/fields") {
        Some(Value::Array(f)) => f.as_slice(),
        _ => &[],
    };
    let mut columns = Vec::with_capacity(fields.len());
    for (i, field) in fields.iter().enumerate() {
        columns
            .push(column(field, i as i64 + 1).map_err(|e| anyhow!("table {dataset}.{name}: {e}"))?);
    }

    let mut properties = Properties::new();
    properties.insert("table_type".into(), json!(table_type));
    if let Some(d) = text(t, "/description").filter(|d| !d.is_empty()) {
        properties.insert("comment".into(), json!(d));
    }
    if let Some(n) = number(t, "/numBytes") {
        properties.insert("num_bytes".into(), json!(n));
    }
    if let Some(p) = partitioning(t) {
        properties.insert("partitioning".into(), p);
    }
    if let Some(Value::Array(by)) = t.pointer("/clustering/fields")
        && !by.is_empty()
    {
        properties.insert("clustering".into(), json!(by));
    }
    if let Some(Value::Object(labels)) = t.get("labels")
        && !labels.is_empty()
    {
        properties.insert("labels".into(), Value::Object(labels.clone()));
    }
    if let Some(q) = text(t, "/view/query").or_else(|| text(t, "/materializedView/query")) {
        properties.insert("query".into(), json!(q));
    }

    let primary_key: Vec<String> = match t.pointer("/tableConstraints/primaryKey/columns") {
        Some(Value::Array(c)) => c
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect(),
        _ => Vec::new(),
    };
    let mut foreign_keys = Vec::new();
    if let Some(Value::Array(fks)) = t.pointer("/tableConstraints/foreignKeys") {
        for (i, fk) in fks.iter().enumerate() {
            let fk_name = text(fk, "/name")
                .filter(|n| !n.is_empty())
                .map(String::from)
                .unwrap_or_else(|| format!("fk_{name}_{}", i + 1));
            let to_project = text(fk, "/referencedTable/projectId").unwrap_or(project);
            let (Some(to_dataset), Some(to_table)) = (
                text(fk, "/referencedTable/datasetId"),
                text(fk, "/referencedTable/tableId"),
            ) else {
                tracing::warn!("{dataset}.{name}: foreign key {fk_name} names no table; left out");
                continue;
            };
            if to_project != project {
                tracing::warn!(
                    "{dataset}.{name}: foreign key {fk_name} refers to project {to_project}; left out"
                );
                continue;
            }
            // A pair without both columns would leave a shorter key than
            // the one declared: the whole key is left out instead.
            let pairs: Option<Vec<(String, String)>> = match fk.get("columnReferences") {
                Some(Value::Array(refs)) if !refs.is_empty() => refs
                    .iter()
                    .map(|r| {
                        Some((
                            text(r, "/referencingColumn")
                                .filter(|c| !c.is_empty())?
                                .to_string(),
                            text(r, "/referencedColumn")
                                .filter(|c| !c.is_empty())?
                                .to_string(),
                        ))
                    })
                    .collect(),
                _ => None,
            };
            let Some(pairs) = pairs else {
                tracing::warn!(
                    "{dataset}.{name}: foreign key {fk_name} has no columns or an incomplete pair; left out"
                );
                continue;
            };
            foreign_keys.push(ForeignKey {
                name: fk_name,
                from_schema: dataset.to_string(),
                from_table: name.to_string(),
                from_columns: pairs.iter().map(|p| p.0.clone()).collect(),
                to_schema: to_dataset.to_string(),
                to_table: to_table.to_string(),
                to_columns: pairs.into_iter().map(|p| p.1).collect(),
            });
        }
    }

    Ok((
        Table {
            schema: dataset.to_string(),
            name: name.to_string(),
            kind,
            columns,
            primary_key,
            row_estimate: number(t, "/numRows"),
            properties,
        },
        foreign_keys,
    ))
}

fn partitioning(t: &Value) -> Option<Value> {
    let required = t
        .get("requirePartitionFilter")
        .or_else(|| t.pointer("/timePartitioning/requirePartitionFilter"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut p = if let Some(time) = t.get("timePartitioning") {
        let mut p = serde_json::Map::new();
        p.insert("type".into(), json!(text(time, "/type").unwrap_or("DAY")));
        p.insert(
            "field".into(),
            json!(text(time, "/field").unwrap_or("_PARTITIONTIME")),
        );
        if let Some(ms) = number(time, "/expirationMs") {
            p.insert("expiration_ms".into(), json!(ms));
        }
        p
    } else {
        let range = t.get("rangePartitioning")?;
        let mut p = serde_json::Map::new();
        p.insert("type".into(), json!("RANGE"));
        if let Some(field) = text(range, "/field") {
            p.insert("field".into(), json!(field));
        }
        for (key, pointer) in [
            ("start", "/range/start"),
            ("end", "/range/end"),
            ("interval", "/range/interval"),
        ] {
            if let Some(n) = number(range, pointer) {
                p.insert(key.into(), json!(n));
            }
        }
        p
    };
    p.insert("require_partition_filter".into(), json!(required));
    Some(Value::Object(p))
}

fn column(field: &Value, ordinal: i64) -> Result<Column> {
    let name = text(field, "/name")
        .filter(|n| !n.is_empty())
        .ok_or_else(|| anyhow!("column {ordinal} has no name"))?;
    let mut properties = Properties::new();
    if let Some(d) = text(field, "/description").filter(|d| !d.is_empty()) {
        properties.insert("comment".into(), json!(d));
    }
    if let Some(Value::Array(_)) = field.get("fields") {
        properties.insert("fields".into(), nested(field, 0)?);
    }
    Ok(Column {
        name: name.to_string(),
        data_type: sql_type(field, 0)?,
        nullable: mode(field) == "NULLABLE",
        default: text(field, "/defaultValueExpression")
            .filter(|d| !d.is_empty())
            .map(String::from),
        ordinal,
        properties,
    })
}

/// A `RECORD`'s fields as a tree: name, type, mode and description.
fn nested(field: &Value, depth: usize) -> Result<Value> {
    if depth > MAX_DEPTH {
        bail!("its fields nest deeper than {MAX_DEPTH} levels");
    }
    let mut out = Vec::new();
    if let Some(Value::Array(fields)) = field.get("fields") {
        for f in fields {
            let mut one = serde_json::Map::new();
            one.insert("name".into(), json!(nested_name(f)?));
            one.insert("type".into(), json!(sql_type(f, depth + 1)?));
            one.insert("mode".into(), json!(mode(f)));
            if let Some(d) = text(f, "/description").filter(|d| !d.is_empty()) {
                one.insert("description".into(), json!(d));
            }
            if let Some(Value::Array(_)) = f.get("fields") {
                one.insert("fields".into(), nested(f, depth + 1)?);
            }
            out.push(Value::Object(one));
        }
    }
    Ok(Value::Array(out))
}

/// A field's mode in upper case; `NULLABLE` when the answer leaves it out,
/// as BigQuery documents.
fn mode(field: &Value) -> String {
    text(field, "/mode")
        .unwrap_or("NULLABLE")
        .to_ascii_uppercase()
}

fn nested_name(field: &Value) -> Result<&str> {
    text(field, "/name")
        .filter(|n| !n.is_empty())
        .ok_or_else(|| anyhow!("a nested field has no name"))
}

/// The GoogleSQL type of a field: legacy names in their standard form,
/// parameters, `STRUCT<...>` for records and `ARRAY<...>` when repeated.
pub fn sql_type(field: &Value, depth: usize) -> Result<String> {
    if depth > MAX_DEPTH {
        bail!("its fields nest deeper than {MAX_DEPTH} levels");
    }
    let raw = text(field, "/type")
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            anyhow!(
                "field {} has no type",
                text(field, "/name").unwrap_or("without a name")
            )
        })?
        .to_ascii_uppercase();
    let max_length = number(field, "/maxLength");
    let precision = number(field, "/precision");
    let scale = number(field, "/scale");
    let base = match raw.as_str() {
        "INTEGER" | "INT64" => "INT64".to_string(),
        "FLOAT" | "FLOAT64" => "FLOAT64".to_string(),
        "BOOLEAN" | "BOOL" => "BOOL".to_string(),
        "RECORD" | "STRUCT" => {
            let mut parts = Vec::new();
            if let Some(Value::Array(fields)) = field.get("fields") {
                for f in fields {
                    parts.push(format!("{} {}", nested_name(f)?, sql_type(f, depth + 1)?));
                }
            }
            format!("STRUCT<{}>", parts.join(", "))
        }
        "RANGE" => match text(field, "/rangeElementType/type") {
            Some(element) => format!("RANGE<{element}>"),
            None => raw,
        },
        "STRING" | "BYTES" => match max_length {
            Some(n) => format!("{raw}({n})"),
            None => raw,
        },
        "NUMERIC" | "BIGNUMERIC" => match (precision, scale) {
            (Some(p), Some(s)) => format!("{raw}({p}, {s})"),
            (Some(p), None) => format!("{raw}({p})"),
            _ => raw,
        },
        _ => raw,
    };
    Ok(if mode(field) == "REPEATED" {
        format!("ARRAY<{base}>")
    } else {
        base
    })
}

#[cfg(test)]
mod tests;
