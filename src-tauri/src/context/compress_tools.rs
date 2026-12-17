use std::collections::{HashMap, HashSet};

use regex::Regex;
use serde_json::{json, Value};

use crate::context::compress::{
    apply_compression, assign_refs, collect_block_content, mark_block_restored_inline,
    parse_block_id_arg, parse_boundary, retire_blocks, restore_blocks, rewrite_block_summary,
    search_blocks, status_report, AbsorbRecord, CompressConfig, CompressRangeSpec,
    CompressionState, RewriteOutcome, ACP_STATUS_TOOL_NAME, COMPRESS_TOOL_NAME,
    DECOMPRESS_TOOL_NAME, SEARCH_CONTEXT_TOOL_NAME,
};
use crate::context::entry::{Content, Entry, Part};
use crate::context::fold::{fold_view, FoldGroup, FoldId, FoldSource, SummaryProducer};
use crate::context::search::search_folded;

pub const COMPRESS_TOOL_DESCRIPTION: &str = "Replace consumed conversation ranges with self-contained summaries you write, identified by their refs. content = ONE plain string holding ALL ranges — each block starts with its 'm00150–m00220 optional topic' header line followed by that block's summary. Batch multiple ranges into ONE call — do not split into one call per range. Use when content is genuinely consumed.";
pub const DECOMPRESS_TOOL_DESCRIPTION: &str = "Restore a previously compressed block's content. By default restores one tier up (T2→T1 summaries, not raw messages); a leaf block has no lower tier, so the default already returns its content. Use full: true to restore all the way to original messages. Use toFile to write to file instead of inflating context.";
pub const SEARCH_CONTEXT_TOOL_DESCRIPTION: &str = "Search stored compressed-block summaries and folded-away originals by keyword — NOT your currently visible messages. Use BEFORE decompressing to find the right block.";
pub const ACP_STATUS_TOOL_DESCRIPTION: &str = "Show context usage and compressible ranges. No args = overview; pass scope/view/tool/sort/limit/archiveDetail for targeted listings; protectedMass:true adds the attribution-only protected-mass line (off by default).";
pub const ACP_CACHE_TOOL_NAME: &str = "acp_cache";
pub const ACP_CACHE_TOOL_DESCRIPTION: &str = "Prompt-cache reconciliation: grand ledger (total input/cached/output, overall hit rate) with every request's miss split into new content / compression re-pay / upstream-ttl-or-client-rewrite (unattributed stable-prefix misses), plus per-fold economics (breakeven turns vs measured cadence). Defaults to a compact summary (totals + verdicts + anomalies only); pass detail=\"full\" for every fold and its line-item breakdown. Read-only. Call when asked about cache hits, cache invalidation, or what compression costs.";
pub const ACP_RETIRE_TOOL_NAME: &str = "acp_retire";
pub const ACP_RESTORE_TOOL_NAME: &str = "acp_restore";
pub const ACP_REWRITE_TOOL_NAME: &str = "acp_rewrite";
pub const ACP_RETIRE_DESCRIPTION: &str = "Retire compressed block(s): their summaries stop being injected into the resident view every turn, freeing that context mass, while decompress/search_context keep working on them and acp_status lists them under RETIRED BLOCKS. Use for old material you no longer need resident. Roll back with acp_restore.";
pub const ACP_RESTORE_DESCRIPTION: &str = "Restore retired compression block(s) to the resident view: their summaries re-enter context from the next rebuild. No effect on blocks that are not retired.";
pub const ACP_REWRITE_DESCRIPTION: &str = "Replace a compressed block's stored summary with shorter text you supply — no re-compression, no regeneration. The previous summary is kept one step deep for rollback; the block's original messages are untouched (decompress still returns them). Pass blockId+summary for one block, or items:[{blockId,summary}] for a batch.";
pub const ABSORB_TOOL_NAME: &str = "absorb";
pub const ABSORB_TOOL_DESCRIPTION: &str = "Distill a tool result into a compact summary you write. REQUIRED immediately after a tool result ends with an [ACP absorb] instruction: pass its ref and the distilled essentials (outcome, key values, paths:lines, errors, decisions). The original output is then removed from context; your summary is the durable record. If nothing worth keeping survives, say so in the summary (e.g. '(nothing needed)') — that discards the output cleanly.";
pub const ACP_READONLY_TOOLS: &[&str] = &[
    SEARCH_CONTEXT_TOOL_NAME,
    ACP_STATUS_TOOL_NAME,
    ACP_CACHE_TOOL_NAME,
];
pub const ACP_MUTATING_TOOLS: &[&str] = &[
    COMPRESS_TOOL_NAME,
    DECOMPRESS_TOOL_NAME,
    ACP_RETIRE_TOOL_NAME,
    ACP_RESTORE_TOOL_NAME,
    ACP_REWRITE_TOOL_NAME,
];
pub const BLOCK_OP_TOOL_NAMES: &[&str] = &[
    ACP_RETIRE_TOOL_NAME,
    ACP_RESTORE_TOOL_NAME,
    ACP_REWRITE_TOOL_NAME,
];

pub fn is_context_tool_name(name: &str) -> bool {
    matches!(
        name,
        COMPRESS_TOOL_NAME
            | DECOMPRESS_TOOL_NAME
            | SEARCH_CONTEXT_TOOL_NAME
            | ACP_STATUS_TOOL_NAME
            | ACP_CACHE_TOOL_NAME
            | ACP_RETIRE_TOOL_NAME
            | ACP_RESTORE_TOOL_NAME
            | ACP_REWRITE_TOOL_NAME
            | ABSORB_TOOL_NAME
    )
}

pub fn is_context_tool_name_for(name: &str, config: &CompressConfig) -> bool {
    match name {
        COMPRESS_TOOL_NAME
        | DECOMPRESS_TOOL_NAME
        | SEARCH_CONTEXT_TOOL_NAME
        | ACP_STATUS_TOOL_NAME
        | ACP_CACHE_TOOL_NAME => true,
        ACP_RETIRE_TOOL_NAME | ACP_RESTORE_TOOL_NAME | ACP_REWRITE_TOOL_NAME => {
            config.block_ops_enabled
        }
        other => config.absorb_enabled && other == config.absorb_tool_name,
    }
}

pub fn compress_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "content": {
                "type": "string",
                "description": "ONE plain string holding ALL ranges to compress — each block starts with its 'm00150–m00220 optional topic' header line followed by that block's summary markdown. Batch multiple ranges into ONE call — do not split into one call per range."
            }
        }
    })
}

pub fn decompress_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "blockId": {
                "type": "string",
                "description": "Block ID to decompress (e.g. b5)"
            },
            "toFile": {
                "type": "string",
                "description": "Optional: write content to file instead of context"
            },
            "full": {
                "type": "boolean",
                "description": "Restore all the way to original messages"
            }
        },
        "required": ["blockId"]
    })
}

pub fn search_context_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": { "type": "string", "description": "Search query" },
            "limit": { "type": "number", "description": "Max results (default 5)" }
        },
        "required": ["query"]
    })
}

pub fn acp_status_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "scope": {
                "type": "string",
                "description": "\"uncompressed\": history outside active blocks; \"compressed\": block ledger; omit = default overview"
            },
            "view": {
                "type": "string",
                "description": "\"ranges\" (default) for the compressible-ranges listing; \"messages\" for a per-message drill-down"
            },
            "tool": {
                "type": "string",
                "description": "With view:\"messages\": only list results of this tool name"
            },
            "sort": {
                "type": "string",
                "description": "With view:\"messages\": order by \"size\", \"time\", \"tool\", or \"age\""
            },
            "limit": {
                "type": "number",
                "description": "Max entries to list"
            },
            "archiveDetail": {
                "type": "boolean",
                "description": "List pre-compaction archived blocks per-id instead of grouped by reason"
            },
            "protectedMass": {
                "type": "boolean",
                "description": "Off by default. Adds the PROTECTED MASS attribution line: token mass metered into usage but reachable by no compress offer (hard protection + the protected recent window)."
            }
        }
    })
}

pub fn acp_cache_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "detail": {
                "type": "string",
                "enum": ["summary", "full"],
                "description": "\"summary\" (default): totals, verdicts, notable folds, anomalous requests only. \"full\": every retained fold and its line-item breakdown (most-recent window — the output states the cap)."
            }
        }
    })
}

fn block_ids_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "blockId": { "type": "string", "description": "One block id (e.g. b5)" },
            "ids": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Several block ids in one call (e.g. [\"b3\", \"b7\"])"
            }
        }
    })
}

fn acp_rewrite_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "blockId": { "type": "string", "description": "Block id to rewrite (e.g. b5) — single-block form" },
            "summary": { "type": "string", "description": "The replacement summary text — single-block form" },
            "items": {
                "type": "array",
                "description": "Batch form: several rewrites in one call",
                "items": {
                    "type": "object",
                    "properties": {
                        "blockId": { "type": "string", "description": "Block id (e.g. b5)" },
                        "summary": { "type": "string", "description": "Replacement summary text" }
                    },
                    "required": ["blockId", "summary"]
                }
            }
        }
    })
}

fn absorb_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "ref": {
                "type": "string",
                "description": "mNNNNN ref of the tool result to absorb (from the [ACP absorb] instruction)"
            },
            "summary": {
                "type": "string",
                "description": "Distilled essentials of the tool result — this replaces the original output in context"
            }
        },
        "required": ["ref", "summary"]
    })
}

pub fn tool_definition(name: &str, description: &str, parameters: Value) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": parameters
        }
    })
}

