//! MCP server: exposes memory operations as tools.
//!
//! Tools (camelCase visible names, following MCP convention):
//!   memory_recall       — retrieve a slice of entries by path / tag / pinned
//!   memory_show         — list entries verbatim (debug / "show memory" command)
//!   memory_add          — add a new entry
//!   memory_supersede    — replace an entry, preserving lineage
//!   memory_update       — update one field of an entry
//!   memory_delete       — delete an entry (forget)
//!   memory_link         — link two entries (plain, bidirectional)
//!   memory_link_typed   — directional, typed link (subject → target)
//!   memory_add_task     — capture a task with stakeholder/deadline/etc.
//!   memory_update_task  — replace the task block on an existing task entry
//!   memory_index        — get the auto-generated table of contents

pub mod args;
pub mod parse;

use crate::{
    backend::MemoryBackend,
    server::args::{
        AddArgs, AddTaskArgs, DeleteArgs, LinkArgs, LinkTypedArgs, RecallArgs, ShowArgs,
        SupersedeArgs, UpdateArgs, UpdateTaskArgs,
    },
    server::parse::{
        bad_request, build_task_fields, content_similarity, describe_query, internal, json_result,
        link_kind_str, parse_link_kind, UPDATER_NOOP_THRESHOLD, UPDATER_SIM_THRESHOLD,
        UPDATER_SUPERSEDE_THRESHOLD,
    },
    types::{place_task, EntryType, UpdatableField},
};
use chrono::Utc;
use chrono_tz::Tz;
use rmcp::{
    handler::server::tool::{Parameters, ToolRouter},
    model::{CallToolResult, Content, ErrorData, ServerCapabilities, ServerInfo},
    tool, tool_handler, tool_router, ServerHandler,
};
use std::future::Future;
use std::sync::Arc;

