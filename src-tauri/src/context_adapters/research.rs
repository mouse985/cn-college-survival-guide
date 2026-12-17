use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::context::insights::snapshot::{
    append_step, classify_prepared_tokens, StepEvent, StepSnapshot, StepTool, StepUsage,
};
use crate::context::{
    Content, ContextError, ContextHandle, ContextProfile, ContextReport, ContextToolOutcome,
    EntryDraft, EntryKind, JsonlJournal, Origin, Part, RenderMessage, Tag, Usage,
};
use crate::error::{AppError, Result};
use crate::knowledge::LiteratureExcerpt;

pub struct PreparedResearch {
    pub messages: Vec<Value>,
    pub report: ContextReport,
}

struct PendingStep {
    snapshot: StepSnapshot,
    started: std::time::Instant,
}

pub struct ResearchContext {
    handle: ContextHandle,
    pending_retrievals: Vec<LiteratureExcerpt>,
    project_root: PathBuf,
    session_id: String,
    model: String,
    step_seq: usize,
    pending_step: Option<PendingStep>,
}

impl ResearchContext {
    /// 打开会话上下文：journal 位于 `<project_root>/<session_id>/workspace/.context/journal.jsonl`。
    /// 新 journal 且 resume 时回放会话历史；已有 journal 续聊时只追加本次新用户消息。
    pub fn open(
        project_root: &Path,
        session_id: &str,
        system_prompt: &str,
        resume: bool,
        history: &[Value],
        user_message: &Value,
        working_budget: usize,
    ) -> Result<Self> {
        let path = journal_path(project_root, session_id);
        let mut existed = std::fs::metadata(&path).map(|meta| meta.len() > 0).unwrap_or(false);
        if !resume {
            if path.exists() {
                std::fs::remove_file(&path).map_err(|e| {
                    AppError::Io(format!("重置上下文日志 {} 失败: {e}", path.display()))
                })?;
            }
            let snapshot = path.with_file_name("compression_state.json");
            if snapshot.exists() {
                std::fs::remove_file(&snapshot).map_err(|e| {
                    AppError::Io(format!("重置上下文压缩状态 {} 失败: {e}", snapshot.display()))
                })?;
            }
            existed = false;
        }
        let store = JsonlJournal::new(&path).map_err(map_context)?;
        let mut handle =
            ContextHandle::new(ContextProfile::research_with_budget(working_budget), Box::new(store))
                .map_err(map_context)?;
        // 系统提示词走 Note 槽位：续聊与 key_update 热刷新都能原地更新，且不追加重复 System
        handle
            .update_note("system", system_prompt)
            .map_err(map_context)?;
        if !existed && resume {
            for message in history {
                push_message_into(&mut handle, message)?;
            }
        }
        let duplicate_user = resume && last_is_same_user(&handle, user_message);
        if !duplicate_user {
            push_message_into(&mut handle, user_message)?;
        }
        Ok(Self {
            handle,
            pending_retrievals: Vec::new(),
            project_root: project_root.to_path_buf(),
            session_id: session_id.to_string(),
            model: String::new(),
            step_seq: 0,
            pending_step: None,
        })
    }

    pub fn set_model(&mut self, model: &str) {
        self.model = model.to_string();
    }

    /// 模型返回后记录请求耗时与 usage（流式无 usage 时保持 0，不编造）。
    pub fn record_step_response(&mut self, duration_ms: u64, usage: StepUsage) {
        self.handle.commit_usage(Usage {
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            cached_tokens: usage.cached_tokens,
            total_tokens: usage.total_tokens,
        });
        if let Some(pending) = self.pending_step.as_mut() {
            pending.snapshot.duration_ms = duration_ms;
            pending.snapshot.usage = usage;
        }
    }

    pub fn context_tool_definitions(&self) -> Vec<Value> {
        self.handle.context_tool_definitions()
    }

    pub fn execute_context_tool(
        &mut self,
        name: &str,
        arguments: &str,
        call_id: Option<&str>,
    ) -> Result<Option<ContextToolOutcome>> {
        self.handle
            .execute_context_tool(name, arguments, call_id)
            .map_err(map_context)
    }

    pub fn record_step_tool(&mut self, tool: StepTool) {
        if let Some(pending) = self.pending_step.as_mut() {
            pending.snapshot.tools.push(tool);
        }
    }

    pub fn mark_step_error(&mut self, message: &str) {
        if let Some(pending) = self.pending_step.as_mut() {
            pending.snapshot.events.push(StepEvent {
                kind: "error".to_string(),
                detail: message.chars().take(400).collect(),
                tokens_delta: 0,
            });
        }
    }

