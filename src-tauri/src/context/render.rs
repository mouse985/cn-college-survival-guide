use serde::{Deserialize, Serialize};

use crate::context::entry::{Content, Entry, EntryKind, Part, RenderRole};
use crate::context::policy::RenderRule;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RenderToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RenderMessage {
    pub role: RenderRole,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json_content: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<RenderToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

pub fn render_entry(entry: &Entry, rule: &RenderRule) -> RenderMessage {
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut tool_calls = Vec::new();
    let mut tool_call_id = None;
    let mut json_content = None;
    let mut extra = serde_json::Map::new();

    match &entry.content {
        Content::Text(text) => content.push_str(text),
        Content::Parts(parts) if parts.len() == 1 && matches!(parts[0], Part::Json(_)) => {
            if let Part::Json(value) = &parts[0] {
                json_content = Some(value.clone());
            }
        }
        Content::Parts(parts) => {
            for part in parts {
                match part {
                    Part::Text(text) => append_piece(&mut content, text),
                    Part::Reasoning(text) => append_piece(&mut reasoning, text),
                    Part::ToolCall {
                        id,
                        name,
                        arguments,
                    } => tool_calls.push(RenderToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        arguments: arguments.clone(),
                    }),
                    Part::ToolResult { call_id, text } => {
                        tool_call_id = Some(call_id.clone());
                        append_piece(&mut content, text);
                    }
                    Part::Attachment { path, label } => {
                        let piece = match label {
                            Some(label) => format!("[附件 {label}] {path}"),
                            None => format!("[附件] {path}"),
                        };
                        append_piece(&mut content, &piece);
                    }
                    Part::Json(value) => append_piece(&mut content, &value.to_string()),
                    Part::Meta { key, value } => {
                        extra.insert(key.clone(), value.clone());
                    }
                }
            }
        }
    }

    if rule.tool_result_first_line && entry.kind == EntryKind::ToolResult {
        let first = content
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("")
            .to_string();
        content = first;
    }

    if rule.include_citation_tags && entry.has_tag_str("citation") && !entry.tags.is_empty() {
        let labels: Vec<&str> = entry.tags.iter().map(|tag| tag.as_str()).collect();
        append_piece(&mut content, &format!("[引用: {}]", labels.join(", ")));
    }

    RenderMessage {
        role: entry.role,
        content,
        json_content,
        tool_calls,
        tool_call_id,
        reasoning: if reasoning.is_empty() {
            None
        } else {
            Some(reasoning)
        },
        extra,
    }
}

fn append_piece(target: &mut String, piece: &str) {
    if piece.is_empty() {
        return;
    }
    if !target.is_empty() {
        target.push('\n');
    }
    target.push_str(piece);
}
