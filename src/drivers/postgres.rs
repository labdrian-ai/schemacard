//! PostgreSQL driver. Reads `pg_catalog` inside a read-only transaction on a
//! session whose default transaction mode is read-only.

use anyhow::{Context, Result, anyhow};
use tokio_postgres::{Client, Config, NoTls};

use super::{BoxFuture, Driver};
use crate::model::{Column, ForeignKey, Snapshot, Table, TableKind};

pub struct PostgresDriver;

impl Driver for PostgresDriver {
    fn name(&self) -> &'static str {
        "postgres"
    }

    fn introspect<'a>(&'a self, dsn: &'a str) -> BoxFuture<'a, Result<Snapshot>> {
        Box::pin(async move {
            let client = connect_read_only(dsn).await?;
            introspect(&client).await
        })
    }

    fn normalize_dsn(&self, dsn: &str) -> Result<String> {
        dsn.parse::<Config>()
            .map_err(|_| anyhow!("invalid postgres connection string"))?;
        Ok(dsn.to_string())
    }
}

/// Connects with `default_transaction_read_only=on`, so every transaction on
/// the session is read-only unless a statement explicitly asks otherwise,
/// and then sets the session characteristics to read-only as well.
pub async fn connect_read_only(dsn: &str) -> Result<Client> {
    // The parse error can quote the input, so it is replaced, never shown.
    let mut config: Config = dsn
        .parse()
        .map_err(|_| anyhow!("invalid postgres connection string"))?;
    let options = match config.get_options() {
        Some(existing) => format!("{existing} -c default_transaction_read_only=on"),
        None => "-c default_transaction_read_only=on".to_string(),
    };
    config.options(&options);
    if config.get_application_name().is_none() {
        config.application_name("schemacard");
    }
    let (client, connection) = config
        .connect(NoTls)
        .await
        .map_err(|e| anyhow!("cannot connect to postgres: {e}"))?;
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            tracing::warn!("postgres connection closed: {e}");
        }
    });
    client
        .batch_execute("SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY")
        .await
        .context("cannot make the postgres session read-only")?;
    Ok(client)
}

const USER_SCHEMAS: &str = "n.nspname NOT IN ('pg_catalog', 'information_schema') \
     AND n.nspname NOT LIKE 'pg_toast%' AND n.nspname NOT LIKE 'pg_temp%'";

/// Reads the structure of every user schema.
pub async fn introspect(client: &Client) -> Result<Snapshot> {
    client
        .batch_execute("BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?;
    let result = read_catalog(client).await;
    client.batch_execute("ROLLBACK").await?;
    result
}

async fn read_catalog(client: &Client) -> Result<Snapshot> {
    let tables_sql = format!(
        "SELECT n.nspname::text, c.relname::text, c.relkind::text, c.reltuples::bigint
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE c.relkind IN ('r', 'p', 'v', 'm') AND {USER_SCHEMAS}
         ORDER BY 1, 2"
    );
    let mut tables: Vec<Table> = Vec::new();
    for row in client.query(&tables_sql, &[]).await? {
        let relkind: String = row.get(2);
        let estimate: i64 = row.get(3);
        let kind = if relkind == "v" || relkind == "m" {
            TableKind::View
        } else {
            TableKind::Table
        };
        tables.push(Table {
            schema: row.get(0),
            name: row.get(1),
            kind,
            columns: Vec::new(),
            primary_key: Vec::new(),
            // -1 means never analyzed (PostgreSQL 14+).
            row_estimate: (kind == TableKind::Table && estimate >= 0).then_some(estimate),
        });
    }

    let columns_sql = format!(
        "SELECT n.nspname::text, c.relname::text, a.attname::text,
                format_type(a.atttypid, a.atttypmod), NOT a.attnotnull,
                pg_get_expr(d.adbin, d.adrelid), a.attnum::bigint
         FROM pg_attribute a
         JOIN pg_class c ON c.oid = a.attrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace
         LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
         WHERE a.attnum > 0 AND NOT a.attisdropped
           AND c.relkind IN ('r', 'p', 'v', 'm') AND {USER_SCHEMAS}
         ORDER BY 1, 2, a.attnum"
    );
    for row in client.query(&columns_sql, &[]).await? {
        let schema: String = row.get(0);
        let table: String = row.get(1);
        if let Some(t) = find(&mut tables, &schema, &table) {
            t.columns.push(Column {
                name: row.get(2),
                data_type: row.get(3),
                nullable: row.get(4),
                default: row.get(5),
                ordinal: row.get(6),
            });
        }
    }

    let constraints_sql = format!(
        "SELECT n.nspname::text, c.relname::text, con.conname::text, con.contype::text,
                ARRAY(SELECT a.attname::text FROM unnest(con.conkey) WITH ORDINALITY k(num, ord)
                      JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.num
                      ORDER BY k.ord),
                fn.nspname::text, fc.relname::text,
                ARRAY(SELECT a.attname::text FROM unnest(con.confkey) WITH ORDINALITY k(num, ord)
                      JOIN pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k.num
                      ORDER BY k.ord)
         FROM pg_constraint con
         JOIN pg_class c ON c.oid = con.conrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace
         LEFT JOIN pg_class fc ON fc.oid = con.confrelid
         LEFT JOIN pg_namespace fn ON fn.oid = fc.relnamespace
         WHERE con.contype IN ('p', 'f') AND {USER_SCHEMAS}
         ORDER BY 1, 2, 3"
    );
    let mut foreign_keys = Vec::new();
    for row in client.query(&constraints_sql, &[]).await? {
        let schema: String = row.get(0);
        let table: String = row.get(1);
        let contype: String = row.get(3);
        let columns: Vec<String> = row.get(4);
        if contype == "p" {
            if let Some(t) = find(&mut tables, &schema, &table) {
                t.primary_key = columns;
            }
        } else {
            let to_schema: Option<String> = row.get(5);
            let to_table: Option<String> = row.get(6);
            if let (Some(to_schema), Some(to_table)) = (to_schema, to_table) {
                foreign_keys.push(ForeignKey {
                    name: row.get(2),
                    from_schema: schema,
                    from_table: table,
                    from_columns: columns,
                    to_schema,
                    to_table,
                    to_columns: row.get(7),
                });
            }
        }
    }

    Ok(Snapshot {
        tables,
        foreign_keys,
    })
}

fn find<'a>(tables: &'a mut [Table], schema: &str, name: &str) -> Option<&'a mut Table> {
    tables
        .iter_mut()
        .find(|t| t.schema == schema && t.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_dsn_error_does_not_echo_input() {
        let err = PostgresDriver
            .normalize_dsn("host=db password='s3cret")
            .unwrap_err();
        assert!(!err.to_string().contains("s3cret"));
    }
}
