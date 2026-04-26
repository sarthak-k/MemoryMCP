//! Argument structs for each MCP tool. JsonSchema derives drive the
//! tool-schema advertised to clients; serde defaults make optional
//! fields actually optional in the wire JSON.

use crate::types::TaskFields;
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct RecallArgs {
    /// Hierarchical path prefix to match (e.g. "work.aws.ebs"). Optional.
    #[serde(default)]
    pub path_prefix: Option<String>,
    /// Tag to match, with or without leading '@' (e.g. "perf"). Optional.
    #[serde(default)]
    pub tag: Option<String>,
    /// Whether to always include pin·* entries. Defaults to true.
    #[serde(default = "default_true")]
    pub include_pinned: bool,
    /// Whether to include Superseded/Tombstoned entries. Defaults to false —
    /// audit-only callers (e.g. "why M042") set this true.
    #[serde(default)]
    pub include_superseded: bool,
    /// Cap on returned entries. Defaults to 50.
    #[serde(default)]
    pub limit: Option<i32>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct ShowArgs {
    #[serde(default)]
    pub path_prefix: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    /// Include Superseded/Tombstoned entries. Defaults to false.
    #[serde(default)]
    pub include_superseded: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct AddArgs {
    /// One of: pref | fact | fix | ctx
    pub entry_type: String,
    /// Dot-delimited path, e.g. "work.aws.ebs.fio"
    pub path: String,
    /// Tags (without '@'); e.g. ["perf", "io"]
    #[serde(default)]
    pub tags: Vec<String>,
    pub content: String,
    #[serde(default)]
    pub pinned: bool,
    /// Bypass the duplicate-detection updater step. Use when the caller has
    /// already confirmed the new entry is distinct from any near-match.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct SupersedeArgs {
    /// ID of the entry being replaced (e.g. "M008").
    pub old_id: String,
    pub entry_type: String,
    pub path: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub content: String,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct UpdateArgs {
    pub id: String,
    /// One of: path | tags | content | pinned | entry_type
    pub field: String,
    /// JSON value matching the field type. For tags: array of strings.
    pub value: serde_json::Value,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct DeleteArgs {
    pub id: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct LinkArgs {
    pub id_a: String,
    pub id_b: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct LinkTypedArgs {
    /// The "from" side of the directed edge.
    pub subject: String,
    /// The "to" side of the directed edge.
    pub target: String,
    /// One of: derived_from | evidence_for | output_of | blocks. Omit for
    /// a plain (untyped) association — equivalent to `memory_link`.
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct AddTaskArgs {
    /// Dot-delimited path, e.g. "work.aws.ebs.fio".
    pub path: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Free-form body — typically mirrors `title` plus context.
    pub content: String,
    #[serde(default)]
    pub pinned: bool,

    /// Short imperative title ("ship the foo migration").
    pub title: String,
    /// One of: inbox | active | waiting | done | dropped. Defaults to inbox.
    #[serde(default)]
    pub status: Option<String>,
    /// One of: self | spouse | manager | customer | team | other.
    pub stakeholder: String,
    /// Free-form name when stakeholder=other.
    #[serde(default)]
    pub stakeholder_name: Option<String>,

    /// YYYY-MM-DD. Drives urgency.
    #[serde(default)]
    pub hard_deadline: Option<String>,
    /// YYYY-MM-DD. Soft target; doesn't drive urgency.
    #[serde(default)]
    pub soft_deadline: Option<String>,

    /// Memory ID (e.g. "M042") of a goal entry this task advances.
    #[serde(default)]
    pub goal_link: Option<String>,
    /// Name of an external party waiting on the task (flips urgency).
    #[serde(default)]
    pub external_waiter: Option<String>,
    /// One of: reversible | costly | irreversible.
    #[serde(default)]
    pub reversibility: Option<String>,

    /// Concrete physical next step.
    #[serde(default)]
    pub next_action: Option<String>,
    /// Memory ID of a parent task.
    #[serde(default)]
    pub parent_task: Option<String>,
    /// Memory IDs of tasks that must complete first.
    #[serde(default)]
    pub blocked_by: Vec<String>,
    /// Memory IDs of tasks this one blocks.
    #[serde(default)]
    pub blocks: Vec<String>,
    /// RRULE if the task recurs.
    #[serde(default)]
    pub recurrence: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct UpdateTaskArgs {
    /// ID of the task entry to update (e.g. "M042").
    pub id: String,
    /// Replaces the task block wholesale. Caller is responsible for
    /// read-modify-write — fields omitted here will be cleared.
    pub task: TaskFields,
}