pub fn context_tool_definitions() -> Vec<Value> {
    vec![
        tool_definition(COMPRESS_TOOL_NAME, COMPRESS_TOOL_DESCRIPTION, compress_schema()),
        tool_definition(
            DECOMPRESS_TOOL_NAME,
            DECOMPRESS_TOOL_DESCRIPTION,
            decompress_schema(),
        ),
        tool_definition(
            SEARCH_CONTEXT_TOOL_NAME,
            SEARCH_CONTEXT_TOOL_DESCRIPTION,
            search_context_schema(),
        ),
        tool_definition(
            ACP_STATUS_TOOL_NAME,
            ACP_STATUS_TOOL_DESCRIPTION,
            acp_status_schema(),
        ),
    ]
}

pub fn context_tool_definitions_for(config: &CompressConfig) -> Vec<Value> {
    let mut defs = context_tool_definitions();
    defs.push(tool_definition(
        ACP_CACHE_TOOL_NAME,
        ACP_CACHE_TOOL_DESCRIPTION,
        acp_cache_schema(),
    ));
    if config.block_ops_enabled {
        defs.push(tool_definition(
            ACP_RETIRE_TOOL_NAME,
            ACP_RETIRE_DESCRIPTION,
            block_ids_schema(),
        ));
        defs.push(tool_definition(
            ACP_RESTORE_TOOL_NAME,
            ACP_RESTORE_DESCRIPTION,
            block_ids_schema(),
        ));
        defs.push(tool_definition(
            ACP_REWRITE_TOOL_NAME,
            ACP_REWRITE_DESCRIPTION,
            acp_rewrite_schema(),
        ));
    }
    if config.absorb_enabled {
        defs.push(tool_definition(
            &config.absorb_tool_name,
            ABSORB_TOOL_DESCRIPTION,
            absorb_schema(),
        ));
    }
    defs
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompressParseDiagnostics {
    pub ok: bool,
    pub kind: String,
    pub quote_salvage: bool,
    pub flat_summary_salvage: bool,
    pub content_salvage: bool,
    pub raw_prefix: Option<String>,
    pub length: Option<usize>,
    pub keys: Vec<String>,
    pub invalid_items: usize,
    pub invalid_reasons: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedCompressInput {
    pub ranges: Vec<CompressRangeSpec>,
    pub diagnostics: CompressParseDiagnostics,
}

fn strip_fence(value: &str) -> String {
    let trimmed = value.trim();
    if !trimmed.starts_with("```") {
        return trimmed.to_string();
    }
    let Some(first_newline) = trimmed.find('\n') else {
        return trimmed.to_string();
    };
    let body_start = first_newline + 1;
    match trimmed.rfind("```") {
        Some(end) if end > body_start => trimmed[body_start..end].trim().to_string(),
        _ => trimmed[body_start..].trim().to_string(),
    }
}

fn strip_trailing_commas(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut in_string = false;
    let mut escaped = false;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            index += 1;
            continue;
        }
        if ch == ',' {
            let mut ahead = index + 1;
            while ahead < chars.len()
                && matches!(chars[ahead], ' ' | '\t' | '\n' | '\r')
            {
                ahead += 1;
            }
            if ahead < chars.len() && (chars[ahead] == '}' || chars[ahead] == ']') {
                index += 1;
                continue;
            }
        }
        out.push(ch);
        index += 1;
    }
    out
}

fn escape_raw_control_in_strings(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_string = false;
    let mut escaped = false;
    for ch in input.chars() {
        if !in_string {
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
            continue;
        }
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            out.push(ch);
            escaped = true;
            continue;
        }
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '"' => {
                in_string = false;
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn parser_error_byte_position(input: &str, error: &serde_json::Error) -> Option<usize> {
    if error.line() == 0 || error.column() == 0 {
        return None;
    }
    let mut line_start = 0usize;
    let mut current_line = 1usize;
    for (index, ch) in input.char_indices() {
        if current_line == error.line() {
            line_start = index;
            break;
        }
        if ch == '\n' {
            current_line += 1;
            line_start = index + 1;
        }
    }
    if current_line != error.line() {
        return None;
    }
    let mut byte_pos = line_start;
    let mut column = 1usize;
    for ch in input[line_start..].chars() {
        if column == error.column() {
            return Some(byte_pos);
        }
        byte_pos += ch.len_utf8();
        column += 1;
    }
    if column == error.column() {
        Some(byte_pos)
    } else {
        None
    }
}

/// 原版 repairAtParserPositions：按 serde 解析器报错位置逐字符修复控制字符和坏转义，
/// 每轮只修 parser 指出的那一个字符，最多 500 轮；遇其它错误直接停止。
fn repair_at_parser_positions(input: &str) -> String {
    let mut cur = input.to_string();
    for _ in 0..500 {
        let error = match serde_json::from_str::<Value>(&cur) {
            Ok(_) => return cur,
            Err(error) => error,
        };
        let message = error.to_string();
        let Some(pos) = parser_error_byte_position(&cur, &error) else {
            return cur;
        };
        if pos >= cur.len() {
            return cur;
        }
        let lower = message.to_ascii_lowercase();
        if lower.contains("control character") {
            let ch = cur[pos..].chars().next().unwrap_or('\0');
            let escaped = match ch {
                '\n' => "\\n".to_string(),
                '\r' => "\\r".to_string(),
                '\t' => "\\t".to_string(),
                other if (other as u32) < 32 => format!("\\u{:04x}", other as u32),
                _ => return cur,
            };
            cur = format!("{}{}{}", &cur[..pos], escaped, &cur[pos + ch.len_utf8()..]);
        } else if lower.contains("escape") {
            let bytes = cur.as_bytes();
            let backslash = if pos > 0 && bytes[pos - 1] == b'\\' {
                Some(pos - 1)
            } else if bytes.get(pos) == Some(&b'\\') {
                Some(pos)
            } else {
                None
            };
            let Some(backslash) = backslash else {
                return cur;
            };
            cur = format!("{}\\{}", &cur[..backslash], &cur[backslash + 1..]);
        } else {
            return cur;
        }
    }
    cur
}

fn normalize_single_quotes(raw: &str) -> Option<String> {
    if !raw.contains('\'') || (!raw.contains('{') && !raw.contains('[')) {
        return None;
    }
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut changed = false;
    let mut in_double = false;
    let mut in_single = false;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if in_double {
            out.push(ch);
            if ch == '\\' && index + 1 < chars.len() {
                out.push(chars[index + 1]);
                index += 2;
                continue;
            }
            if ch == '"' {
                in_double = false;
            }
            index += 1;
            continue;
        }
        if in_single {
            if ch == '\\' && index + 1 < chars.len() {
                let next = chars[index + 1];
                if next == '\'' {
                    out.push('\'');
                } else {
                    out.push('\\');
                    out.push(next);
                }
                index += 2;
                continue;
            }
            match ch {
                '\'' => {
                    out.push('"');
                    in_single = false;
                    changed = true;
                }
                '"' => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                other => out.push(other),
            }
            index += 1;
            continue;
        }
        if ch == '"' {
            in_double = true;
            out.push(ch);
            index += 1;
            continue;
        }
        if ch == '\'' {
            in_single = true;
            out.push('"');
            changed = true;
            index += 1;
            continue;
        }
        out.push(ch);
        index += 1;
    }
    if changed {
        Some(out)
    } else {
        None
    }
}

pub fn try_parse_lenient(input: &str) -> Option<Value> {
    if input.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_str::<Value>(input) {
        return Some(value);
    }
    let no_commas = strip_trailing_commas(input);
    if no_commas != input {
        if let Ok(value) = serde_json::from_str::<Value>(&no_commas) {
            return Some(value);
        }
    }
    let escaped = escape_raw_control_in_strings(&no_commas);
    if escaped != no_commas {
        if let Ok(value) = serde_json::from_str::<Value>(&escaped) {
            return Some(value);
        }
    }
    let repaired = repair_at_parser_positions(&no_commas);
    if repaired != no_commas {
        if let Ok(value) = serde_json::from_str::<Value>(&repaired) {
            return Some(value);
        }
    }
    if let Some(normalized) = normalize_single_quotes(&no_commas) {
        if let Ok(value) = serde_json::from_str::<Value>(&normalized) {
            return Some(value);
        }
    }
    None
}

fn regex_static() -> (
    &'static Regex,
    &'static Regex,
    &'static Regex,
    &'static Regex,
    &'static Regex,
) {
    use std::sync::OnceLock;
    static PAIR: OnceLock<Regex> = OnceLock::new();
    static SINGLE: OnceLock<Regex> = OnceLock::new();
    static UNRECOGNIZED: OnceLock<Regex> = OnceLock::new();
    static HEADING: OnceLock<Regex> = OnceLock::new();
    static ARRAY_WRAPPER: OnceLock<Regex> = OnceLock::new();
    let pair = PAIR.get_or_init(|| {
        Regex::new(
            r"(?i)^([mb]\d{1,7})\s*(?:[-\u{2013}\u{2014}\u{2026}~\u{2212}\u{FF0D}]|\.{2,3}|to)\s*([mb]\d{1,7})\b",
        )
        .expect("valid pair regex")
    });
    let single = SINGLE.get_or_init(|| {
        Regex::new(r"(?i)^([mb]\d{1,7})\b").expect("valid single ref regex")
    });
    let unrecognized = UNRECOGNIZED.get_or_init(|| {
        Regex::new(r"(?iu)^\s*[^\p{L}\p{N}\s]{1,3}\s*[mb]\d{1,7}\b")
            .expect("valid separator regex")
    });
    let heading = HEADING.get_or_init(|| {
        Regex::new(r"(?m)^#{1,6}\s+(.+)$").expect("valid heading regex")
    });
    let array_wrapper = ARRAY_WRAPPER.get_or_init(|| {
        Regex::new(r"^\[+\s*").expect("valid array wrapper regex")
    });
    (pair, single, unrecognized, heading, array_wrapper)
}

fn clamp_prefix_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn normalize_line_ref(raw: &str) -> String {
    let lower = raw.to_lowercase();
    let digits = &lower[1..];
    if lower.starts_with('b') {
        format!("b{digits}")
    } else {
        format!("m{:0>5}", digits)
    }
}

fn derive_topic_from_summary(summary: &str) -> Option<String> {
    let (_, _, _, heading, _) = regex_static();
    let source = heading
        .captures(summary)
        .and_then(|caps| caps.get(1).map(|m| m.as_str().to_string()))
        .or_else(|| {
            summary
                .lines()
                .find(|line| !line.trim().is_empty())
                .map(|line| line.to_string())
        })?;
    let trimmed = source.trim();
    let stripped = trimmed
        .strip_prefix("• ")
        .or_else(|| trimmed.strip_prefix("- "))
        .or_else(|| trimmed.strip_prefix("* "))
        .unwrap_or(trimmed)
        .trim();
    if stripped.is_empty() {
        return None;
    }
    if stripped.chars().count() > 60 {
        Some(
            clamp_prefix_chars(stripped, 60)
                .trim_end()
                .to_string(),
        )
    } else {
        Some(stripped.to_string())
    }
}

fn heads_has_ref(entry: &str) -> bool {
    let (pair, single, _, _, _) = regex_static();
    let head = entry.lines().next().unwrap_or("").trim();
    pair.is_match(head) || single.is_match(head)
}

fn is_headerless_line_entry(entry: &Value) -> bool {
    let Some(text) = entry.as_str() else {
        return false;
    };
    !heads_has_ref(text)
}

enum EntryOutcome {
    Range(CompressRangeSpec),
    Invalid(String),
}

fn parse_line_entry(entry: &str, call_id: Option<&str>) -> EntryOutcome {
    let (pair_re, single_re, unrecognized_re, _, _) = regex_static();
    let nl = entry.find('\n');
    let head = match nl {
        Some(index) => entry[..index].trim(),
        None => entry.trim(),
    };
    let summary = match nl {
        Some(index) => entry[index + 1..].trim(),
        None => "",
    };
    let (start_ref, end_ref, after_refs) = if let Some(caps) = pair_re.captures(head) {
        let whole = caps.get(0).map(|m| m.as_str().len()).unwrap_or(0);
        (
            normalize_line_ref(caps.get(1).map(|m| m.as_str()).unwrap_or("")),
            normalize_line_ref(caps.get(2).map(|m| m.as_str()).unwrap_or("")),
            whole,
        )
    } else if let Some(caps) = single_re.captures(head) {
        let whole = caps.get(0).map(|m| m.as_str().len()).unwrap_or(0);
        let rest = &head[whole..];
        if unrecognized_re.is_match(rest) {
            return EntryOutcome::Invalid(
                "line entry: refs separator not recognized — refusing to narrow a ref pair to its first ref (use -, –, —, …, ~, .., or to)".to_string(),
            );
        }
        let normalized = normalize_line_ref(caps.get(1).map(|m| m.as_str()).unwrap_or(""));
        (normalized.clone(), normalized, whole)
    } else {
        return EntryOutcome::Invalid(
            "line entry: no mNNNNN/bN refs in header".to_string(),
        );
    };
    if summary.is_empty() {
        return EntryOutcome::Invalid(
            "line entry: missing summary after the refs header line (every entry needs refs THEN its summary text on the same or the next line; a note about an already-folded range does not belong in the batch — drop it; to rewrite an existing block use a bN..bM block-id header entry)".to_string(),
        );
    }
    let explicit_topic = head.get(after_refs..).unwrap_or("").trim();
    let topic = if explicit_topic.is_empty() {
        derive_topic_from_summary(summary)
    } else {
        Some(explicit_topic.to_string())
    };
    EntryOutcome::Range(CompressRangeSpec {
        start_ref,
        end_ref,
        summary: summary.to_string(),
        topic,
        compress_call_id: call_id.map(|value| value.to_string()),
        summary_max_chars: None,
    })
}

fn string_field(obj: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string())
}

