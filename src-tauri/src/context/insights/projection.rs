use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::context::budget::estimate_text_tokens;
use crate::context::entry::{Entry, EntryKind};
use crate::context::journal::ContextOp;
use crate::context::insights::commands::build_commands;
use crate::context::insights::events::build_events;
use crate::context::insights::file_activity::build_file_ops;
use crate::context::insights::snapshot::{read_steps, StepSnapshot};
use crate::error::{AppError, Result};
use crate::research::session;
use crate::research::config::ResearchStore;

pub fn project_root() -> Result<PathBuf> {
    Ok(ResearchStore::new().data_dir()?.join("project_data"))
}

pub fn validate_session_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if ok {
        Ok(())
    } else {
        Err(AppError::Store(format!("非法的会话 id：{id}")))
    }
}

#[derive(Clone, Debug)]
pub struct ToolRecord {
    pub index: usize,
    pub name: String,
    pub args: Value,
    pub result: Value,
}

#[derive(Clone, Debug)]
pub struct ProjectedEntry {
    pub id: String,
    pub kind: EntryKind,
    pub cat: String,
    pub tokens: usize,
    pub seq: u64,
    pub time: Option<u64>,
    pub text: String,
    pub gone: bool,
}

pub struct SessionArtifacts {
    pub session_id: String,
    pub title: String,
    pub updated_at_ms: u64,
    pub steps: Vec<StepSnapshot>,
    pub ops: Vec<ContextOp>,
    pub entries: Vec<ProjectedEntry>,
    pub tools: Vec<ToolRecord>,
    pub messages: Vec<Value>,
}

fn read_journal_ops(project_root: &Path, session_id: &str) -> Vec<ContextOp> {
    let path = project_root
        .join(session_id)
        .join("workspace")
        .join(".context")
        .join("journal.jsonl");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<ContextOp>(line).ok())
        .collect()
}

fn read_tool_records(project_root: &Path, session_id: &str) -> Vec<ToolRecord> {
    let path = project_root.join(session_id).join("events.jsonl");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value.get("t").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if name.is_empty() {
            continue;
        }
        let args = match value.get("args").cloned().unwrap_or(Value::Null) {
            Value::String(raw) => serde_json::from_str::<Value>(&raw)
                .ok()
                .filter(Value::is_object)
                .unwrap_or_else(|| Value::Object(Default::default())),
            Value::Object(map) => Value::Object(map),
            _ => Value::Object(Default::default()),
        };
        let result = match value.get("result").cloned().unwrap_or(Value::Null) {
            Value::String(raw) => serde_json::from_str::<Value>(&raw)
                .ok()
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({ "content": raw })),
            other => other,
        };
        out.push(ToolRecord {
            index: out.len(),
            name,
            args,
            result,
        });
    }
    out
}

fn read_messages(project_root: &Path, session_id: &str) -> Vec<Value> {
    let path = project_root.join(session_id).join("messages.jsonl");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

fn cat_of(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::System | EntryKind::Note | EntryKind::Summary => "system",
        EntryKind::User => "user",
        EntryKind::External => "inject",
        EntryKind::Assistant | EntryKind::ToolCall => "assistant",
        EntryKind::ToolResult => "tool",
    }
}

fn text_of(entry: &Entry) -> String {
    let text = entry.content.plain_text();
    let clipped: String = text.chars().take(4000).collect();
    clipped
}

