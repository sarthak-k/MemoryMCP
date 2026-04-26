//! Domain types — backend-agnostic.
//!
//! The Entry struct mirrors the v2 prompt notation:
//!   ID / type / path / tags / date / content
//! plus a `pinned` flag (the `pin·` modifier) and lineage metadata.

use anyhow::{anyhow, Result};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum EntryType {
    Pref,
    Fact,
    Fix,
    Ctx,
}

impl EntryType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pref => "pref",
            Self::Fact => "fact",
            Self::Fix => "fix",
            Self::Ctx => "ctx",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "pref" => Ok(Self::Pref),
            "fact" => Ok(Self::Fact),
            "fix" => Ok(Self::Fix),
            "ctx" => Ok(Self::Ctx),
            other => Err(anyhow!("invalid entry type: {other}")),
        }
    }
}

/// Lifecycle state for an entry. Soft-delete model: superseded and tombstoned
/// rows are retained for audit and excluded from default recall.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum EntryStatus {
    #[default]
    Active,
    Superseded,
    Tombstoned,
}

impl EntryStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Superseded => "superseded",
            Self::Tombstoned => "tombstoned",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "active" => Ok(Self::Active),
            "superseded" => Ok(Self::Superseded),
            "tombstoned" => Ok(Self::Tombstoned),
            other => Err(anyhow!("invalid entry status: {other}")),
        }
    }
}

/// Discriminator for the unified entry table. Notes carry only the base
/// `Entry` fields; tasks additionally populate `Entry.task`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    #[default]
    Note,
    Task,
}

impl EntryKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Task => "task",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "note" => Ok(Self::Note),
            "task" => Ok(Self::Task),
            other => Err(anyhow!("invalid entry kind: {other}")),
        }
    }
}

/// Lifecycle of a task. Inbox = newly captured, not yet placed; Active =
/// in flight; Waiting = blocked on someone else; Done/Dropped = terminal.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    #[default]
    Inbox,
    Active,
    Waiting,
    Done,
    Dropped,
}

impl TaskStatus {
    #[allow(dead_code)] // symmetric with parse(); used by future surface code
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Active => "active",
            Self::Waiting => "waiting",
            Self::Done => "done",
            Self::Dropped => "dropped",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "inbox" => Ok(Self::Inbox),
            "active" => Ok(Self::Active),
            "waiting" => Ok(Self::Waiting),
            "done" => Ok(Self::Done),
            "dropped" => Ok(Self::Dropped),
            other => Err(anyhow!("invalid task status: {other}")),
        }
    }
}

/// Who the task is for. Drives both urgency (external party flips it) and
/// importance (Customer/Manager/Spouse weight high). `Other` keeps the
/// enum closed; pair with `stakeholder_name` for free-form disambiguation.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Stakeholder {
    #[serde(rename = "self")]
    Myself,
    Spouse,
    Manager,
    Customer,
    Team,
    Other,
}

impl Stakeholder {
    #[allow(dead_code)] // symmetric with parse(); used by future surface code
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Myself => "self",
            Self::Spouse => "spouse",
            Self::Manager => "manager",
            Self::Customer => "customer",
            Self::Team => "team",
            Self::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "self" | "myself" => Ok(Self::Myself),
            "spouse" => Ok(Self::Spouse),
            "manager" => Ok(Self::Manager),
            "customer" => Ok(Self::Customer),
            "team" => Ok(Self::Team),
            "other" => Ok(Self::Other),
            other => Err(anyhow!("invalid stakeholder: {other}")),
        }
    }

    /// Importance weight on a 0-1 scale. Customer/Manager/Spouse weighted
    /// high per the mere-urgency-effect mitigation in the design doc.
    pub fn importance_weight(&self) -> f32 {
        match self {
            Self::Customer | Self::Manager | Self::Spouse => 0.8,
            Self::Team => 0.55,
            Self::Other => 0.5,
            Self::Myself => 0.35,
        }
    }
}

/// Reversibility of acting on the task. Usually inferred (path-based or
/// stakeholder-based); allowed as an explicit override.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Reversibility {
    Reversible,
    Costly,
    Irreversible,
}

/// Eisenhower quadrant: (urgent?, important?) → action verb.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Quadrant {
    /// Urgent + Important
    Do,
    /// Important + Not urgent
    Schedule,
    /// Urgent + Not important
    Delegate,
    /// Neither
    Delete,
}

impl Quadrant {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Do => "do",
            Self::Schedule => "schedule",
            Self::Delegate => "delegate",
            Self::Delete => "delete",
        }
    }
}

