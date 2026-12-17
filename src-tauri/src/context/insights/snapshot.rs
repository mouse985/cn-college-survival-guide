use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::context::budget::estimate_text_tokens;
use crate::context::entry::RenderRole;
use crate::context::render::RenderMessage;

pub const STEP_SNAPSHOT_SCHEMA: u32 = 1;
pub const STEPS_FILE: &str = "context_steps.jsonl";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StepTokens {
    pub system: usize,
    pub user: usize,
    pub assistant: usize,
    pub tool: usize,
    pub reasoning: usize,
    pub estimated_total: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StepUsage {
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub cached_tokens: usize,
    pub total_tokens: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StepTool {
    pub name: String,
    pub call_id: String,
    pub duration_ms: u64,
    pub ok: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StepEvent {
    pub kind: String,
    pub detail: String,
    pub tokens_delta: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepSnapshot {
    pub schema: u32,
    pub ts_ms: u64,
    pub session_id: String,
    pub turn: usize,
    pub step: usize,
    pub model: String,
    pub tokens: StepTokens,
    pub usage: StepUsage,
    pub duration_ms: u64,
    pub tools: Vec<StepTool>,
    pub events: Vec<StepEvent>,
}

impl StepSnapshot {
    pub fn new(session_id: &str, turn: usize, step: usize, model: &str) -> Self {
        let ts_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Self {
            schema: STEP_SNAPSHOT_SCHEMA,
            ts_ms,
            session_id: session_id.to_string(),
            turn,
            step,
            model: model.to_string(),
            tokens: StepTokens::default(),
            usage: StepUsage::default(),
            duration_ms: 0,
            tools: Vec::new(),
            events: Vec::new(),
        }
    }
}

pub fn classify_prepared_tokens(messages: &[RenderMessage]) -> StepTokens {
    let mut tokens = StepTokens::default();
    for message in messages {
        let content_tokens = estimate_text_tokens(&message.content)
            + message
                .json_content
                .as_ref()
                .map(|value| estimate_text_tokens(&value.to_string()))
                .unwrap_or(0);
        match message.role {
            RenderRole::System => tokens.system += content_tokens,
            RenderRole::User => tokens.user += content_tokens,
            RenderRole::Tool => tokens.tool += content_tokens,
            RenderRole::Assistant => {
                tokens.assistant += content_tokens;
                for call in &message.tool_calls {
                    tokens.assistant += estimate_text_tokens(&call.name)
                        + estimate_text_tokens(&call.arguments);
                }
            }
        }
        if let Some(reasoning) = message.reasoning.as_deref() {
            tokens.reasoning += estimate_text_tokens(reasoning);
        }
    }
    tokens.estimated_total =
        tokens.system + tokens.user + tokens.assistant + tokens.tool + tokens.reasoning;
    tokens
}

pub fn session_context_dir(project_root: &Path, session_id: &str) -> PathBuf {
    project_root
        .join(session_id)
        .join("workspace")
        .join(".context")
}

pub fn steps_path(project_root: &Path, session_id: &str) -> PathBuf {
    session_context_dir(project_root, session_id).join(STEPS_FILE)
}

pub fn append_step(project_root: &Path, snapshot: &StepSnapshot) -> Result<(), String> {
    let path = steps_path(project_root, &snapshot.session_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建上下文快照目录失败 {}: {e}", parent.display()))?;
    }
    let mut line =
        serde_json::to_string(snapshot).map_err(|e| format!("序列化上下文步快照失败: {e}"))?;
    line.push('\n');
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("打开上下文快照文件失败 {}: {e}", path.display()))?;
    file.write_all(line.as_bytes())
        .map_err(|e| format!("写入上下文步快照失败 {}: {e}", path.display()))
}

pub fn read_steps(project_root: &Path, session_id: &str) -> Vec<StepSnapshot> {
    let path = steps_path(project_root, session_id);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<StepSnapshot>(line).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::render::RenderToolCall;
    use serde_json::json;

    #[test]
    fn classifies_roles_and_reasoning_separately() {
        let messages = vec![
            RenderMessage {
                role: RenderRole::System,
                content: "system prompt".into(),
                json_content: None,
                tool_calls: Vec::new(),
                tool_call_id: None,
                reasoning: None,
                extra: serde_json::Map::new(),
            },
            RenderMessage {
                role: RenderRole::Assistant,
                content: "answer body".into(),
                json_content: None,
                tool_calls: vec![RenderToolCall {
                    id: "c1".into(),
                    name: "search".into(),
                    arguments: "{}".into(),
                }],
                tool_call_id: None,
                reasoning: Some("thought".into()),
                extra: serde_json::Map::new(),
            },
            RenderMessage {
                role: RenderRole::Tool,
                content: "result".into(),
                json_content: None,
                tool_calls: Vec::new(),
                tool_call_id: Some("c1".into()),
                reasoning: None,
                extra: serde_json::Map::new(),
            },
            RenderMessage {
                role: RenderRole::User,
                content: String::new(),
                json_content: Some(json!({"text": "hello"})),
                tool_calls: Vec::new(),
                tool_call_id: None,
                reasoning: None,
                extra: serde_json::Map::new(),
            },
        ];
        let tokens = classify_prepared_tokens(&messages);
        assert!(tokens.system > 0);
        assert!(tokens.user > 0);
        assert!(tokens.assistant > 0);
        assert!(tokens.tool > 0);
        assert!(tokens.reasoning > 0);
        assert_eq!(
            tokens.estimated_total,
            tokens.system + tokens.user + tokens.assistant + tokens.tool + tokens.reasoning
        );
    }
}
