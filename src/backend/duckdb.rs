//! DuckDB-backed memory store (local file persistence).
//!
//! Schema mirrors the DDB layout but in a single SQL table:
//!
//!   CREATE TABLE memory_entries (
//!     user_id TEXT NOT NULL,
//!     entry_id TEXT NOT NULL,
//!     entry_type TEXT, path TEXT, tags TEXT[], date_ym TEXT,
//!     content TEXT, pinned BOOLEAN, status TEXT,
//!     supersedes TEXT, superseded_by TEXT, deletion_reason TEXT,
//!     linked_to TEXT[],
//!     counter_value BIGINT,                 -- only set for the __counter__ row
//!     created_at TEXT, updated_at TEXT,
//!     PRIMARY KEY (user_id, entry_id)
//!   );
//!
//! ID counter is stored as a row with `entry_id = '__counter__'` and the
//! current high-water mark in `counter_value`. Allocation uses a transaction
//! to avoid races between concurrent calls within this process. Across
//! processes DuckDB serializes via file locks.
//!
//! All `duckdb` crate calls are sync; we wrap them in `spawn_blocking` to
//! keep the async surface intact.

use crate::backend::{finalize_recall, format_index, MemoryBackend};
use crate::types::{
    Entry, EntryKind, EntryStatus, EntryType, Link, LinkKind, TaskFields, UpdatableField,
};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use duckdb::{params, Connection};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const COUNTER_SK: &str = "__counter__";

#[derive(Clone)]
pub struct DuckdbBackend {
    conn: Arc<Mutex<Connection>>,
    user_id: String,
}

impl DuckdbBackend {
    pub fn open(path: PathBuf, user_id: String) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating parent dir for {path:?}"))?;
        }
        let conn =
            Connection::open(&path).with_context(|| format!("opening DuckDB at {path:?}"))?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            user_id,
        })
    }

    fn init_schema(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS memory_entries (
                user_id          TEXT NOT NULL,
                entry_id         TEXT NOT NULL,
                entry_type       TEXT,
                path             TEXT,
                tags             TEXT,    -- JSON-encoded array of strings
                date_ym          TEXT,
                content          TEXT,
                pinned           BOOLEAN,
                status           TEXT,
                supersedes       TEXT,
                superseded_by    TEXT,
                deletion_reason  TEXT,
                linked_to        TEXT,    -- JSON-encoded array of strings
                counter_value    BIGINT,
                created_at       TEXT,
                updated_at       TEXT,
                last_accessed    TEXT,
                access_count     BIGINT NOT NULL DEFAULT 0,
                kind             TEXT NOT NULL DEFAULT 'note',
                task_json        TEXT,    -- JSON-encoded TaskFields when kind='task'
                PRIMARY KEY (user_id, entry_id)
            );
            CREATE INDEX IF NOT EXISTS idx_path
                ON memory_entries (user_id, path);
            "#,
        )
        .context("init_schema failed")?;
        // Best-effort migrations for stores created before these columns existed.
        let _ = conn.execute_batch(
            "ALTER TABLE memory_entries ADD COLUMN IF NOT EXISTS last_accessed TEXT; \
             ALTER TABLE memory_entries ADD COLUMN IF NOT EXISTS access_count BIGINT NOT NULL DEFAULT 0; \
             ALTER TABLE memory_entries ADD COLUMN IF NOT EXISTS kind TEXT NOT NULL DEFAULT 'note'; \
             ALTER TABLE memory_entries ADD COLUMN IF NOT EXISTS task_json TEXT;",
        );
        Ok(())
    }

    /// Run a closure with the locked connection on a blocking thread.
    async fn with_conn<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = conn
                .lock()
                .map_err(|_| anyhow!("DuckDB connection mutex poisoned"))?;
            f(&mut guard)
        })
        .await
        .context("spawn_blocking join failed")?
    }

    fn alloc_id(conn: &mut Connection, user_id: &str) -> Result<String> {
        let tx = conn.transaction().context("begin tx for alloc_id")?;
        // Read current counter (or 0 if missing).
        let current: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(counter_value), 0) \
                 FROM memory_entries WHERE user_id = ? AND entry_id = ?",
                params![user_id, COUNTER_SK],
                |row| row.get(0),
            )
            .unwrap_or(0);
        let next = current + 1;
        tx.execute(
            "INSERT INTO memory_entries (user_id, entry_id, counter_value) \
             VALUES (?, ?, ?) \
             ON CONFLICT (user_id, entry_id) DO UPDATE SET counter_value = EXCLUDED.counter_value",
            params![user_id, COUNTER_SK, next],
        )
        .context("counter upsert failed")?;
        tx.commit().context("commit alloc_id")?;
        Ok(format!("M{:03}", next))
    }
}