fn project_entries(ops: &[ContextOp]) -> Vec<ProjectedEntry> {
    let mut entries: Vec<ProjectedEntry> = Vec::new();
    let mut notes: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut next_seq: u64 = 0;
    for op in ops {
        match op {
            ContextOp::Append { entry } => {
                next_seq = next_seq.max(entry.created_seq + 1);
                entries.push(ProjectedEntry {
                    id: entry.id.0.clone(),
                    kind: entry.kind,
                    cat: cat_of(entry.kind).to_string(),
                    tokens: entry.tokens_est,
                    seq: entry.created_seq,
                    time: None,
                    text: text_of(entry),
                    gone: false,
                });
            }
            ContextOp::UpdateNote { slot, text } => {
                if let Some(idx) = notes.get(slot).copied() {
                    if let Some(item) = entries.get_mut(idx) {
                        item.text = text.chars().take(4000).collect();
                        item.tokens = estimate_text_tokens(text);
                    }
                } else {
                    let seq = next_seq;
                    next_seq += 1;
                    entries.push(ProjectedEntry {
                        id: format!("note-{slot}"),
                        kind: EntryKind::Note,
                        cat: "system".to_string(),
                        tokens: estimate_text_tokens(text),
                        seq,
                        time: None,
                        text: text.chars().take(4000).collect(),
                        gone: false,
                    });
                    notes.insert(slot.clone(), entries.len() - 1);
                }
            }
            ContextOp::Fold { group } => {
                next_seq = next_seq.max(group.summary.created_seq + 1);
                entries.push(ProjectedEntry {
                    id: group.summary.id.0.clone(),
                    kind: EntryKind::Summary,
                    cat: "inject".to_string(),
                    tokens: group.summary.tokens_est,
                    seq: group.summary.created_seq,
                    time: None,
                    text: text_of(&group.summary),
                    gone: false,
                });
            }
            ContextOp::Restore { .. } => {}
            ContextOp::Expire { entries: ids, .. } => {
                for item in entries.iter_mut() {
                    if ids.iter().any(|id| id.0 == item.id) {
                        item.gone = true;
                    }
                }
            }
        }
    }
    entries.sort_by_key(|entry| entry.seq);
    entries
}

pub fn load_session(project_root: &Path, session_id: &str) -> Result<SessionArtifacts> {
    validate_session_id(session_id)?;
    let metas = session::list(project_root).unwrap_or_default();
    let meta = metas.into_iter().find(|m| m.id == session_id);
    let dir = project_root.join(session_id);
    if !dir.exists() {
        return Err(AppError::Store(format!("会话不存在：{session_id}")));
    }
    let steps = read_steps(project_root, session_id);
    let ops = read_journal_ops(project_root, session_id);
    let entries = project_entries(&ops);
    let tools = read_tool_records(project_root, session_id);
    let messages = read_messages(project_root, session_id);
    let (title, updated_at_ms) = match meta {
        Some(m) => (m.title, m.updated_at.saturating_mul(1000)),
        None => (String::new(), 0),
    };
    Ok(SessionArtifacts {
        session_id: session_id.to_string(),
        title,
        updated_at_ms,
        steps,
        ops,
        entries,
        tools,
        messages,
    })
}

fn tokens_of_step(step: &StepSnapshot) -> usize {
    if step.usage.total_tokens > 0 {
        step.usage.total_tokens
    } else {
        step.tokens.estimated_total
    }
}

pub fn total_tokens(steps: &[StepSnapshot]) -> usize {
    steps.iter().map(tokens_of_step).sum()
}

pub fn token_totals(steps: &[StepSnapshot]) -> (usize, usize, usize, usize, usize) {
    let mut system = 0;
    let mut user = 0;
    let mut assistant = 0;
    let mut tool = 0;
    let mut reasoning = 0;
    for step in steps {
        system += step.tokens.system;
        user += step.tokens.user;
        assistant += step.tokens.assistant;
        tool += step.tokens.tool;
        reasoning += step.tokens.reasoning;
    }
    (system, user, assistant, tool, reasoning)
}

pub fn session_totals(steps: &[StepSnapshot]) -> Value {
    let mut parts = [0usize; 7];
    let mut cache_read = 0usize;
    let mut prompt = 0usize;
    let mut output = 0usize;
    let mut usage_total = 0usize;
    for step in steps {
        parts[0] += step.tokens.system;
        parts[1] += step.tokens.user;
        parts[2] += step.tokens.assistant;
        parts[3] += step.tokens.tool;
        parts[4] += step.tokens.reasoning;
        parts[5] += step.usage.prompt_tokens;
        parts[6] += step.usage.completion_tokens;
        cache_read += step.usage.cached_tokens;
        prompt += step.usage.prompt_tokens;
        output += step.usage.completion_tokens;
        usage_total += step.usage.total_tokens;
    }
    let _ = usage_total;
    json!({
        "system": parts[0],
        "user": parts[1],
        "assistant": parts[2],
        "tool": parts[3],
        "reasoning": parts[4],
        "promptTokens": prompt,
        "completionTokens": output,
        "cachedTokens": cache_read,
        "totalTokens": total_tokens(steps),
    })
}

