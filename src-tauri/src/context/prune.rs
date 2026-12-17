use std::collections::{HashMap, HashSet};

use crate::context::compress::{
    apply_compression, assign_refs, is_rendered_summary_entry, ref_num,
    summary_block_id_of, summary_entry_for_block, summary_message_id,
    CompressConfig, CompressionBlock, CompressionState, COMPRESS_TOOL_NAME,
    SUMMARY_HEADER,
};
use crate::context::entry::{Content, Entry, EntryId, EntryKind, Part};

pub fn summary_message_id_pub(block_id: &str) -> String {
    summary_message_id(block_id)
}

#[derive(Clone, Debug, Default)]
pub struct PruneOptions {
    pub inject_summaries: Option<bool>,
    pub head_summary_anchors: bool,
    pub keep_compress_call_recent: usize,
}

#[derive(Clone, Debug, PartialEq)]
struct SummaryAnchor {
    block_id: String,
    summary: String,
    topic: Option<String>,
    insert_at: usize,
    unresolved: bool,
}

pub fn prune_entries(
    entries: &[Entry],
    state: &CompressionState,
    options: &PruneOptions,
) -> Vec<Entry> {
    let mut covered = state.covered_message_ids();
    let mut absorb_replacements: HashMap<usize, Entry> = HashMap::new();
    let mut base_positions: HashMap<String, usize> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        base_positions
            .entry(entry.id.as_str().to_string())
            .or_insert(index);
    }
    for (record_index, record) in state.absorb_records.iter().enumerate() {
        if let Some(call_id) = &record.message_id {
            covered.insert(call_id.clone());
        }
        if let Some(result_id) = &record.result_message_id {
            covered.insert(result_id.clone());
            let insert_at = base_positions
                .get(result_id)
                .copied()
                .unwrap_or(entries.len());
            let mut tags = vec![crate::context::entry::Tag::new("absorbed")];
            if record.mode == "teach" {
                tags.push(crate::context::entry::Tag::new("absorb-teach"));
            }
            absorb_replacements.insert(
                insert_at,
                Entry {
                    id: EntryId::new(format!("acp_absorbed_{}", record_index + 1)),
                    kind: EntryKind::Summary,
                    role: crate::context::entry::RenderRole::System,
                    content: Content::Text(format!("[ACP absorbed]\n{}", record.summary)),
                    tags,
                    origin: crate::context::entry::Origin::Model,
                    created_seq: 0,
                    tokens_est: crate::context::budget::estimate_text_tokens(&record.summary),
                },
            );
        }
    }
    let inject = options.inject_summaries.unwrap_or(true);
    let first_user_index = entries
        .iter()
        .position(|entry| entry.kind == EntryKind::User);
    let last_user_index = entries
        .iter()
        .rposition(|entry| entry.kind == EntryKind::User);

    let mut base_index_by_id: HashMap<String, usize> = HashMap::new();
    let mut summary_index_by_id: HashMap<String, usize> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let raw = entry.id.as_str().to_string();
        base_index_by_id.entry(raw).or_insert(index);
        if is_rendered_summary_entry(entry) {
            summary_index_by_id.insert(entry.id.as_str().to_string(), index);
        }
    }

    let mut visible_compress_call_ids: HashSet<String> = HashSet::new();
    if inject {
        for entry in entries {
            if let Content::Parts(parts) = &entry.content {
                for part in parts {
                    if let Part::ToolCall { id, name, .. } = part {
                        if name == COMPRESS_TOOL_NAME && !id.is_empty() {
                            visible_compress_call_ids.insert(id.clone());
                        }
                    }
                }
            }
        }
    }
    let fallback_index = if options.head_summary_anchors {
        0
    } else if let Some(index) = last_user_index {
        index
    } else {
        entries.len()
    };
    let anchors = if inject {
        collect_summary_anchors(
            state,
            &base_index_by_id,
            &summary_index_by_id,
            fallback_index,
            &visible_compress_call_ids,
        )
    } else {
        Vec::new()
    };
    let known_summary_ids: HashSet<String> = if inject {
        state
            .blocks
            .iter()
            .map(|block| summary_message_id(&block.block_id))
            .collect()
    } else {
        HashSet::new()
    };

    let rebuilt = rebuild_messages(
        entries,
        &covered,
        first_user_index,
        anchors,
        &known_summary_ids,
        options.head_summary_anchors,
        &absorb_replacements,
    );
    let stripped_calls = strip_orphaned_tool_calls(rebuilt);
    let stripped_results = strip_orphaned_tool_results(stripped_calls);
    let guarded = crate::context::prune_guards::prune_orphaned_tool_parts(&stripped_results);
    strip_orphaned_reasoning(guarded)
}

fn collect_summary_anchors(
    state: &CompressionState,
    base_index_by_id: &HashMap<String, usize>,
    summary_index_by_id: &HashMap<String, usize>,
    fallback_index: usize,
    visible_compress_call_ids: &HashSet<String>,
) -> Vec<SummaryAnchor> {
    let mut anchors = Vec::new();
    for block in state.active_blocks() {
        if block.retired {
            continue;
        }
        if block
            .compress_call_id
            .as_ref()
            .is_some_and(|call| visible_compress_call_ids.contains(call))
        {
            continue;
        }
        let summary_id = summary_message_id(&block.block_id);
        if let Some(index) = summary_index_by_id.get(&summary_id) {
            anchors.push(SummaryAnchor {
                block_id: block.block_id.clone(),
                summary: block.summary.clone(),
                topic: block.topic.clone(),
                insert_at: *index,
                unresolved: false,
            });
            continue;
        }
        let anchor_ids: &[String] = if !block.direct_message_ids.is_empty() {
            &block.direct_message_ids
        } else {
            &block.effective_message_ids
        };
        let mut earliest: Option<usize> = None;
        for id in anchor_ids {
            if let Some(index) = base_index_by_id.get(id) {
                earliest = Some(match earliest {
                    Some(current) => current.min(*index),
                    None => *index,
                });
            }
        }
        anchors.push(SummaryAnchor {
            block_id: block.block_id.clone(),
            summary: block.summary.clone(),
            topic: block.topic.clone(),
            insert_at: earliest.unwrap_or(fallback_index),
            unresolved: earliest.is_none(),
        });
    }
    anchors.sort_by_key(|anchor| anchor.insert_at);
    anchors
}

