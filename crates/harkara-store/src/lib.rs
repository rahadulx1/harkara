//! Everything Harkara keeps on disk, in one SQLite database.
//!
//! Calls block, so the app makes them from its database thread.

mod tree;
mod vault;

pub use tree::{Kind, Place, SearchHit, TreeRow, Wanted};
pub use vault::{Key, KeySource, KeychainKey, MemoryKey, Vault};

use harkara_formats::Environment;
use harkara_model::Fields;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("could not access the database file: {0}")]
    Io(#[from] std::io::Error),
    #[error("stored data is damaged: {0}")]
    Json(#[from] serde_json::Error),
    #[error("the item no longer exists")]
    NotFound,
    #[error("a folder cannot be moved into itself")]
    IntoItself,
    #[error("the database was created by a newer version of Harkara (format {0})")]
    Newer(i64),
    #[error("the stored environment is damaged")]
    DamagedEnvironment,
    #[error("the vault could not be unlocked: {0}")]
    Vault(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// One entry per format version. Never change an entry that has been released.
const MIGRATIONS: &[&str] = &[
    include_str!("schema/1.sql"),
    include_str!("schema/2.sql"),
    include_str!("schema/3.sql"),
];

pub struct Store {
    pub(crate) db: Connection,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Named {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct HistoryEntry {
    pub id: i64,
    /// Seconds since 1970.
    pub at: i64,
    pub method: String,
    pub url: String,
    /// `None` when no response arrived.
    pub status: Option<u16>,
    pub duration_ms: u64,
    pub request: Value,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Connection::open(path)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        Self::prepare(db, Some(path))
    }

    pub fn in_memory() -> Result<Self> {
        Self::prepare(Connection::open_in_memory()?, None)
    }

    fn prepare(mut db: Connection, path: Option<&Path>) -> Result<Self> {
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.pragma_update(None, "foreign_keys", true)?;
        // Deleted secrets must not stay in free pages.
        db.pragma_update(None, "secure_delete", true)?;
        let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let known = MIGRATIONS.len() as i64;
        if version > known {
            return Err(StoreError::Newer(version));
        }
        if version < known {
            if let Some(path) = path.filter(|_| version > 0) {
                let mut backup = path.as_os_str().to_owned();
                backup.push(format!(".v{version}.bak"));
                // VACUUM INTO also includes changes that are still in the write-ahead log.
                if Path::new(&backup).exists() {
                    std::fs::remove_file(&backup)?;
                }
                db.execute("VACUUM INTO ?1", [backup.to_string_lossy()])?;
            }
            let tx = db.transaction()?;
            for sql in &MIGRATIONS[version as usize..] {
                tx.execute_batch(sql)?;
            }
            tx.pragma_update(None, "user_version", known)?;
            tx.commit()?;
        }
        let mut store = Self { db };
        if store.workspaces()?.is_empty() {
            store.add_workspace("My Workspace")?;
        }
        Ok(store)
    }

    pub fn workspaces(&self) -> Result<Vec<Named>> {
        self.named("SELECT id, name FROM workspaces ORDER BY rowid", [])
    }

    pub fn add_workspace(&mut self, name: &str) -> Result<String> {
        let id = new_id();
        self.db.execute(
            "INSERT INTO workspaces (id, name) VALUES (?1, ?2)",
            [&id, name],
        )?;
        Ok(id)
    }

    fn named(&self, sql: &str, params: impl rusqlite::Params) -> Result<Vec<Named>> {
        let mut q = self.db.prepare_cached(sql)?;
        let rows = q.query_map(params, |r| {
            Ok(Named {
                id: r.get(0)?,
                name: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn environments(&self, workspace: &str) -> Result<Vec<Named>> {
        self.named(
            "SELECT id, name FROM environments WHERE workspace_id = ?1 ORDER BY name, rowid",
            [workspace],
        )
    }

    /// Adds an environment in Postman's format.
    pub fn add_environment(&mut self, workspace: &str, file: &Value) -> Result<String> {
        let id = new_id();
        self.db.execute(
            "INSERT INTO environments (id, workspace_id, name, shared, local) VALUES (?1, ?2, ?3, ?4, '{}')",
            params![id, workspace, file["name"].as_str().unwrap_or_default(), file.to_string()],
        )?;
        Ok(id)
    }

    pub fn environment(&self, id: &str) -> Result<Environment> {
        let sql = "SELECT shared, local FROM environments WHERE id = ?1";
        let row = self.db.query_row(sql, [id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        });
        let (shared, local) = row.optional()?.ok_or(StoreError::NotFound)?;
        let damaged = |_| StoreError::DamagedEnvironment;
        let mut env = Environment::from_json(&shared).map_err(damaged)?;
        if let Value::Object(local) = serde_json::from_str(&local)? {
            for (k, v) in local {
                env.set_local(&k, v);
            }
        }
        Ok(env)
    }

    /// Replaces the shared part of an environment.
    pub fn set_environment(&mut self, id: &str, file: &Value) -> Result<()> {
        let name = file["name"].as_str().unwrap_or_default();
        let sql = "UPDATE environments SET name = ?2, shared = ?3 WHERE id = ?1";
        found(self.db.execute(sql, params![id, name, file.to_string()])?)
    }

    /// Values that stay on this machine, as an object.
    pub fn set_local_values(&mut self, id: &str, values: &Value) -> Result<()> {
        found(self.db.execute(
            "UPDATE environments SET local = ?2 WHERE id = ?1",
            params![id, values.to_string()],
        )?)
    }

    pub fn environment_local(&self, id: &str) -> Result<Fields> {
        self.local("SELECT local FROM environments WHERE id = ?1", id)
    }

    /// Values of collection variables that stay on this machine.
    pub fn collection_local(&self, id: &str) -> Result<Fields> {
        self.local("SELECT local FROM collections WHERE id = ?1", id)
    }

    pub fn set_collection_local(&mut self, id: &str, values: &Fields) -> Result<()> {
        let text = serde_json::to_string(values)?;
        found(self.db.execute(
            "UPDATE collections SET local = ?2 WHERE id = ?1",
            [id, &text],
        )?)
    }

    fn local(&self, sql: &str, id: &str) -> Result<Fields> {
        let text: Option<String> = self.db.query_row(sql, [id], |r| r.get(0)).optional()?;
        Ok(serde_json::from_str(&text.ok_or(StoreError::NotFound)?)?)
    }

    pub fn delete_environment(&mut self, id: &str) -> Result<()> {
        found(
            self.db
                .execute("DELETE FROM environments WHERE id = ?1", [id])?,
        )
    }

    pub fn add_history(&mut self, workspace: &str, e: &HistoryEntry) -> Result<i64> {
        self.db.execute(
            "INSERT INTO history (workspace_id, at, method, url, status, duration_ms, request)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                workspace,
                e.at,
                e.method,
                e.url,
                e.status,
                e.duration_ms as i64,
                e.request.to_string()
            ],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn history(&self, workspace: &str, limit: usize) -> Result<Vec<HistoryEntry>> {
        let mut q = self.db.prepare_cached(
            "SELECT id, at, method, url, status, duration_ms, request FROM history
             WHERE workspace_id = ?1 ORDER BY at DESC, id DESC LIMIT ?2",
        )?;
        let rows = q.query_map(params![workspace, limit as i64], |r| {
            Ok(HistoryEntry {
                id: r.get(0)?,
                at: r.get(1)?,
                method: r.get(2)?,
                url: r.get(3)?,
                status: r.get(4)?,
                duration_ms: r.get::<_, i64>(5)? as u64,
                request: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Keeps the newest `keep` entries and drops those from before `oldest`.
    pub fn prune_history(&mut self, keep: usize, oldest: i64) -> Result<()> {
        self.db.execute(
            "DELETE FROM history WHERE at < ?2 OR id NOT IN (SELECT id FROM history ORDER BY at DESC, id DESC LIMIT ?1)",
            params![keep as i64, oldest],
        )?;
        Ok(())
    }

    /// Saves all open tabs, including unsaved changes.
    pub fn save_tabs(&mut self, workspace: &str, tabs: &[Value]) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM tabs WHERE workspace_id = ?1", [workspace])?;
        for (i, tab) in tabs.iter().enumerate() {
            let sql = "INSERT INTO tabs (workspace_id, position, content) VALUES (?1, ?2, ?3)";
            tx.execute(sql, params![workspace, i as i64, tab.to_string()])?;
        }
        Ok(tx.commit()?)
    }

    pub fn tabs(&self, workspace: &str) -> Result<Vec<Value>> {
        let mut q = self
            .db
            .prepare("SELECT content FROM tabs WHERE workspace_id = ?1 ORDER BY position")?;
        let rows = q.query_map([workspace], |r| r.get::<_, String>(0))?;
        rows.map(|r| Ok(serde_json::from_str(&r?)?)).collect()
    }

    pub fn set_setting(&mut self, key: &str, value: &Value) -> Result<()> {
        let sql = "INSERT INTO settings (key, value) VALUES (?1, ?2)
                   ON CONFLICT (key) DO UPDATE SET value = excluded.value";
        self.db.execute(sql, params![key, value.to_string()])?;
        Ok(())
    }

    pub fn setting(&self, key: &str) -> Result<Option<Value>> {
        let sql = "SELECT value FROM settings WHERE key = ?1";
        let text: Option<String> = self.db.query_row(sql, [key], |r| r.get(0)).optional()?;
        Ok(text.map(|t| serde_json::from_str(&t)).transpose()?)
    }
}

pub(crate) fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub(crate) fn found(changed: usize) -> Result<()> {
    if changed == 0 {
        Err(StoreError::NotFound)
    } else {
        Ok(())
    }
}

/// An empty environment in Postman's format.
pub fn empty_environment(name: &str) -> Value {
    json!({"id": new_id(), "name": name, "values": [], "_postman_variable_scope": "environment"})
}