#[async_trait]
impl MemoryBackend for DuckdbBackend {
    async fn add(
        &self,
        entry_type: EntryType,
        path: String,
        tags: Vec<String>,
        content: String,
        pinned: bool,
    ) -> Result<(Entry, Vec<Entry>)> {
        let user_id = self.user_id.clone();
        self.with_conn(move |conn| {
            let conflicts = find_conflicts(conn, &user_id, &path, &tags)?;
            let id = Self::alloc_id(conn, &user_id)?;
            let now = Utc::now();
            let entry = Entry {
                id,
                entry_type,
                path,
                tags,
                content,
                pinned,
                kind: EntryKind::Note,
                task: None,
                supersedes: None,
                superseded_by: None,
                deletion_reason: None,
                status: EntryStatus::Active,
                links: vec![],
                created_at: now,
                updated_at: now,
                last_accessed: None,
                access_count: 0,
            };
            upsert_entry(conn, &user_id, &entry)?;
            Ok((entry, conflicts))
        })
        .await
    }

    async fn supersede(
        &self,
        old_id: String,
        entry_type: EntryType,
        path: String,
        tags: Vec<String>,
        content: String,
        pinned: bool,
    ) -> Result<Entry> {
        let user_id = self.user_id.clone();
        self.with_conn(move |conn| {
            let _old = get_entry(conn, &user_id, &old_id)?
                .ok_or_else(|| anyhow!("cannot supersede {old_id}: not found"))?;
            let id = Self::alloc_id(conn, &user_id)?;
            let now = Utc::now();
            let new = Entry {
                id,
                entry_type,
                path,
                tags,
                content,
                pinned,
                kind: EntryKind::Note,
                task: None,
                supersedes: Some(old_id.clone()),
                superseded_by: None,
                deletion_reason: None,
                status: EntryStatus::Active,
                links: vec![],
                created_at: now,
                updated_at: now,
                last_accessed: None,
                access_count: 0,
            };
            upsert_entry(conn, &user_id, &new)?;
            conn.execute(
                "UPDATE memory_entries \
                 SET status = ?, superseded_by = ?, updated_at = ? \
                 WHERE user_id = ? AND entry_id = ?",
                params![
                    EntryStatus::Superseded.as_str(),
                    new.id,
                    Utc::now().to_rfc3339(),
                    user_id,
                    old_id,
                ],
            )?;
            Ok(new)
        })
        .await
    }