fn build_anchor_pairing_index(entries: &[Entry]) -> (Vec<isize>, Vec<usize>) {
    let n = entries.len();
    let mut result_index_by_call_id: HashMap<String, usize> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        if let Content::Parts(parts) = &entry.content {
            for part in parts {
                if let Part::ToolResult { call_id, .. } = part {
                    if !call_id.is_empty() {
                        result_index_by_call_id
                            .entry(call_id.clone())
                            .or_insert(index);
                    }
                }
            }
        }
    }
    let mut run_start = vec![-1isize; n];
    let mut index = 0usize;
    while index < n {
        if entries[index].role != crate::context::entry::RenderRole::Assistant {
            index += 1;
            continue;
        }
        let mut end = index;
        while end + 1 < n
            && entries[end + 1].role == crate::context::entry::RenderRole::Assistant
        {
            end += 1;
        }
        for position in index..=end {
            run_start[position] = index as isize;
        }
        index = end + 1;
    }
    let mut prefix_end = vec![0usize; n + 1];
    for index in 0..n {
        let mut end = 0usize;
        if let Content::Parts(parts) = &entries[index].content {
            for part in parts {
                if let Part::ToolCall { id, .. } = part {
                    if let Some(result_index) = result_index_by_call_id.get(id) {
                        end = end.max(result_index + 1);
                    }
                }
            }
        }
        prefix_end[index + 1] = prefix_end[index].max(end);
    }
    (run_start, prefix_end)
}

fn pair_safe_anchor_index(
    entries: &[Entry],
    index: usize,
    run_start: &[isize],
    prefix_end: &[usize],
) -> usize {
    let n = entries.len();
    let mut safe = index;
    if safe > 0 && safe < n {
        let start = run_start[safe];
        if start >= 0
            && entries[safe - 1].role == crate::context::entry::RenderRole::Assistant
        {
            safe = start as usize;
        }
    }
    if safe > n {
        return safe;
    }
    for _ in 0..n {
        let next = safe.max(prefix_end.get(safe).copied().unwrap_or(0));
        if next == safe {
            break;
        }
        safe = next;
    }
    safe
}

fn rebuild_messages(
    entries: &[Entry],
    covered: &HashSet<String>,
    first_user_index: Option<usize>,
    anchors: Vec<SummaryAnchor>,
    known_summary_ids: &HashSet<String>,
    head_anchors: bool,
    absorb_replacements: &HashMap<usize, Entry>,
) -> Vec<Entry> {
    let first_user_pin_end = first_user_index.map(|index| index + 1);
    let pairing = if anchors.is_empty() {
        None
    } else {
        Some(build_anchor_pairing_index(entries))
    };
    let mut safe_anchors: Vec<SummaryAnchor> = anchors
        .into_iter()
        .map(|anchor| {
            let insert_at = match &pairing {
                Some((run_start, prefix_end)) => {
                    pair_safe_anchor_index(entries, anchor.insert_at, run_start, prefix_end)
                }
                None => anchor.insert_at,
            };
            let clamped = if head_anchors {
                insert_at
            } else {
                let floor = if anchor.unresolved {
                    first_user_index.unwrap_or(0)
                } else {
                    first_user_pin_end.unwrap_or(0)
                };
                insert_at.max(floor)
            };
            SummaryAnchor {
                insert_at: clamped,
                ..anchor
            }
        })
        .collect();
    safe_anchors.sort_by_key(|anchor| anchor.insert_at);

    let mut result: Vec<Entry> = Vec::new();
    let mut pending_index = 0usize;
    let mut index = 0usize;
    while index < entries.len() {
        while pending_index < safe_anchors.len()
            && safe_anchors[pending_index].insert_at == index
        {
            result.push(render_summary(&safe_anchors[pending_index]));
            pending_index += 1;
        }
        if Some(index) == first_user_index {
            result.push(entries[index].clone());
            index += 1;
            continue;
        }
        let raw = entries[index].id.as_str().to_string();
        if covered.contains(&raw) {
            if let Some(replacement) = absorb_replacements.get(&index) {
                result.push(replacement.clone());
            }
            index += 1;
            continue;
        }
        if is_rendered_summary_entry(&entries[index]) && known_summary_ids.contains(&raw) {
            index += 1;
            continue;
        }
        result.push(entries[index].clone());
        index += 1;
    }
    while pending_index < safe_anchors.len() {
        result.push(render_summary(&safe_anchors[pending_index]));
        pending_index += 1;
    }
    result
}

fn render_summary(anchor: &SummaryAnchor) -> Entry {
    let body = anchor.summary.trim();
    let topic_line = match &anchor.topic {
        Some(topic) if !topic.trim().is_empty() => {
            format!("{SUMMARY_HEADER} — {}", topic.trim())
        }
        _ => SUMMARY_HEADER.to_string(),
    };
    let text = if body.is_empty() {
        topic_line
    } else {
        format!("{topic_line}\n{body}")
    };
    Entry {
        id: EntryId::new(summary_message_id(&anchor.block_id)),
        kind: EntryKind::Summary,
        role: crate::context::entry::RenderRole::System,
        content: Content::Text(text),
        tags: vec![crate::context::entry::Tag::new("summary")],
        origin: crate::context::entry::Origin::Model,
        created_seq: 0,
        tokens_est: crate::context::budget::estimate_text_tokens(body),
    }
}

