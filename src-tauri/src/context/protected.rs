use std::collections::{HashMap, HashSet};

use crate::context::budget::estimate_text_tokens;
use crate::context::compress::{CompressConfig, CompressionState, SUMMARY_HEADER};
use crate::context::entry::{Content, Entry, EntryKind, Part};

pub const ALWAYS_PROTECTED_TOOLS: &[&str] = &["compress", "acp_rule"];
pub const FAILED_COMPRESS_RESULT_PREFIXES: &[&str] = &[
    "[Compression FAILED",
    "[Compression refused",
    "[Compression no-op",
];
pub const COMPRESS_EXCHANGE_KEEP_RECENT: usize = 3;
pub const NEVER_PRESERVE_RECENT_TOOLS: &[&str] = &["decompress", "search_context", "read", "bash"];

pub fn is_compress_tool_name(tool_name: &str) -> bool {
    tool_name == "compress"
}

pub fn is_failed_compress_result_entry(entry: &Entry) -> bool {
    let Content::Parts(parts) = &entry.content else {
        return false;
    };
    parts.iter().any(|part| match part {
        Part::ToolResult { text, .. } => FAILED_COMPRESS_RESULT_PREFIXES
            .iter()
            .any(|prefix| text.starts_with(prefix)),
        _ => false,
    })
}

pub fn collect_failed_compress_call_ids(entries: &[Entry]) -> HashSet<String> {
    let mut ids = HashSet::new();
    for entry in entries {
        if !is_failed_compress_result_entry(entry) {
            continue;
        }
        if let Content::Parts(parts) = &entry.content {
            for part in parts {
                if let Part::ToolResult { call_id, .. } = part {
                    ids.insert(call_id.clone());
                }
            }
        }
    }
    ids
}

pub fn collect_aged_compress_call_ids(
    entries: &[Entry],
    keep_recent: usize,
) -> HashSet<String> {
    let keep_recent = keep_recent.max(0);
    let mut recent: Vec<String> = Vec::new();
    for entry in entries {
        if let Content::Parts(parts) = &entry.content {
            for part in parts {
                if let Part::ToolCall { id, name, .. } = part {
                    if !is_compress_tool_name(name) || id.is_empty() {
                        continue;
                    }
                    if let Some(position) = recent.iter().position(|item| item == id) {
                        recent.remove(position);
                    }
                    recent.push(id.clone());
                    if recent.len() > keep_recent {
                        recent.remove(0);
                    }
                }
            }
        }
    }
    let keep: HashSet<&String> = recent.iter().collect();
    let mut aged = HashSet::new();
    for entry in entries {
        if let Content::Parts(parts) = &entry.content {
            for part in parts {
                if let Part::ToolCall { id, name, .. } = part {
                    if !is_compress_tool_name(name) || id.is_empty() {
                        continue;
                    }
                    if !keep.contains(id) {
                        aged.insert(id.clone());
                    }
                }
            }
        }
    }
    aged
}

pub fn match_tool_pattern(tool_name: &str, pattern: &str) -> bool {
    let name = tool_name.to_lowercase();
    let pattern = pattern.to_lowercase();
    if let Some(prefix) = pattern.strip_suffix('*') {
        return name.starts_with(prefix);
    }
    name == pattern
}

pub fn match_tool_path(path: &str, pattern: &str) -> bool {
    let lowered_pattern = pattern.to_lowercase();
    let lowered_path = path.to_lowercase();
    let pattern_segments: Vec<&str> = lowered_pattern.split('/').collect();
    let path_segments: Vec<&str> = lowered_path.split('/').collect();
    let pattern_first = pattern_segments.first().copied().unwrap_or("");
    let path_first = path_segments.first().copied().unwrap_or("");
    if pattern_segments.len() == 1 {
        return match_tool_pattern(path_first, pattern_first);
    }
    if pattern_segments.len() == 2 && pattern_segments[1] == "*" {
        return match_tool_pattern(path_first, pattern_first);
    }
    pattern_segments.len() == path_segments.len()
        && pattern_segments
            .iter()
            .zip(path_segments.iter())
            .all(|(pattern_segment, path_segment)| {
                match_tool_pattern(path_segment, pattern_segment)
            })
}

