//! Re-introspects a source and applies the result to the store.

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};

use crate::crypto::Cipher;
use crate::drivers;
use crate::store::{Store, SyncReport};

/// Syncs one source. The store lock is not held while the driver talks to
/// the source database.
pub async fn sync_source(
    store: &Arc<Mutex<Store>>,
    cipher: &Cipher,
    name: &str,
) -> Result<SyncReport> {
    let record = lock(store)?
        .source(name)?
        .ok_or_else(|| anyhow!("no source named {name}"))?;
    let driver = drivers::by_name(&record.driver)
        .ok_or_else(|| anyhow!("source {name} uses unknown driver {}", record.driver))?;
    let dsn = String::from_utf8(cipher.open(&record.name, &record.dsn_sealed)?)
        .context("stored connection string is not text")?;
    let snapshot = driver
        .introspect(&dsn)
        .await
        .with_context(|| format!("introspecting source {name}"))?;
    drop(dsn);
    lock(store)?.apply_snapshot(record.id, record.sync_generation, &snapshot)
}

/// Locks the store, turning a poisoned lock into an error.
pub fn lock(store: &Mutex<Store>) -> Result<std::sync::MutexGuard<'_, Store>> {
    store.lock().map_err(|_| anyhow!("store lock poisoned"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shop_file(dir: &std::path::Path) -> String {
        let path = dir.join("shop.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE customers (id INTEGER PRIMARY KEY, email TEXT);
             CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER REFERENCES customers(id));",
        )
        .unwrap();
        path.to_string_lossy().into_owned()
    }

    fn store_with(cipher: &Cipher, dsn: &str) -> Arc<Mutex<Store>> {
        let mut store = Store::open_in_memory().unwrap();
        let sealed = cipher.seal("shop", dsn.as_bytes()).unwrap();
        store.add_source("shop", "sqlite", &sealed).unwrap();
        Arc::new(Mutex::new(store))
    }

    #[tokio::test]
    async fn syncs_a_sqlite_source_twice_without_changes() {
        let dir = tempfile::tempdir().unwrap();
        let cipher = Cipher::from_key(&[5u8; 32]);
        let store = store_with(&cipher, &shop_file(dir.path()));

        let first = sync_source(&store, &cipher, "shop").await.unwrap();
        assert_eq!((first.tables, first.columns, first.foreign_keys), (2, 4, 1));
        assert_eq!(first.added, 6);
        let second = sync_source(&store, &cipher, "shop").await.unwrap();
        assert_eq!((second.added, second.dropped, second.restored), (0, 0, 0));
    }

    #[tokio::test]
    async fn fails_cleanly_with_the_wrong_key_or_an_unknown_source() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with(&Cipher::from_key(&[5u8; 32]), &shop_file(dir.path()));
        let other_key = Cipher::from_key(&[6u8; 32]);
        let err = sync_source(&store, &other_key, "shop").await.unwrap_err();
        assert!(format!("{err:#}").contains("cannot be decrypted"));
        assert!(sync_source(&store, &other_key, "nope").await.is_err());
        assert!(
            lock(&store).unwrap().sources().unwrap()[0]
                .last_synced_at
                .is_none()
        );
    }
}
