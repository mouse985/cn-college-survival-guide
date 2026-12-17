use std::collections::HashSet;

use crate::context::entry::{Content, Entry, Part};

/// 清理孤立半对（正向去孤立回执、反向去孤立调用），只改 Part 列表，
/// 不删除 Entry 本身，避免渲染层把不完整 pair 发给模型。
pub fn prune_orphaned_tool_parts(entries: &[Entry]) -> Vec<Entry> {
    let mut calls = HashSet::new();
    let mut results = HashSet::new();
    for entry in entries {
        if let Content::Parts(parts) = &entry.content {
            for part in parts {
                match part {
                    Part::ToolCall { id, .. } if !id.is_empty() => {
                        calls.insert(id.clone());
                    }
                    Part::ToolResult { call_id, .. } if !call_id.is_empty() => {
                        results.insert(call_id.clone());
                    }
                    _ => {}
                }
            }
        }
    }
    let has_call: HashSet<&str> = calls.iter().map(String::as_str).collect();
    let has_result: HashSet<&str> = results.iter().map(String::as_str).collect();
    entries
        .iter()
        .map(|entry| match &entry.content {
            Content::Parts(parts) => {
                let kept: Vec<Part> = parts
                    .iter()
                    .filter(|part| match part {
                        Part::ToolCall { id, .. } => has_result.contains(id.as_str()),
                        Part::ToolResult { call_id, .. } => has_call.contains(call_id.as_str()),
                        _ => true,
                    })
                    .cloned()
                    .collect();
                if kept.len() == parts.len() {
                    entry.clone()
                } else {
                    Entry {
                        content: Content::Parts(kept),
                        ..entry.clone()
                    }
                }
            }
            Content::Text(_) => entry.clone(),
        })
        .collect()
}
