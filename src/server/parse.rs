//! Free-standing parsers and helpers for the MCP tool surface.
//!
//! These convert the loosely-typed wire JSON into the strongly-typed
//! domain enums and structs in `crate::types`, plus a couple of pure
//! utilities (similarity scoring, query description) that don't belong
//! on `MemoryServer` itself.

use crate::server::args::{AddTaskArgs, RecallArgs};
use crate::types::{LinkKind, Reversibility, Stakeholder, TaskFields, TaskStatus};
use anyhow::anyhow;
use chrono::NaiveDate;
use rmcp::model::{CallToolResult, Content, ErrorData};
use serde::Serialize;

// ---- updater thresholds ----------------------------------------------
//
// Similarity is Jaccard over lower-cased word-shingle sets (length 1).
// Tuned for one-sentence atomic entries; adjust if entry length shifts.

pub const UPDATER_SIM_THRESHOLD: f32 = 0.45;
pub const UPDATER_SUPERSEDE_THRESHOLD: f32 = 0.65;
pub const UPDATER_NOOP_THRESHOLD: f32 = 0.92;

pub fn json_result<T: Serialize>(v: &T) -> CallToolResult {
    let s = serde_json::to_string_pretty(v).unwrap_or_else(|e| format!("{{\"error\": \"{e}\"}}"));
    CallToolResult::success(vec![Content::text(s)])
}

pub fn internal<E: std::fmt::Display>(e: E) -> ErrorData {
    ErrorData::internal_error(format!("{e}"), None)
}

pub fn bad_request<E: std::fmt::Display>(e: E) -> ErrorData {
    ErrorData::invalid_params(format!("{e}"), None)
}

pub fn content_similarity(a: &str, b: &str) -> f32 {
    use std::collections::HashSet;
    let tok = |s: &str| -> HashSet<String> {
        s.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() > 2)
            .map(|w| w.to_string())
            .collect()
    };
    let sa = tok(a);
    let sb = tok(b);
    if sa.is_empty() && sb.is_empty() {
        return 1.0;
    }
    let inter = sa.intersection(&sb).count() as f32;
    let union = sa.union(&sb).count() as f32;
    if union == 0.0 {
        0.0
    } else {
        inter / union
    }
}

pub fn parse_link_kind(s: &str) -> Result<LinkKind, anyhow::Error> {
    match s.to_ascii_lowercase().as_str() {
        "derived_from" | "derivedfrom" => Ok(LinkKind::DerivedFrom),
        "evidence_for" | "evidencefor" => Ok(LinkKind::EvidenceFor),
        "output_of" | "outputof" => Ok(LinkKind::OutputOf),
        "blocks" => Ok(LinkKind::Blocks),
        other => Err(anyhow!(
            "unknown link kind `{other}` (expected: derived_from | evidence_for | output_of | blocks)"
        )),
    }
}

pub fn link_kind_str(k: &LinkKind) -> &'static str {
    match k {
        LinkKind::DerivedFrom => "derived_from",
        LinkKind::EvidenceFor => "evidence_for",
        LinkKind::OutputOf => "output_of",
        LinkKind::Blocks => "blocks",
    }
}

pub fn parse_date(s: &str) -> Result<NaiveDate, anyhow::Error> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .map_err(|e| anyhow!("invalid date `{s}` (expected YYYY-MM-DD): {e}"))
}

pub fn parse_reversibility(s: &str) -> Result<Reversibility, anyhow::Error> {
    match s.to_ascii_lowercase().as_str() {
        "reversible" => Ok(Reversibility::Reversible),
        "costly" => Ok(Reversibility::Costly),
        "irreversible" => Ok(Reversibility::Irreversible),
        other => Err(anyhow!(
            "unknown reversibility `{other}` (expected: reversible | costly | irreversible)"
        )),
    }
}

pub fn build_task_fields(args: &AddTaskArgs) -> Result<TaskFields, anyhow::Error> {
    let status = match args.status.as_deref() {
        None | Some("") => TaskStatus::default(),
        Some(s) => TaskStatus::parse(s)?,
    };
    let stakeholder = Stakeholder::parse(&args.stakeholder)?;
    let hard_deadline = match &args.hard_deadline {
        Some(s) if !s.is_empty() => Some(parse_date(s)?),
        _ => None,
    };
    let soft_deadline = match &args.soft_deadline {
        Some(s) if !s.is_empty() => Some(parse_date(s)?),
        _ => None,
    };
    let reversibility = match &args.reversibility {
        Some(s) if !s.is_empty() => Some(parse_reversibility(s)?),
        _ => None,
    };
    Ok(TaskFields {
        title: args.title.clone(),
        status,
        stakeholder,
        stakeholder_name: args.stakeholder_name.clone(),
        hard_deadline,
        soft_deadline,
        goal_link: args.goal_link.clone(),
        external_waiter: args.external_waiter.clone(),
        reversibility,
        next_action: args.next_action.clone(),
        parent_task: args.parent_task.clone(),
        blocked_by: args.blocked_by.clone(),
        blocks: args.blocks.clone(),
        done_at: None,
        recurrence: args.recurrence.clone(),
    })
}