fn request_of(step: &StepSnapshot, seq: u64, index: usize) -> Value {
    let tool_calls = step.tools.len();
    let assistant = step.tokens.assistant + step.tokens.reasoning;
    json!({
        "seq": seq,
        "turn": step.turn,
        "step": if step.step > 0 { step.step } else { index + 1 },
        "time": step.ts_ms,
        "system": step.tokens.system,
        "tools": 0,
        "user": step.tokens.user,
        "inject": 0,
        "assistant": assistant,
        "tool": step.tokens.tool,
        "skill": 0,
        "total": step.tokens.estimated_total,
        "prompt": step.usage.prompt_tokens,
        "output": step.usage.completion_tokens,
        "cacheRead": step.usage.cached_tokens,
        "durationMs": step.duration_ms,
        "activeMs": step.duration_ms,
        "stepCount": if tool_calls > 0 { tool_calls } else { 1 },
    })
}

pub fn current_of_last(last: Option<&StepSnapshot>) -> Value {
    let Some(step) = last else {
        return json!({
            "system": 0, "tools": 0, "user": 0, "inject": 0, "skill": 0,
            "assistant": 0, "assistantReasoning": 0, "tool": 0, "total": 0,
        });
    };
    json!({
        "system": step.tokens.system,
        "tools": 0,
        "user": step.tokens.user,
        "inject": 0,
        "skill": 0,
        "assistant": step.tokens.assistant,
        "assistantReasoning": step.tokens.reasoning,
        "tool": step.tokens.tool,
        "total": step.tokens.estimated_total,
    })
}

pub fn headers_of(steps: &[StepSnapshot]) -> Value {
    let Some(first) = steps.first() else {
        return json!({ "headers": [] });
    };
    json!({
        "headers": [{
            "seq": 1,
            "time": first.ts_ms,
            "systemTokens": first.tokens.system,
            "tools": [],
        }]
    })
}

pub fn breakdown_of(steps: &[StepSnapshot]) -> Option<Value> {
    let last = steps.last()?;
    let messages = last.tokens.user + last.tokens.assistant + last.tokens.reasoning + last.tokens.tool;
    Some(json!({
        "systemTokens": last.tokens.system,
        "toolsTokens": 0,
        "messageTokens": messages,
    }))
}

pub fn token_usage_of(steps: &[StepSnapshot]) -> Option<Value> {
    let last = steps.last()?;
    if last.usage.total_tokens == 0 && last.usage.prompt_tokens == 0 {
        return None;
    }
    Some(json!({
        "uncachedInputTokens": last.usage.prompt_tokens.saturating_sub(last.usage.cached_tokens),
        "outputTokens": last.usage.completion_tokens,
        "cacheReadTokens": last.usage.cached_tokens,
        "cacheWriteTokens": 0,
    }))
}

pub fn tool_tally_of(steps: &[StepSnapshot]) -> Value {
    let mut map = serde_json::Map::new();
    for step in steps {
        for tool in &step.tools {
            let key = tool.name.clone();
            let next = map.get(&key).and_then(Value::as_u64).unwrap_or(0) + 1;
            map.insert(key, json!(next));
        }
    }
    Value::Object(map)
}

pub fn timing_of(steps: &[StepSnapshot]) -> Value {
    let mut wall = 0u64;
    let mut tools_ms = 0u64;
    let mut tool_calls = 0u64;
    let mut tools_map = serde_json::Map::new();
    for step in steps {
        wall += step.duration_ms;
        for tool in &step.tools {
            tool_calls += 1;
            tools_ms += tool.duration_ms;
            let entry = tools_map
                .entry(tool.name.clone())
                .or_insert_with(|| json!({ "calls": 0, "ms": 0 }));
            let calls = entry.get("calls").and_then(Value::as_u64).unwrap_or(0) + 1;
            let ms = entry.get("ms").and_then(Value::as_u64).unwrap_or(0) + tool.duration_ms;
            *entry = json!({ "calls": calls, "ms": ms });
        }
    }
    json!({
        "wallMs": wall,
        "ttftMs": 0,
        "genMs": wall,
        "calls": steps.len(),
        "toolsMs": tools_ms,
        "toolBusyMs": tools_ms,
        "toolCalls": tool_calls,
        "tools": Value::Object(tools_map),
        "idleMs": 0,
    })
}

