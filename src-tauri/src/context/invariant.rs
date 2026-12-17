use std::collections::HashSet;

use crate::context::entry::{Content, Entry, Part};
use crate::context::render::RenderMessage;

/// 出站协议不变量：assistant 的每个 tool_call 必须紧跟其全部 tool 回执，
/// 不能缺失、不能重复、中间不能插入非 tool 消息；也不允许孤立 tool 回执。
pub fn verify_tool_integrity(messages: &[RenderMessage]) -> Result<(), String> {
    let mut index = 0usize;
    while index < messages.len() {
        let message = &messages[index];
        if !message.tool_calls.is_empty() {
            let mut expected: HashSet<&str> = HashSet::new();
            for call in &message.tool_calls {
                if call.id.trim().is_empty() {
                    return Err(format!("assistant 消息 index={index} 含空 tool_call id"));
                }
                if !expected.insert(call.id.as_str()) {
                    return Err(format!(
                        "assistant 消息 index={index} 的 tool_call id 重复: {}",
                        call.id
                    ));
                }
            }
            let mut seen: HashSet<String> = HashSet::new();
            let mut cursor = index + 1;
            while cursor < messages.len() && messages[cursor].role == crate::context::entry::RenderRole::Tool
            {
                let Some(call_id) = messages[cursor].tool_call_id.as_deref() else {
                    return Err(format!("tool 消息 index={cursor} 缺少 tool_call_id"));
                };
                if !expected.contains(call_id) {
                    return Err(format!(
                        "tool 消息 index={cursor} 的 tool_call_id={call_id} 不属于前一条 assistant 消息"
                    ));
                }
                if !seen.insert(call_id.to_string()) {
                    return Err(format!("tool_call_id={call_id} 的回执重复出现"));
                }
                cursor += 1;
            }
            for call in &message.tool_calls {
                if !seen.contains(&call.id) {
                    return Err(format!(
                        "assistant 消息 index={index} 的 tool_call id={} 缺少回执",
                        call.id
                    ));
                }
            }
            index = cursor;
            continue;
        }
        if message.role == crate::context::entry::RenderRole::Tool {
            let call_id = message.tool_call_id.as_deref().unwrap_or("");
            return Err(format!(
                "tool 消息 index={index} 出现孤立回执（tool_call_id={call_id}），前面没有声明它的 assistant"
            ));
        }
        index += 1;
    }
    Ok(())
}

/// 条目级版本：prune 投影后的 Entry 列表在渲染前必须满足与出站
/// `verify_tool_integrity` 相同的配对约束——每个 tool call id 全局唯一，
/// 且必须有且仅有一个对应 tool 回执；不允许孤立回执。
pub fn verify_entries_integrity(entries: &[Entry]) -> Result<(), String> {
    let mut open_calls: Vec<String> = Vec::new();
    let mut seen_calls: HashSet<String> = HashSet::new();
    let mut answered: HashSet<String> = HashSet::new();
    for (index, entry) in entries.iter().enumerate() {
        let Content::Parts(parts) = &entry.content else {
            continue;
        };
        for part in parts {
            match part {
                Part::ToolCall { id, name, .. } => {
                    if id.trim().is_empty() {
                        return Err(format!("条目 index={index} 含空 tool_call id"));
                    }
                    if !seen_calls.insert(id.clone()) {
                        return Err(format!(
                            "tool_call id={id} 在同一出站视图重复声明（条目 index={index}）"
                        ));
                    }
                    if name.is_empty() {
                        return Err(format!("tool_call id={id} 缺少工具名"));
                    }
                    open_calls.push(id.clone());
                }
                Part::ToolResult { call_id, .. } => {
                    if call_id.trim().is_empty() {
                        return Err(format!("条目 index={index} 的 tool 回执缺少 call_id"));
                    }
                    if !seen_calls.contains(call_id) {
                        return Err(format!(
                            "条目 index={index} 出现孤立回执 call_id={call_id}，前面没有声明它的 tool_call"
                        ));
                    }
                    if !answered.insert(call_id.clone()) {
                        return Err(format!("call_id={call_id} 的回执重复出现"));
                    }
                }
                _ => {}
            }
        }
    }
    for call_id in &open_calls {
        if !answered.contains(call_id) {
            return Err(format!("tool_call id={call_id} 缺少回执"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::entry::{EntryId, EntryKind, RenderRole};
    use crate::context::render::{RenderMessage, RenderToolCall};

    fn message(role: RenderRole) -> RenderMessage {
        RenderMessage {
            role,
            content: String::new(),
            json_content: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            reasoning: None,
            extra: serde_json::Map::new(),
        }
    }

    #[test]
    fn accepts_complete_pair_and_rejects_split() {
        let mut assistant = message(RenderRole::Assistant);
        assistant.tool_calls.push(RenderToolCall {
            id: "c1".into(),
            name: "search".into(),
            arguments: "{}".into(),
        });
        let mut result = message(RenderRole::Tool);
        result.tool_call_id = Some("c1".into());
        assert!(verify_tool_integrity(&[assistant.clone(), result.clone()]).is_ok());
        assert!(verify_tool_integrity(&[assistant]).is_err());
        assert!(verify_tool_integrity(&[result]).is_err());
    }

    #[test]
    fn entry_level_integrity_rejects_orphans_and_accepts_complete_pairs() {
        let call = Entry {
            id: EntryId::new("call"),
            kind: EntryKind::Assistant,
            role: RenderRole::Assistant,
            content: Content::Parts(vec![Part::ToolCall {
                id: "c1".into(),
                name: "search".into(),
                arguments: "{}".into(),
            }]),
            tags: Vec::new(),
            origin: crate::context::entry::Origin::Scene,
            created_seq: 1,
            tokens_est: 1,
        };
        let result = Entry {
            id: EntryId::new("result"),
            kind: EntryKind::ToolResult,
            role: RenderRole::Tool,
            content: Content::Parts(vec![Part::ToolResult {
                call_id: "c1".into(),
                text: "ok".into(),
            }]),
            tags: Vec::new(),
            origin: crate::context::entry::Origin::Scene,
            created_seq: 2,
            tokens_est: 1,
        };
        assert!(verify_entries_integrity(&[call.clone(), result.clone()]).is_ok());
        assert!(verify_entries_integrity(&[call.clone()]).is_err());
        assert!(verify_entries_integrity(&[result.clone()]).is_err());
        let duplicate_result = Entry {
            id: EntryId::new("dup"),
            ..result.clone()
        };
        assert!(verify_entries_integrity(&[call, result, duplicate_result]).is_err());
    }
}