/// Threshold below which the importance weight tips a task into "not
/// important". Customer/Manager/Spouse (0.8), Team (0.55), Other (0.5)
/// all clear it; Myself (0.35) does not — so personal-only tasks need a
/// `goal_link` to be flagged important. Mirrors the mere-urgency-effect
/// mitigation in the design doc.
const IMPORTANCE_THRESHOLD: f32 = 0.5;
/// "Soon" window for `hard_deadline` urgency. Three days is short enough
/// that ignoring it tomorrow is risky; longer than that, plan via Schedule.
const URGENCY_DAYS: i64 = 3;

/// Compute Eisenhower placement for a task.
///
/// Urgent if any of: hard_deadline within 3 days, external_waiter set,
/// `blocks` non-empty.
/// Important if any of: goal_link set, stakeholder weight ≥ 0.5, or
/// reversibility = Irreversible.
///
/// `today` is passed in (not read from the clock) so the function stays
/// pure and testable, and so the caller controls the user's display zone.
pub fn place_task(t: &TaskFields, today: NaiveDate) -> Quadrant {
    let urgent = t
        .hard_deadline
        .map(|d| (d - today).num_days() <= URGENCY_DAYS)
        .unwrap_or(false)
        || t.external_waiter.is_some()
        || !t.blocks.is_empty();

    let important = t.goal_link.is_some()
        || t.stakeholder.importance_weight() >= IMPORTANCE_THRESHOLD
        || matches!(t.reversibility, Some(Reversibility::Irreversible));

    match (urgent, important) {
        (true, true) => Quadrant::Do,
        (false, true) => Quadrant::Schedule,
        (true, false) => Quadrant::Delegate,
        (false, false) => Quadrant::Delete,
    }
}

/// Task-only fields. Stored on `Entry.task` when `Entry.kind == Task`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskFields {
    pub title: String,
    #[serde(default)]
    pub status: TaskStatus,
    pub stakeholder: Stakeholder,
    /// Free-form name when `stakeholder = Other` ("my CA", "the contractor").
    /// Optional even for Other so capture stays cheap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stakeholder_name: Option<String>,

    /// Anchor for urgency. Absent ≠ "not urgent" — external_waiter or
    /// blocks_others can still flip the bit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_deadline: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_deadline: Option<NaiveDate>,

    /// Memory ID (e.g. "M042") of a goal entry this task advances. Best
    /// importance signal we can capture cheaply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_link: Option<String>,
    /// Name of an external party waiting on the task. Flips urgency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_waiter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reversibility: Option<Reversibility>,

    /// Agent-derived. Concrete physical next step, lifted from title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task: Option<String>,
    /// Other tasks that must complete before this can start.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<String>,
    /// Other tasks this one blocks. Used both to flip urgency and to
    /// surface dependents on completion.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<DateTime<Utc>>,
    /// RRULE if the task recurs. Only set when the user says "every".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurrence: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Entry {
    pub id: String,
    pub entry_type: EntryType,
    pub path: String,
    pub tags: Vec<String>,
    pub content: String,
    pub pinned: bool,
    #[serde(default)]
    pub kind: EntryKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskFields>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_reason: Option<String>,
    #[serde(default)]
    pub status: EntryStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Link>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Last recall hit. None until first recall touches it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_accessed: Option<DateTime<Utc>>,
    /// Lifetime number of recall hits. Used for decay-weighted ranking.
    #[serde(default)]
    pub access_count: u64,
}

impl Entry {
    /// Render in wire-format: `M042 / pin·fix / work.cpp.tmpl / @odr / 2026-04 / Inline templates...`
    ///
    /// `display_tz` controls which zone the date column is rendered in.
    /// Pass `Tz::UTC` for the canonical wire format.
    pub fn format_line(&self, display_tz: Tz) -> String {
        let type_str = if self.pinned {
            format!("pin·{}", self.entry_type.as_str())
        } else {
            self.entry_type.as_str().to_string()
        };
        let tags_str = self
            .tags
            .iter()
            .map(|t| format!("@{}", t.trim_start_matches('@')))
            .collect::<Vec<_>>()
            .join(",");
        let status_marker = match self.status {
            EntryStatus::Active => String::new(),
            EntryStatus::Superseded => match &self.superseded_by {
                Some(by) => format!(" [superseded→{by}]"),
                None => " [superseded]".to_string(),
            },
            EntryStatus::Tombstoned => match &self.deletion_reason {
                Some(r) => format!(" [tombstoned: {r}]"),
                None => " [tombstoned]".to_string(),
            },
        };
        let date_ym = display_tz
            .from_utc_datetime(&self.created_at.naive_utc())
            .format("%Y-%m")
            .to_string();
        format!(
            "{} / {} / {} / {} / {} / {}{}",
            self.id, type_str, self.path, tags_str, date_ym, self.content, status_marker
        )
    }
}