fn skill_name_from_arguments(arguments: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(arguments).ok()?;
    let object = parsed.as_object()?;
    for key in ["skill", "name", "command"] {
        if let Some(value) = object.get(key).and_then(|value| value.as_str()) {
            let valid = !value.is_empty()
                && value.len() <= 128
                && value
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_alphanumeric())
                && value
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'));
            if valid {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn skill_anchor_from_text(text: &str) -> Option<String> {
    let lowered = text.to_lowercase();
    let index = lowered.find("skill.md")?;
    let prefix = &text[..index];
    let trimmed = prefix.trim_end_matches(|ch| ch == '/' || ch == '\\');
    let name = trimmed
        .rsplit(|ch| ch == '/' || ch == '\\')
        .next()?
        .trim();
    if name.is_empty()
        || name.len() > 128
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return None;
    }
    Some(name.to_string())
}

pub fn tool_path_of_part(name: &str, arguments: &str) -> String {
    if name.eq_ignore_ascii_case("skill") {
        if let Some(skill) = skill_name_from_arguments(arguments) {
            return format!("skill/{skill}");
        }
    }
    if let Some(skill) = skill_anchor_from_text(arguments) {
        return format!("skill/{skill}");
    }
    name.to_string()
}

pub fn entry_tool_parts(entry: &Entry) -> Vec<(String, String, String, String)> {
    // (kind: "call"|"result", id/call_id, name, text)
    let mut out = Vec::new();
    let Content::Parts(parts) = &entry.content else {
        return out;
    };
    for part in parts {
        match part {
            Part::ToolCall {
                id,
                name,
                arguments,
            } => out.push((
                "call".to_string(),
                id.clone(),
                name.clone(),
                arguments.clone(),
            )),
            Part::ToolResult { call_id, text } => out.push((
                "result".to_string(),
                call_id.clone(),
                String::new(),
                text.clone(),
            )),
            _ => {}
        }
    }
    out
}

pub fn entry_tool_names(entry: &Entry) -> Vec<String> {
    let mut names = Vec::new();
    if let Content::Parts(parts) = &entry.content {
        for part in parts {
            if let Part::ToolCall { name, .. } = part {
                if !name.is_empty() && !names.contains(name) {
                    names.push(name.clone());
                }
            }
        }
    }
    names
}

pub fn collect_protected_tool_call_ids(
    entries: &[Entry],
    config: &CompressConfig,
) -> HashSet<String> {
    let mut ids = HashSet::new();
    for entry in entries {
        if let Content::Parts(parts) = &entry.content {
            for part in parts {
                if let Part::ToolCall {
                    id,
                    name,
                    arguments,
                } = part
                {
                    let path = tool_path_of_part(name, arguments);
                    let matched = config
                        .protected_tools
                        .iter()
                        .any(|pattern| {
                            match_tool_path(&path, pattern) || match_tool_pattern(name, pattern)
                        })
                        || ALWAYS_PROTECTED_TOOLS
                            .iter()
                            .any(|always| *always == name.as_str());
                    if matched {
                        ids.insert(id.clone());
                    }
                }
            }
        }
    }
    ids
}

pub fn is_never_preserve_recent(entry: &Entry) -> bool {
    if entry.kind != EntryKind::ToolResult && entry.kind != EntryKind::ToolCall {
        return false;
    }
    for name in entry_tool_names(entry) {
        if NEVER_PRESERVE_RECENT_TOOLS
            .iter()
            .any(|tool| match_tool_pattern(&name, tool))
        {
            return true;
        }
    }
    false
}

pub fn entry_has_tag_summary_header(entry: &Entry) -> bool {
    match &entry.content {
        Content::Text(text) => text.starts_with(SUMMARY_HEADER),
        Content::Parts(_) => entry
            .content
            .plain_text()
            .starts_with(SUMMARY_HEADER),
    }
}

pub fn last_user_anchor<'a>(
    entries: &'a [Entry],
    covered: &HashSet<String>,
) -> Option<&'a Entry> {
    for entry in entries.iter().rev() {
        if entry.kind != EntryKind::User {
            continue;
        }
        if entry_has_tag_summary_header(entry) {
            continue;
        }
        if covered.contains(entry.id.as_str()) {
            continue;
        }
        return Some(entry);
    }
    None
}