fn conversation_nodes(messages: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    let mut calls: std::collections::HashMap<String, (String, String)> = std::collections::HashMap::new();
    let mut seq = 0u64;
    for message in messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        if role == "system" {
            continue;
        }
        if role == "assistant" {
            if let Some(list) = message.get("tool_calls").and_then(Value::as_array) {
                for call in list {
                    let id = call.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                    let name = call
                        .pointer("/function/name")
                        .and_then(Value::as_str)
                        .unwrap_or("?")
                        .to_string();
                    let args = call
                        .pointer("/function/arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if !id.is_empty() {
                        calls.insert(id, (name, args));
                    }
                }
            }
        }
        seq += 1;
        let node = match role {
            "user" => {
                let text = message
                    .get("content")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| message.get("content").map(|v| v.to_string()).unwrap_or_default());
                json!({
                    "kind": "user",
                    "seq": seq,
                    "content": [{ "type": "text", "text": text }],
                })
            }
            "assistant" => {
                let text = message.get("content").and_then(Value::as_str).unwrap_or("");
                let reasoning = message
                    .get("reasoning_content")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mut blocks = Vec::new();
                if !reasoning.is_empty() {
                    blocks.push(json!({ "kind": "reasoning", "text": reasoning }));
                }
                if !text.is_empty() {
                    blocks.push(json!({ "kind": "text", "text": text }));
                }
                if let Some(list) = message.get("tool_calls").and_then(Value::as_array) {
                    for call in list {
                        blocks.push(json!({
                            "kind": "tool-call",
                            "name": call.pointer("/function/name").and_then(Value::as_str).unwrap_or("?"),
                            "argsRaw": call.pointer("/function/arguments").and_then(Value::as_str).unwrap_or(""),
                        }));
                    }
                }
                json!({ "kind": "assistant", "seq": seq, "blocks": blocks })
            }
            "tool" => {
                let call_id = message.get("tool_call_id").and_then(Value::as_str).unwrap_or("");
                let call = calls.get(call_id).map(|(name, args)| {
                    json!({ "name": name, "argsRaw": args })
                });
                let text = message.get("content").and_then(Value::as_str).unwrap_or("");
                json!({
                    "kind": "tool-result",
                    "seq": seq,
                    "call": call,
                    "content": [{ "type": "text", "text": text }],
                    "isError": false,
                })
            }
            _ => continue,
        };
        out.push(node);
    }
    out
}