fn validate_entry(value: &Value, call_id: Option<&str>) -> EntryOutcome {
    if let Some(text) = value.as_str() {
        return parse_line_entry(text, call_id);
    }
    let Some(obj) = value.as_object() else {
        return EntryOutcome::Invalid("not an object".to_string());
    };
    let start = string_field(obj, "startRef")
        .or_else(|| string_field(obj, "startId"))
        .or_else(|| string_field(obj, "messageId"));
    let end = string_field(obj, "endRef")
        .or_else(|| string_field(obj, "endId"))
        .or_else(|| string_field(obj, "messageId"));
    let (Some(start), Some(end)) = (start, end) else {
        return EntryOutcome::Invalid(
            "missing range bounds (need startRef/startId and endRef/endId)".to_string(),
        );
    };
    let Some(summary) = string_field(obj, "summary") else {
        return EntryOutcome::Invalid("missing summary".to_string());
    };
    let topic = string_field(obj, "topic");
    let summary_max_chars = obj
        .get("summaryMaxChars")
        .and_then(|value| value.as_f64())
        .filter(|value| value.is_finite())
        .map(|value| value.max(0.0) as usize);
    EntryOutcome::Range(CompressRangeSpec {
        start_ref: start,
        end_ref: end,
        summary,
        topic,
        compress_call_id: call_id.map(|value| value.to_string()),
        summary_max_chars,
    })
}

fn coalesce_line_entries(entries: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut header_only_idx: Option<usize> = None;
    for entry in entries {
        if let Some(text) = entry.as_str() {
            let nl = text.find('\n');
            let head = match nl {
                Some(index) => text[..index].trim(),
                None => text.trim(),
            };
            let (pair_re, single_re, _, _, _) = regex_static();
            let has_ref = pair_re.is_match(head) || single_re.is_match(head);
            if !has_ref {
                if let Some(index) = header_only_idx {
                    if let Some(Value::String(existing)) = out.get(index) {
                        let merged = format!("{existing}\n{text}");
                        out[index] = Value::String(merged);
                        continue;
                    }
                }
            }
            out.push(entry);
            header_only_idx = if has_ref && nl.is_none() {
                Some(out.len() - 1)
            } else {
                None
            };
        } else {
            out.push(entry);
            header_only_idx = None;
        }
    }
    out
}

fn validate_entries(
    entries: Vec<Value>,
    call_id: Option<&str>,
) -> (Vec<CompressRangeSpec>, usize, Vec<String>) {
    let mut ranges = Vec::new();
    let mut invalid = 0usize;
    let mut reasons = Vec::new();
    for (index, entry) in coalesce_line_entries(entries).into_iter().enumerate() {
        match validate_entry(&entry, call_id) {
            EntryOutcome::Range(range) => ranges.push(range),
            EntryOutcome::Invalid(reason) => {
                invalid += 1;
                reasons.push(format!("entry {index}: {reason}"));
            }
        }
    }
    (ranges, invalid, reasons)
}

fn strip_json_wrapper_residue(input: &str) -> String {
    let (_, _, _, _, array_wrapper) = regex_static();
    let mut text = input.trim().to_string();
    if text.starts_with('[') {
        text = array_wrapper.replace(&text, "").to_string();
    }
    if let Some(stripped) = text.strip_prefix('"') {
        text = stripped.to_string();
    }
    if text.ends_with(']') {
        let mut end = text.len();
        while end > 0 && text.as_bytes()[end - 1] == b']' {
            end -= 1;
        }
        text = text[..end].trim_end().to_string();
    }
    if text.ends_with('"') {
        text.pop();
    }
    text.trim().to_string()
}

fn skip_whitespace(chars: &[char], mut index: usize) -> usize {
    while index < chars.len() && chars[index].is_whitespace() {
        index += 1;
    }
    index
}

fn refs_header_at(chars: &[char], index: usize) -> bool {
    let (pair_re, _, _, _, _) = regex_static();
    let slice: String = chars[index..].iter().collect();
    pair_re.is_match(&slice)
}

fn starts_line_entry(chars: &[char], index: usize) -> bool {
    if index >= chars.len() {
        return false;
    }
    let ch = chars[index];
    if ch != '"' && ch != '\'' {
        return refs_header_at(chars, index);
    }
    let after_quote = skip_whitespace(chars, index + 1);
    if after_quote >= chars.len() || chars[after_quote] != ',' {
        return refs_header_at(chars, after_quote);
    }
    let after_comma = skip_whitespace(chars, after_quote + 1);
    if after_comma >= chars.len() || (chars[after_comma] != '"' && chars[after_comma] != '\'') {
        return refs_header_at(chars, after_comma);
    }
    refs_header_at(chars, skip_whitespace(chars, after_comma + 1))
}

fn split_line_entries(content: &str) -> Vec<Value> {
    let chars: Vec<char> = content.chars().collect();
    let mut chunks: Vec<String> = Vec::new();
    let mut chunk_start = 0usize;
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] != '\n' {
            index += 1;
            continue;
        }
        let run_end = skip_whitespace(&chars, index + 1);
        if starts_line_entry(&chars, run_end) {
            let mut position = index;
            while position < run_end {
                if chars[position] == '\n' {
                    chunks.push(chars[chunk_start..position].iter().collect());
                    chunk_start = position + 1;
                }
                position += 1;
            }
        }
        index = run_end.max(index + 1);
    }
    chunks.push(chars[chunk_start..].iter().collect());
    let parts: Vec<Value> = chunks
        .into_iter()
        .map(|part| {
            let mut text = part.trim().to_string();
            loop {
                let Some(rest) = text.strip_prefix('"').or_else(|| text.strip_prefix('\'')) else {
                    break;
                };
                let mut after = rest.trim_start();
                if let Some(stripped) = after.strip_prefix(',') {
                    after = stripped.trim_start();
                }
                text = after.to_string();
            }
            let mut end = text.trim_end();
            if let Some(stripped) = end.strip_suffix('"').or_else(|| end.strip_suffix('\'')) {
                end = stripped.trim_end();
            }
            Value::String(end.to_string())
        })
        .filter(|value| value.as_str().map(|text| !text.is_empty()).unwrap_or(false))
        .collect();
    if parts.is_empty() {
        vec![Value::String(content.trim().to_string())]
    } else {
        parts
    }
}

