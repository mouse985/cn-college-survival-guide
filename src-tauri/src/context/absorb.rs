use std::collections::{HashMap, HashSet};

use crate::context::budget::estimate_text_tokens;
use crate::context::compress::{
    CompressConfig, CompressionState, ACP_STATUS_TOOL_NAME, BLOCKED_REF, COMPRESS_TOOL_NAME,
    DECOMPRESS_TOOL_NAME, SEARCH_CONTEXT_TOOL_NAME,
};
use crate::context::compress_tools::{
    ABSORB_TOOL_NAME, ACP_CACHE_TOOL_NAME, ACP_RESTORE_TOOL_NAME, ACP_RETIRE_TOOL_NAME,
    ACP_REWRITE_TOOL_NAME, BLOCK_OP_TOOL_NAMES,
};
use crate::context::entry::{Content, Entry, EntryId, EntryKind, Origin, Part};
use crate::context::protected::{
    collect_failed_compress_call_ids, collect_latest_protected_ids,
    collect_protected_tool_call_ids,
};

pub const ABSORB_PROMPT_MARKER: &str = "[ACP absorb]";

fn format_token_count(tokens: usize) -> String {
    if tokens < 1000 {
        tokens.to_string()
    } else if tokens < 10_000 {
        format!("{:.1}K", tokens as f64 / 1000.0)
    } else {
        format!("{}K", (tokens as f64 / 1000.0).round() as usize)
    }
}

pub fn build_absorb_prompt(reference: &str, tokens: usize, tool_name: &str) -> String {
    format!(
        "{ABSORB_PROMPT_MARKER} This tool result (~{} tokens) will be REMOVED from context. \
Your IMMEDIATE next action: call {tool_name}({{ ref: \"{reference}\", summary: \"...\" }}) — summary = distilled essentials only \
(outcome, key values, exact paths:lines, error text verbatim, decisions). \
Afterwards work from your summary; do NOT re-run this tool. \
If the result contains nothing you need, call {tool_name} with summary \"(nothing needed)\".",
        format_token_count(tokens)
    )
}

fn is_acp_or_configured_tool(name: Option<&str>, config: &CompressConfig) -> bool {
    let Some(name) = name else {
        return false;
    };
    name == config.absorb_tool_name
        || name == ABSORB_TOOL_NAME
        || matches!(
            name,
            COMPRESS_TOOL_NAME
                | DECOMPRESS_TOOL_NAME
                | SEARCH_CONTEXT_TOOL_NAME
                | ACP_STATUS_TOOL_NAME
                | ACP_CACHE_TOOL_NAME
                | ACP_RETIRE_TOOL_NAME
                | ACP_RESTORE_TOOL_NAME
                | ACP_REWRITE_TOOL_NAME
        )
        || BLOCK_OP_TOOL_NAMES.contains(&name)
}

fn paired_call_names(visible: &[Entry]) -> HashMap<String, String> {
    let mut names = HashMap::new();
    for entry in visible {
        let Content::Parts(parts) = &entry.content else {
            continue;
        };
        for part in parts {
            if let Part::ToolCall { id, name, .. } = part {
                if !id.is_empty() {
                    names
                        .entry(id.clone())
                        .or_insert_with(|| name.clone());
                }
            }
        }
    }
    names
}

pub fn absorb_prompts_for_visible(
    visible: &[Entry],
    state: &CompressionState,
    config: &CompressConfig,
    token_count: usize,
) -> HashMap<EntryId, String> {
    let mut prompts = HashMap::new();
    if !config.absorb_enabled {
        return prompts;
    }
    let limit = config.model_context_limit;
    if config.absorb_context_threshold_pct > 0.0
        && limit > 0
        && (token_count as f64) < config.absorb_context_threshold_pct * limit as f64
    {
        return prompts;
    }
    let absorbed_ids: HashSet<&str> = state
        .absorb_records
        .iter()
        .filter_map(|record| record.result_message_id.as_deref())
        .collect();
    let failed_call_ids = collect_failed_compress_call_ids(visible);
    let mut protected_call_ids = collect_protected_tool_call_ids(visible, config);
    protected_call_ids.retain(|id| !failed_call_ids.contains(id));
    let latest_protected_ids = collect_latest_protected_ids(visible, config);
    let call_names = paired_call_names(visible);

    for entry in visible {
        if entry.origin == Origin::Retrieval || entry.kind != EntryKind::ToolResult {
            continue;
        }
        if absorbed_ids.contains(entry.id.as_str()) {
            continue;
        }
        let Content::Parts(parts) = &entry.content else {
            continue;
        };
        let Some((call_id, text)) = parts.iter().find_map(|part| match part {
            Part::ToolResult { call_id, text } if !call_id.is_empty() => {
                Some((call_id.as_str(), text.as_str()))
            }
            _ => None,
        }) else {
            continue;
        };
        let tool_name = call_names.get(call_id).map(String::as_str);
        if is_acp_or_configured_tool(tool_name, config) {
            continue;
        }
        if protected_call_ids.contains(call_id) || latest_protected_ids.contains(entry.id.as_str()) {
            continue;
        }
        if text.contains(ABSORB_PROMPT_MARKER) {
            continue;
        }
        let tokens = estimate_text_tokens(text);
        if tokens < config.absorb_min_tokens {
            continue;
        }
        let Some(reference) = state.message_refs.by_raw.get(entry.id.as_str()) else {
            continue;
        };
        if reference == BLOCKED_REF {
            continue;
        }
        prompts.insert(
            entry.id.clone(),
            format!(
                "\n\n{}",
                build_absorb_prompt(reference, tokens, &config.absorb_tool_name)
            ),
        );
    }
    prompts
}
