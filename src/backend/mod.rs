//! Persistence backend abstraction.
//!
//! Two implementations ship today:
//!   - `dynamo`  — AWS DynamoDB (production-grade, requires AWS credentials).
//!   - `duckdb`  — local file-backed (free, single-process, good for dev).
//!
//! Selection happens in `main.rs` via `MEMORY_BACKEND={dynamo|duckdb}`.

use crate::types::{Entry, EntryType, LinkKind, TaskFields, UpdatableField};
use anyhow::Result;
use async_trait::async_trait;

pub mod duckdb;
pub mod dynamo;

#[async_trait]
pub trait MemoryBackend: Send + Sync {
    async fn add(
        &self,
        entry_type: EntryType,
        path: String,
        tags: Vec<String>,
        content: String,
        pinned: bool,
    ) -> Result<(Entry, Vec<Entry>)>;

    async fn supersede(
        &self,
        old_id: String,
        entry_type: EntryType,
        path: String,
        tags: Vec<String>,
        content: String,
        pinned: bool,
    ) -> Result<Entry>;

    async fn update_field(
        &self,
        id: &str,
        field: UpdatableField,
        value: serde_json::Value,
    ) -> Result<Entry>;

    async fn link(&self, a: &str, b: &str) -> Result<()>;

    /// Typed, directional link: subject → target. `kind = None` reads as a
    /// plain association (same as `link`). Idempotent: a duplicate
    /// (target_id, kind) is a no-op.
    async fn link_typed(&self, subject: &str, target: &str, kind: Option<LinkKind>) -> Result<()>;

    /// Add a task. Persists `kind = Task` and `task = Some(fields)`.
    /// Path/tags/content/pinned mirror `add` and feed the same recall.
    async fn add_task(
        &self,
        path: String,
        tags: Vec<String>,
        content: String,
        pinned: bool,
        task: TaskFields,
    ) -> Result<Entry>;

    /// Replace the entire task block on an existing task entry. Bumps
    /// `updated_at`. Caller is responsible for not blowing away fields
    /// it doesn't intend to change (read-modify-write).
    async fn update_task(&self, id: &str, task: TaskFields) -> Result<Entry>;

    async fn delete(&self, id: &str, reason: Option<String>) -> Result<()>;

    async fn get(&self, id: &str) -> Result<Option<Entry>>;

    async fn recall(
        &self,
        path_prefix: Option<String>,
        tag: Option<String>,
        include_pinned: bool,
        include_superseded: bool,
        limit: Option<i32>,
    ) -> Result<Vec<Entry>>;

    async fn list_all(&self) -> Result<Vec<Entry>>;

    async fn build_index(&self) -> Result<String>;
}