/// Semantics for an inter-entry link. None means a plain association.
/// `Blocks` is the task-flavored variant — kept here so links can express
/// task dependencies without a separate edge table.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    DerivedFrom,
    EvidenceFor,
    OutputOf,
    Blocks,
}

/// A directed link from this entry to `target_id`. Custom (de)serialization
/// accepts either the structured form or a bare string ID for back-compat
/// with rows written before typed links existed.
#[derive(Debug, Clone, JsonSchema, PartialEq, Eq)]
pub struct Link {
    pub target_id: String,
    pub kind: Option<LinkKind>,
}

impl Serialize for Link {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut s = ser.serialize_struct("Link", 2)?;
        s.serialize_field("target_id", &self.target_id)?;
        if let Some(k) = &self.kind {
            s.serialize_field("kind", k)?;
        } else {
            s.skip_field("kind")?;
        }
        s.end()
    }
}

impl<'de> Deserialize<'de> for Link {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Bare(String),
            Full {
                target_id: String,
                #[serde(default)]
                kind: Option<LinkKind>,
            },
        }
        Ok(match Repr::deserialize(de)? {
            Repr::Bare(target_id) => Link {
                target_id,
                kind: None,
            },
            Repr::Full { target_id, kind } => Link { target_id, kind },
        })
    }
}