    async fn update_field(
        &self,
        id: &str,
        field: UpdatableField,
        value: serde_json::Value,
    ) -> Result<Entry> {
        let user_id = self.user_id.clone();
        let id = id.to_string();
        self.with_conn(move |conn| {
            let mut entry =
                get_entry(conn, &user_id, &id)?.ok_or_else(|| anyhow!("entry {id} not found"))?;
            match field {
                UpdatableField::Path => {
                    entry.path = value
                        .as_str()
                        .ok_or_else(|| anyhow!("path must be a string"))?
                        .to_string();
                }
                UpdatableField::Tags => {
                    let arr = value
                        .as_array()
                        .ok_or_else(|| anyhow!("tags must be an array of strings"))?;
                    entry.tags = arr
                        .iter()
                        .map(|v| v.as_str().map(|s| s.to_string()))
                        .collect::<Option<Vec<_>>>()
                        .ok_or_else(|| anyhow!("tags must be an array of strings"))?;
                }
                UpdatableField::Content => {
                    entry.content = value
                        .as_str()
                        .ok_or_else(|| anyhow!("content must be a string"))?
                        .to_string();
                }
                UpdatableField::Pinned => {
                    entry.pinned = value
                        .as_bool()
                        .ok_or_else(|| anyhow!("pinned must be bool"))?;
                }
                UpdatableField::EntryType => {
                    let s = value
                        .as_str()
                        .ok_or_else(|| anyhow!("entry_type must be a string"))?;
                    entry.entry_type = EntryType::parse(s)?;
                }
            }
            entry.updated_at = Utc::now();
            upsert_entry(conn, &user_id, &entry)?;
            Ok(entry)
        })
        .await
    }

    async fn link(&self, a: &str, b: &str) -> Result<()> {
        let user_id = self.user_id.clone();
        let a = a.to_string();
        let b = b.to_string();
        self.with_conn(move |conn| {
            for id in [&a, &b] {
                if get_entry(conn, &user_id, id)?.is_none() {
                    return Err(anyhow!("entry {id} not found"));
                }
            }
            // Idempotent: read, dedup-add, write back. Cheap at this scale.
            for (subj, other) in [(&a, &b), (&b, &a)] {
                let mut entry = get_entry(conn, &user_id, subj)?.unwrap();
                if !entry.links.iter().any(|l| &l.target_id == other) {
                    entry.links.push(Link {
                        target_id: other.to_string(),
                        kind: None,
                    });
                }
                entry.updated_at = Utc::now();
                upsert_entry(conn, &user_id, &entry)?;
            }
            Ok(())
        })
        .await
    }

    async fn link_typed(&self, subject: &str, target: &str, kind: Option<LinkKind>) -> Result<()> {
        let user_id = self.user_id.clone();
        let subject = subject.to_string();
        let target = target.to_string();
        self.with_conn(move |conn| {
            if get_entry(conn, &user_id, &subject)?.is_none() {
                return Err(anyhow!("entry {subject} not found"));
            }
            if get_entry(conn, &user_id, &target)?.is_none() {
                return Err(anyhow!("entry {target} not found"));
            }
            let mut entry = get_entry(conn, &user_id, &subject)?.unwrap();
            if !entry
                .links
                .iter()
                .any(|l| l.target_id == target && l.kind == kind)
            {
                entry.links.push(Link {
                    target_id: target,
                    kind,
                });
                entry.updated_at = Utc::now();
                upsert_entry(conn, &user_id, &entry)?;
            }
            Ok(())
        })
        .await
    }

    async fn add_task(
        &self,
        path: String,
        tags: Vec<String>,
        content: String,
        pinned: bool,
        task: TaskFields,
    ) -> Result<Entry> {
        let user_id = self.user_id.clone();
        self.with_conn(move |conn| {
            let id = Self::alloc_id(conn, &user_id)?;
            let now = Utc::now();
            let entry = Entry {
                id,
                entry_type: EntryType::Ctx,
                path,
                tags,
                content,
                pinned,
                kind: EntryKind::Task,
                task: Some(task),
                supersedes: None,
                superseded_by: None,
                deletion_reason: None,
                status: EntryStatus::Active,
                links: vec![],
                created_at: now,
                updated_at: now,
                last_accessed: None,
                access_count: 0,
            };
            upsert_entry(conn, &user_id, &entry)?;
            Ok(entry)
        })
        .await
    }

    async fn update_task(&self, id: &str, task: TaskFields) -> Result<Entry> {
        let user_id = self.user_id.clone();
        let id = id.to_string();
        self.with_conn(move |conn| {
            let mut entry =
                get_entry(conn, &user_id, &id)?.ok_or_else(|| anyhow!("task {id} not found"))?;
            if entry.kind != EntryKind::Task {
                return Err(anyhow!("entry {id} is not a task"));
            }
            entry.task = Some(task);
            entry.updated_at = Utc::now();
            upsert_entry(conn, &user_id, &entry)?;
            Ok(entry)
        })
        .await
    }