fn salvage_content_entries(raw: &str) -> Vec<Value> {
    let Some(match_start) = raw.find("\"content\"") else {
        return Vec::new();
    };
    let rest = &raw[match_start + "\"content\"".len()..];
    let Some(open_rel) = rest.find('[') else {
        return Vec::new();
    };
    let array_start = match_start + "\"content\"".len() + open_rel;
    let chars: Vec<(usize, char)> = raw.char_indices().collect();
    let mut entries = Vec::new();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut entry_start: Option<usize> = None;
    let mut started_scan = false;
    for (byte_index, ch) in chars {
        if byte_index < array_start + 1 {
            continue;
        }
        if !started_scan {
            started_scan = true;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if ch == '"' {
            in_string = true;
            continue;
        }
        if ch == '{' || ch == '[' {
            if depth == 0 && ch == '{' && entry_start.is_none() {
                entry_start = Some(byte_index);
            }
            depth += 1;
            continue;
        }
        if ch == '}' || ch == ']' {
            if depth == 0 {
                break;
            }
            depth -= 1;
            if depth == 0 {
                if let Some(start) = entry_start.take() {
                    let slice = &raw[start..=byte_index];
                    if let Some(parsed) = try_parse_lenient(slice) {
                        entries.push(parsed);
                    }
                }
            }
        }
    }
    entries
}

fn parse_content_array(input: &str) -> Option<(Vec<Value>, bool)> {
    let cleaned = strip_fence(input);
    let try_core = |text: &str| -> Option<(Vec<Value>, bool)> {
        if text.trim().is_empty() {
            return None;
        }
        let mut value = try_parse_lenient(text);
        if let Some(Value::String(inner)) = &value {
            if let Some(parsed) = try_parse_lenient(&strip_fence(inner)) {
                value = Some(parsed);
            }
        }
        match value {
            Some(Value::Array(items)) => Some((items, false)),
            None => {
                let wrapped = format!("{{\"content\": {text}}}");
                let salvaged = salvage_content_entries(&wrapped);
                let non_empty = !salvaged.is_empty();
                Some((salvaged, non_empty))
            }
            _ => None,
        }
    };
    if let Some(result) = try_core(&cleaned) {
        if !result.0.is_empty() {
            return Some(result);
        }
        let direct = result;
        if let Some(normalized) = normalize_single_quotes(&cleaned) {
            if let Some(retry) = try_core(&normalized) {
                if !retry.0.is_empty() {
                    return Some(retry);
                }
            }
        }
        return Some(direct);
    }
    None
}

fn parse_stringified_entry(
    content: &str,
    call_id: Option<&str>,
) -> Option<CompressRangeSpec> {
    let value = try_parse_lenient(&strip_fence(content))?;
    if !value.is_object() {
        return None;
    }
    match validate_entry(&value, call_id) {
        EntryOutcome::Range(range) => Some(range),
        EntryOutcome::Invalid(_) => None,
    }
}

fn flat_single_range_from_content(
    obj: &serde_json::Map<String, Value>,
    content: &str,
    call_id: Option<&str>,
) -> Option<CompressRangeSpec> {
    let start = string_field(obj, "startRef")
        .or_else(|| string_field(obj, "startId"))
        .or_else(|| string_field(obj, "messageId"))?;
    let end = string_field(obj, "endRef")
        .or_else(|| string_field(obj, "endId"))
        .or_else(|| string_field(obj, "messageId"))?;
    let mut summary = string_field(obj, "summary");
    let mut topic = string_field(obj, "topic");
    if summary.is_none() {
        if let Some(inner) = try_parse_lenient(&strip_fence(content)) {
            if let Some(inner_obj) = inner.as_object() {
                summary = string_field(inner_obj, "summary");
                if topic.is_none() {
                    topic = string_field(inner_obj, "topic");
                }
            }
        }
        if summary.is_none() {
            let text = content.trim();
            if !text.is_empty() {
                summary = Some(text.to_string());
            }
        }
    }
    let summary = summary?;
    let entry = json!({
        "startRef": start,
        "endRef": end,
        "summary": summary,
        "topic": topic,
    });
    match validate_entry(&entry, call_id) {
        EntryOutcome::Range(range) => Some(range),
        EntryOutcome::Invalid(_) => None,
    }
}

fn finish(
    ranges: Vec<CompressRangeSpec>,
    mut diagnostics: CompressParseDiagnostics,
) -> ParsedCompressInput {
    diagnostics.ok = !ranges.is_empty();
    ParsedCompressInput { ranges, diagnostics }
}

fn parse_object_value(
    value: &serde_json::Map<String, Value>,
    call_id: Option<&str>,
    mut diagnostics: CompressParseDiagnostics,
) -> ParsedCompressInput {
    diagnostics.keys = value.keys().cloned().collect();
    let Some(content) = value.get("content") else {
        if let EntryOutcome::Range(range) = validate_entry(&Value::Object(value.clone()), call_id)
        {
            diagnostics.kind = "ok".to_string();
            return finish(vec![range], diagnostics);
        }
        diagnostics.kind = "missing-content".to_string();
        return finish(Vec::new(), diagnostics);
    };
    let mut entries: Vec<Value>;
    let mut salvaged = false;
    if let Some(array) = content.as_array() {
        entries = array.clone();
    } else if let Some(content_str) = content.as_str() {
        if let Some((parsed, was_salvaged)) = parse_content_array(content_str) {
            if !parsed.is_empty() {
                entries = parsed;
                salvaged = was_salvaged;
            } else {
                entries = Vec::new();
                salvaged = was_salvaged;
            }
        } else {
            entries = Vec::new();
        }
        if entries.is_empty() {
            let bare = strip_json_wrapper_residue(content_str);
            let line_entries = split_line_entries(&bare);
            let (ranges, invalid, reasons) =
                validate_entries(line_entries.clone(), call_id);
            if !ranges.is_empty() {
                diagnostics.invalid_items = invalid;
                diagnostics.invalid_reasons = reasons;
                diagnostics.kind = "ok".to_string();
                return finish(ranges, diagnostics);
            }
            if line_entries.is_empty()
                || line_entries.iter().all(is_headerless_line_entry)
            {
                if let Some(flat) =
                    flat_single_range_from_content(value, content_str, call_id)
                {
                    diagnostics.flat_summary_salvage = true;
                    diagnostics.kind = "ok".to_string();
                    return finish(vec![flat], diagnostics);
                }
                if let Some(single) = parse_stringified_entry(content_str, call_id) {
                    diagnostics.content_salvage = true;
                    diagnostics.kind = "ok".to_string();
                    return finish(vec![single], diagnostics);
                }
            }
            diagnostics.invalid_items = invalid;
            diagnostics.invalid_reasons = reasons;
            diagnostics.kind = if line_entries.iter().any(|entry| !is_headerless_line_entry(entry))
            {
                "no-valid-ranges".to_string()
            } else {
                "content-not-array".to_string()
            };
            return finish(Vec::new(), diagnostics);
        }
    } else if let Some(obj) = content.as_object() {
        if let Some(Value::Array(nested)) = obj.get("ranges") {
            entries = nested.clone();
        } else {
            entries = vec![Value::Object(obj.clone())];
        }
        diagnostics.content_salvage = true;
    } else {
        diagnostics.kind = "content-not-array".to_string();
        return finish(Vec::new(), diagnostics);
    }
    let (mut ranges, invalid, reasons) = validate_entries(entries, call_id);
    let top_topic = string_field(value, "topic");
    let top_max_chars = value
        .get("summaryMaxChars")
        .and_then(|value| value.as_f64())
        .filter(|value| value.is_finite())
        .map(|value| value.max(0.0) as usize);
    for range in &mut ranges {
        if range.topic.is_none() {
            if let Some(topic) = &top_topic {
                range.topic = Some(topic.clone());
            }
        }
        if range.summary_max_chars.is_none() {
            range.summary_max_chars = top_max_chars;
        }
    }
    diagnostics.invalid_items = invalid;
    diagnostics.invalid_reasons = reasons;
    diagnostics.kind = if salvaged {
        "truncated".to_string()
    } else if !ranges.is_empty() {
        "ok".to_string()
    } else {
        "no-valid-ranges".to_string()
    };
    finish(ranges, diagnostics)
}

fn finish_salvage(
    entries: Vec<Value>,
    call_id: Option<&str>,
    mut diagnostics: CompressParseDiagnostics,
    truncated_shape: bool,
) -> ParsedCompressInput {
    let (ranges, invalid, reasons) = validate_entries(entries.clone(), call_id);
    diagnostics.invalid_items = invalid;
    diagnostics.invalid_reasons = reasons;
    diagnostics.kind = if !entries.is_empty() || truncated_shape {
        "truncated".to_string()
    } else {
        "malformed-json".to_string()
    };
    finish(ranges, diagnostics)
}

fn looks_truncated(input: &str) -> bool {
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for ch in input.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' | '[' => depth += 1,
            '}' | ']' => depth -= 1,
            _ => {}
        }
    }
    depth > 0 || in_string
}