/// Shared post-processing for `recall` results: dedup-merge by id keeping
/// newer `updated_at`, filter by status, sort by decay-weighted score
/// (pinned desc → score desc → path asc → id asc), optionally truncate.
/// Backends populate `acc` from their own queries; this finalizes into
/// the wire-format ordering the prompt protocol expects.
pub(crate) fn finalize_recall(
    acc: std::collections::HashMap<String, Entry>,
    include_superseded: bool,
    limit: Option<i32>,
) -> Vec<Entry> {
    use crate::types::EntryStatus;
    let now = chrono::Utc::now();
    let mut scored: Vec<(f64, Entry)> = acc
        .into_values()
        .filter(|e| match e.status {
            EntryStatus::Active => true,
            EntryStatus::Superseded | EntryStatus::Tombstoned => include_superseded,
        })
        .map(|e| (rank_score(&e, now), e))
        .collect();
    scored.sort_by(|(sa, a), (sb, b)| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| sb.partial_cmp(sa).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut out: Vec<Entry> = scored.into_iter().map(|(_, e)| e).collect();
    if let Some(n) = limit {
        out.truncate(n as usize);
    }
    out
}

/// Decay-weighted relevance score: `recency_decay × log(access_count + e)`.
///
/// Recency uses `last_accessed`, falling back to `updated_at`. Half-life
/// is 30 days (loosely "a month-old untouched memory is half as salient
/// as today's"). Access count is logarithmic so a memory hit 100× isn't
/// 100× more salient than one hit twice.
fn rank_score(e: &Entry, now: chrono::DateTime<chrono::Utc>) -> f64 {
    const HALF_LIFE_DAYS: f64 = 30.0;
    let ts = e.last_accessed.unwrap_or(e.updated_at);
    let age_days = (now - ts).num_seconds() as f64 / 86_400.0;
    let recency = 0.5_f64.powf(age_days.max(0.0) / HALF_LIFE_DAYS);
    let popularity = ((e.access_count as f64) + std::f64::consts::E).ln();
    recency * popularity
}

/// Shared TOC builder: backends produce `list_all`, this groups & formats.
pub(crate) fn format_index(entries: &[Entry]) -> String {
    let mut by_path: std::collections::BTreeMap<String, Vec<&Entry>> =
        std::collections::BTreeMap::new();
    for e in entries {
        by_path.entry(e.path.clone()).or_default().push(e);
    }
    let mut lines = vec![];
    for (path, group) in by_path {
        let ids: Vec<&str> = group.iter().map(|e| e.id.as_str()).collect();
        let lo = ids.iter().min().copied().unwrap_or("?");
        let hi = ids.iter().max().copied().unwrap_or("?");
        let summary = group
            .first()
            .map(|e| short(&e.content, 60))
            .unwrap_or_default();
        let id_range = if lo == hi {
            lo.to_string()
        } else {
            format!("{lo}-{hi}")
        };
        lines.push(format!(
            "{path:<28} ({n}): {id_range:<14} — {summary}",
            n = group.len(),
        ));
    }
    lines.join("\n")
}

fn short(s: &str, n: usize) -> String {
    if s.len() <= n {
        s.to_string()
    } else {
        format!("{}…", &s[..n.min(s.len())])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Entry, EntryKind, EntryStatus, EntryType};
    use chrono::TimeZone;
    use std::collections::HashMap;

    fn mk_entry(id: &str, path: &str, created: chrono::DateTime<chrono::Utc>) -> Entry {
        Entry {
            id: id.into(),
            entry_type: EntryType::Fact,
            path: path.into(),
            tags: vec![],
            content: format!("content for {id}"),
            pinned: false,
            kind: EntryKind::Note,
            task: None,
            supersedes: None,
            superseded_by: None,
            deletion_reason: None,
            status: EntryStatus::Active,
            links: vec![],
            created_at: created,
            updated_at: created,
            last_accessed: None,
            access_count: 0,
        }
    }

    #[test]
    fn rank_score_decays_with_age() {
        let now = chrono::Utc.with_ymd_and_hms(2026, 4, 26, 0, 0, 0).unwrap();
        let fresh = mk_entry("M1", "p", now);
        let old = mk_entry("M2", "p", now - chrono::Duration::days(60));
        assert!(rank_score(&fresh, now) > rank_score(&old, now));
    }

    #[test]
    fn rank_score_half_life_is_30_days() {
        let now = chrono::Utc.with_ymd_and_hms(2026, 4, 26, 0, 0, 0).unwrap();
        let today = mk_entry("M1", "p", now);
        let mut month = mk_entry("M2", "p", now);
        month.updated_at = now - chrono::Duration::days(30);
        let s_today = rank_score(&today, now);
        let s_month = rank_score(&month, now);
        let ratio = s_month / s_today;
        assert!((ratio - 0.5).abs() < 0.01, "ratio = {ratio}");
    }

    #[test]
    fn rank_score_popularity_is_logarithmic() {
        let now = chrono::Utc.with_ymd_and_hms(2026, 4, 26, 0, 0, 0).unwrap();
        let mut a = mk_entry("M1", "p", now);
        a.access_count = 1;
        let mut b = mk_entry("M2", "p", now);
        b.access_count = 100;
        let ratio = rank_score(&b, now) / rank_score(&a, now);
        assert!(ratio < 5.0, "popularity not logarithmic: ratio = {ratio}");
        assert!(ratio > 1.0);
    }

    #[test]
    fn finalize_recall_sorts_pinned_first() {
        let now = chrono::Utc.with_ymd_and_hms(2026, 4, 26, 0, 0, 0).unwrap();
        let mut acc = HashMap::new();
        let mut pinned = mk_entry("M2", "p", now);
        pinned.pinned = true;
        acc.insert("M1".into(), mk_entry("M1", "p", now));
        acc.insert("M2".into(), pinned);
        let out = finalize_recall(acc, false, None);
        assert_eq!(out[0].id, "M2");
        assert_eq!(out[1].id, "M1");
    }

    #[test]
    fn finalize_recall_excludes_superseded_by_default() {
        let now = chrono::Utc.with_ymd_and_hms(2026, 4, 26, 0, 0, 0).unwrap();
        let mut acc = HashMap::new();
        let mut sup = mk_entry("M2", "p", now);
        sup.status = EntryStatus::Superseded;
        acc.insert("M1".into(), mk_entry("M1", "p", now));
        acc.insert("M2".into(), sup);
        let out = finalize_recall(acc, false, None);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "M1");
    }

    #[test]
    fn finalize_recall_includes_superseded_when_requested() {
        let now = chrono::Utc.with_ymd_and_hms(2026, 4, 26, 0, 0, 0).unwrap();
        let mut acc = HashMap::new();
        let mut sup = mk_entry("M2", "p", now);
        sup.status = EntryStatus::Superseded;
        acc.insert("M1".into(), mk_entry("M1", "p", now));
        acc.insert("M2".into(), sup);
        let out = finalize_recall(acc, true, None);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn finalize_recall_truncates_to_limit() {
        let now = chrono::Utc.with_ymd_and_hms(2026, 4, 26, 0, 0, 0).unwrap();
        let mut acc = HashMap::new();
        for i in 0..5 {
            let e = mk_entry(&format!("M{i}"), "p", now);
            acc.insert(e.id.clone(), e);
        }
        let out = finalize_recall(acc, false, Some(2));
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn format_index_groups_by_path() {
        let now = chrono::Utc.with_ymd_and_hms(2026, 4, 26, 0, 0, 0).unwrap();
        let entries = vec![
            mk_entry("M1", "work.a", now),
            mk_entry("M2", "work.a", now),
            mk_entry("M3", "work.b", now),
        ];
        let idx = format_index(&entries);
        assert!(idx.contains("work.a"));
        assert!(idx.contains("work.b"));
        assert!(idx.contains("M1-M2"), "expected id range, got: {idx}");
    }
}