    /// 落盘上一轮 StepSnapshot（下一次 prepare 前或整轮运行结束时调用）。
    pub fn finish_step(&mut self) -> Result<()> {
        let Some(mut pending) = self.pending_step.take() else {
            return Ok(());
        };
        if pending.snapshot.duration_ms == 0 {
            pending.snapshot.duration_ms = pending.started.elapsed().as_millis() as u64;
        }
        append_step(&self.project_root, &pending.snapshot)
            .map_err(|e| AppError::Io(format!("写入上下文步快照失败: {e}")))
    }

    pub fn refresh_system(&mut self, system_prompt: &str) -> Result<()> {
        self.handle
            .update_note("system", system_prompt)
            .map_err(map_context)?;
        Ok(())
    }

    pub fn push_message(&mut self, message: &Value) -> Result<()> {
        push_message_into(&mut self.handle, message)
    }

    pub fn push_reminder(&mut self, text: &str) -> Result<()> {
        self.handle
            .append(
                EntryDraft::text(EntryKind::User, text)
                    .with_tag("reminder")
                    .with_origin(Origin::Machine),
            )
            .map_err(map_context)?;
        Ok(())
    }

    /// 记录 search_knowledge 命中的片段为检索来源条目；在下一轮 prepare 时落进上下文，
    /// 避免 External(User 角色) 插进 assistant tool_calls 与 tool 回执之间。
    pub fn record_retrieval(&mut self, excerpts: &[LiteratureExcerpt]) {
        self.pending_retrievals.extend(excerpts.iter().cloned());
    }

    pub fn prepare(&mut self) -> Result<PreparedResearch> {
        self.finish_step()?;
        self.flush_retrievals()?;
        let prepared = self.handle.prepare().map_err(map_context)?;
        self.step_seq += 1;
        let mut snapshot = StepSnapshot::new(
            &self.session_id,
            1,
            self.step_seq,
            &self.model,
        );
        snapshot.tokens = classify_prepared_tokens(&prepared.messages);
        if prepared.report.over_budget {
            snapshot.events.push(StepEvent {
                kind: "over_budget".to_string(),
                detail: format!(
                    "estimated={} limit={}",
                    prepared.report.estimated_tokens, prepared.report.limit
                ),
                tokens_delta: 0,
            });
        }
        for action in &prepared.report.actions {
            let (kind, detail) = match action {
                crate::context::OverflowAction::Compress { block_ids, sources } => {
                    ("fold", format!("sources={sources} blocks={}", block_ids.len()))
                }
                crate::context::OverflowAction::Absorb { records } => {
                    ("inject", format!("absorbed={records}"))
                }
                crate::context::OverflowAction::Truncate {
                    entries,
                    saved_tokens,
                } => (
                    "truncate",
                    format!("entries={} saved={saved_tokens}", entries.len()),
                ),
                crate::context::OverflowAction::Nudge { tier, reason } => (
                    "inject",
                    format!("nudge tier={:?} {reason}", tier),
                ),
                crate::context::OverflowAction::Withdraw { block_ids, reason } => (
                    "error",
                    format!("withdraw {}: {reason}", block_ids.join(",")),
                ),
            };
            snapshot.events.push(StepEvent {
                kind: kind.to_string(),
                detail,
                tokens_delta: 0,
            });
        }
        for notice in &prepared.report.notices {
            snapshot.events.push(StepEvent {
                kind: "error".to_string(),
                detail: notice.chars().take(400).collect(),
                tokens_delta: 0,
            });
        }
        self.pending_step = Some(PendingStep {
            snapshot,
            started: std::time::Instant::now(),
        });
        let messages = prepared.messages.iter().map(message_to_value).collect();
        Ok(PreparedResearch {
            messages,
            report: prepared.report,
        })
    }

    fn flush_retrievals(&mut self) -> Result<()> {
        for excerpt in std::mem::take(&mut self.pending_retrievals) {
            let year = excerpt
                .year
                .map(|value| value.to_string())
                .unwrap_or_default();
            let mut head = format!("[引用 {}] {}", excerpt.citation_key, excerpt.title);
            if !excerpt.authors.trim().is_empty() {
                head.push_str(&format!(" — {}", excerpt.authors));
            }
            if !year.is_empty() {
                head.push_str(&format!(" ({year})"));
            }
            if !excerpt.venue.trim().is_empty() {
                head.push_str(&format!(" {}", excerpt.venue));
            }
            head.push_str(&format!(" locator={}", excerpt.locator));
            let body = format!("{head}\n{}", excerpt.text);
            self.handle
                .append(
                    EntryDraft::text(EntryKind::External, body)
                        .with_tags([Tag::new("citation"), Tag::new(excerpt.doc_id.clone())])
                        .with_origin(Origin::Retrieval),
                )
                .map_err(map_context)?;
        }
        Ok(())
    }
}