pub fn parse_compress_args(input: &str, call_id: Option<&str>) -> ParsedCompressInput {
    let mut diagnostics = CompressParseDiagnostics::default();
    let raw = input.trim();
    if raw.is_empty() {
        diagnostics.kind = "empty-input".to_string();
        return finish(Vec::new(), diagnostics);
    }
    let cleaned = strip_fence(raw);
    let raw_chars: Vec<char> = raw.chars().collect();
    diagnostics.raw_prefix = Some(clamp_prefix_chars(raw, 800));
    diagnostics.length = Some(raw_chars.len());
    let parse_clean = |text: &str,
                       call_id: Option<&str>,
                       diag: CompressParseDiagnostics|
     -> ParsedCompressInput {
        let mut diag = diag;
        let mut value = try_parse_lenient(text);
        if let Some(Value::String(inner)) = &value {
            if let Some(parsed) = try_parse_lenient(&strip_fence(inner)) {
                value = Some(parsed);
            }
        }
        match value {
            Some(Value::Object(obj)) => parse_object_value(&obj, call_id, diag),
            Some(_) => {
                diag.kind = "not-object".to_string();
                finish(Vec::new(), diag)
            }
            None => {
                let entries = salvage_content_entries(text);
                finish_salvage(
                    entries,
                    call_id,
                    diag,
                    looks_truncated(text),
                )
            }
        }
    };
    let first_diag = CompressParseDiagnostics {
        raw_prefix: diagnostics.raw_prefix.clone(),
        length: diagnostics.length,
        ..CompressParseDiagnostics::default()
    };
    let first = parse_clean(&cleaned, call_id, first_diag);
    if first.ranges.is_empty() || first.diagnostics.invalid_items > 0 {
        if let Some(normalized) = normalize_single_quotes(&cleaned) {
            let retry_diag = CompressParseDiagnostics {
                raw_prefix: diagnostics.raw_prefix.clone(),
                length: diagnostics.length,
                ..CompressParseDiagnostics::default()
            };
            let retry = parse_clean(&normalized, call_id, retry_diag);
            if retry.ranges.len() > first.ranges.len() {
                let mut diagnostics = retry.diagnostics;
                diagnostics.quote_salvage = true;
                return finish(retry.ranges, diagnostics);
            }
        }
    }
    first
}

pub fn parse_compress_args_json(raw: &str) -> Vec<CompressRangeSpec> {
    parse_compress_args(raw, None).ranges
}

#[derive(Clone, Debug)]
pub struct DecompressArgs {
    pub block_id: String,
    pub to_file: Option<String>,
    pub full: bool,
}

pub fn parse_decompress_args(raw: &str) -> Result<DecompressArgs, String> {
    let value = try_parse_lenient(raw).ok_or_else(|| {
        "decompress arguments are not valid JSON — expected {\"blockId\":\"b5\"}".to_string()
    })?;
    let obj = value
        .as_object()
        .ok_or_else(|| "decompress arguments must be a JSON object".to_string())?;
    let block_raw = obj
        .get("blockId")
        .and_then(|value| value.as_str())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "decompress requires blockId (e.g. \"b5\")".to_string())?;
    let block_id = parse_block_id_arg(&block_raw)
        .ok_or_else(|| format!("\"{block_raw}\" is not a valid block id (expected e.g. b5)"))?;
    let to_file = obj
        .get("toFile")
        .and_then(|value| value.as_str())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let full = obj
        .get("full")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    Ok(DecompressArgs {
        block_id,
        to_file,
        full,
    })
}

#[derive(Clone, Debug)]
pub struct SearchArgs {
    pub query: String,
    pub limit: usize,
}

pub fn parse_search_args(raw: &str) -> Result<SearchArgs, String> {
    let value = try_parse_lenient(raw).ok_or_else(|| {
        "search_context arguments are not valid JSON — expected {\"query\":\"...\"}".to_string()
    })?;
    let obj = value
        .as_object()
        .ok_or_else(|| "search_context arguments must be a JSON object".to_string())?;
    let query = obj
        .get("query")
        .and_then(|value| value.as_str())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "search_context requires a non-empty query".to_string())?;
    let limit = obj
        .get("limit")
        .and_then(|value| value.as_f64())
        .filter(|value| value.is_finite() && *value >= 1.0)
        .map(|value| value as usize)
        .unwrap_or(5)
        .min(50);
    Ok(SearchArgs { query, limit })
}

#[derive(Clone, Debug)]
pub struct ToolExecution {
    pub output: Value,
    pub state: CompressionState,
    pub ok: bool,
}

fn tool_error(message: String, state: CompressionState) -> ToolExecution {
    ToolExecution {
        output: json!({ "ok": false, "error": message }),
        state,
        ok: false,
    }
}

pub fn execute_compress_tool(
    raw_args: &str,
    call_id: Option<&str>,
    entries: &[Entry],
    state: &CompressionState,
    config: &CompressConfig,
) -> ToolExecution {
    let parsed = parse_compress_args(raw_args, call_id);
    if parsed.ranges.is_empty() {
        return tool_error(
            format!(
                "no valid compress ranges parsed (kind={}, invalidItems={}, reasons: {})",
                parsed.diagnostics.kind,
                parsed.diagnostics.invalid_items,
                if parsed.diagnostics.invalid_reasons.is_empty() {
                    "none".to_string()
                } else {
                    parsed.diagnostics.invalid_reasons.join(" | ")
                }
            ),
            state.clone(),
        );
    }
    let applied = apply_compression(&parsed.ranges, entries, state, config);
    let ok = applied.result.errors.is_empty();
    let status = if !ok {
        "error"
    } else if applied.result.blocks_created == 0 {
        "noop"
    } else {
        "ok"
    };
    let output = json!({
        "ok": ok,
        "status": status,
        "blocksCreated": applied.result.blocks_created,
        "tokensCompressed": applied.result.tokens_compressed,
        "errors": applied.result.errors,
        "warnings": applied.result.warnings,
        "notes": applied.result.notes,
        "noop": applied.result.noop,
        "diagnostics": {
            "kind": parsed.diagnostics.kind,
            "invalidItems": parsed.diagnostics.invalid_items,
            "invalidReasons": parsed.diagnostics.invalid_reasons,
            "quoteSalvage": parsed.diagnostics.quote_salvage,
            "flatSummarySalvage": parsed.diagnostics.flat_summary_salvage,
            "contentSalvage": parsed.diagnostics.content_salvage
        }
    });
    ToolExecution {
        output,
        state: applied.state,
        ok,
    }
}

pub fn execute_decompress_tool(
    raw_args: &str,
    entries: &[Entry],
    state: &CompressionState,
) -> ToolExecution {
    let args = match parse_decompress_args(raw_args) {
        Ok(args) => args,
        Err(message) => return tool_error(message, state.clone()),
    };
    let Some(block) = state.block_by_id(&args.block_id) else {
        return tool_error(
            format!(
                "{} does not exist in this session — run acp_status for the current block list",
                args.block_id
            ),
            state.clone(),
        );
    };
    let collected = collect_block_content(state, block, entries, args.full);
    if collected.count == 0 || collected.text.trim().is_empty() {
        return tool_error(
            format!(
                "{} has no stored content available to restore",
                args.block_id
            ),
            state.clone(),
        );
    }
    let mut next_state = state.clone();
    mark_block_restored_inline(&mut next_state, &args.block_id);
    if let Some(path) = &args.to_file {
        if let Err(error) = std::fs::write(path, &collected.text) {
            return tool_error(
                format!("failed to write {} to file {path}: {error}", args.block_id),
                state.clone(),
            );
        }
        return ToolExecution {
            output: json!({
                "ok": true,
                "blockId": args.block_id,
                "tier": block.tier,
                "count": collected.count,
                "writtenTo": path
            }),
            state: next_state,
            ok: true,
        };
    }
    ToolExecution {
        output: json!({
            "ok": true,
            "blockId": args.block_id,
            "tier": block.tier,
            "count": collected.count,
            "full": args.full,
            "content": collected.text
        }),
        state: next_state,
        ok: true,
    }
}

fn blocks_to_fold_view(state: &CompressionState) -> (Vec<FoldGroup>, crate::context::fold::FoldView) {
    let groups: Vec<FoldGroup> = state
        .active_blocks()
        .into_iter()
        .map(|block| {
            let mut sources: Vec<FoldSource> = block
                .direct_message_ids
                .iter()
                .map(|id| FoldSource::Entry(crate::context::entry::EntryId::new(id.clone())))
                .collect();
            for child in &block.direct_block_ids {
                sources.push(FoldSource::Group(FoldId::new(child.clone())));
            }
            FoldGroup {
                id: FoldId::new(block.block_id.clone()),
                sources,
                effective_entries: block
                    .effective_message_ids
                    .iter()
                    .map(|id| crate::context::entry::EntryId::new(id.clone()))
                    .collect(),
                summary: crate::context::compress::summary_entry_for_block(block),
                producer: SummaryProducer::Model,
                anchor_seq: 0,
            }
        })
        .collect();
    let restored = HashSet::new();
    let view = fold_view(&groups, &restored);
    (groups, view)
}