fn entry_ref(state: &CompressionState, entry: &Entry) -> Option<String> {
    state
        .message_refs
        .by_raw
        .get(entry.id.as_str())
        .filter(|reference| reference.as_str() != crate::context::compress::BLOCKED_REF)
        .cloned()
}

pub const TURN_ANCHOR_PROTECT_CAP_TOKENS: usize = 2000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaPayloadSummary {
    pub has_media: bool,
    pub media_refs: Vec<String>,
    pub has_unrecoverable_payload: bool,
}

fn collect_json_media(
    value: &serde_json::Value,
    refs: &mut Vec<String>,
    unrecoverable: &mut bool,
) {
    match value {
        serde_json::Value::Object(map) => {
            let kind = map
                .get("type")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let is_media = matches!(
                kind,
                "image" | "image_url" | "input_image" | "audio" | "video" | "file" | "document"
            ) || map.contains_key("image_url")
                || map.contains_key("file_id")
                || map.contains_key("fileUri");
            if is_media {
                let mut found = false;
                for key in ["url", "file_id", "fileUri", "uri", "file_path", "path"] {
                    if let Some(text) = map.get(key).and_then(serde_json::Value::as_str) {
                        if !text.is_empty() && text != "data:" {
                            refs.push(text.to_string());
                            found = true;
                        }
                    }
                }
                if let Some(serde_json::Value::Object(content)) = map.get("content") {
                    if let Some(url) = content.get("url").and_then(serde_json::Value::as_str) {
                        refs.push(url.to_string());
                        found = true;
                    }
                }
                if !found {
                    *unrecoverable = true;
                }
            }
            for nested in map.values() {
                collect_json_media(nested, refs, unrecoverable);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_json_media(item, refs, unrecoverable);
            }
        }
        _ => {}
    }
}

/// 把青签 Entry/Part 映射到原版“媒体载荷/可重取句柄”语义：
/// - `Part::Attachment`：青签附件已落盘或带 URL，视为可重取句柄；
/// - `Part::Json` 里的 image_url/input_image/audio/video/file 结构：有 url/file_id/fileUri 时可重取，
///   否则（如内联 data/未知结构）视为不可恢复媒体载荷；
/// - 纯文本/推理/工具调用/工具结果不含媒体结构，无对应数据时返回空。
pub fn media_payload_summary(entry: &Entry) -> MediaPayloadSummary {
    let mut summary = MediaPayloadSummary::default();
    match &entry.content {
        Content::Text(_) => {}
        Content::Parts(parts) => {
            for part in parts {
                match part {
                    Part::Attachment { path, label } => {
                        if !path.trim().is_empty() {
                            summary.has_media = true;
                            if !path.starts_with("data:") {
                                if !summary.media_refs.contains(path) {
                                    summary.media_refs.push(path.clone());
                                }
                            } else {
                                summary.has_unrecoverable_payload = true;
                            }
                            if let Some(label) = label {
                                if label.starts_with("data:") {
                                    summary.has_unrecoverable_payload = true;
                                }
                            }
                        }
                    }
                    Part::Json(value) => {
                        let mut refs = Vec::new();
                        let mut unrecoverable = false;
                        collect_json_media(value, &mut refs, &mut unrecoverable);
                        if !refs.is_empty() || unrecoverable {
                            summary.has_media = true;
                        }
                        for reference in refs {
                            if !summary.media_refs.contains(&reference) {
                                summary.media_refs.push(reference);
                            }
                        }
                        if unrecoverable {
                            summary.has_unrecoverable_payload = true;
                        }
                    }
                    Part::Meta { .. } => {}
                    _ => {}
                }
            }
        }
    }
    summary
}

pub fn has_unrecoverable_media_payload(entry: &Entry) -> bool {
    media_payload_summary(entry).has_unrecoverable_payload
}