pub fn build_timeline(art: &SessionArtifacts) -> Value {
    let steps = &art.steps;
    let mut requests = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let seq = if step.step > 0 { step.step as u64 } else { (index + 1) as u64 };
        requests.push(request_of(step, seq, index));
    }
    let events = build_events(steps, &art.ops, &art.entries);
    let nodes: Vec<Value> = art
        .entries
        .iter()
        .map(|entry| {
            let mut node = json!({
                "seq": entry.seq,
                "cat": entry.cat,
                "tokens": entry.tokens,
                "text": entry.text,
                "name": entry.id,
            });
            if entry.gone {
                node["gone"] = json!(1);
            }
            node
        })
        .collect();
    let file_ops = build_file_ops(&art.tools, &art.session_id);
    let command_data = build_commands(&art.tools, &art.session_id);
    let tally = tool_tally_of(steps);
    let tool_calls: u64 = tally.as_object().map(|m| m.values().filter_map(Value::as_u64).sum()).unwrap_or(0);
    let counts = json!({
        "turns": steps.iter().map(|s| s.turn).max().unwrap_or(0),
        "steps": steps.len(),
        "injects": events.iter().filter(|e| e["kind"] == "inject").count(),
        "compactions": events.iter().filter(|e| e["kind"] == "compaction").count(),
        "prunes": events.iter().filter(|e| e["kind"] == "prune").count(),
        "skills": 0,
        "events": events.len(),
        "modelSwitches": events.iter().filter(|e| e["kind"] == "model").count(),
    });
    let last_req = requests.last().cloned();
    let last = last_req.as_ref().map(|req| {
        let mut out = json!({
            "seq": req["seq"],
            "total": req["total"],
            "prompt": req["prompt"],
        });
        if out["prompt"].as_u64().unwrap_or(0) == 0 {
            if let Some(obj) = out.as_object_mut() {
                obj.remove("prompt");
            }
        }
        out
    });
    let user_messages = art
        .messages
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        .count();
    let answers = art
        .messages
        .iter()
        .filter(|m| {
            m.get("role").and_then(Value::as_str) == Some("assistant")
                && m.get("content").and_then(Value::as_str).map(|s| !s.trim().is_empty()).unwrap_or(false)
        })
        .count();
    let last_user = art
        .messages
        .iter()
        .rev()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        .and_then(|m| m.get("content").and_then(Value::as_str))
        .map(|s| s.chars().take(200).collect::<String>());
    let model = steps.iter().rev().find(|s| !s.model.is_empty()).map(|s| s.model.clone());
    let mut timeline = json!({
        "ok": true,
        "model": model,
        "current": current_of_last(steps.last()),
        "requests": requests,
        "events": events,
        "nodes": nodes,
        "droppedNodes": art.entries.iter().filter(|e| e.gone).count(),
        "archive": [],
        "toolCalls": tool_calls,
        "images": 0,
        "toolTally": tally,
        "programTally": {},
        "humanInputs": user_messages,
        "answers": answers,
        "counts": counts,
        "timing": timing_of(steps),
        "fileOps": file_ops["ops"],
        "commands": command_data["commands"],
        "commandStats": command_data["stats"],
    });
    if let Some(last) = last {
        timeline["last"] = last;
    }
    if let Some(user) = last_user {
        timeline["lastUser"] = json!(user);
    }
    timeline
}

pub fn build_session_payload(art: &SessionArtifacts) -> Value {
    let steps_json: Vec<Value> = art
        .steps
        .iter()
        .map(|step| serde_json::to_value(step).unwrap_or(Value::Null))
        .collect();
    let timeline = build_timeline(art);
    let events = timeline["events"].clone();
    let tool_tally = tool_tally_of(&art.steps);
    let tool_calls: u64 = art.steps.iter().map(|s| s.tools.len() as u64).sum();
    let prompt: usize = art.steps.iter().map(|s| s.usage.prompt_tokens).sum();
    let cached: usize = art.steps.iter().map(|s| s.usage.cached_tokens).sum();
    let cache_hit_rate = if prompt > 0 { (cached as f64 / prompt as f64 * 100.0).round() } else { 0.0 };
    let total = total_tokens(&art.steps);
    let estimated: usize = art.steps.iter().map(|s| s.tokens.estimated_total).sum();
    let messages = art.messages.len();
    let nodes = conversation_nodes(&art.messages);
    let headers = headers_of(&art.steps);
    let breakdown = breakdown_of(&art.steps);
    let token_usage = token_usage_of(&art.steps);
    let mut payload = json!({
        "sessionId": art.session_id,
        "title": art.title,
        "hasSnapshot": !art.steps.is_empty(),
        "steps": steps_json,
        "rounds": art.steps.iter().map(|s| s.turn).max().unwrap_or(0),
        "messages": messages,
        "toolCalls": tool_calls,
        "cacheHitRate": cache_hit_rate,
        "cacheHit": cache_hit_rate,
        "totalTokens": total,
        "estimatedTokens": estimated,
        "tokens": total,
        "current": current_of_last(art.steps.last()),
        "usage": {
            "promptTokens": art.steps.iter().map(|s| s.usage.prompt_tokens).sum::<usize>(),
            "completionTokens": art.steps.iter().map(|s| s.usage.completion_tokens).sum::<usize>(),
            "cachedTokens": cached,
            "totalTokens": total,
        },
        "toolTally": tool_tally,
        "events": events,
        "headers": headers,
        "timeline": timeline,
        "conversationNodes": nodes,
        "breakdown": breakdown,
        "tokenUsage": token_usage,
    });
    if breakdown.is_none() {
        payload["breakdown"] = Value::Null;
    }
    payload
}
