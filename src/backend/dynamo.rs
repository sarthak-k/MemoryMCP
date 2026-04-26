//! DynamoDB-backed memory store.
//!
//! Schema (single-table, per-user partitioning):
//!
//!   Table: $MEMORY_TABLE_NAME
//!     PK: user_id   (S)
//!     SK: entry_id  (S, e.g. "M042" or "__counter__")
//!     attrs: entry_type, path, tags (SS), date_ym, content, pinned (BOOL),
//!            supersedes, linked_to (SS), created_at, updated_at
//!
//!   GSI: path-index
//!     PK: user_id (S)
//!     SK: path    (S)         <- enables `begins_with` for path-prefix recall
//!
//! ID assignment uses an atomic counter row (`entry_id = "__counter__"`)
//! incremented via UpdateItem ADD, returning the new value.

use crate::backend::{finalize_recall, format_index, MemoryBackend};
use crate::types::{
    Entry, EntryKind, EntryStatus, EntryType, Link, LinkKind, TaskFields, UpdatableField,
};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use aws_sdk_dynamodb::{
    types::{AttributeValue, ReturnValue},
    Client,
};
use chrono::{DateTime, Utc};
use std::collections::HashMap;

const COUNTER_SK: &str = "__counter__";
const PATH_INDEX: &str = "path-index";

#[derive(Clone)]
pub struct DynamoBackend {
    client: Client,
    table: String,
    user_id: String,
}

impl DynamoBackend {
    pub fn new(client: Client, table: String, user_id: String) -> Self {
        Self {
            client,
            table,
            user_id,
        }
    }

    async fn next_id(&self) -> Result<String> {
        let resp = self
            .client
            .update_item()
            .table_name(&self.table)
            .key("user_id", AttributeValue::S(self.user_id.clone()))
            .key("entry_id", AttributeValue::S(COUNTER_SK.into()))
            .update_expression("SET next_id = if_not_exists(next_id, :zero) + :one")
            .expression_attribute_values(":zero", AttributeValue::N("0".into()))
            .expression_attribute_values(":one", AttributeValue::N("1".into()))
            .return_values(ReturnValue::UpdatedNew)
            .send()
            .await
            .context("counter UpdateItem failed")?;

        let n = resp
            .attributes()
            .and_then(|a| a.get("next_id"))
            .and_then(|v| v.as_n().ok())
            .ok_or_else(|| anyhow!("counter did not return next_id"))?
            .parse::<u64>()
            .context("counter value is not numeric")?;

        Ok(format!("M{:03}", n))
    }

    async fn find_conflict_candidates(&self, path: &str, tags: &[String]) -> Result<Vec<Entry>> {
        let mut acc: HashMap<String, Entry> = HashMap::new();
        for e in self.query_by_path_prefix(path).await? {
            if e.path == path && matches!(e.status, EntryStatus::Active) {
                acc.insert(e.id.clone(), e);
            }
        }
        for tag in tags {
            for e in self.query_by_tag(tag).await? {
                if matches!(e.status, EntryStatus::Active) {
                    acc.entry(e.id.clone()).or_insert(e);
                }
            }
        }
        Ok(acc.into_values().collect())
    }

    async fn mark_superseded(&self, old_id: &str, new_id: &str) -> Result<()> {
        self.client
            .update_item()
            .table_name(&self.table)
            .key("user_id", AttributeValue::S(self.user_id.clone()))
            .key("entry_id", AttributeValue::S(old_id.into()))
            .update_expression("SET #s = :s, superseded_by = :nid, updated_at = :u")
            .expression_attribute_names("#s", "status")
            .expression_attribute_values(
                ":s",
                AttributeValue::S(EntryStatus::Superseded.as_str().into()),
            )
            .expression_attribute_values(":nid", AttributeValue::S(new_id.into()))
            .expression_attribute_values(":u", AttributeValue::S(Utc::now().to_rfc3339()))
            .send()
            .await
            .context("mark_superseded UpdateItem failed")?;
        Ok(())
    }