#[derive(Clone)]
pub struct MemoryServer {
    store: Arc<dyn MemoryBackend>,
    display_tz: Tz,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl MemoryServer {
    pub fn new(store: Arc<dyn MemoryBackend>, display_tz: Tz) -> Self {
        Self {
            store,
            display_tz,
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        description = "Retrieve a slice of memory entries. Combines pinned entries, \
                       path-prefix matches, and tag matches. Returns wire-format lines."
    )]
    async fn memory_recall(
        &self,
        Parameters(args): Parameters<RecallArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let entries = self
            .store
            .recall(
                args.path_prefix.clone(),
                args.tag.clone(),
                args.include_pinned,
                args.include_superseded,
                args.limit.or(Some(50)),
            )
            .await
            .map_err(internal)?;

        let lines: Vec<String> = entries
            .iter()
            .map(|e| e.format_line(self.display_tz))
            .collect();
        let ids: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
        let trace = format!(
            "[recall: {} ← {}]",
            if ids.is_empty() {
                "∅".to_string()
            } else {
                ids.join(", ")
            },
            describe_query(&args)
        );
        let body = format!("{trace}\n{}", lines.join("\n"));
        Ok(CallToolResult::success(vec![Content::text(body)]))
    }

    #[tool(description = "List entries matching path prefix and/or tag, in wire format.")]
    async fn memory_show(
        &self,
        Parameters(args): Parameters<ShowArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let entries = self
            .store
            .recall(
                args.path_prefix,
                args.tag,
                false,
                args.include_superseded,
                None,
            )
            .await
            .map_err(internal)?;
        let body = entries
            .iter()
            .map(|e| e.format_line(self.display_tz))
            .collect::<Vec<_>>()
            .join("\n");
        Ok(CallToolResult::success(vec![Content::text(body)]))
    }

    #[tool(
        description = "Add a new memory entry. Runs an updater step first: if an \
                       active entry on the same path has high content similarity, \
                       the add is held and a routing decision is returned \
                       (`update`/`supersede`/`noop`). Pass `force: true` to bypass \
                       and add anyway. On a clean add, returns the new entry plus \
                       `conflict_candidates` (entries sharing path or tags)."
    )]
    async fn memory_add(
        &self,
        Parameters(args): Parameters<AddArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let t = EntryType::parse(&args.entry_type).map_err(bad_request)?;

        if !args.force {
            // Updater step: peek at same-path active entries and pick the
            // strongest content match. Uses list_all to avoid bumping
            // access_count on entries that aren't being recalled for use.
            let candidates = self.store.list_all().await.map_err(internal)?;

            let best = candidates
                .iter()
                .filter(|e| {
                    e.path == args.path && matches!(e.status, crate::types::EntryStatus::Active)
                })
                .map(|e| (e, content_similarity(&args.content, &e.content)))
                .filter(|(_, score)| *score >= UPDATER_SIM_THRESHOLD)
                .max_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

            if let Some((m, score)) = best {
                let decision = if score >= UPDATER_NOOP_THRESHOLD {
                    "noop"
                } else if score >= UPDATER_SUPERSEDE_THRESHOLD {
                    "supersede"
                } else {
                    "update"
                };
                let payload = serde_json::json!({
                    "decision": decision,
                    "matched_id": m.id,
                    "similarity": score,
                    "matched_line": m.format_line(self.display_tz),
                    "hint": format!(
                        "An active entry on `{}` looks similar (sim={:.2}). \
                         Suggested: {} via memory_update. \
                         Pass force=true to add anyway.",
                        m.path, score, decision
                    ),
                });
                return Ok(CallToolResult::success(vec![Content::text(
                    serde_json::to_string_pretty(&payload).unwrap_or_default(),
                )]));
            }
        }

        let (entry, conflicts) = self
            .store
            .add(t, args.path, args.tags, args.content, args.pinned)
            .await
            .map_err(internal)?;
        let payload = serde_json::json!({
            "entry": entry,
            "conflict_candidates": conflicts.iter().map(|e| {
                serde_json::json!({
                    "id": e.id,
                    "path": e.path,
                    "line": e.format_line(self.display_tz),
                })
            }).collect::<Vec<_>>(),
        });
        Ok(CallToolResult::success(vec![Content::text(
            serde_json::to_string_pretty(&payload).unwrap_or_default(),
        )]))
    }

    #[tool(
        description = "Replace an existing entry with a new one. Lineage preserved via \
                       `supersedes` pointer; old entry deleted."
    )]
    async fn memory_supersede(
        &self,
        Parameters(args): Parameters<SupersedeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let t = EntryType::parse(&args.entry_type).map_err(bad_request)?;
        let entry = self
            .store
            .supersede(
                args.old_id,
                t,
                args.path,
                args.tags,
                args.content,
                args.pinned,
            )
            .await
            .map_err(internal)?;
        Ok(json_result(&entry))
    }

    #[tool(description = "Update one field of an entry. Field is one of: \
                       path | tags | content | pinned | entry_type.")]
    async fn memory_update(
        &self,
        Parameters(args): Parameters<UpdateArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let field = match args.field.as_str() {
            "path" => UpdatableField::Path,
            "tags" => UpdatableField::Tags,
            "content" => UpdatableField::Content,
            "pinned" => UpdatableField::Pinned,
            "entry_type" => UpdatableField::EntryType,
            other => return Err(bad_request(anyhow::anyhow!("unknown field `{other}`"))),
        };
        let entry = self
            .store
            .update_field(&args.id, field, args.value)
            .await
            .map_err(internal)?;
        Ok(json_result(&entry))
    }

    #[tool(
        description = "Soft-delete (tombstone) an entry by ID. The row is retained \
                       for audit; recall excludes it by default. Pass `reason` to \
                       record why."
    )]
    async fn memory_delete(
        &self,
        Parameters(args): Parameters<DeleteArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.store
            .delete(&args.id, args.reason.clone())
            .await
            .map_err(internal)?;
        let msg = match args.reason {
            Some(r) => format!("×{} {}", args.id, r),
            None => format!("×{}", args.id),
        };
        Ok(CallToolResult::success(vec![Content::text(msg)]))
    }

    #[tool(description = "Link two entries as related (bidirectional, idempotent).")]
    async fn memory_link(
        &self,
        Parameters(args): Parameters<LinkArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.store
            .link(&args.id_a, &args.id_b)
            .await
            .map_err(internal)?;
        Ok(CallToolResult::success(vec![Content::text(format!(
            "↔{}—{}",
            args.id_a, args.id_b
        ))]))
    }

    #[tool(description = "Directional, typed link from `subject` to `target`. \
                       `kind` is one of: derived_from | evidence_for | output_of | blocks. \
                       Omit `kind` for a plain association. Idempotent on (target, kind).")]
    async fn memory_link_typed(
        &self,
        Parameters(args): Parameters<LinkTypedArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let kind = match args.kind.as_deref() {
            None | Some("") => None,
            Some(s) => Some(parse_link_kind(s).map_err(bad_request)?),
        };
        self.store
            .link_typed(&args.subject, &args.target, kind.clone())
            .await
            .map_err(internal)?;
        let arrow = match &kind {
            Some(k) => format!("→[{}]→", link_kind_str(k)),
            None => "↔".to_string(),
        };
        Ok(CallToolResult::success(vec![Content::text(format!(
            "{}{}{}",
            args.subject, arrow, args.target
        ))]))
    }

    #[tool(
        description = "Capture a task. Persists kind=task with the given task fields. \
                       The task is also placed onto the Eisenhower matrix (do/schedule/\
                       delegate/delete) using the user's display timezone."
    )]
    async fn memory_add_task(
        &self,
        Parameters(args): Parameters<AddTaskArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let task = build_task_fields(&args).map_err(bad_request)?;
        let entry = self
            .store
            .add_task(
                args.path,
                args.tags,
                args.content,
                args.pinned,
                task.clone(),
            )
            .await
            .map_err(internal)?;
        let today = Utc::now().with_timezone(&self.display_tz).date_naive();
        let quadrant = place_task(&task, today);
        let payload = serde_json::json!({
            "entry": entry,
            "quadrant": quadrant.as_str(),
        });
        Ok(CallToolResult::success(vec![Content::text(
            serde_json::to_string_pretty(&payload).unwrap_or_default(),
        )]))
    }

    #[tool(
        description = "Replace the task block on an existing task entry. The full \
                       TaskFields object is required — perform a read-modify-write \
                       to preserve fields you don't intend to change."
    )]
    async fn memory_update_task(
        &self,
        Parameters(args): Parameters<UpdateTaskArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let entry = self
            .store
            .update_task(&args.id, args.task.clone())
            .await
            .map_err(internal)?;
        let today = Utc::now().with_timezone(&self.display_tz).date_naive();
        let quadrant = place_task(&args.task, today);
        let payload = serde_json::json!({
            "entry": entry,
            "quadrant": quadrant.as_str(),
        });
        Ok(CallToolResult::success(vec![Content::text(
            serde_json::to_string_pretty(&payload).unwrap_or_default(),
        )]))
    }

    #[tool(description = "Get the auto-generated index (table of contents) of all entries.")]
    async fn memory_index(&self) -> Result<CallToolResult, ErrorData> {
        let idx = self.store.build_index().await.map_err(internal)?;
        Ok(CallToolResult::success(vec![Content::text(idx)]))
    }
}

#[tool_handler]
impl ServerHandler for MemoryServer {
    fn get_info(&self) -> ServerInfo {
        ServerInfo {
            instructions: Some(
                "Persistent memory store for the self-learning prompt protocol. \
                 Call memory_recall before answering each turn, and emit deltas \
                 (memory_add / memory_supersede / memory_update / memory_delete / \
                 memory_link / memory_link_typed) as learnings occur. When the user \
                 mentions something they need to do, capture it with memory_add_task \
                 — supply title, stakeholder, and any of hard_deadline / \
                 external_waiter / goal_link / blocks to drive Eisenhower placement. \
                 Progress a task via memory_update_task (read-modify-write the full \
                 task block); record task dependencies with memory_link_typed \
                 kind=blocks."
                    .into(),
            ),
            capabilities: ServerCapabilities::builder().enable_tools().build(),
            ..Default::default()
        }
    }
}