pub fn execute_search_context_tool(
    raw_args: &str,
    entries: &[Entry],
    state: &CompressionState,
) -> ToolExecution {
    let args = match parse_search_args(raw_args) {
        Ok(args) => args,
        Err(message) => return tool_error(message, state.clone()),
    };
    let (_, view) = blocks_to_fold_view(state);
    let expired = HashSet::new();
    let truncations = HashMap::new();
    let session_hits = search_folded(entries, &view, &expired, &truncations, &args.query);
    let summary_hits = search_blocks(&args.query, state);
    let folded_by_id: HashMap<String, &crate::context::compress::CompressionBlock> = state
        .blocks
        .iter()
        .map(|block| (block.block_id.clone(), block))
        .collect();
    let mut results = Vec::new();
    let mut seen_blocks: HashSet<String> = HashSet::new();
    for hit in session_hits {
        let block_id = hit.fold_id.as_ref().map(|id| id.as_str().to_string());
        let block = block_id
            .as_ref()
            .and_then(|id| folded_by_id.get(id).copied());
        let Some(block) = block else {
            continue;
        };
        if !seen_blocks.insert(block.block_id.clone()) {
            continue;
        }
        results.push(json!({
            "blockId": block.block_id,
            "tier": block.tier,
            "topic": block.topic,
            "summary": block.summary,
            "match": hit.snippet,
            "score": hit.score
        }));
    }
    for block in summary_hits {
        if !seen_blocks.insert(block.block_id.clone()) {
            continue;
        }
        results.push(json!({
            "blockId": block.block_id,
            "tier": block.tier,
            "topic": block.topic,
            "summary": block.summary,
            "match": block.summary,
            "score": 1
        }));
    }
    results.truncate(args.limit);
    let ok = !results.is_empty();
    ToolExecution {
        output: json!({
            "ok": ok,
            "query": args.query,
            "limit": args.limit,
            "results": results,
            "note": if ok { Value::Null } else { Value::String("no stored block matched the query".to_string()) }
        }),
        state: state.clone(),
        ok: true,
    }
}

pub fn execute_acp_status_tool(
    raw_args: &str,
    entries: &[Entry],
    state: &CompressionState,
    config: &CompressConfig,
    token_count: usize,
) -> ToolExecution {
    let parsed_value = if raw_args.trim().is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        match try_parse_lenient(raw_args) {
            Some(value) if value.is_object() => value,
            _ => {
                return tool_error(
                    "acp_status arguments must be a JSON object (or omitted)".to_string(),
                    state.clone(),
                );
            }
        }
    };
    let report = status_report(state, token_count, config);
    let scope = parsed_value.get("scope").and_then(|v| v.as_str());
    let view = parsed_value
        .get("view")
        .and_then(|v| v.as_str())
        .unwrap_or("ranges");
    let tool_filter = parsed_value.get("tool").and_then(|v| v.as_str());
    let sort = parsed_value.get("sort").and_then(|v| v.as_str());
    let limit = parsed_value
        .get("limit")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v >= 1.0)
        .map(|v| v as usize)
        .unwrap_or(20);
    let mut blocks: Vec<Value> = report
        .blocks
        .iter()
        .filter(|block| match scope {
            Some("compressed") => true,
            Some("uncompressed") => false,
            _ => true,
        })
        .map(|block| {
            json!({
                "blockId": block.block_id,
                "tier": block.tier,
                "active": block.active,
                "retired": block.retired,
                "topic": block.topic,
                "summaryChars": block.summary_chars,
                "compressedTokens": block.compressed_tokens,
                "effectiveMessages": block.effective_messages
            })
        })
        .collect();
    if view == "messages" {
        let mut messages: Vec<Value> = entries
            .iter()
            .filter(|entry| {
                if let Some(tool) = tool_filter {
                    let names = crate::context::protected::entry_tool_names(entry);
                    if !names.is_empty() && !names.iter().any(|name| name == tool) {
                        return false;
                    }
                }
                true
            })
            .map(|entry| {
                json!({
                    "id": entry.id,
                    "kind": entry.kind,
                    "role": entry.role,
                    "tokens": entry.tokens_est,
                    "preview": entry.content.plain_text().chars().take(120).collect::<String>()
                })
            })
            .collect();
        if sort == Some("size") {
            messages.sort_by(|a, b| {
                let left = a.get("tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                let right = b.get("tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                right.cmp(&left)
            });
        }
        messages.truncate(limit);
        let output = json!({
            "ok": true,
            "tokenCount": report.token_count,
            "modelContextLimit": report.model_context_limit,
            "contextUsage": report.context_usage,
            "activeBlocks": report.active_blocks,
            "totalBlocks": report.total_blocks,
            "tokensCompressed": report.tokens_compressed,
            "blocks": blocks,
            "messages": messages
        });
        return ToolExecution {
            output,
            state: state.clone(),
            ok: true,
        };
    }
    blocks.truncate(limit);
    let compressible = crate::context::nudge::recommend_compressible_ranges(entries, state, config);
    let ranges: Vec<Value> = compressible
        .iter()
        .map(|range| {
            json!({
                "startRef": range.start_ref,
                "endRef": range.end_ref,
                "messageCount": range.count,
                "tokens": range.tokens
            })
        })
        .collect();
    ToolExecution {
        output: json!({
            "ok": true,
            "tokenCount": report.token_count,
            "modelContextLimit": report.model_context_limit,
            "contextUsage": report.context_usage,
            "activeBlocks": report.active_blocks,
            "totalBlocks": report.total_blocks,
            "tokensCompressed": report.tokens_compressed,
            "blocks": blocks,
            "compressibleRanges": ranges
        }),
        state: state.clone(),
        ok: true,
    }
}

pub fn parse_block_ids_args(raw: &str) -> Result<Vec<String>, String> {
    let value = try_parse_lenient(raw).ok_or_else(|| {
        "block-op arguments are not valid JSON — expected {\"blockId\":\"b5\"} or {\"ids\":[...]}".to_string()
    })?;
    let obj = value
        .as_object()
        .ok_or_else(|| "block-op arguments must be a JSON object".to_string())?;
    let mut ids: Vec<String> = Vec::new();
    if let Some(block_id) = obj.get("blockId").and_then(Value::as_str) {
        let trimmed = block_id.trim();
        if !trimmed.is_empty() {
            ids.push(trimmed.to_string());
        }
    }
    if let Some(items) = obj.get("ids").and_then(Value::as_array) {
        for item in items {
            let Some(text) = item.as_str() else {
                return Err("ids must contain strings".to_string());
            };
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                ids.push(trimmed.to_string());
            }
        }
    }
    if ids.is_empty() {
        return Err("provide blockId or a non-empty ids array".to_string());
    }
    for id in &ids {
        if parse_block_id_arg(id).is_none() {
            return Err(format!("\"{id}\" is not a valid block id (expected e.g. b5)"));
        }
    }
    let mut deduped = Vec::new();
    for id in ids {
        if !deduped.contains(&id) {
            deduped.push(id);
        }
    }
    if deduped.len() > 20 {
        return Err("too many block ids in one call (max 20)".to_string());
    }
    Ok(deduped)
}

pub fn execute_retire_tool(
    raw_args: &str,
    entries: &[Entry],
    state: &CompressionState,
    config: &CompressConfig,
) -> ToolExecution {
    let ids = match parse_block_ids_args(raw_args) {
        Ok(ids) => ids,
        Err(message) => return tool_error(message, state.clone()),
    };
    if !config.block_ops_enabled {
        return tool_error(
            "block ops are disabled in this profile (blockOps.enabled=false)".to_string(),
            state.clone(),
        );
    }
    let mut next = state.clone();
    assign_refs(entries, &mut next);
    let outcome = retire_blocks(&mut next, &ids);
    let ok = outcome.applied.len() > 0 || (outcome.noop.len() > 0 && outcome.failed.is_empty());
    ToolExecution {
        output: json!({
            "ok": ok,
            "status": if ok { if outcome.applied.is_empty() { "noop" } else { "ok" } } else { "error" },
            "retired": outcome.applied,
            "noop": outcome.noop,
            "failed": outcome.failed.iter().map(|(id, reason)| json!({"blockId": id, "reason": reason})).collect::<Vec<_>>()
        }),
        state: if ok { next } else { state.clone() },
        ok,
    }
}

pub fn execute_restore_tool(
    raw_args: &str,
    entries: &[Entry],
    state: &CompressionState,
    config: &CompressConfig,
) -> ToolExecution {
    let ids = match parse_block_ids_args(raw_args) {
        Ok(ids) => ids,
        Err(message) => return tool_error(message, state.clone()),
    };
    if !config.block_ops_enabled {
        return tool_error(
            "block ops are disabled in this profile (blockOps.enabled=false)".to_string(),
            state.clone(),
        );
    }
    let mut next = state.clone();
    assign_refs(entries, &mut next);
    let outcome = restore_blocks(&mut next, &ids);
    let ok = outcome.applied.len() > 0 || (outcome.noop.len() > 0 && outcome.failed.is_empty());
    ToolExecution {
        output: json!({
            "ok": ok,
            "status": if ok { if outcome.applied.is_empty() { "noop" } else { "ok" } } else { "error" },
            "restored": outcome.applied,
            "noop": outcome.noop,
            "failed": outcome.failed.iter().map(|(id, reason)| json!({"blockId": id, "reason": reason})).collect::<Vec<_>>()
        }),
        state: if ok { next } else { state.clone() },
        ok,
    }
}