    async fn delete(&self, id: &str, reason: Option<String>) -> Result<()> {
        let user_id = self.user_id.clone();
        let id = id.to_string();
        self.with_conn(move |conn| {
            let exists: bool = conn
                .query_row(
                    "SELECT 1 FROM memory_entries WHERE user_id = ? AND entry_id = ?",
                    params![user_id, id],
                    |_| Ok(true),
                )
                .unwrap_or(false);
            if !exists {
                return Err(anyhow!("cannot delete {id}: not found"));
            }
            conn.execute(
                "UPDATE memory_entries \
                 SET status = ?, deletion_reason = ?, updated_at = ? \
                 WHERE user_id = ? AND entry_id = ?",
                params![
                    EntryStatus::Tombstoned.as_str(),
                    reason,
                    Utc::now().to_rfc3339(),
                    user_id,
                    id,
                ],
            )?;
            Ok(())
        })
        .await
    }

    async fn get(&self, id: &str) -> Result<Option<Entry>> {
        let user_id = self.user_id.clone();
        let id = id.to_string();
        self.with_conn(move |conn| get_entry(conn, &user_id, &id))
            .await
    }

    async fn recall(
        &self,
        path_prefix: Option<String>,
        tag: Option<String>,
        include_pinned: bool,
        include_superseded: bool,
        limit: Option<i32>,
    ) -> Result<Vec<Entry>> {
        let user_id = self.user_id.clone();
        self.with_conn(move |conn| {
            let mut acc: HashMap<String, Entry> = HashMap::new();

            if include_pinned {
                for e in query_entries(
                    conn,
                    "SELECT * FROM memory_entries \
                     WHERE user_id = ? AND entry_id != ? AND pinned = TRUE",
                    params![user_id, COUNTER_SK],
                )? {
                    acc.insert(e.id.clone(), e);
                }
            }

            if let Some(prefix) = path_prefix.as_ref() {
                let pattern = format!("{prefix}%");
                for e in query_entries(
                    conn,
                    "SELECT * FROM memory_entries \
                     WHERE user_id = ? AND entry_id != ? AND path LIKE ?",
                    params![user_id, COUNTER_SK, pattern],
                )? {
                    merge_keep_newer(&mut acc, e);
                }
            }

            if let Some(t) = tag.as_ref() {
                let needle = json_tag_needle(t);
                for e in query_entries(
                    conn,
                    "SELECT * FROM memory_entries \
                     WHERE user_id = ? AND entry_id != ? AND tags LIKE ?",
                    params![user_id, COUNTER_SK, needle],
                )? {
                    merge_keep_newer(&mut acc, e);
                }
            }

            let mut out = finalize_recall(acc, include_superseded, limit);
            // Record access on hits so decay-weighted ranking has stats.
            if !out.is_empty() {
                let now = Utc::now();
                let now_s = now.to_rfc3339();
                let ids: Vec<String> = out.iter().map(|e| e.id.clone()).collect();
                let placeholders = std::iter::repeat_n("?", ids.len())
                    .collect::<Vec<_>>()
                    .join(",");
                let sql = format!(
                    "UPDATE memory_entries \
                     SET last_accessed = ?, access_count = access_count + 1 \
                     WHERE user_id = ? AND entry_id IN ({placeholders})"
                );
                let mut bound: Vec<&dyn duckdb::ToSql> = Vec::with_capacity(2 + ids.len());
                bound.push(&now_s as &dyn duckdb::ToSql);
                bound.push(&user_id as &dyn duckdb::ToSql);
                for id in &ids {
                    bound.push(id as &dyn duckdb::ToSql);
                }
                conn.execute(&sql, duckdb::params_from_iter(bound.iter().copied()))
                    .ok();
                for e in &mut out {
                    e.last_accessed = Some(now);
                    e.access_count += 1;
                }
            }
            Ok(out)
        })
        .await
    }

