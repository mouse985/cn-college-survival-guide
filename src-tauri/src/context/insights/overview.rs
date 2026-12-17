use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use chrono::{Local, TimeZone};
use serde_json::{json, Value};

use crate::context::insights::commands::build_commands;
use crate::context::insights::projection::{load_session, timing_of, token_totals, tool_tally_of};
use crate::context::insights::snapshot::StepSnapshot;

fn day_key(ts_ms: u64) -> String {
    Local
        .timestamp_millis_opt(ts_ms as i64)
        .single()
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "1970-01-01".to_string())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

struct Window {
    days: Vec<String>,
    start_ms: u64,
}

fn window_of(range: Option<&str>) -> Window {
    let now = now_ms();
    let day_ms = 86_400_000u64;
    let now_day = day_key(now);
    let raw = range.unwrap_or("7d");
    if let Some(rest) = raw.strip_prefix("custom:") {
        let mut parts = rest.split(':');
        let start = parts.next().and_then(|s| s.parse::<u64>().ok());
        let end = parts.next().and_then(|s| s.parse::<u64>().ok());
        if let (Some(start), Some(end)) = (start, end) {
            let end = end.max(start);
            let start_day = day_key(start);
            let end_day = day_key(end);
            let mut days = Vec::new();
            let mut cursor = start;
            let mut guard = 0;
            while cursor <= end && guard < 366 * 3 {
                let key = day_key(cursor);
                if days.last() != Some(&key) {
                    days.push(key);
                }
                cursor = cursor.saturating_add(day_ms);
                guard += 1;
            }
            if days.is_empty() {
                days.push(start_day);
            }
            if days.last() != Some(&end_day) {
                days.push(end_day);
            }
            return Window { days, start_ms: start };
        }
    }
    let (count, span_ms) = match raw {
        "today" => (1usize, day_ms),
        "30d" => (30usize, 30 * day_ms),
        "all" => (60usize, 60 * day_ms),
        _ => (7usize, 7 * day_ms),
    };
    let mut days = Vec::new();
    for i in (0..count).rev() {
        let ts = now.saturating_sub((i as u64) * day_ms);
        let key = day_key(ts);
        if days.last() == Some(&key) {
            continue;
        }
        days.push(key);
    }
    if days.last() != Some(&now_day) {
        days.push(now_day);
    }
    Window {
        days,
        start_ms: now.saturating_sub(span_ms),
    }
}

fn tokens_by_day(steps: &[StepSnapshot]) -> BTreeMap<String, (usize, BTreeSet<String>)> {
    let mut out: BTreeMap<String, (usize, BTreeSet<String>)> = BTreeMap::new();
    for step in steps {
        let key = day_key(step.ts_ms);
        let entry = out.entry(key).or_insert_with(|| (0, BTreeSet::new()));
        entry.0 += if step.usage.total_tokens > 0 {
            step.usage.total_tokens
        } else {
            step.tokens.estimated_total
        };
        entry.1.insert(step.session_id.clone());
    }
    out
}