pub fn parse_rewrite_items(raw: &str) -> Result<Vec<(String, String)>, String> {
    let value = try_parse_lenient(raw).ok_or_else(|| {
        "acp_rewrite arguments are not valid JSON — expected {\"blockId\":\"b5\",\"summary\":\"...\"}".to_string()
    })?;
    let obj = value
        .as_object()
        .ok_or_else(|| "acp_rewrite arguments must be a JSON object".to_string())?;
    let mut items: Vec<(String, String)> = Vec::new();
    if let Some(block_id) = obj.get("blockId").and_then(Value::as_str) {
        let summary = obj
            .get("summary")
            .and_then(Value::as_str)
            .ok_or_else(|| "single-block rewrite requires summary".to_string())?;
        if summary.trim().is_empty() {
            return Err("summary must be non-empty text".to_string());
        }
        items.push((block_id.trim().to_string(), summary.to_string()));
    }
    if let Some(array) = obj.get("items").and_then(Value::as_array) {
        for item in array {
            let Some(map) = item.as_object() else {
                return Err("items entries must be objects with blockId and summary".to_string());
            };
            let block_id = map
                .get("blockId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .ok_or_else(|| "rewrite item missing blockId".to_string())?;
            let summary = map
                .get("summary")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
                .ok_or_else(|| "rewrite item missing non-empty summary".to_string())?;
            items.push((block_id.to_string(), summary.to_string()));
        }
    }
    if items.is_empty() {
        return Err("provide blockId+summary or a non-empty items array".to_string());
    }
    if items.len() > 20 {
        return Err("too many rewrite items in one call (max 20)".to_string());
    }
    for (block_id, _) in &items {
        if parse_block_id_arg(block_id).is_none() {
            return Err(format!("\"{block_id}\" is not a valid block id (expected e.g. b5)"));
        }
    }
    Ok(items)
}

pub fn execute_rewrite_tool(
    raw_args: &str,
    entries: &[Entry],
    state: &CompressionState,
    config: &CompressConfig,
) -> ToolExecution {
    if !config.block_ops_enabled {
        return tool_error(
            "block ops are disabled in this profile (blockOps.enabled=false)".to_string(),
            state.clone(),
        );
    }
    let items = match parse_rewrite_items(raw_args) {
        Ok(items) => items,
        Err(message) => return tool_error(message, state.clone()),
    };
    let mut next = state.clone();
    assign_refs(entries, &mut next);
    let mut applied = Vec::new();
    let mut failed = Vec::new();
    for (block_id, summary) in items {
        match rewrite_block_summary(&mut next, &block_id, &summary) {
            RewriteOutcome::Ok {
                block_id,
                prev_chars,
                new_chars,
            } => applied.push(json!({
                "blockId": block_id,
                "prevChars": prev_chars,
                "newChars": new_chars
            })),
            RewriteOutcome::Failed { id, reason } => {
                failed.push(json!({"blockId": id, "reason": reason}))
            }
        }
    }
    let ok = !applied.is_empty();
    ToolExecution {
        output: json!({
            "ok": ok,
            "status": if ok { "ok" } else { "error" },
            "rewritten": applied,
            "failed": failed
        }),
        state: if ok { next } else { state.clone() },
        ok,
    }
}

pub fn execute_acp_cache_tool(
    raw_args: &str,
    state: &CompressionState,
    config: &CompressConfig,
) -> ToolExecution {
    let detail = if raw_args.trim().is_empty() {
        "summary".to_string()
    } else {
        match try_parse_lenient(raw_args) {
            Some(value) => value
                .get("detail")
                .and_then(Value::as_str)
                .unwrap_or("summary")
                .to_string(),
            None => {
                return tool_error(
                    "acp_cache arguments must be a JSON object (or omitted)".to_string(),
                    state.clone(),
                );
            }
        }
    };
    let detail = if detail == "full" { "full" } else { "summary" };
    let mut total_input = 0usize;
    let mut total_cached = 0usize;
    let mut total_output = 0usize;
    let mut total_all = 0usize;
    for sample in &state.cache_samples {
        total_input += sample.prompt_tokens;
        total_cached += sample.cached_tokens.min(sample.prompt_tokens);
        total_output += sample.completion_tokens;
        total_all += sample.total_tokens;
    }
    let hit_rate = if total_input > 0 {
        total_cached as f64 / total_input as f64
    } else {
        0.0
    };
    let blocks: Vec<CompressionBlockView> = state
        .blocks
        .iter()
        .map(|block| CompressionBlockView {
            block_id: block.block_id.clone(),
            tier: block.tier,
            active: block.active,
            retired: block.retired,
            summary_tokens: crate::context::budget::estimate_text_tokens(&block.summary),
            compressed_tokens: block.compressed_tokens,
            survived_count: block.survived_count,
        })
        .collect();
    let fold_count = blocks.len();
    let fold_lines: Vec<Value> = blocks
        .iter()
        .map(|block| {
            json!({
                "blockId": block.block_id,
                "tier": block.tier,
                "active": block.active,
                "retired": block.retired,
                "summaryTokens": block.summary_tokens,
                "compressedTokens": block.compressed_tokens,
                "survivedTurns": block.survived_count,
                "breakevenTurns": if block.compressed_tokens > block.summary_tokens.max(1) {
                    Some((block.compressed_tokens + block.summary_tokens - 1) / block.summary_tokens.max(1))
                } else { None }
            })
        })
        .collect();
    let samples_view: Vec<Value> = if detail == "full" {
        state
            .cache_samples
            .iter()
            .map(|sample| {
                json!({
                    "input": sample.prompt_tokens,
                    "cached": sample.cached_tokens,
                    "output": sample.completion_tokens,
                    "miss": sample.prompt_tokens.saturating_sub(sample.cached_tokens),
                    "unattributedMiss": sample.prompt_tokens.saturating_sub(sample.cached_tokens)
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    let verdict = if state.cache_samples.is_empty() {
        "no_usage_samples".to_string()
    } else if hit_rate >= 0.5 {
        "cache_effective".to_string()
    } else {
        "cache_low_hit".to_string()
    };
    let ok = true;
    ToolExecution {
        output: json!({
            "ok": ok,
            "detail": detail,
            "ledger": {
                "requests": state.cache_samples.len(),
                "totalInput": total_input,
                "totalCached": total_cached,
                "totalOutput": total_output,
                "totalTokens": total_all,
                "hitRate": hit_rate,
                "missTokens": total_input.saturating_sub(total_cached)
            },
            "folds": {
                "count": fold_count,
                "items": fold_lines,
                "contextLimit": config.model_context_limit
            },
            "verdict": verdict,
            "samples": samples_view
        }),
        state: state.clone(),
        ok,
    }
}

struct CompressionBlockView {
    block_id: String,
    tier: u8,
    active: bool,
    retired: bool,
    summary_tokens: usize,
    compressed_tokens: usize,
    survived_count: u32,
}

pub fn execute_absorb_tool(
    raw_args: &str,
    call_id: Option<&str>,
    entries: &[Entry],
    state: &CompressionState,
    config: &CompressConfig,
) -> ToolExecution {
    if !config.absorb_enabled {
        return tool_error(
            "absorb is disabled in this profile (absorb.enabled=false)".to_string(),
            state.clone(),
        );
    }
    let value = match try_parse_lenient(raw_args) {
        Some(value) if value.is_object() => value,
        _ => {
            return tool_error(
                "absorb arguments must be JSON object with ref and summary".to_string(),
                state.clone(),
            );
        }
    };
    let Some(raw_ref) = value.get("ref").and_then(Value::as_str) else {
        return tool_error("absorb requires ref (mNNNNN)".to_string(), state.clone());
    };
    let Some(summary) = value.get("summary").and_then(Value::as_str) else {
        return tool_error("absorb requires summary".to_string(), state.clone());
    };
    let summary = summary.trim();
    if summary.is_empty() {
        return tool_error("absorb summary must be non-empty".to_string(), state.clone());
    }
    let Some(parsed) = parse_boundary(raw_ref) else {
        return tool_error(
            format!("\"{raw_ref}\" is not a valid ref (expected mNNNNN)"),
            state.clone(),
        );
    };
    let normalized_ref = match parsed.kind {
        crate::context::compress::BoundaryKind::Message => {
            crate::context::compress::index_to_ref(parsed.numeric_id)
        }
        crate::context::compress::BoundaryKind::Block => {
            return tool_error(
                format!("{raw_ref} is a block ref — absorb targets a tool-result message ref (mNNNNN)"),
                state.clone(),
            );
        }
    };
    let Some(raw_id) = state.message_refs.by_ref.get(&normalized_ref) else {
        return tool_error(
            format!("{normalized_ref} not found in this session — run acp_status for live refs"),
            state.clone(),
        );
    };
    let Some(entry) = entries.iter().find(|entry| entry.id.as_str() == raw_id) else {
        return tool_error(
            format!("{normalized_ref} no longer exists in context"),
            state.clone(),
        );
    };
    let has_tool_result = match &entry.content {
        Content::Parts(parts) => parts
            .iter()
            .any(|part| matches!(part, Part::ToolResult { .. })),
        _ => false,
    };
    if !has_tool_result {
        return tool_error(
            format!("{normalized_ref} is not a tool-result message — absorb only targets tool results"),
            state.clone(),
        );
    }
    if state
        .absorb_records
        .iter()
        .any(|record| record.result_message_id.as_deref() == Some(raw_id.as_str()))
    {
        return tool_error(
            format!("{normalized_ref} was already absorbed — use its summary ref instead"),
            state.clone(),
        );
    }
    let mut paired_call_id = None;
    let mut paired_entry_id = None;
    if let Content::Parts(parts) = &entry.content {
        for part in parts {
            if let Part::ToolResult { call_id: cid, .. } = part {
                for earlier in entries {
                    if let Content::Parts(earlier_parts) = &earlier.content {
                        for earlier_part in earlier_parts {
                            if let Part::ToolCall { id, .. } = earlier_part {
                                if id == cid {
                                    paired_call_id = Some(cid.clone());
                                    paired_entry_id = Some(earlier.id.as_str().to_string());
                                    break;
                                }
                            }
                        }
                    }
                    if paired_call_id.is_some() {
                        break;
                    }
                }
                if paired_call_id.is_some() {
                    break;
                }
            }
        }
    }
    let absorbed_blocks: Vec<String> = state
        .active_blocks()
        .into_iter()
        .filter(|block| {
            block
                .effective_message_ids
                .iter()
                .any(|id| id == raw_id.as_str() || paired_entry_id.as_deref() == Some(id.as_str()))
        })
        .map(|block| block.block_id.clone())
        .collect();
    let mut next = state.clone();
    next.absorb_records.push(AbsorbRecord {
        absorb_call_id: call_id.unwrap_or("absorb").to_string(),
        tool_call_id: paired_call_id.unwrap_or_else(|| raw_id.as_str().to_string()),
        message_id: paired_entry_id,
        result_message_id: Some(raw_id.as_str().to_string()),
        summary: summary.to_string(),
        prompt_keys: vec![normalized_ref.clone()],
        absorbed_blocks: absorbed_blocks.clone(),
        mode: config.absorb_prompt_mode.clone(),
        created_count: 1,
    });
    next.nudge.absorbed_debt += crate::context::budget::estimate_text_tokens(summary);
    next.nudge.absorb_count += 1;
    ToolExecution {
        output: json!({
            "ok": true,
            "status": "ok",
            "ref": normalized_ref,
            "absorbed": true,
            "summary": summary,
            "absorbedBlocks": absorbed_blocks
        }),
        state: next,
        ok: true,
    }
}

pub fn execute_context_tool_with_call(
    tool_name: &str,
    arguments_json: &str,
    call_id: Option<&str>,
    entries: &[Entry],
    state: &CompressionState,
    config: &CompressConfig,
    token_count: usize,
) -> Option<ToolExecution> {
    match tool_name {
        COMPRESS_TOOL_NAME => Some(execute_compress_tool(
            arguments_json,
            call_id,
            entries,
            state,
            config,
        )),
        DECOMPRESS_TOOL_NAME => Some(execute_decompress_tool(arguments_json, entries, state)),
        SEARCH_CONTEXT_TOOL_NAME => {
            Some(execute_search_context_tool(arguments_json, entries, state))
        }
        ACP_STATUS_TOOL_NAME => Some(execute_acp_status_tool(
            arguments_json,
            entries,
            state,
            config,
            token_count,
        )),
        ACP_CACHE_TOOL_NAME => Some(execute_acp_cache_tool(arguments_json, state, config)),
        ACP_RETIRE_TOOL_NAME => Some(execute_retire_tool(arguments_json, entries, state, config)),
        ACP_RESTORE_TOOL_NAME => Some(execute_restore_tool(arguments_json, entries, state, config)),
        ACP_REWRITE_TOOL_NAME => Some(execute_rewrite_tool(arguments_json, entries, state, config)),
        name if name == config.absorb_tool_name || name == ABSORB_TOOL_NAME => {
            Some(execute_absorb_tool(arguments_json, call_id, entries, state, config))
        }
        _ => None,
    }
}

pub fn execute_context_tool(
    tool_name: &str,
    arguments_json: &str,
    entries: &[Entry],
    state: &CompressionState,
    config: &CompressConfig,
    token_count: usize,
) -> Option<ToolExecution> {
    execute_context_tool_with_call(
        tool_name,
        arguments_json,
        None,
        entries,
        state,
        config,
        token_count,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::compress::assign_refs;
    use crate::context::entry::{Content, EntryId, EntryKind, Origin, RenderRole};

    fn make_entry(id: &str, kind: EntryKind, text: &str) -> Entry {
        Entry {
            id: EntryId::new(id),
            kind,
            role: kind.role(),
            content: Content::Text(text.to_string()),
            tags: Vec::new(),
            origin: Origin::Scene,
            created_seq: 1,
            tokens_est: crate::context::budget::estimate_text_tokens(text),
        }
    }

    fn config() -> CompressConfig {
        CompressConfig {
            min_compress_range: 0,
            min_summary_length: 1,
            preserve_recent_messages: 0,
            preserve_recent_tokens: 0,
            ..CompressConfig::default()
        }
    }

    #[test]
    fn tool_definitions_carry_original_names_and_fields() {
        let defs = context_tool_definitions();
        assert_eq!(defs.len(), 4);
        let names: Vec<String> = defs
            .iter()
            .map(|def| {
                def.pointer("/function/name")
                    .and_then(|value| value.as_str())
                    .unwrap_or("")
                    .to_string()
            })
            .collect();
        assert_eq!(
            names,
            vec!["compress", "decompress", "search_context", "acp_status"]
        );
        let compress = &defs[0];
        assert!(compress
            .pointer("/function/parameters/properties/content")
            .is_some());
        let decompress = &defs[1];
        assert!(decompress
            .pointer("/function/parameters/properties/blockId")
            .is_some());
        assert!(decompress
            .pointer("/function/parameters/properties/full")
            .is_some());
        let search = &defs[2];
        assert!(search.pointer("/function/parameters/properties/query").is_some());
        let status = &defs[3];
        assert!(status
            .pointer("/function/parameters/properties/protectedMass")
            .is_some());
    }

    #[test]
    fn parses_json_array_entries_and_single_range_drift() {
        let array = r#"{"content":[{"startId":"m00001","endId":"m00002","summary":"the summary","topic":"auth"},{"startRef":"m00003","endRef":"m00003","summary":"third","summaryMaxChars":900}]}"#;
        let parsed = parse_compress_args(array, Some("call-1"));
        assert_eq!(parsed.ranges.len(), 2);
        assert_eq!(parsed.ranges[0].start_ref, "m00001");
        assert_eq!(parsed.ranges[0].end_ref, "m00002");
        assert_eq!(parsed.ranges[0].topic.as_deref(), Some("auth"));
        assert_eq!(parsed.ranges[0].compress_call_id.as_deref(), Some("call-1"));
        assert_eq!(parsed.ranges[1].summary_max_chars, Some(900));
        let single = r#"{"startRef":"m00005","endRef":"m00009","summary":"standalone"}"#;
        let parsed_single = parse_compress_args(single, None);
        assert_eq!(parsed_single.ranges.len(), 1);
        assert_eq!(parsed_single.ranges[0].start_ref, "m00005");
    }

    #[test]
    fn parses_line_form_sibling_entries_and_flat_content_salvage() {
        let content = json!({
            "content": ["m00150–m00220 Auth", "the auth summary\nwith two lines"],
            "topic": "top-topic",
            "summaryMaxChars": 1234
        })
        .to_string();
        let parsed = parse_compress_args(&content, None);
        assert_eq!(parsed.ranges.len(), 1);
        assert_eq!(parsed.ranges[0].start_ref, "m00150");
        assert_eq!(parsed.ranges[0].end_ref, "m00220");
        assert_eq!(parsed.ranges[0].topic.as_deref(), Some("Auth"));
        assert!(parsed.ranges[0].summary.contains("the auth summary"));
        let flat = json!({
            "content": "summary provided in the content string",
            "startId": "m00001",
            "endId": "m00004",
            "topic": "flat"
        })
        .to_string();
        let parsed_flat = parse_compress_args(&flat, None);
        assert_eq!(parsed_flat.ranges.len(), 1);
        assert_eq!(parsed_flat.ranges[0].summary, "summary provided in the content string");
    }

    #[test]
    fn parses_fenced_trailing_comma_single_quote_and_truncated_json() {
        let fenced = "```json\n{'content': [{'startRef': 'm1', 'endRef': 'm2', 'summary': 'ok',},],}\n```";
        let parsed = parse_compress_args(fenced, None);
        assert_eq!(parsed.ranges.len(), 1);
        assert_eq!(parsed.ranges[0].start_ref, "m1");
        assert_eq!(parsed.ranges[0].end_ref, "m2");
        let truncated = r#"{"content":[{"startRef":"m00001","endRef":"m00002","summary":"first complete"},{"startRef":"m00003","endRef":"m00004","summary":"partial"#;
        let parsed_trunc = parse_compress_args(truncated, None);
        assert_eq!(parsed_trunc.ranges.len(), 1);
        assert_eq!(parsed_trunc.diagnostics.kind, "truncated");
    }

    #[test]
    fn line_form_rejects_unknown_ref_separator() {
        let parsed = parse_compress_args(
            r#"{"content":["m00150=>m00220\nsummary"]}"#,
            None,
        );
        assert!(parsed.ranges.is_empty());
        assert!(parsed
            .diagnostics
            .invalid_reasons
            .iter()
            .any(|reason| reason.contains("separator not recognized")));
    }

    #[test]
    fn compress_tool_executes_and_returns_structured_result() {
        let entries = vec![
            make_entry("a", EntryKind::ToolResult, "alpha body"),
            make_entry("b", EntryKind::ToolResult, "beta body"),
        ];
        let mut state = CompressionState::default();
        assign_refs(&entries, &mut state);
        let exec = execute_compress_tool(
            r#"{"content":[{"startRef":"m00001","endRef":"m00002","summary":"combined summary text"}]}"#,
            Some("call-1"),
            &entries,
            &state,
            &config(),
        );
        assert!(exec.ok);
        assert_eq!(exec.output["blocksCreated"], 1);
        assert_eq!(exec.state.blocks.len(), 1);
        let decompress = execute_decompress_tool(
            r#"{"blockId":"b1"}"#,
            &entries,
            &exec.state,
        );
        assert!(decompress.ok);
        assert!(decompress.output["content"]
            .as_str()
            .unwrap()
            .contains("alpha body"));
        let search = execute_search_context_tool(r#"{"query":"combined"}"#, &entries, &exec.state);
        assert!(search.ok);
        assert!(search.output["results"].as_array().unwrap().len() >= 1);
        let status = execute_acp_status_tool("{}", &entries, &exec.state, &config(), 100);
        assert!(status.ok);
        assert_eq!(status.output["activeBlocks"], 1);
    }
}
