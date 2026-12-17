use std::path::Path;

use serde_json::{json, Value};

use crate::context::insights::events::filter_events;
use crate::context::insights::projection::{build_timeline, load_session};

fn snapshot_at<'a>(steps: &'a [crate::context::insights::snapshot::StepSnapshot], step: Option<u64>) -> Option<&'a crate::context::insights::snapshot::StepSnapshot> {
    let Some(step) = step else {
        return steps.last();
    };
    steps
        .iter()
        .find(|item| item.step as u64 == step)
        .or_else(|| steps.last())
}

fn category_tokens(snapshot: &crate::context::insights::snapshot::StepSnapshot) -> Value {
    json!({
        "system": snapshot.tokens.system,
        "user": snapshot.tokens.user,
        "assistant": snapshot.tokens.assistant,
        "reasoning": snapshot.tokens.reasoning,
        "tool": snapshot.tokens.tool,
        "estimatedTotal": snapshot.tokens.estimated_total,
    })
}

pub fn timeline(project_root: &Path, session_id: &str, _granularity: Option<&str>, _mode: Option<&str>) -> crate::error::Result<Value> {
    let art = load_session(project_root, session_id)?;
    Ok(build_timeline(&art))
}

pub fn browser(project_root: &Path, session_id: &str, step: Option<u64>) -> crate::error::Result<Value> {
    let art = load_session(project_root, session_id)?;
    let snapshot = snapshot_at(&art.steps, step);
    let entries: Vec<Value> = art
        .entries
        .iter()
        .map(|entry| {
            json!({
                "id": entry.id,
                "seq": entry.seq,
                "kind": entry.kind,
                "cat": entry.cat,
                "tokens": entry.tokens,
                "text": entry.text,
                "gone": entry.gone,
            })
        })
        .collect();
    let snapshot_json = snapshot.map(|s| serde_json::to_value(s).unwrap_or(Value::Null));
    Ok(json!({
        "sessionId": session_id,
        "step": step,
        "available": !entries.is_empty() && snapshot.is_some(),
        "entries": entries,
        "snapshot": snapshot_json,
        "categories": snapshot.map(category_tokens),
        "reason": if art.steps.is_empty() && entries.is_empty() {
            "该会话没有上下文快照与 Journal 记录"
        } else if entries.is_empty() {
            "该会话 Journal 没有可浏览条目"
        } else {
            ""
        },
    }))
}

pub fn step_detail(
    project_root: &Path,
    session_id: &str,
    step: Option<u64>,
    category: Option<&str>,
) -> crate::error::Result<Value> {
    let art = load_session(project_root, session_id)?;
    let snapshot = snapshot_at(&art.steps, step);
    let wanted = category.unwrap_or("").trim().to_ascii_lowercase();
    let items: Vec<Value> = art
        .entries
        .iter()
        .filter(|entry| wanted.is_empty() || entry.cat.eq_ignore_ascii_case(&wanted))
        .map(|entry| {
            json!({
                "id": entry.id,
                "seq": entry.seq,
                "kind": entry.kind,
                "cat": entry.cat,
                "tokens": entry.tokens,
                "text": entry.text,
                "gone": entry.gone,
            })
        })
        .collect();
    let snapshot_tokens = snapshot.map(|s| {
        if wanted == "system" {
            json!({ "system": s.tokens.system })
        } else if wanted == "user" {
            json!({ "user": s.tokens.user })
        } else if wanted == "assistant" || wanted == "reasoning" {
            json!({ "assistant": s.tokens.assistant, "reasoning": s.tokens.reasoning })
        } else if wanted == "tool" {
            json!({ "tool": s.tokens.tool })
        } else {
            category_tokens(s)
        }
    });
    Ok(json!({
        "sessionId": session_id,
        "step": step,
        "category": category,
        "available": !items.is_empty() && snapshot.is_some(),
        "items": items,
        "snapshotTokens": snapshot_tokens,
    }))
}

pub fn events(project_root: &Path, session_id: &str, filter: Option<&str>) -> crate::error::Result<Value> {
    let art = load_session(project_root, session_id)?;
    let timeline = build_timeline(&art);
    let all = timeline
        .get("events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let filtered = filter_events(all, filter);
    Ok(json!({
        "sessionId": session_id,
        "filter": filter.unwrap_or("all"),
        "events": filtered,
    }))
}