pub fn journal_path(project_root: &Path, session_id: &str) -> PathBuf {
    project_root
        .join(session_id)
        .join("workspace")
        .join(".context")
        .join("journal.jsonl")
}

fn push_message_into(handle: &mut ContextHandle, message: &Value) -> Result<()> {
    let role = message
        .get("role")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::Api("上下文消息缺少 role".into()))?;
    let draft = match role {
        "system" => {
            let text = content_str(message.get("content"));
            EntryDraft::text(EntryKind::System, text).with_tag("system")
        }
        "user" => {
            let content = match message.get("content") {
                Some(Value::String(text)) => Content::Text(text.clone()),
                Some(other) => Content::Parts(vec![Part::Json(other.clone())]),
                None => Content::Text(String::new()),
            };
            EntryDraft {
                kind: EntryKind::User,
                role: crate::context::RenderRole::User,
                content,
                tags: Vec::new(),
                origin: Origin::Scene,
            }
        }
        "assistant" => {
            let content = message
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let reasoning = message
                .get("reasoning_content")
                .and_then(Value::as_str)
                .or_else(|| message.get("reasoning").and_then(Value::as_str))
                .unwrap_or("")
                .to_string();
            let mut parts = Vec::new();
            if !content.is_empty()
                || (reasoning.is_empty() && !message.get("tool_calls").is_some_and(Value::is_array))
            {
                parts.push(Part::Text(content));
            }
            if let Some(map) = message.as_object() {
                for (key, value) in map {
                    if matches!(
                        key.as_str(),
                        "role" | "content" | "reasoning_content" | "reasoning" | "tool_calls"
                    ) || value.is_null()
                    {
                        continue;
                    }
                    parts.push(Part::Meta {
                        key: key.clone(),
                        value: value.clone(),
                    });
                }
            }
            if !reasoning.is_empty() {
                parts.push(Part::Reasoning(reasoning));
            }
            if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    let id = call
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let function = call.get("function");
                    let name = function
                        .and_then(|value| value.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let arguments = function
                        .and_then(|value| value.get("arguments"))
                        .map(|value| match value {
                            Value::String(text) => text.clone(),
                            other => other.to_string(),
                        })
                        .unwrap_or_default();
                    parts.push(Part::ToolCall {
                        id,
                        name,
                        arguments,
                    });
                }
            }
            EntryDraft::parts(
                EntryKind::Assistant,
                crate::context::RenderRole::Assistant,
                parts,
            )
            .with_origin(Origin::Model)
        }
        "tool" => {
            let call_id = message
                .get("tool_call_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let text = content_str(message.get("content"));
            EntryDraft::parts(
                EntryKind::ToolResult,
                crate::context::RenderRole::Tool,
                vec![Part::ToolResult { call_id, text }],
            )
        }
        other => return Err(AppError::Api(format!("上下文不支持的消息角色: {other}"))),
    };
    handle.append(draft).map_err(map_context)?;
    Ok(())
}

fn last_is_same_user(handle: &ContextHandle, message: &Value) -> bool {
    let Some(last) = handle.entries().last() else {
        return false;
    };
    if last.kind != EntryKind::User {
        return false;
    }
    let desired = match message.get("content") {
        Some(Value::String(text)) => Content::Text(text.clone()),
        Some(other) => Content::Parts(vec![Part::Json(other.clone())]),
        None => Content::Text(String::new()),
    };
    last.content == desired
}

fn message_to_value(message: &RenderMessage) -> Value {
    let mut map = Map::new();
    map.insert("role".to_string(), json!(message.role.as_str()));
    match &message.json_content {
        Some(value) => {
            map.insert("content".to_string(), value.clone());
        }
        None => {
            map.insert("content".to_string(), json!(message.content));
        }
    }
    if !message.tool_calls.is_empty() {
        let calls: Vec<Value> = message
            .tool_calls
            .iter()
            .map(|call| {
                json!({
                    "id": call.id,
                    "type": "function",
                    "function": {"name": call.name, "arguments": call.arguments},
                })
            })
            .collect();
        map.insert("tool_calls".to_string(), Value::Array(calls));
    }
    if let Some(call_id) = &message.tool_call_id {
        map.insert("tool_call_id".to_string(), json!(call_id));
    }
    if let Some(reasoning) = &message.reasoning {
        map.insert("reasoning_content".to_string(), json!(reasoning));
    }
    for (key, value) in &message.extra {
        map.insert(key.clone(), value.clone());
    }
    Value::Object(map)
}

fn content_str(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

fn map_context(error: ContextError) -> AppError {
    AppError::Store(format!("上下文失败: {error}"))
}