    async fn put(&self, entry: &Entry) -> Result<()> {
        self.client
            .put_item()
            .table_name(&self.table)
            .set_item(Some(entry_to_item(entry, &self.user_id)))
            .send()
            .await
            .context("PutItem failed")?;
        Ok(())
    }

    async fn scan_pinned(&self) -> Result<Vec<Entry>> {
        let resp = self
            .client
            .query()
            .table_name(&self.table)
            .key_condition_expression("user_id = :u AND begins_with(entry_id, :m)")
            .expression_attribute_values(":u", AttributeValue::S(self.user_id.clone()))
            .expression_attribute_values(":m", AttributeValue::S("M".into()))
            .filter_expression("pinned = :t")
            .expression_attribute_values(":t", AttributeValue::Bool(true))
            .send()
            .await
            .context("scan_pinned Query failed")?;
        items_to_entries(resp.items())
    }

    async fn query_by_path_prefix(&self, prefix: &str) -> Result<Vec<Entry>> {
        let resp = self
            .client
            .query()
            .table_name(&self.table)
            .index_name(PATH_INDEX)
            .key_condition_expression("user_id = :u AND begins_with(#p, :prefix)")
            .expression_attribute_names("#p", "path")
            .expression_attribute_values(":u", AttributeValue::S(self.user_id.clone()))
            .expression_attribute_values(":prefix", AttributeValue::S(prefix.into()))
            .send()
            .await
            .context("path-index Query failed")?;
        items_to_entries(resp.items())
    }

    async fn query_by_tag(&self, tag: &str) -> Result<Vec<Entry>> {
        let normalized = tag.trim_start_matches('@').to_string();
        let resp = self
            .client
            .query()
            .table_name(&self.table)
            .key_condition_expression("user_id = :u AND begins_with(entry_id, :m)")
            .expression_attribute_values(":u", AttributeValue::S(self.user_id.clone()))
            .expression_attribute_values(":m", AttributeValue::S("M".into()))
            .filter_expression("contains(tags, :t)")
            .expression_attribute_values(":t", AttributeValue::S(normalized))
            .send()
            .await
            .context("query_by_tag failed")?;
        items_to_entries(resp.items())
    }
}