pub fn describe_query(args: &RecallArgs) -> String {
    let mut parts = vec![];
    if let Some(p) = &args.path_prefix {
        parts.push(p.clone());
    }
    if let Some(t) = &args.tag {
        parts.push(format!("@{}", t.trim_start_matches('@')));
    }
    if args.include_pinned {
        parts.push("pin·*".into());
    }
    if parts.is_empty() {
        "*".into()
    } else {
        parts.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn similarity_identical_strings_is_one() {
        assert_eq!(content_similarity("foo bar baz", "foo bar baz"), 1.0);
    }

    #[test]
    fn similarity_disjoint_strings_is_zero() {
        assert_eq!(
            content_similarity("alpha beta gamma", "delta epsilon zeta"),
            0.0
        );
    }

    #[test]
    fn similarity_ignores_short_words_and_case() {
        // "to", "is" are 2 chars and dropped; case-insensitive.
        let s = content_similarity("FOO is BAR", "foo to bar");
        assert_eq!(s, 1.0);
    }

    #[test]
    fn similarity_partial_overlap() {
        // sets {hello, world} vs {hello, there} → 1/3
        let s = content_similarity("hello world", "hello there");
        assert!((s - (1.0 / 3.0)).abs() < 1e-6, "got {s}");
    }

    #[test]
    fn similarity_both_empty_after_filter_is_one() {
        // All tokens filtered (length ≤ 2) → both empty sets → 1.0.
        assert_eq!(content_similarity("a b c", "x y"), 1.0);
    }

    #[test]
    fn parse_link_kind_accepts_all_variants() {
        assert_eq!(
            parse_link_kind("derived_from").unwrap(),
            LinkKind::DerivedFrom
        );
        assert_eq!(
            parse_link_kind("EVIDENCE_FOR").unwrap(),
            LinkKind::EvidenceFor
        );
        assert_eq!(parse_link_kind("output_of").unwrap(), LinkKind::OutputOf);
        assert_eq!(parse_link_kind("blocks").unwrap(), LinkKind::Blocks);
    }

    #[test]
    fn parse_link_kind_rejects_unknown() {
        assert!(parse_link_kind("nope").is_err());
    }

    #[test]
    fn parse_date_yyyymmdd() {
        let d = parse_date("2026-04-26").unwrap();
        assert_eq!(d, NaiveDate::from_ymd_opt(2026, 4, 26).unwrap());
    }

    #[test]
    fn parse_date_rejects_other_formats() {
        assert!(parse_date("4/26/2026").is_err());
        assert!(parse_date("April 26, 2026").is_err());
    }

    #[test]
    fn parse_reversibility_is_case_insensitive() {
        assert_eq!(
            parse_reversibility("Reversible").unwrap(),
            Reversibility::Reversible
        );
        assert_eq!(
            parse_reversibility("COSTLY").unwrap(),
            Reversibility::Costly
        );
        assert_eq!(
            parse_reversibility("irreversible").unwrap(),
            Reversibility::Irreversible
        );
        assert!(parse_reversibility("maybe").is_err());
    }

    fn add_task_args() -> AddTaskArgs {
        AddTaskArgs {
            path: "work.test".into(),
            tags: vec![],
            content: "do the thing".into(),
            pinned: false,
            title: "do the thing".into(),
            status: None,
            stakeholder: "self".into(),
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
            recurrence: None,
        }
    }

    #[test]
    fn build_task_fields_defaults_status_to_inbox() {
        let args = add_task_args();
        let t = build_task_fields(&args).unwrap();
        assert_eq!(t.status, crate::types::TaskStatus::Inbox);
        assert_eq!(t.stakeholder, crate::types::Stakeholder::Myself);
        assert!(t.hard_deadline.is_none());
        assert!(t.done_at.is_none());
    }

    #[test]
    fn build_task_fields_treats_empty_string_as_none() {
        let mut args = add_task_args();
        args.hard_deadline = Some(String::new());
        args.reversibility = Some(String::new());
        args.status = Some(String::new());
        let t = build_task_fields(&args).unwrap();
        assert!(t.hard_deadline.is_none());
        assert!(t.reversibility.is_none());
        assert_eq!(t.status, crate::types::TaskStatus::Inbox);
    }

    #[test]
    fn build_task_fields_propagates_bad_date() {
        let mut args = add_task_args();
        args.hard_deadline = Some("not a date".into());
        assert!(build_task_fields(&args).is_err());
    }

    #[test]
    fn describe_query_empty_is_wildcard() {
        let args = RecallArgs {
            path_prefix: None,
            tag: None,
            include_pinned: false,
            include_superseded: false,
            limit: None,
        };
        assert_eq!(describe_query(&args), "*");
    }

    #[test]
    fn describe_query_strips_at_prefix_on_tag() {
        let args = RecallArgs {
            path_prefix: Some("work".into()),
            tag: Some("@perf".into()),
            include_pinned: true,
            include_superseded: false,
            limit: None,
        };
        assert_eq!(describe_query(&args), "work, @perf, pin·*");
    }
}