    async fn list_all(&self) -> Result<Vec<Entry>> {
        let user_id = self.user_id.clone();
        self.with_conn(move |conn| {
            query_entries(
                conn,
                "SELECT * FROM memory_entries WHERE user_id = ? AND entry_id != ?",
                params![user_id, COUNTER_SK],
            )
        })
        .await
    }

    async fn build_index(&self) -> Result<String> {
        let entries = self.list_all().await?;
        Ok(format_index(&entries))
    }
}

// ---- row <-> Entry ---------------------------------------------------

fn upsert_entry(conn: &Connection, user_id: &str, e: &Entry) -> Result<()> {
    let tags: Vec<String> = e
        .tags
        .iter()
        .map(|t| t.trim_start_matches('@').to_string())
        .collect();
    let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into());
    let linked_json = serde_json::to_string(&e.links).unwrap_or_else(|_| "[]".into());
    let last_accessed_s = e.last_accessed.map(|d| d.to_rfc3339());
    let task_json = e
        .task
        .as_ref()
        .map(|t| serde_json::to_string(t).unwrap_or_else(|_| "{}".into()));
    conn.execute(
        "INSERT INTO memory_entries (\
            user_id, entry_id, entry_type, path, tags, content, \
            pinned, status, supersedes, superseded_by, deletion_reason, \
            linked_to, created_at, updated_at, last_accessed, access_count, \
            kind, task_json\
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (user_id, entry_id) DO UPDATE SET \
            entry_type = EXCLUDED.entry_type, \
            path = EXCLUDED.path, \
            tags = EXCLUDED.tags, \
            content = EXCLUDED.content, \
            pinned = EXCLUDED.pinned, \
            status = EXCLUDED.status, \
            supersedes = EXCLUDED.supersedes, \
            superseded_by = EXCLUDED.superseded_by, \
            deletion_reason = EXCLUDED.deletion_reason, \
            linked_to = EXCLUDED.linked_to, \
            created_at = EXCLUDED.created_at, \
            updated_at = EXCLUDED.updated_at, \
            last_accessed = EXCLUDED.last_accessed, \
            access_count = EXCLUDED.access_count, \
            kind = EXCLUDED.kind, \
            task_json = EXCLUDED.task_json",
        params![
            user_id,
            e.id,
            e.entry_type.as_str(),
            e.path,
            tags_json,
            e.content,
            e.pinned,
            e.status.as_str(),
            e.supersedes,
            e.superseded_by,
            e.deletion_reason,
            linked_json,
            e.created_at.to_rfc3339(),
            e.updated_at.to_rfc3339(),
            last_accessed_s,
            e.access_count as i64,
            e.kind.as_str(),
            task_json,
        ],
    )
    .context("upsert_entry failed")?;
    Ok(())
}

fn get_entry(conn: &Connection, user_id: &str, id: &str) -> Result<Option<Entry>> {
    let mut rows = query_entries(
        conn,
        "SELECT * FROM memory_entries WHERE user_id = ? AND entry_id = ?",
        params![user_id, id],
    )?;
    Ok(rows.pop())
}

fn query_entries(conn: &Connection, sql: &str, p: impl duckdb::Params) -> Result<Vec<Entry>> {
    let mut stmt = conn.prepare(sql).context("prepare failed")?;
    let rows = stmt
        .query_map(p, row_to_entry)
        .context("query_map failed")?;
    let mut out = vec![];
    for r in rows {
        match r? {
            Some(e) => out.push(e),
            None => continue, // counter row sentinel
        }
    }
    Ok(out)
}