fn strip_orphaned_tool_results(entries: Vec<Entry>) -> Vec<Entry> {
    let mut open_call_ids: HashSet<String> = HashSet::new();
    let mut result = Vec::new();
    for entry in entries {
        match &entry.content {
            Content::Parts(parts) => {
                let mut kept = Vec::new();
                for part in parts {
                    match part {
                        Part::ToolCall { id, .. } if !id.is_empty() => {
                            open_call_ids.insert(id.clone());
                            kept.push(part.clone());
                        }
                        Part::ToolResult { call_id, .. } if !call_id.is_empty() => {
                            if open_call_ids.contains(call_id) {
                                kept.push(part.clone());
                            }
                        }
                        other => kept.push(other.clone()),
                    }
                }
                if kept.is_empty() && !parts.is_empty() {
                    continue;
                }
                if kept.len() == parts.len() {
                    result.push(entry);
                } else {
                    result.push(Entry {
                        content: Content::Parts(kept),
                        ..entry
                    });
                }
            }
            Content::Text(_) => result.push(entry),
        }
    }
    result
}

fn strip_orphaned_tool_calls(entries: Vec<Entry>) -> Vec<Entry> {
    let mut answered_call_ids: HashSet<String> = HashSet::new();
    let mut result = Vec::new();
    for entry in entries.into_iter().rev() {
        match &entry.content {
            Content::Parts(parts) => {
                let mut kept_rev = Vec::new();
                for part in parts.iter().rev() {
                    match part {
                        Part::ToolResult { call_id, .. } if !call_id.is_empty() => {
                            answered_call_ids.insert(call_id.clone());
                            kept_rev.push(part.clone());
                        }
                        Part::ToolCall { id, .. } if !id.is_empty() => {
                            if answered_call_ids.contains(id) {
                                kept_rev.push(part.clone());
                            }
                        }
                        other => kept_rev.push(other.clone()),
                    }
                }
                kept_rev.reverse();
                if kept_rev.is_empty() && !parts.is_empty() {
                    continue;
                }
                if kept_rev.len() == parts.len() {
                    result.push(entry);
                } else {
                    result.push(Entry {
                        content: Content::Parts(kept_rev),
                        ..entry
                    });
                }
            }
            Content::Text(_) => result.push(entry),
        }
    }
    result.reverse();
    result
}

fn strip_orphaned_reasoning(entries: Vec<Entry>) -> Vec<Entry> {
    let mut result = Vec::new();
    for entry in entries {
        let Content::Parts(parts) = &entry.content else {
            result.push(entry);
            continue;
        };
        let has_companion = parts
            .iter()
            .any(|part| matches!(part, Part::Text(_) | Part::ToolCall { .. }));
        if has_companion {
            result.push(entry);
            continue;
        }
        let kept: Vec<Part> = parts
            .iter()
            .filter(|part| !matches!(part, Part::Reasoning(_)))
            .cloned()
            .collect();
        if kept.is_empty() {
            continue;
        }
        result.push(Entry {
            content: Content::Parts(kept),
            ..entry
        });
    }
    result
}

