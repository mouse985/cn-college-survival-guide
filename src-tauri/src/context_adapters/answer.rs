use std::path::Path;

use serde_json::{json, Map, Value};

use crate::ai_store::ThinkingLevel;
use crate::context::{
    CompressionProfile, Content, ContextError, ContextHandle, ContextProfile, ContextReport,
    ContextToolOutcome, EntryDraft, EntryId, EntryKind, JsonlJournal, KeepRule, Origin, Part,
    PinRule, RenderMessage, RenderRole, RenderRule, StorageRule, Tag, Usage,
};
use crate::error::{AppError, Result};

const NOTE_MARKER: &str = "【本题进度】";
const MAX_ENTRIES: usize = 15;
const ENTRY_CHARS: usize = 100;

pub struct PreparedAnswer {
    pub messages: Vec<Value>,
    pub report: ContextReport,
}

pub struct AnswerContext {
    handle: ContextHandle,
    progress_entries: Vec<String>,
    progress_folded: usize,
}

impl AnswerContext {
    pub fn open(task_dir: &Path) -> Result<Self> {
        let store = JsonlJournal::new(task_dir.join("context.jsonl")).map_err(map_context)?;
        let handle = ContextHandle::new(answer_profile(), Box::new(store)).map_err(map_context)?;
        Ok(Self {
            handle,
            progress_entries: Vec::new(),
            progress_folded: 0,
        })
    }

    pub fn append_initial(&mut self, system: &str, content: &Value) -> Result<()> {
        self.handle
            .append(EntryDraft::text(EntryKind::System, system).with_tag("system"))
            .map_err(map_context)?;
        let user_content = match content {
            Value::String(text) => Content::Text(text.clone()),
            other => Content::Parts(vec![Part::Json(other.clone())]),
        };
        self.handle
            .append(EntryDraft {
                kind: EntryKind::User,
                role: RenderRole::User,
                content: user_content,
                tags: vec![Tag::new("problem")],
                origin: Origin::Scene,
            })
            .map_err(map_context)?;
        self.handle
            .update_note("progress", "")
            .map_err(map_context)?;
        Ok(())
    }

    pub fn push_message(&mut self, message: &Value) -> Result<()> {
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
                    role: RenderRole::User,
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
                if !content.is_empty() || (reasoning.is_empty() && !message.get("tool_calls").is_some_and(Value::is_array)) {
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
                EntryDraft::parts(EntryKind::Assistant, RenderRole::Assistant, parts)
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
                    RenderRole::Tool,
                    vec![Part::ToolResult { call_id, text }],
                )
            }
            other => return Err(AppError::Api(format!("上下文不支持的消息角色: {other}"))),
        };
        self.handle.append(draft).map_err(map_context)?;
        Ok(())
    }

    pub fn record_tool(&mut self, tool: &str, ok: bool, detail: &str) -> Result<EntryId> {
        let detail = digest(detail);
        let line = if detail.is_empty() {
            format!("{tool} → {}", if ok { "成功" } else { "失败" })
        } else {
            format!("{tool} → {detail}")
        };
        self.progress_entries.push(clip(&line, ENTRY_CHARS));
        while self.progress_entries.len() > MAX_ENTRIES {
            self.progress_entries.remove(0);
            self.progress_folded += 1;
        }
        let mut body = String::from(NOTE_MARKER);
        body.push_str("本题已完成的动作（按时间顺序，不要重复做）：\n");
        if self.progress_folded > 0 {
            body.push_str(&format!(
                "（更早还有 {} 次动作已折叠）\n",
                self.progress_folded
            ));
        }
        for (index, entry) in self.progress_entries.iter().enumerate() {
            body.push_str(&format!("{}. {entry}\n", index + 1));
        }
        self.handle
            .update_note("progress", body)
            .map_err(map_context)
    }

    pub fn prepare(&mut self, level: ThinkingLevel) -> Result<PreparedAnswer> {
        let prepared = self.handle.prepare().map_err(map_context)?;
        let include_reasoning = level != ThinkingLevel::Off;
        let messages = prepared
            .messages
            .iter()
            .map(|message| message_to_value(message, include_reasoning))
            .collect();
        Ok(PreparedAnswer {
            messages,
            report: prepared.report,
        })
    }

    pub fn context_tools_enabled(&self) -> bool {
        self.handle.profile().compression_tools_enabled()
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

    pub fn commit_usage(&mut self, usage: Usage) {
        self.handle.commit_usage(usage);
    }
}

pub fn answer_profile() -> ContextProfile {
    let mut profile = ContextProfile::research_standard();
    profile.name = "answer";
    profile.pin = vec![
        PinRule::Kind(EntryKind::System),
        PinRule::Tag(Tag::new("problem")),
        PinRule::Tag(Tag::new("progress")),
    ];
    profile.keep = vec![KeepRule::LastOfKind {
        kind: EntryKind::ToolResult,
        count: 4,
    }];
    profile.storage = StorageRule::File;
    profile.render = RenderRule {
        include_citation_tags: false,
        tool_result_first_line: false,
        render_refs: true,
    };
    profile.compression = CompressionProfile::answer_default(profile.budget.max_tokens);
    profile
}

fn message_to_value(message: &RenderMessage, include_reasoning: bool) -> Value {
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
    if include_reasoning {
        if let Some(reasoning) = &message.reasoning {
            map.insert("reasoning_content".to_string(), json!(reasoning));
        }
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

fn digest(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|ch| if ch.is_whitespace() { ' ' } else { ch })
        .collect();
    flat.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip(text: &str, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return text.to_string();
    }
    format!("{}…", chars[..limit].iter().collect::<String>())
}

fn map_context(error: ContextError) -> AppError {
    AppError::Store(format!("上下文失败: {error}"))
}