/// Field selector for partial updates (`~M{id}`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpdatableField {
    Path,
    Tags,
    Content,
    Pinned,
    EntryType,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn entry_at(id: &str, created_utc: DateTime<Utc>) -> Entry {
        Entry {
            id: id.into(),
            entry_type: EntryType::Fact,
            path: "work.test".into(),
            tags: vec!["perf".into()],
            content: "hello world".into(),
            pinned: false,
            kind: EntryKind::Note,
            task: None,
            supersedes: None,
            superseded_by: None,
            deletion_reason: None,
            status: EntryStatus::Active,
            links: vec![],
            created_at: created_utc,
            updated_at: created_utc,
            last_accessed: None,
            access_count: 0,
        }
    }

    fn task(stakeholder: Stakeholder) -> TaskFields {
        TaskFields {
            title: "ship it".into(),
            status: TaskStatus::Inbox,
            stakeholder,
            stakeholder_name: None,
            hard_deadline: None,
            soft_deadline: None,
            goal_link: None,
            external_waiter: None,
            reversibility: None,
            next_action: None,
            parent_task: None,
            blocked_by: vec![],
            blocks: vec![],
            done_at: None,
            recurrence: None,
        }
    }

    #[test]
    fn format_line_active_with_pin_and_tags() {
        let created = Utc.with_ymd_and_hms(2026, 4, 26, 12, 0, 0).unwrap();
        let mut e = entry_at("M042", created);
        e.pinned = true;
        e.entry_type = EntryType::Fix;
        e.path = "work.cpp.tmpl".into();
        e.tags = vec!["odr".into()];
        e.content = "Inline templates".into();
        let line = e.format_line(chrono_tz::Tz::UTC);
        assert_eq!(
            line,
            "M042 / pin·fix / work.cpp.tmpl / @odr / 2026-04 / Inline templates"
        );
    }

    #[test]
    fn format_line_superseded_marker() {
        let mut e = entry_at("M001", Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap());
        e.status = EntryStatus::Superseded;
        e.superseded_by = Some("M002".into());
        let line = e.format_line(chrono_tz::Tz::UTC);
        assert!(line.ends_with(" [superseded→M002]"), "got: {line}");
    }

    #[test]
    fn format_line_tombstoned_with_reason() {
        let mut e = entry_at("M005", Utc.with_ymd_and_hms(2026, 2, 2, 0, 0, 0).unwrap());
        e.status = EntryStatus::Tombstoned;
        e.deletion_reason = Some("obsolete".into());
        let line = e.format_line(chrono_tz::Tz::UTC);
        assert!(line.ends_with(" [tombstoned: obsolete]"));
    }

    #[test]
    fn format_line_strips_leading_at_in_tag() {
        let mut e = entry_at("M001", Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap());
        e.tags = vec!["@perf".into(), "io".into()];
        let line = e.format_line(chrono_tz::Tz::UTC);
        assert!(line.contains(" @perf,@io "), "got: {line}");
    }

    #[test]
    fn place_task_self_no_signals_is_delete() {
        // Stakeholder=self (weight 0.35) clears nothing; no goal, no urgency.
        let today = NaiveDate::from_ymd_opt(2026, 4, 26).unwrap();
        assert_eq!(
            place_task(&task(Stakeholder::Myself), today),
            Quadrant::Delete
        );
    }

    #[test]
    fn place_task_customer_no_urgency_is_schedule() {
        let today = NaiveDate::from_ymd_opt(2026, 4, 26).unwrap();
        assert_eq!(
            place_task(&task(Stakeholder::Customer), today),
            Quadrant::Schedule
        );
    }

    #[test]
    fn place_task_hard_deadline_within_3_days_is_urgent() {
        let today = NaiveDate::from_ymd_opt(2026, 4, 26).unwrap();
        let mut t = task(Stakeholder::Myself);
        t.hard_deadline = Some(NaiveDate::from_ymd_opt(2026, 4, 28).unwrap());
        // Urgent (deadline in 2 days) but not important (self, no goal) → Delegate.
        assert_eq!(place_task(&t, today), Quadrant::Delegate);
    }

    #[test]
    fn place_task_external_waiter_flips_urgency() {
        let today = NaiveDate::from_ymd_opt(2026, 4, 26).unwrap();
        let mut t = task(Stakeholder::Customer);
        t.external_waiter = Some("legal".into());
        // Customer (important) + external_waiter (urgent) → Do.
        assert_eq!(place_task(&t, today), Quadrant::Do);
    }

    #[test]
    fn place_task_blocks_non_empty_is_urgent() {
        let today = NaiveDate::from_ymd_opt(2026, 4, 26).unwrap();
        let mut t = task(Stakeholder::Myself);
        t.blocks = vec!["M100".into()];
        // Self (not important) + blocks others (urgent) → Delegate.
        assert_eq!(place_task(&t, today), Quadrant::Delegate);
    }

    #[test]
    fn place_task_irreversible_self_is_important() {
        let today = NaiveDate::from_ymd_opt(2026, 4, 26).unwrap();
        let mut t = task(Stakeholder::Myself);
        t.reversibility = Some(Reversibility::Irreversible);
        // Self + irreversible → important; no urgency → Schedule.
        assert_eq!(place_task(&t, today), Quadrant::Schedule);
    }

    #[test]
    fn place_task_goal_link_self_is_important() {
        let today = NaiveDate::from_ymd_opt(2026, 4, 26).unwrap();
        let mut t = task(Stakeholder::Myself);
        t.goal_link = Some("M042".into());
        assert_eq!(place_task(&t, today), Quadrant::Schedule);
    }

    #[test]
    fn place_task_far_deadline_is_not_urgent() {
        let today = NaiveDate::from_ymd_opt(2026, 4, 26).unwrap();
        let mut t = task(Stakeholder::Customer);
        t.hard_deadline = Some(NaiveDate::from_ymd_opt(2026, 5, 26).unwrap());
        // 30 days out → not urgent. Customer → important → Schedule.
        assert_eq!(place_task(&t, today), Quadrant::Schedule);
    }

    #[test]
    fn link_serializes_without_kind() {
        let l = Link {
            target_id: "M001".into(),
            kind: None,
        };
        let s = serde_json::to_string(&l).unwrap();
        assert_eq!(s, r#"{"target_id":"M001"}"#);
    }

    #[test]
    fn link_serializes_with_kind() {
        let l = Link {
            target_id: "M001".into(),
            kind: Some(LinkKind::Blocks),
        };
        let s = serde_json::to_string(&l).unwrap();
        assert_eq!(s, r#"{"target_id":"M001","kind":"blocks"}"#);
    }

    #[test]
    fn link_deserializes_bare_string() {
        let l: Link = serde_json::from_str(r#""M042""#).unwrap();
        assert_eq!(
            l,
            Link {
                target_id: "M042".into(),
                kind: None
            }
        );
    }

    #[test]
    fn link_deserializes_full_form() {
        let l: Link =
            serde_json::from_str(r#"{"target_id":"M042","kind":"derived_from"}"#).unwrap();
        assert_eq!(
            l,
            Link {
                target_id: "M042".into(),
                kind: Some(LinkKind::DerivedFrom)
            }
        );
    }

    #[test]
    fn entry_type_roundtrip() {
        for s in ["pref", "fact", "fix", "ctx"] {
            let t = EntryType::parse(s).unwrap();
            assert_eq!(t.as_str(), s);
        }
        assert!(EntryType::parse("nope").is_err());
    }

    #[test]
    fn stakeholder_self_alias() {
        assert_eq!(Stakeholder::parse("self").unwrap(), Stakeholder::Myself);
        assert_eq!(Stakeholder::parse("myself").unwrap(), Stakeholder::Myself);
    }
}