#[async_trait]
impl MemoryBackend for DynamoBackend {
    async fn add(
        &self,
        entry_type: EntryType,
        path: String,
        tags: Vec<String>,
        content: String,
        pinned: bool,
    ) -> Result<(Entry, Vec<Entry>)> {
        let conflicts = self.find_conflict_candidates(&path, &tags).await?;
        let now = Utc::now();
        let entry = Entry {
            id: self.next_id().await?,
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
        self.put(&entry).await?;
        Ok((entry, conflicts))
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
        let _old = self
            .get(&old_id)
            .await?
            .ok_or_else(|| anyhow!("cannot supersede {old_id}: not found"))?;

        let now = Utc::now();
        let new = Entry {
            id: self.next_id().await?,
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
        self.put(&new).await?;
        self.mark_superseded(&old_id, &new.id).await?;
        Ok(new)
    }

    async fn update_field(
        &self,
        id: &str,
        field: UpdatableField,
        value: serde_json::Value,
    ) -> Result<Entry> {
        let mut entry = self
            .get(id)
            .await?
            .ok_or_else(|| anyhow!("entry {id} not found"))?;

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
        self.put(&entry).await?;
        Ok(entry)
    }

    async fn link(&self, a: &str, b: &str) -> Result<()> {
        for (subj, other) in [(a, b), (b, a)] {
            let mut entry = self
                .get(subj)
                .await?
                .ok_or_else(|| anyhow!("entry {subj} not found"))?;
            if !entry.links.iter().any(|l| l.target_id == other) {
                entry.links.push(Link {
                    target_id: other.to_string(),
                    kind: None,
                });
                entry.updated_at = Utc::now();
                self.put(&entry).await?;
            }
        }
        Ok(())
    }

    async fn link_typed(&self, subject: &str, target: &str, kind: Option<LinkKind>) -> Result<()> {
        let _ = self
            .get(target)
            .await?
            .ok_or_else(|| anyhow!("entry {target} not found"))?;
        let mut entry = self
            .get(subject)
            .await?
            .ok_or_else(|| anyhow!("entry {subject} not found"))?;
        if !entry
            .links
            .iter()
            .any(|l| l.target_id == target && l.kind == kind)
        {
            entry.links.push(Link {
                target_id: target.to_string(),
                kind,
            });
            entry.updated_at = Utc::now();
            self.put(&entry).await?;
        }
        Ok(())
    }

    async fn add_task(
        &self,
        path: String,
        tags: Vec<String>,
        content: String,
        pinned: bool,
        task: TaskFields,
    ) -> Result<Entry> {
        let now = Utc::now();
        let entry = Entry {
            id: self.next_id().await?,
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
        self.put(&entry).await?;
        Ok(entry)
    }

    async fn update_task(&self, id: &str, task: TaskFields) -> Result<Entry> {
        let mut entry = self
            .get(id)
            .await?
            .ok_or_else(|| anyhow!("task {id} not found"))?;
        if entry.kind != EntryKind::Task {
            return Err(anyhow!("entry {id} is not a task"));
        }
        entry.task = Some(task);
        entry.updated_at = Utc::now();
        self.put(&entry).await?;
        Ok(entry)
    }

    async fn delete(&self, id: &str, reason: Option<String>) -> Result<()> {
        let _entry = self
            .get(id)
            .await?
            .ok_or_else(|| anyhow!("cannot delete {id}: not found"))?;

        let mut update = self
            .client
            .update_item()
            .table_name(&self.table)
            .key("user_id", AttributeValue::S(self.user_id.clone()))
            .key("entry_id", AttributeValue::S(id.into()))
            .expression_attribute_names("#s", "status")
            .expression_attribute_values(
                ":s",
                AttributeValue::S(EntryStatus::Tombstoned.as_str().into()),
            )
            .expression_attribute_values(":u", AttributeValue::S(Utc::now().to_rfc3339()));

        if let Some(r) = reason {
            update = update
                .update_expression("SET #s = :s, deletion_reason = :r, updated_at = :u")
                .expression_attribute_values(":r", AttributeValue::S(r));
        } else {
            update = update.update_expression("SET #s = :s, updated_at = :u");
        }

        update.send().await.context("tombstone UpdateItem failed")?;
        Ok(())
    }

    async fn get(&self, id: &str) -> Result<Option<Entry>> {
        let resp = self
            .client
            .get_item()
            .table_name(&self.table)
            .key("user_id", AttributeValue::S(self.user_id.clone()))
            .key("entry_id", AttributeValue::S(id.into()))
            .send()
            .await
            .context("GetItem failed")?;
        match resp.item {
            Some(item) => Ok(Some(entry_from_item(&item)?)),
            None => Ok(None),
        }
    }

    async fn recall(
        &self,
        path_prefix: Option<String>,
        tag: Option<String>,
        include_pinned: bool,
        include_superseded: bool,
        limit: Option<i32>,
    ) -> Result<Vec<Entry>> {
        let mut acc: HashMap<String, Entry> = HashMap::new();

        if include_pinned {
            for e in self.scan_pinned().await? {
                acc.insert(e.id.clone(), e);
            }
        }

        if let Some(prefix) = path_prefix.as_ref() {
            for e in self.query_by_path_prefix(prefix).await? {
                merge_keep_newer(&mut acc, e);
            }
        }

        if let Some(t) = tag.as_ref() {
            for e in self.query_by_tag(t).await? {
                merge_keep_newer(&mut acc, e);
            }
        }

        let mut out = finalize_recall(acc, include_superseded, limit);
        if !out.is_empty() {
            let now = Utc::now();
            let now_s = now.to_rfc3339();
            for e in &mut out {
                let _ = self
                    .client
                    .update_item()
                    .table_name(&self.table)
                    .key("user_id", AttributeValue::S(self.user_id.clone()))
                    .key("entry_id", AttributeValue::S(e.id.clone()))
                    .update_expression(
                        "SET last_accessed = :la \
                         ADD access_count :one",
                    )
                    .expression_attribute_values(":la", AttributeValue::S(now_s.clone()))
                    .expression_attribute_values(":one", AttributeValue::N("1".into()))
                    .send()
                    .await;
                e.last_accessed = Some(now);
                e.access_count += 1;
            }
        }
        Ok(out)
    }

    async fn list_all(&self) -> Result<Vec<Entry>> {
        let mut out = vec![];
        let mut last_key: Option<HashMap<String, AttributeValue>> = None;
        loop {
            let mut q = self
                .client
                .query()
                .table_name(&self.table)
                .key_condition_expression("user_id = :u AND begins_with(entry_id, :m)")
                .expression_attribute_values(":u", AttributeValue::S(self.user_id.clone()))
                .expression_attribute_values(":m", AttributeValue::S("M".into()));
            if let Some(k) = last_key.take() {
                q = q.set_exclusive_start_key(Some(k));
            }
            let resp = q.send().await.context("list_all Query failed")?;
            out.extend(items_to_entries(resp.items())?);
            match resp.last_evaluated_key {
                Some(k) if !k.is_empty() => last_key = Some(k),
                _ => break,
            }
        }
        Ok(out)
    }

    async fn build_index(&self) -> Result<String> {
        let entries = self.list_all().await?;
        Ok(format_index(&entries))
    }
}

// ---- DDB <-> Entry conversions ---------------------------------------

fn entry_to_item(entry: &Entry, user_id: &str) -> HashMap<String, AttributeValue> {
    let mut item = HashMap::new();
    item.insert("user_id".into(), AttributeValue::S(user_id.into()));
    item.insert("entry_id".into(), AttributeValue::S(entry.id.clone()));
    item.insert(
        "entry_type".into(),
        AttributeValue::S(entry.entry_type.as_str().into()),
    );
    item.insert("path".into(), AttributeValue::S(entry.path.clone()));
    if !entry.tags.is_empty() {
        let normalized: Vec<String> = entry
            .tags
            .iter()
            .map(|t| t.trim_start_matches('@').to_string())
            .collect();
        item.insert("tags".into(), AttributeValue::Ss(normalized));
    }
    item.insert("content".into(), AttributeValue::S(entry.content.clone()));
    item.insert("pinned".into(), AttributeValue::Bool(entry.pinned));
    item.insert(
        "status".into(),
        AttributeValue::S(entry.status.as_str().into()),
    );
    if let Some(s) = &entry.supersedes {
        item.insert("supersedes".into(), AttributeValue::S(s.clone()));
    }
    if let Some(s) = &entry.superseded_by {
        item.insert("superseded_by".into(), AttributeValue::S(s.clone()));
    }
    if let Some(r) = &entry.deletion_reason {
        item.insert("deletion_reason".into(), AttributeValue::S(r.clone()));
    }
    if !entry.links.is_empty() {
        let json = serde_json::to_string(&entry.links).unwrap_or_else(|_| "[]".into());
        item.insert("links".into(), AttributeValue::S(json));
    }
    item.insert(
        "created_at".into(),
        AttributeValue::S(entry.created_at.to_rfc3339()),
    );
    item.insert(
        "updated_at".into(),
        AttributeValue::S(entry.updated_at.to_rfc3339()),
    );
    if let Some(la) = &entry.last_accessed {
        item.insert("last_accessed".into(), AttributeValue::S(la.to_rfc3339()));
    }
    item.insert(
        "access_count".into(),
        AttributeValue::N(entry.access_count.to_string()),
    );
    item.insert("kind".into(), AttributeValue::S(entry.kind.as_str().into()));
    if let Some(task) = &entry.task {
        let json = serde_json::to_string(task).unwrap_or_else(|_| "{}".into());
        item.insert("task".into(), AttributeValue::S(json));
    }
    item
}

fn entry_from_item(item: &HashMap<String, AttributeValue>) -> Result<Entry> {
    Ok(Entry {
        id: get_s(item, "entry_id")?,
        entry_type: EntryType::parse(&get_s(item, "entry_type")?)?,
        path: get_s(item, "path")?,
        tags: get_ss(item, "tags").unwrap_or_default(),
        content: get_s(item, "content")?,
        pinned: item
            .get("pinned")
            .and_then(|v| v.as_bool().ok().copied())
            .unwrap_or(false),
        supersedes: item.get("supersedes").and_then(|v| v.as_s().ok().cloned()),
        superseded_by: item
            .get("superseded_by")
            .and_then(|v| v.as_s().ok().cloned()),
        deletion_reason: item
            .get("deletion_reason")
            .and_then(|v| v.as_s().ok().cloned()),
        status: item
            .get("status")
            .and_then(|v| v.as_s().ok())
            .map(|s| EntryStatus::parse(s).unwrap_or_default())
            .unwrap_or_default(),
        kind: item
            .get("kind")
            .and_then(|v| v.as_s().ok())
            .map(|s| EntryKind::parse(s).unwrap_or_default())
            .unwrap_or_default(),
        task: item
            .get("task")
            .and_then(|v| v.as_s().ok())
            .and_then(|s| serde_json::from_str::<TaskFields>(s).ok()),
        links: read_links(item),
        created_at: parse_dt(item, "created_at")?,
        updated_at: parse_dt(item, "updated_at")?,
        last_accessed: item
            .get("last_accessed")
            .and_then(|v| v.as_s().ok())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc)),
        access_count: item
            .get("access_count")
            .and_then(|v| v.as_n().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0),
    })
}

/// Read links from either the new JSON `links` column or the legacy `linked_to`
/// String Set (which only carried target IDs, no kind).
fn read_links(item: &HashMap<String, AttributeValue>) -> Vec<Link> {
    if let Some(av) = item.get("links") {
        if let Ok(s) = av.as_s() {
            if let Ok(v) = serde_json::from_str::<Vec<Link>>(s) {
                return v;
            }
        }
    }
    get_ss(item, "linked_to")
        .unwrap_or_default()
        .into_iter()
        .map(|target_id| Link {
            target_id,
            kind: None,
        })
        .collect()
}

fn parse_dt(item: &HashMap<String, AttributeValue>, key: &str) -> Result<DateTime<Utc>> {
    let s = get_s(item, key)?;
    DateTime::parse_from_rfc3339(&s)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| anyhow!("field `{key}` not RFC3339: {e}"))
}

fn get_s(item: &HashMap<String, AttributeValue>, key: &str) -> Result<String> {
    item.get(key)
        .with_context(|| format!("missing field `{key}`"))?
        .as_s()
        .map_err(|_| anyhow!("field `{key}` is not a string"))
        .cloned()
}

fn get_ss(item: &HashMap<String, AttributeValue>, key: &str) -> Option<Vec<String>> {
    item.get(key).and_then(|v| v.as_ss().ok().cloned())
}

fn items_to_entries(items: &[HashMap<String, AttributeValue>]) -> Result<Vec<Entry>> {
    items
        .iter()
        .filter(|i| {
            i.get("entry_id")
                .and_then(|v| v.as_s().ok())
                .map(|s| s.as_str() != COUNTER_SK)
                .unwrap_or(true)
        })
        .map(entry_from_item)
        .collect()
}

fn merge_keep_newer(acc: &mut HashMap<String, Entry>, e: Entry) {
    match acc.get(&e.id) {
        Some(existing) if existing.updated_at >= e.updated_at => {}
        _ => {
            acc.insert(e.id.clone(), e);
        }
    }
}
