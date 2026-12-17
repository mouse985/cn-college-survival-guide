use std::collections::{HashMap, HashSet};

use crate::context::budget::estimate_text_tokens;
use crate::context::entry::{Content, Entry, EntryId, EntryKind, Origin};
use crate::context::truncate::{clamp_prefix, clamp_window, scrub_lone_surrogates};


const TRUNCATION_MARKER: &str = "[truncated for context space]";

#[derive(Clone, Debug)]
pub struct TruncateOptions {
    pub min_output_tokens: usize,
    pub keep_prefix_chars: usize,
    pub keep_suffix_chars: usize,
    pub protect_recent_messages: usize,
    pub include_text_messages: bool,
}

impl Default for TruncateOptions {
    fn default() -> Self {
        Self {
            min_output_tokens: 1000,
            keep_prefix_chars: 2000,
            keep_suffix_chars: 2000,
            protect_recent_messages: 3,
            include_text_messages: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct TruncateResult {
    pub replacements: HashMap<EntryId, String>,
    pub truncated_count: usize,
    pub saved_tokens: usize,
    pub candidates_found: usize,
    pub truncated_ids: Vec<EntryId>,
}

fn provisional_tokens(entry: &Entry) -> usize {
    match &entry.content {
        Content::Text(text) => estimate_text_tokens(text),
        Content::Parts(parts) => parts
            .iter()
            .map(|part| match part {
                crate::context::entry::Part::Text(text) => estimate_text_tokens(text),
                crate::context::entry::Part::ToolResult { text, .. } => estimate_text_tokens(text),
                _ => 0,
            })
            .sum(),
    }
}

fn primary_text(entry: &Entry) -> Option<&str> {
    match &entry.content {
        Content::Text(text) => Some(text.as_str()),
        Content::Parts(parts) => parts.iter().find_map(|part| match part {
            crate::context::entry::Part::ToolResult { text, .. } => Some(text.as_str()),
            crate::context::entry::Part::Text(text) => Some(text.as_str()),
            _ => None,
        }),
    }
}

fn set_text(entry: &Entry, replacement: String) -> Entry {
    match &entry.content {
        Content::Text(_) => Entry {
            content: Content::Text(replacement),
            ..entry.clone()
        },
        Content::Parts(parts) => {
            let mut replaced = false;
            let parts = parts
                .iter()
                .map(|part| match part {
                    crate::context::entry::Part::ToolResult { call_id, .. } if !replaced => {
                        replaced = true;
                        crate::context::entry::Part::ToolResult {
                            call_id: call_id.clone(),
                            text: replacement.clone(),
                        }
                    }
                    crate::context::entry::Part::Text(_) if !replaced => {
                        replaced = true;
                        crate::context::entry::Part::Text(replacement.clone())
                    }
                    other => other.clone(),
                })
                .collect();
            Entry {
                content: Content::Parts(parts),
                ..entry.clone()
            }
        }
    }
}

/// 应急确定性截断（照搬 `truncateLargeToolOutputs`）：只在 token 数达到阈值时触发，
/// 先截断旧工具回执，必要时最后手段才截断旧 user/assistant 正文；摘要与检索引用不动。
pub fn truncate_large_tool_outputs(
    entries: &[Entry],
    token_count: usize,
    model_context_limit: usize,
    threshold: f64,
    count_tokens: impl Fn(&str) -> usize,
    options: &TruncateOptions,
) -> TruncateResult {
    if model_context_limit == 0
        || (token_count as f64) < threshold * model_context_limit as f64
    {
        return TruncateResult::default();
    }
    let protected_index = entries.len().saturating_sub(options.protect_recent_messages);

    let find_candidates = |predicate: &dyn Fn(&Entry) -> bool| -> Vec<usize> {
        let mut found: Vec<usize> = Vec::new();
        for index in 0..protected_index {
            let entry = &entries[index];
            if !predicate(entry) {
                continue;
            }
            let Some(text) = primary_text(entry) else {
                continue;
            };
            if text.is_empty() || text.contains(TRUNCATION_MARKER) {
                continue;
            }
            if count_tokens(text) < options.min_output_tokens {
                continue;
            }
            found.push(index);
        }
        found.sort_by(|left, right| {
            let left_tokens = primary_text(&entries[*left]).map(&count_tokens).unwrap_or(0);
            let right_tokens = primary_text(&entries[*right]).map(&count_tokens).unwrap_or(0);
            right_tokens.cmp(&left_tokens)
        });
        found
    };

    let is_rendered_summary = |entry: &Entry| {
        entry.has_tag_str("summary")
            || primary_text(entry)
                .map(|text| text.starts_with(crate::context::compress::SUMMARY_HEADER))
                .unwrap_or(false)
    };
    let tool_results = find_candidates(&|entry| {
        entry.kind == EntryKind::ToolResult
            && entry.origin != Origin::Retrieval
            && !is_rendered_summary(entry)
    });
    let text_messages = if options.include_text_messages {
        find_candidates(&|entry| {
            matches!(entry.kind, EntryKind::User | EntryKind::Assistant)
                && entry.origin != Origin::Retrieval
                && !is_rendered_summary(entry)
                && !entry.has_tag_str("citation")
                && !matches!(&entry.content, Content::Parts(parts) if parts.iter().any(|p| matches!(p, crate::context::entry::Part::ToolCall { .. })))
        })
    } else {
        Vec::new()
    };
    let candidates_found = tool_results.len() + text_messages.len();
    if candidates_found == 0 {
        return TruncateResult {
            candidates_found,
            ..TruncateResult::default()
        };
    }

    let target_tokens = (threshold * model_context_limit as f64 * 0.9) as usize;
    let mut remaining = token_count;
    let mut replacements: HashMap<EntryId, String> = HashMap::new();
    let mut truncated_ids: Vec<EntryId> = Vec::new();
    let mut truncated_count = 0usize;
    let mut saved_tokens = 0usize;

    let mut apply_to = |candidates: Vec<usize>| {
        for index in candidates {
            if remaining <= target_tokens {
                break;
            }
            let entry = &entries[index];
            let Some(original) = primary_text(entry) else {
                continue;
            };
            let tokens = count_tokens(original);
            if original.encode_utf16().count()
                <= options.keep_prefix_chars + options.keep_suffix_chars
            {
                continue;
            }
            let marker = format!(
                "\n\n...{TRUNCATION_MARKER} — original ~{tokens} tokens]...\n\n"
            );
            let original_units = original.encode_utf16().count();
            let marker_units = marker.encode_utf16().count();
            if original_units <= marker_units + 4 {
                continue;
            }
            let max_keep = original_units - marker_units - 4;
            if max_keep < 64 {
                continue;
            }
            let keep = (options.keep_prefix_chars + options.keep_suffix_chars).min(max_keep);
            let prefix_keep = keep / 2;
            let suffix_keep = keep - prefix_keep;
            let prefix = clamp_prefix(original, prefix_keep);
            let suffix = clamp_window(original, original_units.saturating_sub(suffix_keep), original_units);
            let replacement = scrub_lone_surrogates(&format!("{prefix}{marker}{suffix}"));
            if replacement.encode_utf16().count() >= original_units {
                continue;
            }
            replacements.insert(entry.id.clone(), replacement);
            truncated_ids.push(entry.id.clone());
            truncated_count += 1;
            let replacement_tokens = count_tokens(replacements.get(&entry.id).map(String::as_str).unwrap_or(""));
            let saved = tokens.saturating_sub(replacement_tokens);
            remaining = remaining.saturating_sub(saved);
            saved_tokens += saved;
        }
    };
    apply_to(tool_results);
    apply_to(text_messages);

    if replacements.is_empty() {
        return TruncateResult {
            candidates_found,
            ..TruncateResult::default()
        };
    }
    TruncateResult {
        replacements,
        truncated_count,
        saved_tokens,
        candidates_found,
        truncated_ids,
    }
}

pub fn apply_replacements(entries: &[Entry], replacements: &HashMap<EntryId, String>) -> Vec<Entry> {
    let ids: HashSet<&EntryId> = replacements.keys().collect();
    entries
        .iter()
        .map(|entry| {
            if ids.contains(&entry.id) {
                set_text(entry, replacements[&entry.id].clone())
            } else {
                entry.clone()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::entry::{Entry, EntryKind, Origin, RenderRole};

    fn tool_entry(id: &str, text: &str) -> Entry {
        let entry = Entry {
            id: EntryId::new(id),
            kind: EntryKind::ToolResult,
            role: RenderRole::Tool,
            content: Content::text(text),
            tags: Vec::new(),
            origin: Origin::Scene,
            created_seq: 1,
            tokens_est: 0,
        };
        Entry {
            tokens_est: provisional_tokens(&entry),
            ..entry
        }
    }

    #[test]
    fn truncates_old_large_tool_output_with_marker() {
        let entries = vec![
            tool_entry("old", &"x".repeat(4000)),
            tool_entry("a", "recent"),
            tool_entry("b", "recent"),
            tool_entry("c", "recent"),
        ];
        let tokens = 9000;
        let result = truncate_large_tool_outputs(
            &entries,
            tokens,
            10000,
            0.8,
            |text| text.len() / 4,
            &TruncateOptions::default(),
        );
        assert_eq!(result.truncated_count, 1);
        assert!(result.replacements[&EntryId::new("old")].contains(TRUNCATION_MARKER));
        assert!(!result.replacements.contains_key(&EntryId::new("c")));
    }

    #[test]
    fn keeps_first_and_last_and_is_utf16_surrogate_safe() {
        let mut original = String::new();
        original.push_str("HEAD");
        original.push_str(&"😀".repeat(3000));
        original.push_str("TAIL");
        let entries = vec![
            tool_entry("big", &original),
            tool_entry("r1", "r1"),
            tool_entry("r2", "r2"),
            tool_entry("r3", "r3"),
        ];
        let result = truncate_large_tool_outputs(
            &entries,
            9500,
            10000,
            0.8,
            |text| text.encode_utf16().count() / 4,
            &TruncateOptions::default(),
        );
        let replacement = result.replacements.get(&EntryId::new("big")).unwrap();
        assert!(replacement.starts_with("HEAD"));
        assert!(replacement.ends_with("TAIL"));
        assert!(replacement.contains(TRUNCATION_MARKER));
        assert!(replacement.encode_utf16().count() < original.encode_utf16().count());
        // 末尾 3 条（r1/r2/r3）受保护，最近 3 条永不截断。
        assert!(!result.replacements.contains_key(&EntryId::new("r1")));
        assert!(!result.replacements.contains_key(&EntryId::new("r2")));
        assert!(!result.replacements.contains_key(&EntryId::new("r3")));
    }

    #[test]
    fn never_truncates_rendered_summary_and_text_stage_is_last_resort() {
        let entries = vec![
            tool_entry("old_tool", &"x".repeat(5000)),
            Entry {
                id: EntryId::new("summary"),
                kind: EntryKind::Summary,
                role: RenderRole::System,
                content: Content::Text(format!(
                    "{}\n{}",
                    crate::context::compress::SUMMARY_HEADER,
                    "y".repeat(5000)
                )),
                tags: vec![crate::context::entry::Tag::new("summary")],
                origin: Origin::Model,
                created_seq: 1,
                tokens_est: 0,
            },
            tool_entry("r1", "r1"),
            tool_entry("r2", "r2"),
            tool_entry("r3", "r3"),
        ];
        let result = truncate_large_tool_outputs(
            &entries,
            9500,
            10000,
            0.8,
            |text| text.len() / 4,
            &TruncateOptions {
                include_text_messages: true,
                ..TruncateOptions::default()
            },
        );
        assert!(!result.replacements.contains_key(&EntryId::new("summary")));
        assert!(result.replacements.contains_key(&EntryId::new("old_tool")));
    }

    #[test]
    fn below_threshold_is_noop() {
        let entries = vec![tool_entry("old", &"x".repeat(4000))];
        let result = truncate_large_tool_outputs(
            &entries,
            100,
            10000,
            0.8,
            |text| text.len() / 4,
            &TruncateOptions::default(),
        );
        assert_eq!(result.truncated_count, 0);
        assert!(result.replacements.is_empty());
    }
}