#[derive(Clone, Debug, Default)]
pub struct HideConsumedResult {
    pub entries: Vec<Entry>,
    pub hidden: usize,
    pub hidden_orphan_refs: Vec<String>,
    pub newly_swept_call_ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallFate {
    Active,
    Inactive,
    Orphan,
}

fn normalize_call_ref(reference: &str) -> String {
    match crate::context::compress::parse_boundary(reference) {
        Some(parsed) => match parsed.kind {
            crate::context::compress::BoundaryKind::Message => {
                crate::context::compress::index_to_ref(parsed.numeric_id)
            }
            crate::context::compress::BoundaryKind::Block => format!("b{}", parsed.numeric_id),
        },
        None => reference.trim().to_ascii_lowercase(),
    }
}

fn call_range_key(start: &str, end: &str) -> String {
    format!(
        "{}::{}",
        normalize_call_ref(start),
        normalize_call_ref(end)
    )
}

struct ParsedCallText {
    prefix: String,
    obj: serde_json::Map<String, serde_json::Value>,
    content: Vec<serde_json::Value>,
    content_was_string: bool,
}

fn parse_call_text(text: &str) -> Option<ParsedCallText> {
    let start = text.find('{')?;
    let prefix = text[..start].to_string();
    let parsed: serde_json::Value = serde_json::from_str(&text[start..]).ok()?;
    let obj = parsed.as_object()?.clone();
    let mut content = Vec::new();
    let mut content_was_string = false;
    match obj.get("content") {
        Some(serde_json::Value::Array(items)) => content = items.clone(),
        Some(serde_json::Value::String(inner)) => {
            if let Ok(serde_json::Value::Array(items)) =
                serde_json::from_str::<serde_json::Value>(inner)
            {
                content_was_string = true;
                content = items;
            }
        }
        _ => return None,
    }
    if content.is_empty() {
        return None;
    }
    Some(ParsedCallText {
        prefix,
        obj,
        content,
        content_was_string,
    })
}

fn entry_field_range(entry: &serde_json::Value) -> Option<(String, String)> {
    let map = entry.as_object()?;
    let start = map
        .get("startId")
        .or_else(|| map.get("startRef"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| map.get("messageId").and_then(serde_json::Value::as_str));
    let end = map
        .get("endId")
        .or_else(|| map.get("endRef"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| map.get("messageId").and_then(serde_json::Value::as_str));
    match (start, end) {
        (Some(start), Some(end)) if !start.is_empty() && !end.is_empty() => {
            Some((start.to_string(), end.to_string()))
        }
        _ => None,
    }
}

fn quoted_range_keys(text: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    if let Some(parsed) = parse_call_text(text) {
        for entry in &parsed.content {
            if let Some((start, end)) = entry_field_range(entry) {
                out.insert(call_range_key(&start, &end));
            }
        }
    }
    if !text.is_empty() {
        let slice = match text.find('{') {
            Some(index) => &text[index..],
            None => text,
        };
        let parsed = crate::context::compress_tools::parse_compress_args(slice, None);
        for range in parsed.ranges {
            out.insert(call_range_key(&range.start_ref, &range.end_ref));
        }
    }
    out
}

fn quotes_active_block(text: &str, active_range_keys: &HashSet<String>) -> bool {
    quoted_range_keys(text)
        .iter()
        .any(|key| active_range_keys.contains(key))
}

fn summary_stub(entry: &serde_json::Value) -> serde_json::Value {
    let Some(map) = entry.as_object() else {
        return entry.clone();
    };
    let Some(summary) = map.get("summary").and_then(serde_json::Value::as_str) else {
        return entry.clone();
    };
    if summary.chars().count() <= 200 {
        return entry.clone();
    }
    let clipped: String = summary.chars().take(199).collect();
    let mut out = map.clone();
    out.insert(
        "summary".to_string(),
        serde_json::Value::String(format!("{clipped}…")),
    );
    serde_json::Value::Object(out)
}

fn serialize_compacted(
    obj: &serde_json::Map<String, serde_json::Value>,
    content: &[serde_json::Value],
    content_was_string: bool,
) -> (String, bool) {
    let mut changed = false;
    let compacted: Vec<serde_json::Value> = content
        .iter()
        .map(|entry| {
            let out = summary_stub(entry);
            if &out != entry {
                changed = true;
            }
            out
        })
        .collect();
    let mut out_obj = obj.clone();
    let value = if content_was_string {
        serde_json::Value::String(
            serde_json::to_string(&compacted).unwrap_or_else(|_| "[]".to_string()),
        )
    } else {
        serde_json::Value::Array(compacted)
    };
    out_obj.insert("content".to_string(), value);
    (
        serde_json::Value::Object(out_obj).to_string(),
        changed,
    )
}

fn rewrite_compress_text(text: &str, live_keys: &HashSet<String>) -> Option<String> {
    let parsed = parse_call_text(text)?;
    let kept: Vec<serde_json::Value> = parsed
        .content
        .iter()
        .filter(|entry| {
            entry_field_range(entry)
                .map(|(start, end)| live_keys.contains(&call_range_key(&start, &end)))
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    if kept.is_empty() {
        return None;
    }
    let (out, _) = serialize_compacted(&parsed.obj, &kept, parsed.content_was_string);
    Some(format!("{}{}", parsed.prefix, out))
}

fn compact_compress_text(text: &str) -> Option<String> {
    let parsed = parse_call_text(text)?;
    let (out, changed) = serialize_compacted(&parsed.obj, &parsed.content, parsed.content_was_string);
    if changed {
        Some(format!("{}{}", parsed.prefix, out))
    } else {
        None
    }
}

fn is_line_form_call(text: &str) -> bool {
    let Some(start) = text.find('{') else {
        return false;
    };
    let slice = &text[start..];
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(slice) else {
        return false;
    };
    let Some(obj) = parsed.as_object() else {
        return false;
    };
    if parsed.is_array() {
        return false;
    }
    let Some(content) = obj.get("content").and_then(serde_json::Value::as_str) else {
        return false;
    };
    if content.trim().is_empty() {
        return false;
    }
    if let Ok(serde_json::Value::Array(_)) = serde_json::from_str::<serde_json::Value>(content) {
        return false;
    }
    let parsed_args = crate::context::compress_tools::parse_compress_args(slice, None);
    !parsed_args.ranges.is_empty()
        && parsed_args.ranges.iter().all(|range| {
            range.start_ref.starts_with('m') && range.end_ref.starts_with('m')
        })
}

fn stale_call_stub(block_ids: &str) -> String {
    let first = block_ids.split(", ").next().unwrap_or("");
    let block_part = if block_ids.is_empty() {
        String::new()
    } else {
        format!(" in block(s) {block_ids}")
    };
    let restore = if first.is_empty() {
        String::new()
    } else {
        format!("; restore with decompress({{ blockId: \"{first}\" }})")
    };
    serde_json::json!({
        "content": format!("[stale compress — summary archived{block_part}{restore}]")
    })
    .to_string()
}

fn stale_result_stub(block_ids: &str) -> String {
    let block_part = if block_ids.is_empty() {
        String::new()
    } else {
        format!(" in block(s) {block_ids}")
    };
    format!(
        "[Compressed — stale pair retired to a recall pointer; summary archived{block_part}, restore with decompress; see the block ledger above for the full record"
    )
}

fn entry_compress_call_args(entry: &Entry) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    if let Content::Parts(parts) = &entry.content {
        for (index, part) in parts.iter().enumerate() {
            if let Part::ToolCall { name, arguments, .. } = part {
                if name == COMPRESS_TOOL_NAME {
                    out.push((index, arguments.clone()));
                }
            }
        }
    }
    out
}

fn entry_paired_result_text(entries: &[Entry], index: usize, call_id: &str) -> Option<String> {
    for entry in entries.iter().skip(index + 1) {
        if let Content::Parts(parts) = &entry.content {
            for part in parts {
                if let Part::ToolResult { call_id: id, text } = part {
                    if id == call_id {
                        return Some(text.clone());
                    }
                }
            }
        }
    }
    None
}

fn compress_result_is_success(text: &str) -> bool {
    if text.starts_with("[Compressed ") {
        return true;
    }
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(text) {
        return value.get("ok").and_then(serde_json::Value::as_bool) == Some(true)
            && value
                .get("blocksCreated")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
                > 0;
    }
    false
}

fn entry_has_thought_signature(entry: &Entry) -> bool {
    let Content::Parts(parts) = &entry.content else {
        return false;
    };
    parts.iter().any(|part| match part {
        Part::Meta { key, value } => {
            matches!(
                key.as_str(),
                "googleThoughtSignature"
                    | "google_thought_signature"
                    | "thinkingSignature"
                    | "thinking_signature"
                    | "thought_signature"
            ) && value
                .as_str()
                .map(|text| !text.is_empty())
                .unwrap_or(!value.is_null())
        }
        _ => false,
    })
}

pub fn hide_consumed_compress_calls(
    state: &CompressionState,
    entries: &[Entry],
) -> HideConsumedResult {
    let mut all_block_call_ids: HashSet<String> = HashSet::new();
    let mut active_call_ids: HashSet<String> = HashSet::new();
    let mut active_range_keys: HashSet<String> = HashSet::new();
    let mut any_range_keys: HashSet<String> = HashSet::new();
    let mut legacy_live_by_call_id: HashSet<String> = HashSet::new();
    let mut live_range_keys_by_call_id: HashMap<String, HashSet<String>> = HashMap::new();
    for block in &state.blocks {
        let Some(call_id) = &block.compress_call_id else {
            continue;
        };
        all_block_call_ids.insert(call_id.clone());
        if let (Some(start), Some(end)) = (&block.start_ref, &block.end_ref) {
            any_range_keys.insert(call_range_key(start, end));
        }
        if !block.active {
            continue;
        }
        active_call_ids.insert(call_id.clone());
        let (Some(start), Some(end)) = (&block.start_ref, &block.end_ref) else {
            legacy_live_by_call_id.insert(call_id.clone());
            continue;
        };
        let key = call_range_key(start, end);
        active_range_keys.insert(key.clone());
        live_range_keys_by_call_id
            .entry(call_id.clone())
            .or_default()
            .insert(key);
    }
    let mut consumed_block_ids: HashSet<String> = HashSet::new();
    for block in &state.blocks {
        for id in &block.direct_block_ids {
            consumed_block_ids.insert(id.clone());
        }
    }
    let mut consumed_carrier_by_call_id: HashMap<String, bool> = HashMap::new();
    for block in &state.blocks {
        let Some(call_id) = &block.compress_call_id else {
            continue;
        };
        let consumed = consumed_block_ids.contains(&block.block_id);
        consumed_carrier_by_call_id
            .entry(call_id.clone())
            .and_modify(|value| *value = *value && consumed)
            .or_insert(consumed);
    }

    let resolve_fate = |tool_name: &str, call_id: &str, text: &str| -> CallFate {
        if !call_id.is_empty() {
            if active_call_ids.contains(call_id) {
                return CallFate::Active;
            }
            if all_block_call_ids.contains(call_id) {
                return CallFate::Inactive;
            }
        }
        if call_id.is_empty() || tool_name == COMPRESS_TOOL_NAME {
            return CallFate::Orphan;
        }
        let quoted = quoted_range_keys(text);
        for key in &quoted {
            if active_range_keys.contains(key) {
                return CallFate::Active;
            }
        }
        for key in &quoted {
            if any_range_keys.contains(key) {
                return CallFate::Inactive;
            }
        }
        CallFate::Orphan
    };

    struct CompressCallSite {
        entry_index: usize,
        part_index: usize,
        call_id: String,
        arguments: String,
        fate: CallFate,
    }
    let mut sites: Vec<CompressCallSite> = Vec::new();
    for (entry_index, entry) in entries.iter().enumerate() {
        let Content::Parts(parts) = &entry.content else {
            continue;
        };
        for (part_index, part) in parts.iter().enumerate() {
            if let Part::ToolCall {
                id,
                name,
                arguments,
            } = part
            {
                if name == COMPRESS_TOOL_NAME {
                    sites.push(CompressCallSite {
                        entry_index,
                        part_index,
                        call_id: id.clone(),
                        arguments: arguments.clone(),
                        fate: resolve_fate(name, id, arguments),
                    });
                }
            }
        }
    }
    let fate_of_call: HashMap<String, CallFate> = sites
        .iter()
        .filter(|site| !site.call_id.is_empty())
        .map(|site| (site.call_id.clone(), site.fate))
        .collect();

    let swept_set: HashSet<&String> = state.swept_orphan_call_ids.iter().collect();
    let fold_min_ref = state.pending_orphan_sweep_min_ref;
    let mut keep_call_ids: HashSet<String> = HashSet::new();
    let mut hidden_call_ids: HashSet<String> = HashSet::new();
    let mut newly_swept_call_ids: Vec<String> = Vec::new();

    for site in &sites {
        if site.call_id.is_empty() {
            continue;
        }
        let mut hide = false;
        if site.fate == CallFate::Inactive
            && consumed_carrier_by_call_id
                .get(&site.call_id)
                .copied()
                .unwrap_or(false)
        {
            hide = true;
        } else if site.fate == CallFate::Orphan {
            let ref_text = state
                .message_refs
                .by_raw
                .get(entries[site.entry_index].id.as_str())
                .cloned();
            if swept_set.contains(&site.call_id) {
                hide = true;
            } else if ref_text
                .as_ref()
                .is_some_and(|reference| state.hidden_orphan_refs.contains(reference))
            {
                hide = true;
            } else if let Some(min_ref) = fold_min_ref {
                let quotes_live = quotes_active_block(&site.arguments, &active_range_keys);
                if !quotes_live {
                    if let Some(num) = ref_num(ref_text.as_deref()) {
                        if num >= min_ref {
                            hide = true;
                            newly_swept_call_ids.push(site.call_id.clone());
                        }
                    }
                }
            }
        }
        if hide {
            hidden_call_ids.insert(site.call_id.clone());
        } else {
            keep_call_ids.insert(site.call_id.clone());
        }
    }

    // #8122 签名锚点：并行工具组首条带 thought signature 的调用不能被隐藏。
    for (entry_index, entry) in entries.iter().enumerate() {
        if !entry_has_thought_signature(entry) {
            continue;
        }
        let Some(first_site) = sites
            .iter()
            .find(|site| site.entry_index == entry_index && !site.call_id.is_empty())
        else {
            continue;
        };
        if !hidden_call_ids.contains(&first_site.call_id) {
            continue;
        }
        let has_parallel_sibling = sites
            .iter()
            .any(|site| site.entry_index == entry_index && site.part_index != first_site.part_index)
            || entries
                .get(entry_index + 1)
                .map(|next| {
                    matches!(&next.content, Content::Parts(parts) if parts.iter().any(|p| matches!(p, Part::ToolCall { .. })))
                })
                .unwrap_or(false);
        let was_first_part = sites
            .iter()
            .filter(|site| site.entry_index == entry_index)
            .all(|site| site.part_index >= first_site.part_index);
        if has_parallel_sibling && was_first_part {
            hidden_call_ids.remove(&first_site.call_id);
            keep_call_ids.insert(first_site.call_id.clone());
        }
    }

    // #8153 行式成功旧调用：保留最新一对，更老且唯一认领的改成 recall 指针。
    let mut block_ids_by_call_id: HashMap<String, Vec<String>> = HashMap::new();
    let mut block_ids_by_range_key: HashMap<String, Vec<String>> = HashMap::new();
    let active_block_ids: HashSet<String> = state
        .blocks
        .iter()
        .filter(|block| block.active)
        .map(|block| block.block_id.clone())
        .collect();
    for block in &state.blocks {
        if block.block_id.is_empty() {
            continue;
        }
        if let Some(call_id) = &block.compress_call_id {
            block_ids_by_call_id
                .entry(call_id.clone())
                .or_default()
                .push(block.block_id.clone());
        }
        if let (Some(start), Some(end)) = (&block.start_ref, &block.end_ref) {
            block_ids_by_range_key
                .entry(call_range_key(start, end))
                .or_default()
                .push(block.block_id.clone());
        }
    }
    let prefer_active = |ids: &[String]| -> Vec<String> {
        let active: Vec<String> = ids
            .iter()
            .filter(|id| active_block_ids.contains(*id))
            .cloned()
            .collect();
        if active.is_empty() {
            ids.to_vec()
        } else {
            active
        }
    };
    let is_successful_line_form = |site: &CompressCallSite| -> bool {
        if site.call_id.is_empty() || !is_line_form_call(&site.arguments) {
            return false;
        }
        entry_paired_result_text(entries, site.entry_index, &site.call_id)
            .map(|text| compress_result_is_success(&text))
            .unwrap_or(false)
    };
    let mut success_sites: Vec<&CompressCallSite> = Vec::new();
    for site in &sites {
        if site.call_id.is_empty()
            || hidden_call_ids.contains(&site.call_id)
            || !is_successful_line_form(site)
        {
            continue;
        }
        success_sites.push(site);
    }
    let newest_success_site = success_sites.last().map(|site| *site);
    let claimed_blocks = |site: &CompressCallSite| -> Vec<String> {
        let mut out = Vec::new();
        if let Some(direct) = block_ids_by_call_id.get(&site.call_id) {
            for id in direct {
                if !out.contains(id) {
                    out.push(id.clone());
                }
            }
        }
        for key in quoted_range_keys(&site.arguments) {
            if let Some(by_range) = block_ids_by_range_key.get(&key) {
                for id in by_range {
                    if !out.contains(id) {
                        out.push(id.clone());
                    }
                }
            }
        }
        out
    };
    let mut claimants: HashMap<String, HashSet<String>> = HashMap::new();
    for site in &success_sites {
        for block_id in claimed_blocks(site) {
            claimants
                .entry(block_id)
                .or_default()
                .insert(site.call_id.clone());
        }
    }
    let mut stale_call_ids: HashSet<String> = HashSet::new();
    let mut stale_block_ids_by_call: HashMap<String, String> = HashMap::new();
    if let Some(newest) = newest_success_site {
        let newest_order = (newest.entry_index, newest.part_index);
        for site in &success_sites {
            if (site.entry_index, site.part_index) >= newest_order {
                continue;
            }
            if entries
                .get(site.entry_index)
                .map(entry_has_thought_signature)
                .unwrap_or(false)
            {
                continue;
            }
            let blocks = claimed_blocks(site);
            if blocks.is_empty() {
                continue;
            }
            let unique = blocks.iter().all(|block_id| {
                claimants
                    .get(block_id)
                    .is_some_and(|set| set.len() == 1 && set.contains(&site.call_id))
            });
            if !unique {
                continue;
            }
            stale_call_ids.insert(site.call_id.clone());
            let block_text = block_ids_by_call_id
                .get(&site.call_id)
                .map(|ids| prefer_active(ids).join(", "))
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| prefer_active(&blocks).join(", "));
            stale_block_ids_by_call.insert(site.call_id.clone(), block_text);
        }
    }

    let mut hidden = 0usize;
    let mut hidden_orphan_refs: Vec<String> = state.hidden_orphan_refs.clone();
    let mut remember_hidden_ref = |entry: &Entry, call_id: &str| {
        if fate_of_call.get(call_id).copied() != Some(CallFate::Orphan) {
            return;
        }
        if let Some(reference) = state.message_refs.by_raw.get(entry.id.as_str()) {
            if reference.as_str() != crate::context::compress::BLOCKED_REF
                && !hidden_orphan_refs.contains(reference)
            {
                hidden_orphan_refs.push(reference.clone());
            }
        }
    };
    let mut result: Vec<Entry> = Vec::new();
    for (entry_index, entry) in entries.iter().enumerate() {
        let Content::Parts(parts) = &entry.content else {
            result.push(entry.clone());
            continue;
        };
        let mut kept_parts: Vec<Part> = Vec::new();
        for part in parts {
            match part {
                Part::ToolCall {
                    id,
                    name,
                    arguments,
                } if name == COMPRESS_TOOL_NAME => {
                    if id.is_empty() || hidden_call_ids.contains(id) {
                        hidden += 1;
                        remember_hidden_ref(entry, id);
                        continue;
                    }
                    if stale_call_ids.contains(id) {
                        let block_ids = stale_block_ids_by_call
                            .get(id)
                            .map(String::as_str)
                            .unwrap_or("");
                        kept_parts.push(Part::ToolCall {
                            id: id.clone(),
                            name: name.clone(),
                            arguments: stale_call_stub(block_ids),
                        });
                        continue;
                    }
                    if keep_call_ids.contains(id) {
                        let mut rewritten = None;
                        let live_keys = live_range_keys_by_call_id.get(id).cloned();
                        let is_bare_name = name == COMPRESS_TOOL_NAME;
                        let derived = if live_keys.is_none()
                            && !legacy_live_by_call_id.contains(id)
                            && !is_bare_name
                        {
                            Some(
                                quoted_range_keys(arguments)
                                    .into_iter()
                                    .filter(|key| active_range_keys.contains(key))
                                    .collect::<HashSet<_>>(),
                            )
                        } else {
                            None
                        };
                        let effective_live = live_keys.or(derived);
                        if let Some(keys) = effective_live {
                            if !keys.is_empty() && !legacy_live_by_call_id.contains(id) {
                                rewritten = rewrite_compress_text(arguments, &keys);
                            }
                        }
                        let final_args = rewritten
                            .or_else(|| compact_compress_text(arguments))
                            .unwrap_or_else(|| arguments.clone());
                        kept_parts.push(Part::ToolCall {
                            id: id.clone(),
                            name: name.clone(),
                            arguments: final_args,
                        });
                        continue;
                    }
                    kept_parts.push(part.clone());
                }
                Part::ToolResult { call_id, text } => {
                    if !call_id.is_empty() && hidden_call_ids.contains(call_id) {
                        hidden += 1;
                        remember_hidden_ref(entry, call_id);
                        continue;
                    }
                    if !call_id.is_empty() && stale_call_ids.contains(call_id) {
                        let block_ids = stale_block_ids_by_call
                            .get(call_id)
                            .map(String::as_str)
                            .unwrap_or("");
                        kept_parts.push(Part::ToolResult {
                            call_id: call_id.clone(),
                            text: stale_result_stub(block_ids),
                        });
                        continue;
                    }
                    kept_parts.push(part.clone());
                }
                other => kept_parts.push(other.clone()),
            }
        }
        let _ = entry_index;
        if kept_parts.is_empty() && !parts.is_empty() {
            continue;
        }
        if kept_parts.len() == parts.len() && kept_parts.iter().zip(parts.iter()).all(|(a, b)| a == b) {
            result.push(entry.clone());
        } else {
            result.push(Entry {
                content: Content::Parts(kept_parts),
                ..entry.clone()
            });
        }
    }
    HideConsumedResult {
        entries: result,
        hidden,
        hidden_orphan_refs,
        newly_swept_call_ids,
    }
}

pub fn rebuild_compression_state(
    state: &CompressionState,
    entries: &[Entry],
    config: &CompressConfig,
) -> (CompressionState, usize) {
    let mut working = state.clone();
    assign_refs(entries, &mut working);
    let mut blocks_rebuilt = 0usize;
    for entry in entries {
        let invocations: Vec<(String, String)> = match &entry.content {
            Content::Parts(parts) => parts
                .iter()
                .filter_map(|part| match part {
                    Part::ToolCall {
                        id,
                        name,
                        arguments,
                    } if name == COMPRESS_TOOL_NAME => {
                        Some((id.clone(), arguments.clone()))
                    }
                    _ => None,
                })
                .collect(),
            Content::Text(_) => Vec::new(),
        };
        for (call_id, raw) in invocations {
            let mut ranges = crate::context::compress_tools::parse_compress_args_json(&raw);
            if ranges.is_empty() {
                continue;
            }
            for range in &mut ranges {
                if range.compress_call_id.is_none() && !call_id.is_empty() {
                    range.compress_call_id = Some(call_id.clone());
                }
            }
            let applied = apply_compression(&ranges, entries, &working, config);
            if applied.result.blocks_created > 0 {
                blocks_rebuilt += applied.result.blocks_created;
                working = applied.state;
            }
        }
    }
    (working, blocks_rebuilt)
}

pub fn active_block_for_summary(block: &CompressionBlock) -> String {
    summary_block_id_of(&summary_message_id(&block.block_id))
        .unwrap_or(&block.block_id)
        .to_string()
}

pub fn fold_group_summary(block: &CompressionBlock) -> Entry {
    summary_entry_for_block(block)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::compress::{apply_compression, CompressRangeSpec};
    use crate::context::entry::{EntryDraft, Origin, RenderRole};

    fn text_entry(id: &str, kind: EntryKind, text: &str) -> Entry {
        Entry {
            id: EntryId::new(id),
            kind,
            role: kind.role(),
            content: Content::Text(text.to_string()),
            tags: Vec::new(),
            origin: Origin::Scene,
            created_seq: 1,
            tokens_est: 1,
        }
    }

    fn tool_result_entry(id: &str, call_id: &str, text: &str) -> Entry {
        Entry {
            id: EntryId::new(id),
            kind: EntryKind::ToolResult,
            role: RenderRole::Tool,
            content: Content::Parts(vec![Part::ToolResult {
                call_id: call_id.to_string(),
                text: text.to_string(),
            }]),
            tags: Vec::new(),
            origin: Origin::Scene,
            created_seq: 1,
            tokens_est: 1,
        }
    }

    fn tool_call_entry(id: &str, call_id: &str, name: &str) -> Entry {
        Entry {
            id: EntryId::new(id),
            kind: EntryKind::Assistant,
            role: RenderRole::Assistant,
            content: Content::Parts(vec![Part::ToolCall {
                id: call_id.to_string(),
                name: name.to_string(),
                arguments: "{}".to_string(),
            }]),
            tags: Vec::new(),
            origin: Origin::Scene,
            created_seq: 1,
            tokens_est: 1,
        }
    }

    #[test]
    fn prune_hides_covered_entries_and_inserts_summary_anchor() {
        let entries = vec![
            text_entry("u", EntryKind::User, "question"),
            text_entry("a", EntryKind::ToolResult, "old result"),
            text_entry("b", EntryKind::Assistant, "answer"),
        ];
        let mut state = CompressionState::default();
        assign_refs(&entries, &mut state);
        let applied = apply_compression(
            &[CompressRangeSpec {
                start_ref: "m00002".into(),
                end_ref: "m00002".into(),
                summary: "summary of old result".into(),
                topic: Some("old".into()),
                compress_call_id: None,
                summary_max_chars: None,
            }],
            &entries,
            &state,
            &CompressConfig {
                min_compress_range: 0,
                min_summary_length: 1,
                preserve_recent_messages: 0,
                preserve_recent_tokens: 0,
                ..CompressConfig::default()
            },
        );
        let pruned = prune_entries(&entries, &applied.state, &PruneOptions::default());
        assert_eq!(pruned.len(), 3);
        assert_eq!(pruned[0].id.as_str(), "u");
        assert_eq!(pruned[1].id.as_str(), "acp_summary_b1");
        assert!(pruned[1].content.plain_text().contains("summary of old result"));
        assert_eq!(pruned[2].id.as_str(), "b");
    }

    #[test]
    fn prune_strips_orphan_tool_call_and_result_parts() {
        let entries = vec![
            tool_call_entry("call", "c1", "search"),
            tool_result_entry("result", "c1", "ok"),
        ];
        let pruned = prune_entries(&entries, &CompressionState::default(), &PruneOptions::default());
        assert_eq!(pruned.len(), 2);
        // 孤立清理：把 result 的 call 部分留下但 result 丢失时整条调用被去掉。
        let orphan_call = vec![tool_call_entry("call", "missing", "search")];
        let stripped = prune_entries(&orphan_call, &CompressionState::default(), &PruneOptions::default());
        assert!(stripped.is_empty());
        let orphan_result = vec![tool_result_entry("result", "missing", "orphan")];
        let stripped_result = prune_entries(&orphan_result, &CompressionState::default(), &PruneOptions::default());
        assert!(stripped_result.is_empty());
    }

    #[test]
    fn hide_consumed_compress_calls_hides_inactive_carrier_pair() {
        let entries = vec![
            tool_call_entry("call", "cc1", "compress"),
            tool_result_entry("result", "cc1", "[Compressed m1-m2 -> b1]"),
            text_entry("keep", EntryKind::User, "other"),
        ];
        let mut state = CompressionState::default();
        assign_refs(&entries, &mut state);
        state.blocks.push(CompressionBlock {
            block_id: "b1".into(),
            run_id: "r1".into(),
            tier: 1,
            topic: None,
            summary: "s".into(),
            direct_message_ids: vec!["x".into()],
            effective_message_ids: vec!["x".into()],
            direct_block_ids: vec![],
            compressed_tokens: 1,
            survived_count: 0,
            generation: crate::context::compress::BlockGeneration::Young,
            active: false,
            retired: false,
            restored_inline: false,
            previous_summary: None,
            compress_call_id: Some("cc1".into()),
            start_ref: None,
            end_ref: None,
        });
        state.blocks.push(CompressionBlock {
            block_id: "b2".into(),
            run_id: "r2".into(),
            tier: 2,
            topic: None,
            summary: "parent".into(),
            direct_message_ids: vec![],
            effective_message_ids: vec!["x".into()],
            direct_block_ids: vec!["b1".into()],
            compressed_tokens: 1,
            survived_count: 0,
            generation: crate::context::compress::BlockGeneration::Young,
            active: true,
            retired: false,
            restored_inline: false,
            previous_summary: None,
            compress_call_id: None,
            start_ref: None,
            end_ref: None,
        });
        let hidden = hide_consumed_compress_calls(&state, &entries);
        assert_eq!(hidden.hidden, 2);
        assert_eq!(hidden.entries.len(), 1);
        assert_eq!(hidden.entries[0].id.as_str(), "keep");
    }

    #[test]
    fn rebuild_replays_historical_compress_calls() {
        let entries = vec![
            text_entry("a", EntryKind::ToolResult, "alpha"),
            text_entry("b", EntryKind::ToolResult, "beta"),
            Entry {
                id: EntryId::new("call"),
                kind: EntryKind::ToolCall,
                role: RenderRole::Assistant,
                content: Content::Parts(vec![Part::ToolCall {
                    id: "c1".into(),
                    name: "compress".into(),
                    arguments: "{\"content\": \"m00001-m00002 work\\nsummary text here\"}".into(),
                }]),
                tags: Vec::new(),
                origin: Origin::Scene,
                created_seq: 1,
                tokens_est: 1,
            },
        ];
        let config = CompressConfig {
            min_compress_range: 0,
            min_summary_length: 1,
            preserve_recent_messages: 0,
            preserve_recent_tokens: 0,
            ..CompressConfig::default()
        };
        let (state, rebuilt) =
            rebuild_compression_state(&CompressionState::default(), &entries, &config);
        assert_eq!(rebuilt, 1);
        assert_eq!(state.blocks.len(), 1);
        let _ = EntryDraft::text(EntryKind::System, "unused");
    }
}
