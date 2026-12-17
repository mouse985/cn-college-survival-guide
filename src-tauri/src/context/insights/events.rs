use serde_json::{json, Value};

use crate::context::insights::projection::ProjectedEntry;
use crate::context::journal::ContextOp;
use crate::context::insights::snapshot::StepSnapshot;

fn parse_count(detail: &str, key: &str) -> Option<usize> {
    let needle = format!("{key}=");
    let start = detail.find(&needle)? + needle.len();
    let digits: String = detail[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

pub fn build_events(steps: &[StepSnapshot], ops: &[ContextOp], entries: &[ProjectedEntry]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut seq = 0u64;
    let mut next_seq = || {
        seq += 1;
        seq
    };
    let has_snapshot_fold = steps.iter().any(|s| s.events.iter().any(|e| e.kind == "fold"));
    let has_snapshot_expire = steps.iter().any(|s| {
        s.events
            .iter()
            .any(|e| e.kind == "truncate" || e.kind == "expire")
    });
    let first_ts = steps.first().map(|s| s.ts_ms).unwrap_or(0);
    for step in steps {
        for ev in &step.events {
            let s = next_seq();
            let record = match ev.kind.as_str() {
                "fold" => {
                    let count = parse_count(&ev.detail, "sources").unwrap_or(0);
                    json!({
                        "seq": s,
                        "time": step.ts_ms,
                        "kind": "compaction",
                        "count": count,
                        "turn": step.turn,
                        "step": step.step,
                        "detail": ev.detail,
                        "tokens": ev.tokens_delta.max(0),
                    })
                }
                "truncate" | "expire" => {
                    let count = parse_count(&ev.detail, "entries").unwrap_or(0);
                    json!({
                        "seq": s,
                        "time": step.ts_ms,
                        "kind": "prune",
                        "count": count,
                        "turn": step.turn,
                        "step": step.step,
                        "name": ev.kind,
                        "detail": ev.detail,
                        "tokens": ev.tokens_delta.max(0),
                    })
                }
                "inject" | "retrieval" => json!({
                    "seq": s,
                    "time": step.ts_ms,
                    "kind": "inject",
                    "tokens": ev.tokens_delta.max(0),
                    "turn": step.turn,
                    "step": step.step,
                    "detail": ev.detail,
                }),
                "model" => json!({
                    "seq": s,
                    "time": step.ts_ms,
                    "kind": "model",
                    "from": ev.detail.split("->").next().unwrap_or("").trim(),
                    "to": ev.detail.split("->").nth(1).unwrap_or("").trim(),
                    "turn": step.turn,
                    "step": step.step,
                }),
                "over_budget" => json!({
                    "seq": s,
                    "time": step.ts_ms,
                    "kind": "prune",
                    "form": "over-budget",
                    "turn": step.turn,
                    "step": step.step,
                    "detail": ev.detail,
                }),
                "error" => json!({
                    "seq": s,
                    "time": step.ts_ms,
                    "kind": "prune",
                    "form": "error",
                    "turn": step.turn,
                    "step": step.step,
                    "detail": ev.detail,
                }),
                _ => json!({
                    "seq": s,
                    "time": step.ts_ms,
                    "kind": "inject",
                    "form": ev.kind,
                    "name": ev.kind,
                    "turn": step.turn,
                    "step": step.step,
                    "detail": ev.detail,
                    "tokens": ev.tokens_delta.max(0),
                }),
            };
            out.push(record);
        }
    }
    let mut prev_model = String::new();
    for step in steps {
        if !step.model.is_empty() && !prev_model.is_empty() && step.model != prev_model {
            let s = next_seq();
            out.push(json!({
                "seq": s,
                "time": step.ts_ms,
                "kind": "model",
                "from": prev_model,
                "to": step.model,
                "turn": step.turn,
                "step": step.step,
            }));
        }
        if !step.model.is_empty() {
            prev_model = step.model.clone();
        }
    }
    for op in ops {
        match op {
            ContextOp::Append { entry } => {
                if entry.kind == crate::context::entry::EntryKind::External {
                    let s = next_seq();
                    let name = entry
                        .tags
                        .first()
                        .map(|t| t.0.clone())
                        .unwrap_or_else(|| "external".to_string());
                    out.push(json!({
                        "seq": s,
                        "time": first_ts,
                        "kind": "inject",
                        "form": "external",
                        "name": name,
                        "tokens": entry.tokens_est,
                        "detail": entry.content.plain_text().chars().take(160).collect::<String>(),
                    }));
                }
            }
            ContextOp::Fold { group } => {
                if !has_snapshot_fold {
                    let s = next_seq();
                    out.push(json!({
                        "seq": s,
                        "time": first_ts,
                        "kind": "compaction",
                        "count": group.effective_entries.len(),
                        "tokens": group.summary.tokens_est,
                        "detail": format!("fold {}", group.id.0),
                    }));
                }
            }
            ContextOp::Expire { entries: ids, .. } => {
                if !has_snapshot_expire {
                    let s = next_seq();
                    out.push(json!({
                        "seq": s,
                        "time": first_ts,
                        "kind": "prune",
                        "count": ids.len(),
                        "detail": format!("expire {}", ids.len()),
                    }));
                }
            }
            _ => {}
        }
    }
    let _ = entries;
    out.sort_by_key(|e| {
        (
            e.get("time").and_then(Value::as_u64).unwrap_or(0),
            e.get("seq").and_then(Value::as_u64).unwrap_or(0),
        )
    });
    out
}

pub fn filter_events(events: Vec<Value>, filter: Option<&str>) -> Vec<Value> {
    let Some(raw) = filter else {
        return events;
    };
    let key = raw.trim().to_ascii_lowercase();
    let wanted = match key.as_str() {
        "" | "all" | "全部" => return events,
        "inject" | "注入" => "inject",
        "compaction" | "compress" | "压缩" => "compaction",
        "prune" | "truncate" | "剪枝" => "prune",
        "model" | "switch" | "切换" => "model",
        _ => return events,
    };
    events
        .into_iter()
        .filter(|e| e.get("kind").and_then(Value::as_str) == Some(wanted))
        .collect()
}