pub fn overview(project_root: &Path, range: Option<&str>) -> crate::error::Result<Value> {
    let window = window_of(range);
    let range_label = range.unwrap_or("7d").to_string();
    let metas = crate::research::session::list(project_root).unwrap_or_default();
    let total_sessions = metas.len();

    struct SessionRow {
        id: String,
        title: String,
        updated_at_ms: u64,
        steps: Vec<StepSnapshot>,
        tokens: usize,
        parts: Vec<(String, usize)>,
        total: usize,
        series: Vec<Value>,
        timing: Value,
        tally: Value,
        commands: Vec<Value>,
        command_stats: Value,
        has_usage: bool,
        prompt: usize,
        cached: usize,
        model: String,
    }

    let mut rows: Vec<SessionRow> = Vec::new();
    let mut all_scoped_steps: Vec<StepSnapshot> = Vec::new();
    for meta in &metas {
        let Ok(art) = load_session(project_root, &meta.id) else {
            continue;
        };
        let scoped: Vec<StepSnapshot> = art
            .steps
            .iter()
            .filter(|s| s.ts_ms >= window.start_ms)
            .cloned()
            .collect();
        if scoped.is_empty() && meta.updated_at.saturating_mul(1000) < window.start_ms {
            continue;
        }
        all_scoped_steps.extend(scoped.iter().cloned());
        let tokens: usize = scoped
            .iter()
            .map(|s| if s.usage.total_tokens > 0 { s.usage.total_tokens } else { s.tokens.estimated_total })
            .sum();
        let (system, user, assistant, tool, reasoning) = token_totals(&scoped);
        let parts = vec![
            ("system".to_string(), system),
            ("tools".to_string(), 0),
            ("user".to_string(), user),
            ("inject".to_string(), 0),
            ("assistant".to_string(), assistant + reasoning),
            ("tool".to_string(), tool),
        ];
        let total = scoped.last().map(|s| s.tokens.estimated_total).unwrap_or(0);
        let requests: Vec<Value> = scoped
            .iter()
            .map(|s| {
                json!({
                    "seq": s.step,
                    "time": s.ts_ms,
                    "total": s.tokens.estimated_total,
                    "prompt": s.usage.prompt_tokens,
                })
            })
            .collect();
        let _ = requests;
        let series: Vec<Value> = {
            let mut by_day: BTreeMap<String, usize> = BTreeMap::new();
            for step in &scoped {
                let key = day_key(step.ts_ms);
                let add = if step.usage.total_tokens > 0 { step.usage.total_tokens } else { step.tokens.estimated_total };
                *by_day.entry(key).or_insert(0) += add;
            }
            by_day
                .into_iter()
                .map(|(day, tokens)| json!({ "from": day, "to": day, "tokens": tokens, "costUsd": null }))
                .collect()
        };
        let timing = timing_of(&scoped);
        let tally = tool_tally_of(&scoped);
        let command_data = build_commands(&art.tools, &art.session_id);
        let prompt: usize = scoped.iter().map(|s| s.usage.prompt_tokens).sum();
        let cached: usize = scoped.iter().map(|s| s.usage.cached_tokens).sum();
        let has_usage = scoped.iter().any(|s| s.usage.total_tokens > 0);
        let model = scoped
            .iter()
            .rev()
            .find(|s| !s.model.is_empty())
            .map(|s| s.model.clone())
            .unwrap_or_default();
        rows.push(SessionRow {
            id: meta.id.clone(),
            title: if meta.title.trim().is_empty() { meta.id.clone() } else { meta.title.clone() },
            updated_at_ms: meta.updated_at.saturating_mul(1000).max(scoped.last().map(|s| s.ts_ms).unwrap_or(0)),
            steps: scoped,
            tokens,
            parts,
            total,
            series,
            timing,
            tally,
            commands: command_data
                .get("commands")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            command_stats: command_data.get("stats").cloned().unwrap_or(Value::Null),
            has_usage,
            prompt,
            cached,
            model,
        });
    }
    rows.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));

    let total_tokens: usize = rows.iter().map(|r| r.tokens).sum();
    let total_turns: usize = rows.iter().map(|r| r.steps.iter().map(|s| s.turn).max().unwrap_or(0)).sum();
    let total_prompt: usize = rows.iter().map(|r| r.prompt).sum();
    let total_cached: usize = rows.iter().map(|r| r.cached).sum();
    let usage_sessions = rows.iter().filter(|r| r.has_usage).count();
    let cache_hit = if total_prompt > 0 {
        Some(format!("{:.1}", total_cached as f64 / total_prompt as f64 * 100.0))
    } else {
        None
    };
    let mut token_parts = [0usize; 6];
    for row in &rows {
        for (idx, (_, value)) in row.parts.iter().enumerate() {
            if idx < token_parts.len() {
                token_parts[idx] += value;
            }
        }
    }
    let token_parts_json: Vec<Value> = ["system", "tools", "user", "inject", "assistant", "tool"]
        .iter()
        .enumerate()
        .map(|(i, key)| json!({ "key": key, "value": token_parts[i] }))
        .collect();
    let combined_timing = timing_of(&all_scoped_steps);
    let wall_ms = combined_timing.get("wallMs").and_then(Value::as_u64).unwrap_or(0);
    let tools_ms = combined_timing.get("toolsMs").and_then(Value::as_u64).unwrap_or(0);
    let tool_calls = combined_timing.get("toolCalls").and_then(Value::as_u64).unwrap_or(0);
    let steps_count: usize = all_scoped_steps.len();
    let day_map = tokens_by_day(&all_scoped_steps);

    let mut series: Vec<Value> = Vec::new();
    let mut days: Vec<Value> = Vec::new();
    for day in &window.days {
        let (tokens, sessions) = day_map
            .get(day)
            .map(|(t, set)| (*t, set.len()))
            .unwrap_or((0, 0));
        series.push(json!({ "from": day, "to": day, "tokens": tokens, "costUsd": null }));
        days.push(json!({ "key": day, "tokens": tokens, "sessions": sessions, "costUsd": null }));
    }
    let today = window.days.last().cloned().unwrap_or_else(|| day_key(now_ms()));

    let summary = json!({
        "sessions": rows.len(),
        "sessionsTotal": total_sessions,
        "sessionsArchived": 0,
        "archivedScoped": 0,
        "tokens": total_tokens,
        "turns": total_turns,
        "costUsd": null,
        "costSessions": 0,
        "usageSessions": usage_sessions,
        "cacheHit": cache_hit,
        "tokenParts": token_parts_json,
        "timing": combined_timing,
        "windowTiming": {
            "calls": steps_count,
            "toolCalls": tool_calls,
            "toolsMs": tools_ms,
            "activeMs": wall_ms,
        },
        "series": series,
        "coverage": {
            "complete": true,
            "running": false,
            "remaining": 0,
            "failed": 0,
            "total": total_sessions,
            "covered": total_sessions,
            "unsupported": 0,
            "unreadable": 0,
        },
    });

    let page_items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let parts: Vec<Value> = row
                .parts
                .iter()
                .map(|(key, value)| json!({ "key": key, "value": value }))
                .collect();
            let turns = row.steps.iter().map(|s| s.turn).max().unwrap_or(0);
            json!({
                "id": row.id,
                "title": row.title,
                "updatedAt": row.updated_at_ms,
                "running": false,
                "archived": false,
                "group": "科研会话",
                "tokens": row.tokens,
                "turns": turns,
                "steps": row.steps.len(),
                "parts": parts,
                "total": row.total,
                "model": if row.model.is_empty() { Value::Null } else { json!(row.model) },
                "costUsd": null,
            })
        })
        .collect();
    let groups = if page_items.is_empty() {
        vec![]
    } else {
        vec![json!({ "key": "科研会话", "count": page_items.len() })]
    };
    let page = json!({
        "items": page_items,
        "index": 0,
        "count": 1,
        "total": rows.len(),
        "scopeTotal": rows.len(),
        "groups": groups,
    });

    let projects = vec![json!({ "key": "科研会话", "tokens": total_tokens, "sessions": rows.len() })];

    let mut tool_stats: BTreeMap<String, (usize, BTreeSet<String>, u64)> = BTreeMap::new();
    let mut cmd_stats: BTreeMap<String, (usize, BTreeSet<String>, u64)> = BTreeMap::new();
    for row in &rows {
        for step in &row.steps {
            for tool in &step.tools {
                let entry = tool_stats
                    .entry(tool.name.clone())
                    .or_insert_with(|| (0, BTreeSet::new(), 0));
                entry.0 += 1;
                entry.1.insert(row.id.clone());
                entry.2 = entry.2.max(step.ts_ms);
            }
        }
        for cmd in &row.commands {
            let name = cmd.get("cmd").and_then(Value::as_str).unwrap_or("").to_string();
            let program = name.split_whitespace().next().unwrap_or("").to_string();
            if program.is_empty() {
                continue;
            }
            let entry = cmd_stats
                .entry(program)
                .or_insert_with(|| (0, BTreeSet::new(), 0));
            entry.0 += 1;
            entry.1.insert(row.id.clone());
            entry.2 = entry.2.max(row.updated_at_ms);
        }
    }
    let tool_list: Vec<Value> = tool_stats
        .into_iter()
        .map(|(name, (n, sessions, last))| json!({ "name": name, "n": n, "sessions": sessions.len(), "last": last }))
        .collect();
    let cmd_list: Vec<Value> = cmd_stats
        .into_iter()
        .map(|(name, (n, sessions, last))| json!({ "name": name, "n": n, "sessions": sessions.len(), "last": last }))
        .collect();
    let revision = format!("real-{}-{}-{}", rows.len(), total_tokens, steps_count);
    Ok(json!({
        "range": range_label,
        "revision": revision,
        "pricingReady": false,
        "parts": {
            "summary": { "summary": summary },
            "days": { "days": days, "today": today },
            "page": { "page": page },
            "projects": { "projects": projects },
            "tally": {
                "skills": { "tally": { "field": "skills", "stats": [] } },
                "tools": { "tally": { "field": "tools", "stats": tool_list } },
                "cmds": { "tally": { "field": "cmds", "stats": cmd_list } },
            },
        },
    }))
}