/// 对应原版 collectLatestProtected：每个受保护工具路径只保护最后一次调用及其回执。
pub fn collect_latest_protected_ids(
    entries: &[Entry],
    config: &CompressConfig,
) -> HashSet<String> {
    if config.protected_latest_tools.is_empty() {
        return HashSet::new();
    }
    let mut latest_by_key: Vec<(String, String, String)> = Vec::new(); // (key, call_id, entry_id)
    for entry in entries {
        let Content::Parts(parts) = &entry.content else {
            continue;
        };
        for part in parts {
            if let Part::ToolCall {
                id,
                name,
                arguments,
            } = part
            {
                let path = tool_path_of_part(name, arguments);
                let matched = config.protected_latest_tools.iter().any(|pattern| {
                    match_tool_path(&path, pattern) || match_tool_pattern(name, pattern)
                });
                if !matched {
                    continue;
                }
                let key = if path.contains('/') { path } else { name.clone() };
                if let Some(slot) = latest_by_key.iter_mut().find(|(slot_key, _, _)| *slot_key == key)
                {
                    slot.1 = id.clone();
                    slot.2 = entry.id.as_str().to_string();
                } else {
                    latest_by_key.push((key, id.clone(), entry.id.as_str().to_string()));
                }
            }
        }
    }
    let live_call_ids: HashSet<String> = latest_by_key
        .iter()
        .map(|(_, call_id, _)| call_id.clone())
        .collect();
    let mut ids: HashSet<String> = latest_by_key
        .iter()
        .map(|(_, _, entry_id)| entry_id.clone())
        .collect();
    for entry in entries {
        if let Content::Parts(parts) = &entry.content {
            for part in parts {
                if let Part::ToolResult { call_id, .. } = part {
                    if live_call_ids.contains(call_id) {
                        ids.insert(entry.id.as_str().to_string());
                    }
                }
            }
        }
    }
    ids
}

/// 对应原版 turn-aligned 保护：用户轮次起点消息保持逐字可见，但超过保护上限的消息允许折叠。
pub fn turn_anchor_protected_ids(
    entries: &[Entry],
    config: &CompressConfig,
) -> HashSet<String> {
    if !config.turn_aligned {
        return HashSet::new();
    }
    entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::User)
        .filter(|entry| !entry_has_tag_summary_header(entry))
        .filter(|entry| {
            estimate_text_tokens(&entry.content.plain_text()) <= TURN_ANCHOR_PROTECT_CAP_TOKENS
        })
        .map(|entry| entry.id.as_str().to_string())
        .collect()
}