fn row_to_entry(row: &duckdb::Row) -> duckdb::Result<Option<Entry>> {
    let id: String = row.get("entry_id")?;
    if id == COUNTER_SK {
        return Ok(None);
    }
    let entry_type_s: Option<String> = row.get("entry_type")?;
    let path: Option<String> = row.get("path")?;
    let tags_json: Option<String> = row.get("tags")?;
    let content: Option<String> = row.get("content")?;
    let pinned: Option<bool> = row.get("pinned")?;
    let status_s: Option<String> = row.get("status")?;
    let supersedes: Option<String> = row.get("supersedes")?;
    let superseded_by: Option<String> = row.get("superseded_by")?;
    let deletion_reason: Option<String> = row.get("deletion_reason")?;
    let linked_json: Option<String> = row.get("linked_to")?;
    let created_at_s: Option<String> = row.get("created_at")?;
    let updated_at_s: Option<String> = row.get("updated_at")?;
    let last_accessed_s: Option<String> = row.get("last_accessed").ok().flatten();
    let access_count: i64 = row
        .get::<_, Option<i64>>("access_count")
        .ok()
        .flatten()
        .unwrap_or(0);
    let kind_s: Option<String> = row.get("kind").ok().flatten();
    let task_json_s: Option<String> = row.get("task_json").ok().flatten();

    let entry_type =
        EntryType::parse(entry_type_s.as_deref().unwrap_or("fact")).unwrap_or(EntryType::Fact);
    let status = status_s
        .as_deref()
        .map(|s| EntryStatus::parse(s).unwrap_or_default())
        .unwrap_or_default();

    let tags = tags_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
        .unwrap_or_default();
    let links: Vec<Link> = linked_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<Vec<Link>>(s).ok())
        .unwrap_or_default();

    let parse_dt = |s: Option<String>| -> DateTime<Utc> {
        s.as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(Utc::now)
    };
    let created_at = parse_dt(created_at_s);
    let updated_at = parse_dt(updated_at_s);
    let last_accessed = last_accessed_s
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc));

    Ok(Some(Entry {
        id,
        entry_type,
        path: path.unwrap_or_default(),
        tags,
        content: content.unwrap_or_default(),
        pinned: pinned.unwrap_or(false),
        kind: kind_s
            .as_deref()
            .map(|s| EntryKind::parse(s).unwrap_or_default())
            .unwrap_or_default(),
        task: task_json_s
            .as_deref()
            .and_then(|s| serde_json::from_str::<TaskFields>(s).ok()),
        supersedes,
        superseded_by,
        deletion_reason,
        status,
        links,
        created_at,
        updated_at,
        last_accessed,
        access_count: access_count.max(0) as u64,
    }))
}

fn find_conflicts(
    conn: &Connection,
    user_id: &str,
    path: &str,
    tags: &[String],
) -> Result<Vec<Entry>> {
    let mut acc: HashMap<String, Entry> = HashMap::new();
    for e in query_entries(
        conn,
        "SELECT * FROM memory_entries \
         WHERE user_id = ? AND entry_id != ? AND path = ? AND status = 'active'",
        params![user_id, COUNTER_SK, path],
    )? {
        acc.insert(e.id.clone(), e);
    }
    for tag in tags {
        let needle = json_tag_needle(tag);
        for e in query_entries(
            conn,
            "SELECT * FROM memory_entries \
             WHERE user_id = ? AND entry_id != ? \
             AND tags LIKE ? AND status = 'active'",
            params![user_id, COUNTER_SK, needle],
        )? {
            acc.entry(e.id.clone()).or_insert(e);
        }
    }
    Ok(acc.into_values().collect())
}

/// LIKE pattern that matches the JSON-encoded form of a single tag —
/// `"tag"` (quoted) so `"foo"` doesn't match a `"foobar"` substring.
/// We escape `%`, `_`, and `\` and `"` characters in the tag itself; the
/// surrounding `%` are wildcards.
fn json_tag_needle(tag: &str) -> String {
    let normalized = tag.trim_start_matches('@');
    let escaped = normalized
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
        .replace('"', "\\\"");
    format!("%\"{escaped}\"%")
}

fn merge_keep_newer(acc: &mut HashMap<String, Entry>, e: Entry) {
    match acc.get(&e.id) {
        Some(existing) if existing.updated_at >= e.updated_at => {}
        _ => {
            acc.insert(e.id.clone(), e);
        }
    }
}