pub fn compute_protected_refs(
    entries: &[Entry],
    state: &CompressionState,
    config: &CompressConfig,
) -> HashSet<String> {
    let preserve_n = config.preserve_recent_messages;
    let preserve_tokens = config.preserve_recent_tokens;
    let covered = state.covered_message_ids();
    let mut result: HashSet<String> = HashSet::new();
    let mut visible: Vec<(String, usize)> = Vec::new();
    for entry in entries {
        let raw = entry.id.as_str().to_string();
        let is_synthetic = crate::context::compress::is_rendered_summary_entry(entry);
        if is_synthetic || covered.contains(&raw) {
            continue;
        }
        if is_never_preserve_recent(entry) {
            continue;
        }
        let Some(reference) = entry_ref(state, entry) else {
            continue;
        };
        let tokens = estimate_text_tokens(&entry.content.plain_text());
        visible.push((reference, tokens));
    }
    if preserve_n > 0 {
        let start = visible.len().saturating_sub(preserve_n);
        for (reference, _) in &visible[start..] {
            result.insert(reference.clone());
        }
    }
    if preserve_tokens > 0 {
        let mut accumulated = 0usize;
        for (reference, tokens) in visible.iter().rev() {
            if accumulated >= preserve_tokens {
                break;
            }
            result.insert(reference.clone());
            accumulated += tokens;
        }
    }
    if preserve_n > 0 {
        if let Some(anchor) = last_user_anchor(entries, &covered) {
            if let Some(reference) = entry_ref(state, anchor) {
                result.insert(reference);
            }
        }
    }
    let mut structural_protected = collect_latest_protected_ids(entries, config);
    structural_protected.extend(turn_anchor_protected_ids(entries, config));
    for entry in entries {
        if has_unrecoverable_media_payload(entry) {
            structural_protected.insert(entry.id.as_str().to_string());
        }
    }
    for entry in entries {
        let raw = entry.id.as_str().to_string();
        if covered.contains(&raw) || !structural_protected.contains(&raw) {
            continue;
        }
        if let Some(reference) = entry_ref(state, entry) {
            result.insert(reference);
        }
    }
    // 闭合工具配对缺口：软保护区一侧被保护时，同 toolCallId 的另一半一并保护。
    let mut call_ref_by_call_id: HashMap<String, String> = HashMap::new();
    let mut result_ref_by_call_id: HashMap<String, String> = HashMap::new();
    for entry in entries {
        let raw = entry.id.as_str().to_string();
        if covered.contains(&raw) {
            continue;
        }
        let Some(reference) = entry_ref(state, entry) else {
            continue;
        };
        if let Content::Parts(parts) = &entry.content {
            for part in parts {
                match part {
                    Part::ToolCall { id, .. } if !id.is_empty() => {
                        call_ref_by_call_id
                            .entry(id.clone())
                            .or_insert(reference.clone());
                    }
                    Part::ToolResult { call_id, .. } if !call_id.is_empty() => {
                        result_ref_by_call_id
                            .entry(call_id.clone())
                            .or_insert(reference.clone());
                    }
                    _ => {}
                }
            }
        }
    }
    let protected_snapshot: Vec<String> = result.iter().cloned().collect();
    for reference in protected_snapshot {
        for entry in entries {
            let raw = entry.id.as_str().to_string();
            if covered.contains(&raw) || entry_ref(state, entry).as_deref() != Some(&reference) {
                continue;
            }
            if let Content::Parts(parts) = &entry.content {
                for part in parts {
                    match part {
                        Part::ToolCall { id, .. } if !id.is_empty() => {
                            if let Some(paired) = result_ref_by_call_id.get(id) {
                                result.insert(paired.clone());
                            }
                        }
                        Part::ToolResult { call_id, .. } if !call_id.is_empty() => {
                            if let Some(paired) = call_ref_by_call_id.get(call_id) {
                                result.insert(paired.clone());
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    result
}

pub fn is_entry_protected(
    entry: &Entry,
    config: &CompressConfig,
    failed_call_ids: &HashSet<String>,
    aged_compress_call_ids: &HashSet<String>,
    paired_protected_call_ids: &HashSet<String>,
) -> bool {
    let has_tool_parts = matches!(&entry.content, Content::Parts(parts) if parts.iter().any(|p| matches!(p, Part::ToolCall{..} | Part::ToolResult{..})));
    if !has_tool_parts {
        return false;
    }
    if is_failed_compress_result_entry(entry) {
        return false;
    }
    if let Content::Parts(parts) = &entry.content {
        for part in parts {
            match part {
                Part::ToolCall {
                    id,
                    name,
                    arguments,
                } => {
                    if failed_call_ids.contains(id) || aged_compress_call_ids.contains(id) {
                        return false;
                    }
                    if is_compress_tool_name(name) {
                        return true;
                    }
                    if ALWAYS_PROTECTED_TOOLS
                        .iter()
                        .any(|always| *always == name.as_str())
                    {
                        return true;
                    }
                    let path = tool_path_of_part(name, arguments);
                    for pattern in &config.protected_tools {
                        if match_tool_path(&path, pattern)
                            || match_tool_pattern(name, pattern)
                        {
                            return true;
                        }
                    }
                }
                Part::ToolResult { call_id, .. } => {
                    if failed_call_ids.contains(call_id) || aged_compress_call_ids.contains(call_id)
                    {
                        return false;
                    }
                    if paired_protected_call_ids.contains(call_id) {
                        return true;
                    }
                }
                _ => {}
            }
        }
    }
    false
}

pub fn entry_hard_protected_ids(
    entries: &[Entry],
    config: &CompressConfig,
) -> HashSet<String> {
    let failed = collect_failed_compress_call_ids(entries);
    let aged = collect_aged_compress_call_ids(entries, COMPRESS_EXCHANGE_KEEP_RECENT);
    let protected_calls = collect_protected_tool_call_ids(entries, config);
    let mut ids = HashSet::new();
    for entry in entries {
        if is_entry_protected(entry, config, &failed, &aged, &protected_calls) {
            ids.insert(entry.id.as_str().to_string());
        } else if has_unrecoverable_media_payload(entry) {
            ids.insert(entry.id.as_str().to_string());
        }
    }
    ids.extend(collect_latest_protected_ids(entries, config));
    ids.extend(turn_anchor_protected_ids(entries, config));
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::compress::assign_refs;
    use crate::context::entry::{EntryId, Origin, RenderRole};

    fn entry_with_parts(id: &str, kind: EntryKind, parts: Vec<Part>) -> Entry {
        Entry {
            id: EntryId::new(id),
            kind,
            role: kind.role(),
            content: Content::Parts(parts),
            tags: Vec::new(),
            origin: Origin::Scene,
            created_seq: 1,
            tokens_est: 1,
        }
    }

    fn text_entry(id: &str, kind: EntryKind, text: &str) -> Entry {
        Entry {
            id: EntryId::new(id),
            kind,
            role: kind.role(),
            content: Content::Text(text.to_string()),
            tags: Vec::new(),
            origin: Origin::Scene,
            created_seq: 1,
            tokens_est: estimate_text_tokens(text),
        }
    }

    #[test]
    fn tool_pattern_supports_glob_suffix_case_insensitive() {
        assert!(match_tool_pattern("Read", "read"));
        assert!(match_tool_pattern("bash", "ba*"));
        assert!(match_tool_pattern("skill/review-loop", "skill/review-loop"));
        assert!(match_tool_path("skill/review-loop", "skill"));
        assert!(match_tool_path("skill/review-loop", "skill/*"));
        assert!(!match_tool_path("skill/review-loop", "skill/other"));
    }

    #[test]
    fn soft_zone_protects_recent_messages_and_last_user() {
        let entries = vec![
            text_entry("u1", EntryKind::User, "old ask"),
            text_entry("a1", EntryKind::Assistant, "old answer"),
            text_entry("u2", EntryKind::User, "new ask"),
            text_entry("a2", EntryKind::Assistant, "new answer"),
        ];
        let mut state = CompressionState::default();
        assign_refs(&entries, &mut state);
        let config = CompressConfig {
            preserve_recent_messages: 2,
            preserve_recent_tokens: 0,
            ..CompressConfig::default()
        };
        let protected = compute_protected_refs(&entries, &state, &config);
        assert!(protected.contains("m00003"));
        assert!(protected.contains("m00004"));
        assert!(!protected.contains("m00001"));
    }

    #[test]
    fn always_protected_compress_call_but_failed_compress_is_foldable() {
        let call = entry_with_parts(
            "call",
            EntryKind::ToolCall,
            vec![Part::ToolCall {
                id: "c1".into(),
                name: "compress".into(),
                arguments: "{}".into(),
            }],
        );
        let failed = entry_with_parts(
            "res",
            EntryKind::ToolResult,
            vec![Part::ToolResult {
                call_id: "c2".into(),
                text: "[Compression FAILED: bad range]".into(),
            }],
        );
        let failed_call = entry_with_parts(
            "call2",
            EntryKind::ToolCall,
            vec![Part::ToolCall {
                id: "c2".into(),
                name: "compress".into(),
                arguments: "{}".into(),
            }],
        );
        let entries = vec![call, failed, failed_call];
        let config = CompressConfig::default();
        let protected = entry_hard_protected_ids(&entries, &config);
        assert!(protected.contains("call"));
        assert!(!protected.contains("res"));
        assert!(!protected.contains("call2"));
    }

    #[test]
    fn protected_tool_pattern_protects_result_half_by_pairing() {
        let call = entry_with_parts(
            "call",
            EntryKind::ToolCall,
            vec![Part::ToolCall {
                id: "c9".into(),
                name: "read".into(),
                arguments: "{}".into(),
            }],
        );
        let result = entry_with_parts(
            "result",
            EntryKind::ToolResult,
            vec![Part::ToolResult {
                call_id: "c9".into(),
                text: "file body".into(),
            }],
        );
        let entries = vec![call, result];
        let config = CompressConfig {
            protected_tools: vec!["read".into()],
            ..CompressConfig::default()
        };
        let protected = entry_hard_protected_ids(&entries, &config);
        assert!(protected.contains("call"));
        assert!(protected.contains("result"));
        let _ = RenderRole::Tool;
    }
}
