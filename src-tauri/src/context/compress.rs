use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::context::budget::estimate_text_tokens;
use crate::context::entry::{Content, Entry, EntryId, EntryKind, Part};
use crate::context::fold::{FoldGroup, FoldId, FoldSource, SummaryProducer};
use crate::context::protected::compute_protected_refs;
use crate::context::tool_pairs::{
    adjust_boundaries_for_tool_pairs, build_tool_pair_extremes,
};
use crate::context::turn_integrity::compute_integrity_withdrawals;

pub const BLOCKED_REF: &str = "BLOCKED";
pub const COMPRESS_TOOL_NAME: &str = "compress";
pub const DECOMPRESS_TOOL_NAME: &str = "decompress";
pub const SEARCH_CONTEXT_TOOL_NAME: &str = "search_context";
pub const ACP_STATUS_TOOL_NAME: &str = "acp_status";
pub const SUMMARY_HEADER: &str = "[Compressed conversation section]";
pub const SUMMARY_ID_PREFIX: &str = "acp_summary_";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BlockGeneration {
    Young,
    Old,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct MessageRefMap {
    pub by_raw: HashMap<String, String>,
    pub by_ref: HashMap<String, String>,
}

impl Default for MessageRefMap {
    fn default() -> Self {
        Self {
            by_raw: HashMap::new(),
            by_ref: HashMap::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CompressionStats {
    pub tokens_compressed: usize,
    pub compression_count: usize,
}

impl Default for CompressionStats {
    fn default() -> Self {
        Self {
            tokens_compressed: 0,
            compression_count: 0,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CompressionBlock {
    pub block_id: String,
    pub run_id: String,
    pub tier: u8,
    pub topic: Option<String>,
    pub summary: String,
    pub direct_message_ids: Vec<String>,
    pub effective_message_ids: Vec<String>,
    pub direct_block_ids: Vec<String>,
    pub compressed_tokens: usize,
    pub survived_count: u32,
    pub generation: BlockGeneration,
    pub active: bool,
    pub retired: bool,
    pub restored_inline: bool,
    pub previous_summary: Option<String>,
    pub compress_call_id: Option<String>,
    pub start_ref: Option<String>,
    pub end_ref: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct NudgeState {
    pub last_shown_tokens: usize,
    pub last_per_message_tokens: usize,
    pub last_user_seq: usize,
    pub absorbed_debt: usize,
    pub absorb_count: u32,
    pub t1_harvest_stall: bool,
    pub last_t1_fire_pending: Option<usize>,
    pub estimate_hold_streak: u32,
    pub last_shown_by_tier: [usize; 4],
}

impl Default for NudgeState {
    fn default() -> Self {
        Self {
            last_shown_tokens: 0,
            last_per_message_tokens: 0,
            last_user_seq: 0,
            absorbed_debt: 0,
            absorb_count: 0,
            t1_harvest_stall: false,
            last_t1_fire_pending: None,
            estimate_hold_streak: 0,
            last_shown_by_tier: [0; 4],
        }
    }
}

pub const MAX_TRUNCATE_LATCH: usize = 64;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct EmergencyTruncateLatchEntry {
    #[serde(rename = "ref")]
    pub reference: String,
    pub text: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AbsorbRecord {
    pub absorb_call_id: String,
    pub tool_call_id: String,
    pub message_id: Option<String>,
    pub result_message_id: Option<String>,
    pub summary: String,
    pub prompt_keys: Vec<String>,
    pub absorbed_blocks: Vec<String>,
    pub mode: String,
    pub created_count: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CompressionState {
    pub blocks: Vec<CompressionBlock>,
    pub message_refs: MessageRefMap,
    pub stats: CompressionStats,
    pub next_block_id: u64,
    pub next_run_id: u64,
    pub dead_refs: Vec<String>,
    pub hidden_orphan_refs: Vec<String>,
    pub swept_orphan_call_ids: Vec<String>,
    pub pending_orphan_sweep_min_ref: Option<usize>,
    #[serde(default)]
    pub nudge: NudgeState,
    #[serde(default)]
    pub absorb_records: Vec<AbsorbRecord>,
    #[serde(default)]
    pub orphan_clean_since_fold: u32,
    #[serde(default)]
    pub cache_samples: Vec<CacheSample>,
    #[serde(default)]
    pub emergency_truncate_latch: Vec<EmergencyTruncateLatchEntry>,
    #[serde(default)]
    pub terminal_streak: u32,
}

impl Default for CompressionState {
    fn default() -> Self {
        Self {
            blocks: Vec::new(),
            message_refs: MessageRefMap::default(),
            stats: CompressionStats::default(),
            next_block_id: 1,
            next_run_id: 1,
            dead_refs: Vec::new(),
            hidden_orphan_refs: Vec::new(),
            swept_orphan_call_ids: Vec::new(),
            pending_orphan_sweep_min_ref: None,
            nudge: NudgeState::default(),
            absorb_records: Vec::new(),
            orphan_clean_since_fold: 0,
            cache_samples: Vec::new(),
            emergency_truncate_latch: Vec::new(),
            terminal_streak: 0,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct CacheSample {
    pub prompt_tokens: usize,
    pub cached_tokens: usize,
    pub completion_tokens: usize,
    pub total_tokens: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompressConfig {
    pub tiers_enabled: bool,
    pub tier2_trigger: usize,
    pub tier3_trigger: usize,
    pub min_compress_range: usize,
    pub max_summary_length: usize,
    pub min_summary_length: usize,
    pub preserve_recent_messages: usize,
    pub preserve_recent_tokens: usize,
    pub protected_tools: Vec<String>,
    pub protected_latest_tools: Vec<String>,
    pub model_context_limit: usize,
    pub band_base_limit: usize,
    pub max_context_limit_pct: f64,
    pub min_context_limit_pct: f64,
    pub emergency_threshold_pct: f64,
    pub nudge_growth_ratio: f64,
    pub nudge_growth_floor: usize,
    pub nudge_growth_cap: usize,
    pub nudge_min_growth_floor: usize,
    pub nudge_min_growth_ratio: f64,
    pub nudge_tier2_growth_multiplier: f64,
    pub nudge_frequency: usize,
    pub nudge_iteration_threshold: usize,
    pub nudge_min_pressure_benefit_tokens: Option<usize>,
    pub promotion_threshold: u32,
    pub truncate_threshold: f64,
    pub truncate_terminal_escape_after: usize,
    pub turn_aligned: bool,
    pub block_ops_enabled: bool,
    pub absorb_enabled: bool,
    pub absorb_tool_name: String,
    pub absorb_min_tokens: usize,
    pub absorb_context_threshold_pct: f64,
    pub absorb_max_windows: usize,
    pub absorb_prompt_mode: String,
    pub absorb_tool_result_absorb: bool,
    pub compress_call_keep_recent: usize,
}

impl Default for CompressConfig {
    fn default() -> Self {
        Self {
            tiers_enabled: true,
            tier2_trigger: 1000,
            tier3_trigger: 2000,
            min_compress_range: 5000,
            max_summary_length: 20000,
            min_summary_length: 50,
            preserve_recent_messages: 3,
            preserve_recent_tokens: 5000,
            protected_tools: Vec::new(),
            protected_latest_tools: vec![
                "write".into(),
                "edit".into(),
                "write_file".into(),
                "str_replace_editor".into(),
            ],
            model_context_limit: 0,
            band_base_limit: 0,
            max_context_limit_pct: 0.75,
            min_context_limit_pct: 0.45,
            emergency_threshold_pct: 0.95,
            nudge_growth_ratio: 0.05,
            nudge_growth_floor: 50000,
            nudge_growth_cap: 50000,
            nudge_min_growth_floor: 20000,
            nudge_min_growth_ratio: 0.45,
            nudge_tier2_growth_multiplier: 1.5,
            nudge_frequency: 5,
            nudge_iteration_threshold: 15,
            nudge_min_pressure_benefit_tokens: None,
            promotion_threshold: 5,
            truncate_threshold: 0.95,
            truncate_terminal_escape_after: 3,
            turn_aligned: false,
            block_ops_enabled: false,
            absorb_enabled: false,
            absorb_tool_name: "absorb".into(),
            absorb_min_tokens: 4000,
            absorb_context_threshold_pct: 0.0,
            absorb_max_windows: 0,
            absorb_prompt_mode: "teach".into(),
            absorb_tool_result_absorb: false,
            compress_call_keep_recent: 3,
        }
    }
}

impl CompressionState {
    pub fn allocate_block_id(&mut self) -> String {
        let id = self.next_block_id.max(1);
        self.next_block_id = id + 1;
        format!("b{id}")
    }

    pub fn allocate_run_id(&mut self) -> String {
        let id = self.next_run_id.max(1);
        self.next_run_id = id + 1;
        format!("r{id}")
    }

    pub fn active_blocks(&self) -> Vec<&CompressionBlock> {
        self.blocks.iter().filter(|block| block.active).collect()
    }

    pub fn block_by_id(&self, block_id: &str) -> Option<&CompressionBlock> {
        self.blocks.iter().find(|block| block.block_id == block_id)
    }

    pub fn block_by_id_mut(&mut self, block_id: &str) -> Option<&mut CompressionBlock> {
        self.blocks
            .iter_mut()
            .find(|block| block.block_id == block_id)
    }

    pub fn covered_message_ids(&self) -> HashSet<String> {
        let mut covered = HashSet::new();
        for block in &self.blocks {
            if !block.active {
                continue;
            }
            for id in &block.effective_message_ids {
                covered.insert(id.clone());
            }
        }
        covered
    }

    pub fn highest_active_tier(&self) -> u8 {
        self.blocks
            .iter()
            .filter(|block| block.active)
            .map(|block| block.tier)
            .max()
            .unwrap_or(0)
    }

    pub fn advance_survival(&mut self, promotion_threshold: u32) {
        for block in &mut self.blocks {
            if !block.active {
                continue;
            }
            block.survived_count += 1;
            if block.survived_count >= promotion_threshold {
                block.generation = BlockGeneration::Old;
            }
        }
    }

    pub fn highest_used_ref_index(&self) -> usize {
        self.message_refs
            .by_ref
            .keys()
            .filter_map(|key| ref_to_index(key))
            .max()
            .unwrap_or(0)
    }
}

pub fn index_to_ref(index: usize) -> String {
    format!("m{index:05}")
}

pub fn normalize_ref_text(reference: &str) -> String {
    match parse_boundary(reference) {
        Some(parsed) => match parsed.kind {
            BoundaryKind::Message => index_to_ref(parsed.numeric_id),
            BoundaryKind::Block => format!("b{}", parsed.numeric_id),
        },
        None => reference.trim().to_ascii_lowercase(),
    }
}

pub fn ref_to_index(reference: &str) -> Option<usize> {
    let trimmed = reference.trim().to_ascii_lowercase();
    let digits = trimmed.strip_prefix('m')?;
    digits.parse::<usize>().ok()
}

pub fn ref_num(reference: Option<&str>) -> Option<usize> {
    let reference = reference?;
    if reference == BLOCKED_REF {
        return None;
    }
    reference
        .chars()
        .filter(|ch| ch.is_ascii_digit())
        .collect::<String>()
        .parse::<usize>()
        .ok()
}

pub fn assign_refs(entries: &[Entry], state: &mut CompressionState) -> HashMap<String, String> {
    let mut next = state.highest_used_ref_index() + 1;
    let mut migrated = HashMap::new();
    for entry in entries {
        let raw = entry.id.as_str().to_string();
        if raw.starts_with(SUMMARY_ID_PREFIX) {
            continue;
        }
        if matches!(
            entry.kind,
            EntryKind::System | EntryKind::Note | EntryKind::Summary
        ) || entry.origin == crate::context::entry::Origin::Retrieval
        {
            continue;
        }
        if state.message_refs.by_raw.contains_key(&raw) {
            continue;
        }
        let reference = index_to_ref(next);
        next += 1;
        state.message_refs.by_raw.insert(raw.clone(), reference.clone());
        state
            .message_refs
            .by_ref
            .insert(reference.clone(), raw.clone());
        migrated.insert(raw, reference);
    }
    migrated
}

pub fn summary_message_id(block_id: &str) -> String {
    format!("{SUMMARY_ID_PREFIX}{block_id}")
}

pub fn is_summary_message_id(id: &str) -> bool {
    id.starts_with(SUMMARY_ID_PREFIX)
}

pub fn is_rendered_summary_entry(entry: &Entry) -> bool {
    is_summary_message_id(entry.id.as_str())
        && entry.role == crate::context::entry::RenderRole::System
        && entry.kind == EntryKind::Summary
}

pub fn summary_entry_for_block(block: &CompressionBlock) -> Entry {
    let body = block.summary.trim();
    let topic_line = match &block.topic {
        Some(topic) if !topic.trim().is_empty() => format!("{SUMMARY_HEADER} — {}", topic.trim()),
        _ => SUMMARY_HEADER.to_string(),
    };
    let text = if body.is_empty() {
        topic_line
    } else {
        format!("{topic_line}\n{body}")
    };
    Entry {
        id: EntryId::new(summary_message_id(&block.block_id)),
        kind: EntryKind::Summary,
        role: crate::context::entry::RenderRole::System,
        content: Content::Text(text),
        tags: vec![crate::context::entry::Tag::new("summary")],
        origin: crate::context::entry::Origin::Model,
        created_seq: 0,
        tokens_est: estimate_text_tokens(body),
    }
}

pub fn summary_block_id_of(id: &str) -> Option<&str> {
    id.strip_prefix(SUMMARY_ID_PREFIX)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoundaryKind {
    Message,
    Block,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedBoundary {
    pub kind: BoundaryKind,
    pub numeric_id: usize,
    pub raw: String,
}

pub fn parse_boundary(reference: &str) -> Option<ParsedBoundary> {
    let normalized = reference.trim().to_ascii_lowercase();
    if let Some(rest) = normalized.strip_prefix('m') {
        if rest.is_empty() || rest.len() > 7 || !rest.chars().all(|ch| ch.is_ascii_digit()) {
            return None;
        }
        let numeric_id = rest.parse::<usize>().ok()?;
        if (1..=9_999_999).contains(&numeric_id) {
            return Some(ParsedBoundary {
                kind: BoundaryKind::Message,
                numeric_id,
                raw: normalized,
            });
        }
        return None;
    }
    if let Some(rest) = normalized.strip_prefix('b') {
        if rest.is_empty() || rest.len() > 9 || !rest.chars().all(|ch| ch.is_ascii_digit()) {
            return None;
        }
        let numeric_id = rest.parse::<usize>().ok()?;
        if numeric_id >= 1 {
            return Some(ParsedBoundary {
                kind: BoundaryKind::Block,
                numeric_id,
                raw: normalized,
            });
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoundaryErrorKind {
    Unknown,
    Consumed,
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundaryError {
    pub kind: BoundaryErrorKind,
    pub endpoint: String,
    pub message: String,
}

impl BoundaryError {
    fn new(kind: BoundaryErrorKind, endpoint: &str, message: String) -> Self {
        Self {
            kind,
            endpoint: endpoint.to_string(),
            message,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedRange {
    pub start_index: usize,
    pub end_index: usize,
    pub message_ids: Vec<String>,
    pub nested_block_ids: Vec<String>,
    pub boundary_kind: BoundaryKind,
    pub snapped_boundaries: Vec<String>,
    pub reversed_note: Option<String>,
    pub effective_start_ref: Option<String>,
    pub effective_end_ref: Option<String>,
}

pub fn build_index_by_message_id(entries: &[Entry]) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        map.insert(entry.id.as_str().to_string(), index);
    }
    map
}

fn format_padded_ref(index: usize) -> String {
    index_to_ref(index)
}

fn snap_to_neighbor_visible(
    state: &CompressionState,
    index_by_id: &HashMap<String, usize>,
    ref_number: usize,
    endpoint: &str,
) -> Option<(usize, String)> {
    let mut best: Option<(usize, String, usize)> = None;
    for (raw_id, index) in index_by_id {
        let Some(ref_text) = state.message_refs.by_raw.get(raw_id) else {
            continue;
        };
        if ref_text == BLOCKED_REF {
            continue;
        }
        let Some(ref_num) = ref_to_index(ref_text) else {
            continue;
        };
        let in_frontier = if endpoint == "start" {
            ref_num > ref_number
        } else {
            ref_num < ref_number
        };
        if !in_frontier {
            continue;
        }
        let better = match &best {
            None => true,
            Some((_, _, best_ref)) => {
                if endpoint == "start" {
                    ref_num < *best_ref
                } else {
                    ref_num > *best_ref
                }
            }
        };
        if better {
            best = Some((*index, ref_text.clone(), ref_num));
        }
    }
    best.map(|(index, reference, _)| (index, reference))
}

fn earliest_index_of_ids(ids: &[String], index_by_id: &HashMap<String, usize>) -> Option<usize> {
    let mut earliest: Option<usize> = None;
    for id in ids {
        if let Some(index) = index_by_id.get(id) {
            earliest = Some(match earliest {
                Some(current) => current.min(*index),
                None => *index,
            });
        }
    }
    earliest
}

fn visible_block_anchor(
    block: &CompressionBlock,
    index_by_id: &HashMap<String, usize>,
) -> Option<usize> {
    if let Some(index) = index_by_id.get(&summary_message_id(&block.block_id)) {
        return Some(*index);
    }
    earliest_index_of_ids(&block.effective_message_ids, index_by_id)
}

fn inherited_content_ids(state: &CompressionState, block: &CompressionBlock) -> HashSet<String> {
    let mut ids = HashSet::new();
    for child_id in &block.direct_block_ids {
        if let Some(child) = state.block_by_id(child_id) {
            for id in &child.effective_message_ids {
                ids.insert(id.clone());
            }
        }
    }
    ids
}

fn active_owner_anchor(
    state: &CompressionState,
    owned_ids: &[String],
    index_by_id: &HashMap<String, usize>,
) -> Option<usize> {
    if owned_ids.is_empty() {
        return None;
    }
    let owned: HashSet<&String> = owned_ids.iter().collect();
    let mut best: Option<usize> = None;
    for block in &state.blocks {
        if !block.active {
            continue;
        }
        let inherited = inherited_content_ids(state, block);
        let owns_inherited = owned.iter().any(|id| inherited.contains(id.as_str()));
        if !owns_inherited {
            continue;
        }
        if let Some(anchor) = visible_block_anchor(block, index_by_id) {
            best = Some(match best {
                Some(current) => current.min(anchor),
                None => anchor,
            });
        }
    }
    best
}

fn block_visible_in_range(
    block: &CompressionBlock,
    index_by_id: &HashMap<String, usize>,
    start_index: usize,
    end_index: usize,
) -> bool {
    if let Some(index) = index_by_id.get(&summary_message_id(&block.block_id)) {
        if *index >= start_index && *index <= end_index {
            return true;
        }
    }
    match earliest_index_of_ids(&block.effective_message_ids, index_by_id) {
        Some(index) => index >= start_index && index <= end_index,
        None => false,
    }
}

fn resolve_anchor_index(
    boundary: &ParsedBoundary,
    state: &CompressionState,
    index_by_id: &HashMap<String, usize>,
    endpoint: &str,
) -> Result<(usize, Option<String>, Option<String>), BoundaryError> {
    let label = if endpoint == "start" { "startId" } else { "endId" };
    if boundary.kind == BoundaryKind::Message {
        let padded_ref = format_padded_ref(boundary.numeric_id);
        let raw_id = state
            .message_refs
            .by_ref
            .get(&boundary.raw)
            .or_else(|| state.message_refs.by_ref.get(&padded_ref))
            .cloned();
        let Some(raw_id) = raw_id else {
            if state.dead_refs.iter().any(|dead| dead == &padded_ref) {
                if let Some((index, _)) = snap_to_neighbor_visible(
                    state,
                    index_by_id,
                    boundary.numeric_id,
                    endpoint,
                ) {
                    return Ok((
                        index,
                        Some(format!(
                            "{label}=\"{}\" no longer backs any visible message (its content was pruned or removed by the client) — anchored to the nearest visible message instead, so the range folds slightly less than requested.",
                            boundary.raw
                        )),
                        None,
                    ));
                }
                return Err(BoundaryError::new(
                    BoundaryErrorKind::Consumed,
                    endpoint,
                    format!(
                        "{label}=\"{}\" is a dead ref (its message was pruned or removed by the client) and no adjacent visible message exists to anchor to — nothing left to fold here. run acp_status for live refs.",
                        boundary.raw
                    ),
                ));
            }
            let highest = state.highest_used_ref_index();
            if boundary.numeric_id > highest {
                if endpoint == "end" {
                    if let Some((index, neighbor_ref)) = snap_to_neighbor_visible(
                        state,
                        index_by_id,
                        boundary.numeric_id,
                        endpoint,
                    ) {
                        let highest_text = if highest > 0 {
                            format_padded_ref(highest)
                        } else {
                            "none".to_string()
                        };
                        return Ok((
                            index,
                            Some(format!(
                                "{label}=\"{}\" is above this session's highest allocated ref ({highest_text}) — clamped to it (refs are minted in order and never pre-allocated, so higher numbers do not exist yet); the fold lands at {neighbor_ref}, the last visible message at or below the frontier.",
                                boundary.raw
                            )),
                            Some(neighbor_ref),
                        ));
                    }
                }
                let highest_text = if highest > 0 {
                    format_padded_ref(highest)
                } else {
                    "none".to_string()
                };
                return Err(BoundaryError::new(
                    BoundaryErrorKind::Unknown,
                    endpoint,
                    format!(
                        "{label}=\"{}\" is above this session's highest allocated ref ({highest_text}) — refs are minted in order and never pre-allocated, so it cannot exist in this session (stale artifact from an earlier generation, or a typo). run acp_status for current refs.",
                        boundary.raw
                    ),
                ));
            }
            return Err(BoundaryError::new(
                BoundaryErrorKind::Unknown,
                endpoint,
                format!(
                    "{label}=\"{}\" was never allocated in this session or was pruned after allocation — the ref space is sparse, so a number at or below the highest is not necessarily present; this is not a cross-session ref. run acp_status for current refs.",
                    boundary.raw
                ),
            ));
        };
        if let Some(index) = index_by_id.get(&raw_id) {
            return Ok((*index, None, None));
        }
        if let Some(owner) = active_owner_anchor(state, &[raw_id.clone()], index_by_id) {
            return Ok((
                owner,
                Some(format!(
                    "{label}=\"{}\" refers to a message already compressed into an active block — anchored to the active block covering it instead.",
                    boundary.raw
                )),
                None,
            ));
        }
        if state.hidden_orphan_refs.iter().any(|item| item == &padded_ref) {
            if let Some((index, _)) = snap_to_neighbor_visible(
                state,
                index_by_id,
                boundary.numeric_id,
                endpoint,
            ) {
                let dir = if endpoint == "start" {
                    "the next visible message after it"
                } else {
                    "the previous visible message before it"
                };
                return Ok((
                    index,
                    Some(format!(
                        "{label}=\"{}\" is a hidden orphan compress call (no matching block) — snapped to {dir} instead.",
                        boundary.raw
                    )),
                    None,
                ));
            }
            return Err(BoundaryError::new(
                BoundaryErrorKind::Consumed,
                endpoint,
                format!(
                    "{label}=\"{}\" is a hidden orphan compress call with no adjacent visible message to anchor to — run acp_status for current refs.",
                    boundary.raw
                ),
            ));
        }
        return Err(BoundaryError::new(
            BoundaryErrorKind::Consumed,
            endpoint,
            format!(
                "{label}=\"{}\" not found in visible context (likely consumed by an existing block).",
                boundary.raw
            ),
        ));
    }

    let block_id = format!("b{}", boundary.numeric_id);
    let Some(block) = state.block_by_id(&block_id) else {
        return Err(BoundaryError::new(
            BoundaryErrorKind::Unknown,
            endpoint,
            format!(
                "{label}=\"{block_id}\" does not exist in this session (typo or wrong session) — run acp_status for current refs."
            ),
        ));
    };
    if block.active {
        if let Some(anchor) = visible_block_anchor(block, index_by_id) {
            return Ok((anchor, None, None));
        }
    }
    if let Some(owner) =
        active_owner_anchor(state, &block.effective_message_ids, index_by_id)
    {
        return Ok((
            owner,
            Some(format!(
                "{label}=\"{block_id}\" was consumed by a higher-tier block — anchored to the active block covering its content instead."
            )),
            None,
        ));
    }
    if !block.active {
        return Err(BoundaryError::new(
            BoundaryErrorKind::Consumed,
            endpoint,
            format!(
                "{label}=\"{block_id}\" not found in visible context (block distilled/consumed by a higher-tier block)."
            ),
        ));
    }
    Err(BoundaryError::new(
        BoundaryErrorKind::Consumed,
        endpoint,
        format!(
            "{label}=\"{block_id}\" is an active block but none of its content (raw messages or rendered summary) is visible in the current context — run acp_status to verify."
        ),
    ))
}

pub fn resolve_boundaries(
    start_ref: &str,
    end_ref: &str,
    entries: &[Entry],
    state: &CompressionState,
    index_by_id: Option<&HashMap<String, usize>>,
) -> Result<ResolvedRange, BoundaryError> {
    let start = parse_boundary(start_ref);
    let end = parse_boundary(end_ref);
    let (Some(start), Some(end)) = (start, end) else {
        return Err(BoundaryError::new(
            BoundaryErrorKind::Invalid,
            "start",
            format!(
                "Invalid boundary ref(s): startId=\"{start_ref}\", endId=\"{end_ref}\". Use mNNNNN or bN."
            ),
        ));
    };
    let owned_index;
    let index_by_id = match index_by_id {
        Some(map) => map,
        None => {
            owned_index = build_index_by_message_id(entries);
            &owned_index
        }
    };
    let mut snapped = Vec::new();
    let (mut start_index, start_snap, effective_start) =
        resolve_anchor_index(&start, state, index_by_id, "start")?;
    if let Some(note) = start_snap {
        snapped.push(note);
    }
    let (mut end_index, end_snap, effective_end) =
        resolve_anchor_index(&end, state, index_by_id, "end")?;
    if let Some(note) = end_snap {
        snapped.push(note);
    }
    let mut reversed_note = None;
    if start_index > end_index {
        std::mem::swap(&mut start_index, &mut end_index);
        reversed_note = Some(format!(
            "note: refs were given reversed ({}→{}), normalized to {}..{}",
            start.raw, end.raw, end.raw, start.raw
        ));
    }
    let mut message_ids = Vec::new();
    for index in start_index..=end_index {
        if let Some(entry) = entries.get(index) {
            if !is_rendered_summary_entry(entry) {
                message_ids.push(entry.id.as_str().to_string());
            }
        }
    }
    let boundary_kind = if start.kind == BoundaryKind::Block || end.kind == BoundaryKind::Block
    {
        BoundaryKind::Block
    } else {
        BoundaryKind::Message
    };
    let mut nested_block_ids = Vec::new();
    for block in state.active_blocks() {
        if block_visible_in_range(block, index_by_id, start_index, end_index) {
            if !nested_block_ids.contains(&block.block_id) {
                nested_block_ids.push(block.block_id.clone());
            }
        }
    }
    Ok(ResolvedRange {
        start_index,
        end_index,
        message_ids,
        nested_block_ids,
        boundary_kind,
        snapped_boundaries: snapped,
        reversed_note,
        effective_start_ref: effective_start,
        effective_end_ref: effective_end,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompressRangeSpec {
    pub start_ref: String,
    pub end_ref: String,
    pub summary: String,
    pub topic: Option<String>,
    pub compress_call_id: Option<String>,
    pub summary_max_chars: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompressResult {
    pub blocks_created: usize,
    pub tokens_compressed: usize,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub notes: Vec<String>,
    pub noop: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ApplyCompressionResult {
    pub state: CompressionState,
    pub result: CompressResult,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SummaryLengthKind {
    Empty,
    TooShort,
    TooLong,
}

fn range_error(spec: &CompressRangeSpec, message: &str) -> String {
    format!("range {}..{}: {message}", spec.start_ref, spec.end_ref)
}

pub fn validate_summary_length(
    spec: &CompressRangeSpec,
    config: &CompressConfig,
    skip_min: bool,
) -> Result<(), (SummaryLengthKind, String)> {
    let summary = spec.summary.trim();
    let length = summary.chars().count();
    if summary.is_empty() {
        return Err((
            SummaryLengthKind::Empty,
            "Summary is empty — provide a meaningful summary of the compressed range.".to_string(),
        ));
    }
    if !skip_min && config.min_summary_length > 0 && length < config.min_summary_length {
        return Err((
            SummaryLengthKind::TooShort,
            format!(
                "Summary too short ({length} chars, min {}). The summary must capture the compressed range's key information.",
                config.min_summary_length
            ),
        ));
    }
    let effective_max = spec
        .summary_max_chars
        .unwrap_or(config.max_summary_length);
    if effective_max > 0 && length > effective_max {
        return Err((
            SummaryLengthKind::TooLong,
            format!(
                "Summary too long ({length} chars, max {effective_max}). Strip noise — keep critical paths, decisions, errors, and code references. Or pass summaryMaxChars to increase the limit — don't lose critical info just to fit."
            ),
        ));
    }
    Ok(())
}

fn length_remediation(kinds: &HashSet<SummaryLengthKind>) -> String {
    let mut parts = Vec::new();
    if kinds.contains(&SummaryLengthKind::TooShort) || kinds.contains(&SummaryLengthKind::Empty) {
        parts.push("expand each too-short/empty summary until it reaches its minimum — write out the key information the range actually contains (do NOT shorten it)");
    }
    if kinds.contains(&SummaryLengthKind::TooLong) {
        parts.push("shorten or split each too-long summary to fit its cap");
    }
    format!(
        "Fix it and resend the whole batch: {}; or drop the offending range(s) and resend only the rest that validate.",
        parts.join("; and ")
    )
}

fn estimate_entry_tokens(entry: &Entry) -> usize {
    match &entry.content {
        Content::Text(text) => estimate_text_tokens(text),
        Content::Parts(parts) => parts
            .iter()
            .map(|part| match part {
                Part::Text(text) | Part::Reasoning(text) => estimate_text_tokens(text),
                Part::ToolCall {
                    name, arguments, ..
                } => estimate_text_tokens(&format!("{name}{arguments}")),
                Part::ToolResult { text, .. } => estimate_text_tokens(text),
                Part::Attachment { path, label } => {
                    let text = match label {
                        Some(label) => format!("{label}{path}"),
                        None => path.clone(),
                    };
                    estimate_text_tokens(&text)
                }
                Part::Json(value) => estimate_text_tokens(&value.to_string()),
                Part::Meta { .. } => 0,
            })
            .sum(),
    }
}

fn entry_text(entry: &Entry) -> String {
    entry.content.plain_text()
}

pub fn find_blocks_overlapping_messages(
    state: &CompressionState,
    message_ids: &HashSet<String>,
) -> Vec<CompressionBlock> {
    if message_ids.is_empty() {
        return Vec::new();
    }
    let mut matched: Vec<CompressionBlock> = state
        .blocks
        .iter()
        .filter(|block| block.active)
        .filter(|block| {
            block
                .effective_message_ids
                .iter()
                .any(|id| message_ids.contains(id))
        })
        .cloned()
        .collect();
    matched.sort_by_key(|block| {
        block
            .block_id
            .trim_start_matches('b')
            .parse::<usize>()
            .unwrap_or(0)
    });
    matched
}

fn find_active_ancestor(state: &CompressionState, block_id: &str) -> Option<String> {
    let start = state.block_by_id(block_id)?;
    let mut queue: Vec<String> = start.direct_block_ids.clone();
    let mut visited = HashSet::new();
    while !queue.is_empty() {
        let current_id = queue.remove(0);
        if !visited.insert(current_id.clone()) {
            continue;
        }
        let Some(current) = state.block_by_id(&current_id) else {
            continue;
        };
        if current.active {
            return Some(current.block_id.clone());
        }
        for ancestor_id in &current.direct_block_ids {
            if !visited.contains(ancestor_id) {
                queue.push(ancestor_id.clone());
            }
        }
    }
    None
}

pub fn deactivate_block(
    state: &CompressionState,
    block_ids: &[String],
    deep: bool,
) -> CompressionState {
    let targets: HashSet<&String> = block_ids.iter().collect();
    let mut next = state.clone();
    for block in &mut next.blocks {
        if targets.contains(&block.block_id) && block.active {
            block.active = false;
        }
    }
    if deep {
        let mut visited = HashSet::new();
        let mut queue: Vec<String> = Vec::new();
        for id in block_ids {
            if let Some(block) = next.block_by_id(id) {
                queue.extend(block.direct_block_ids.clone());
            }
        }
        while !queue.is_empty() {
            let id = queue.remove(0);
            if !visited.insert(id.clone()) {
                continue;
            }
            if let Some(block) = next.block_by_id(&id).cloned() {
                if block.active {
                    if let Some(target) = next.block_by_id_mut(&id) {
                        target.active = false;
                    }
                }
                queue.extend(block.direct_block_ids.clone());
            }
        }
    }
    next
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CollectedContent {
    pub text: String,
    pub count: usize,
}

fn format_entry_for_decompress(entry: &Entry) -> String {
    let role = entry.role.as_str();
    let text = entry_text(entry);
    format!("[{role}]\n{text}")
}

pub fn collect_block_content(
    state: &CompressionState,
    block: &CompressionBlock,
    entries: &[Entry],
    full: bool,
) -> CollectedContent {
    let target: HashSet<&String> = block.effective_message_ids.iter().collect();
    if full {
        let matched: Vec<&Entry> = entries
            .iter()
            .filter(|entry| target.contains(&entry.id.as_str().to_string()))
            .collect();
        if matched.is_empty() {
            return CollectedContent {
                text: String::new(),
                count: 0,
            };
        }
        return CollectedContent {
            text: matched
                .iter()
                .map(|entry| format_entry_for_decompress(entry))
                .collect::<Vec<_>>()
                .join("\n\n"),
            count: matched.len(),
        };
    }
    let mut nested_children = Vec::new();
    let mut nested_covered = HashSet::new();
    for child_id in &block.direct_block_ids {
        if let Some(child) = state.block_by_id(child_id) {
            nested_children.push(child);
            for id in &child.effective_message_ids {
                nested_covered.insert(id.clone());
            }
        }
    }
    let mut parts = Vec::new();
    for child in &nested_children {
        let label = match &child.topic {
            Some(topic) if !topic.is_empty() => {
                format!("{}: {topic}", child.block_id)
            }
            _ => child.block_id.clone(),
        };
        parts.push(format!(
            "{SUMMARY_HEADER} — {label}\n{}",
            child.summary
        ));
    }
    let mut direct_count = 0usize;
    for entry in entries {
        let raw_id = entry.id.as_str().to_string();
        if target.contains(&raw_id) && !nested_covered.contains(&raw_id) {
            parts.push(format_entry_for_decompress(entry));
            direct_count += 1;
        }
    }
    let count = direct_count + nested_children.len();
    if count == 0 {
        return CollectedContent {
            text: String::new(),
            count: 0,
        };
    }
    CollectedContent {
        text: parts.join("\n\n"),
        count,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockOpOutcome {
    pub applied: Vec<String>,
    pub noop: Vec<String>,
    pub failed: Vec<(String, String)>,
}

fn resolve_active_block_raw(
    state: &CompressionState,
    raw: &str,
) -> Result<String, (String, String)> {
    let normalized = raw.trim();
    let block_id = parse_block_id_arg(normalized).ok_or_else(|| {
        (
            normalized.to_string(),
            format!("\"{normalized}\" is not a valid block id (expected e.g. b5)"),
        )
    })?;
    let Some(block) = state.block_by_id(&block_id) else {
        return Err((
            normalized.to_string(),
            format!(
                "{block_id} does not exist in this session — run acp_status for the current block list"
            ),
        ));
    };
    if !block.active {
        return Err((
            normalized.to_string(),
            format!(
                "{block_id} is not active (distilled into a higher tier or deactivated) — only active blocks can be operated on"
            ),
        ));
    }
    Ok(block_id)
}

pub fn parse_block_id_arg(arg: &str) -> Option<String> {
    let normalized = arg.trim().to_ascii_lowercase();
    if let Some(rest) = normalized.strip_prefix('b') {
        if !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()) {
            let num: usize = rest.parse().ok()?;
            if num >= 1 {
                return Some(format!("b{num}"));
            }
        }
    }
    if !normalized.is_empty() && normalized.chars().all(|ch| ch.is_ascii_digit()) {
        let num: usize = normalized.parse().ok()?;
        if num >= 1 {
            return Some(format!("b{num}"));
        }
    }
    None
}

pub fn retire_blocks(state: &mut CompressionState, raw_ids: &[String]) -> BlockOpOutcome {
    let mut outcome = BlockOpOutcome {
        applied: Vec::new(),
        noop: Vec::new(),
        failed: Vec::new(),
    };
    for raw in raw_ids {
        match resolve_active_block_raw(state, raw) {
            Err((id, reason)) => outcome.failed.push((id, reason)),
            Ok(block_id) => {
                let retired = state
                    .block_by_id(&block_id)
                    .map(|block| block.retired)
                    .unwrap_or(false);
                if retired {
                    outcome.noop.push(block_id);
                } else {
                    if let Some(block) = state.block_by_id_mut(&block_id) {
                        block.retired = true;
                    }
                    outcome.applied.push(block_id);
                }
            }
        }
    }
    outcome
}

pub fn restore_blocks(state: &mut CompressionState, raw_ids: &[String]) -> BlockOpOutcome {
    let mut outcome = BlockOpOutcome {
        applied: Vec::new(),
        noop: Vec::new(),
        failed: Vec::new(),
    };
    for raw in raw_ids {
        match resolve_active_block_raw(state, raw) {
            Err((id, reason)) => outcome.failed.push((id, reason)),
            Ok(block_id) => {
                let retired = state
                    .block_by_id(&block_id)
                    .map(|block| block.retired)
                    .unwrap_or(false);
                if retired {
                    if let Some(block) = state.block_by_id_mut(&block_id) {
                        block.retired = false;
                    }
                    outcome.applied.push(block_id);
                } else {
                    outcome.noop.push(block_id);
                }
            }
        }
    }
    outcome
}

pub enum RewriteOutcome {
    Ok {
        block_id: String,
        prev_chars: usize,
        new_chars: usize,
    },
    Failed {
        id: String,
        reason: String,
    },
}

pub fn rewrite_block_summary(
    state: &mut CompressionState,
    raw: &str,
    new_summary: &str,
) -> RewriteOutcome {
    let block_id = match resolve_active_block_raw(state, raw) {
        Err((id, reason)) => return RewriteOutcome::Failed { id, reason },
        Ok(id) => id,
    };
    let next = new_summary.trim().to_string();
    if next.is_empty() {
        return RewriteOutcome::Failed {
            id: block_id,
            reason: "summary must be non-empty text".to_string(),
        };
    }
    let current = state
        .block_by_id(&block_id)
        .map(|block| block.summary.clone())
        .unwrap_or_default();
    if next == current.trim() {
        return RewriteOutcome::Failed {
            id: block_id,
            reason: "new summary is identical to the current one — nothing to do".to_string(),
        };
    }
    let prev_chars = current.chars().count();
    if let Some(block) = state.block_by_id_mut(&block_id) {
        block.previous_summary = Some(block.summary.clone());
        block.summary = next.clone();
    }
    RewriteOutcome::Ok {
        block_id,
        prev_chars,
        new_chars: next.chars().count(),
    }
}

pub fn mark_block_restored_inline(
    state: &mut CompressionState,
    block_id: &str,
) -> Option<(String, Option<String>, Option<String>)> {
    let existing = state.block_by_id(block_id)?.clone();
    if let Some(block) = state.block_by_id_mut(block_id) {
        block.restored_inline = true;
    }
    let start_ref = existing
        .direct_message_ids
        .iter()
        .filter_map(|id| state.message_refs.by_raw.get(id).cloned())
        .min_by_key(|reference| ref_to_index(reference).unwrap_or(usize::MAX));
    let end_ref = existing
        .direct_message_ids
        .iter()
        .filter_map(|id| state.message_refs.by_raw.get(id).cloned())
        .max_by_key(|reference| ref_to_index(reference).unwrap_or(0));
    Some((existing.block_id, start_ref, end_ref))
}

pub fn active_ancestor_ids(state: &CompressionState, block_id: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    visited.insert(block_id.to_string());
    let mut frontier = vec![block_id.to_string()];
    while !frontier.is_empty() {
        let mut next = Vec::new();
        for block in &state.blocks {
            if visited.contains(&block.block_id) {
                continue;
            }
            let touches = block
                .direct_block_ids
                .iter()
                .any(|id| frontier.iter().any(|front| front == id));
            if !touches {
                continue;
            }
            visited.insert(block.block_id.clone());
            if block.active {
                out.push(block.block_id.clone());
            }
            next.push(block.block_id.clone());
        }
        frontier = next;
    }
    out
}

pub fn tier_action_hint(config: &CompressConfig, state: &CompressionState) -> String {
    if !config.tiers_enabled {
        return String::new();
    }
    let live: Vec<&CompressionBlock> = state
        .active_blocks()
        .into_iter()
        .filter(|block| !block.retired)
        .collect();
    let t2: Vec<&CompressionBlock> = live.iter().copied().filter(|b| b.tier == 2).collect();
    if t2.len() >= config.tier3_trigger {
        return format!(
            " Tier condensation is actionable now: compress({{ content: \"{}–{} optional topic\\nsummary markdown...\" }}) merges those tier-2 blocks into one tier-3 block.",
            t2[0].block_id,
            t2[t2.len() - 1].block_id
        );
    }
    let t1: Vec<&CompressionBlock> = live.iter().copied().filter(|b| b.tier == 1).collect();
    if t1.len() >= config.tier2_trigger {
        return format!(
            " Tier distillation is actionable now: compress({{ content: \"{}–{} optional topic\\nsummary markdown...\" }}) merges those tier-1 blocks into one tier-2 block.",
            t1[0].block_id,
            t1[t1.len() - 1].block_id
        );
    }
    String::new()
}

fn output_tier_for_range(
    boundary_kind: &BoundaryKind,
    consumed_block_ids: &[String],
    state: &CompressionState,
    config: &CompressConfig,
) -> Result<u8, String> {
    if boundary_kind != &BoundaryKind::Block {
        return Ok(1);
    }
    let mut max_tier = 0u8;
    for id in consumed_block_ids {
        if let Some(block) = state.block_by_id(id) {
            max_tier = max_tier.max(block.tier);
        }
    }
    if max_tier == 2 {
        return Ok(3);
    }
    if max_tier >= 3 {
        return Err("cannot compress tier-3 blocks further — they are already the minimal index".to_string());
    }
    if !config.tiers_enabled {
        return Err("tier distillation is disabled in this profile".to_string());
    }
    Ok(2)
}

fn clone_reason(value: &str) -> String {
    value.to_string()
}

pub fn apply_compression(
    ranges: &[CompressRangeSpec],
    entries: &[Entry],
    state: &CompressionState,
    config: &CompressConfig,
) -> ApplyCompressionResult {
    let mut state = state.clone();
    assign_refs(entries, &mut state);
    let index_by_id = build_index_by_message_id(entries);
    let pair_extremes = build_tool_pair_extremes(entries);
    let mut protected_refs = compute_protected_refs(entries, &state, config);
    for id in crate::context::protected::entry_hard_protected_ids(entries, config) {
        if let Some(reference) = state.message_refs.by_raw.get(&id) {
            if reference.as_str() != BLOCKED_REF {
                protected_refs.insert(reference.clone());
            }
        }
    }
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    enum Resolution {
        Ok(ResolvedRange),
        Consumed(BoundaryError),
        Unknown(BoundaryError),
        Invalid(String),
    }

    let mut resolutions: Vec<Resolution> = Vec::new();
    let mut consumed_range_indices = Vec::new();
    for (range_index, spec) in ranges.iter().enumerate() {
        match resolve_boundaries(
            &spec.start_ref,
            &spec.end_ref,
            entries,
            &state,
            Some(&index_by_id),
        ) {
            Ok(resolved) => resolutions.push(Resolution::Ok(resolved)),
            Err(error) if error.kind == BoundaryErrorKind::Consumed => {
                consumed_range_indices.push(range_index);
                resolutions.push(Resolution::Consumed(error));
            }
            Err(error) if error.kind == BoundaryErrorKind::Unknown => {
                errors.push(range_error(spec, &error.message));
                resolutions.push(Resolution::Unknown(error));
            }
            Err(error) => {
                errors.push(range_error(spec, &error.message));
                resolutions.push(Resolution::Invalid(error.message));
            }
        }
    }

    let mut range_spans: Vec<(usize, usize, usize)> = Vec::new();
    for (range_index, resolution) in resolutions.iter().enumerate() {
        if let Resolution::Ok(resolved) = resolution {
            range_spans.push((range_index, resolved.start_index, resolved.end_index));
        }
    }
    range_spans.sort_by_key(|(_, start, end)| (*start, *end));
    let mut skip_ranges: HashSet<usize> = HashSet::new();
    let mut accepted_max: Option<usize> = None;
    for (range_index, start, end) in &range_spans {
        if let Some(max_index) = accepted_max {
            if *start <= max_index {
                skip_ranges.insert(*range_index);
                warnings.push(format!(
                    "Skipped range ({}..{}) — overlaps an earlier range in the batch; the earlier range takes precedence. Keep ranges disjoint.",
                    ranges[*range_index].start_ref, ranges[*range_index].end_ref
                ));
                continue;
            }
        }
        accepted_max = Some(match accepted_max {
            Some(max_index) => max_index.max(*end),
            None => *end,
        });
    }

    if config.min_compress_range > 0 && !ranges.is_empty() {
        let mut total_chars = 0usize;
        let mut has_block_boundary = false;
        let mut counted_ranges = 0usize;
        for (range_index, resolution) in resolutions.iter().enumerate() {
            if skip_ranges.contains(&range_index) {
                continue;
            }
            if let Resolution::Ok(resolved) = resolution {
                if resolved.boundary_kind == BoundaryKind::Block {
                    has_block_boundary = true;
                    continue;
                }
                counted_ranges += 1;
                for id in &resolved.message_ids {
                    let chars = entries
                        .iter()
                        .find(|entry| entry.id.as_str() == id)
                        .map(|entry| entry_text(entry).encode_utf16().count())
                        .unwrap_or(0);
                    total_chars += chars;
                }
            }
        }
        if !has_block_boundary && total_chars < config.min_compress_range && counted_ranges > 0 {
            let message = format!(
                "Total compressible content too small ({total_chars} chars across {counted_ranges} range(s), min {}). Combine more messages into your range(s) to meet the threshold.",
                config.min_compress_range
            );
            if errors.is_empty() {
                return ApplyCompressionResult {
                    state,
                    result: CompressResult {
                        blocks_created: 0,
                        tokens_compressed: 0,
                        errors: vec![message],
                        warnings: Vec::new(),
                        notes: Vec::new(),
                        noop: false,
                    },
                };
            }
            errors.push(message);
        }
    }

    let mut fold_candidates: Vec<usize> = Vec::new();
    for (range_index, resolution) in resolutions.iter().enumerate() {
        if skip_ranges.contains(&range_index) {
            continue;
        }
        if let Resolution::Ok(resolved) = resolution {
            if !resolved.message_ids.is_empty() || !resolved.nested_block_ids.is_empty() {
                fold_candidates.push(range_index);
            }
        }
    }
    let mut failure_kinds: HashSet<SummaryLengthKind> = HashSet::new();
    let mut length_failures: Vec<String> = Vec::new();
    if fold_candidates.len() == 1 {
        let spec = &ranges[fold_candidates[0]];
        if let Err((kind, message)) = validate_summary_length(spec, config, false) {
            failure_kinds.insert(kind);
            length_failures.push(range_error(spec, &message));
        }
    } else if fold_candidates.len() > 1 {
        for range_index in &fold_candidates {
            let spec = &ranges[*range_index];
            if let Err((kind, message)) = validate_summary_length(spec, config, true) {
                failure_kinds.insert(kind);
                length_failures.push(range_error(spec, &message));
            }
        }
        if config.min_summary_length > 0 {
            let total: usize = fold_candidates
                .iter()
                .map(|index| ranges[*index].summary.trim().chars().count())
                .sum();
            if total < config.min_summary_length {
                failure_kinds.insert(SummaryLengthKind::TooShort);
                length_failures.push(format!(
                    "Batch summary too short ({total} chars across {} ranges, min {}). The combined summaries must capture the compressed content's key information.",
                    fold_candidates.len(),
                    config.min_summary_length
                ));
            }
        }
    }
    let batch_floor_covered = fold_candidates.len() > 1;
    if !length_failures.is_empty() {
        return ApplyCompressionResult {
            state,
            result: CompressResult {
                blocks_created: 0,
                tokens_compressed: 0,
                errors: vec![format!(
                    "Batch rejected before folding any range — {} of {} requested range(s) failed summary-length validation: {}. Nothing was folded, so no prefix was rewritten. {}",
                    length_failures.len(),
                    ranges.len(),
                    length_failures.join(" | "),
                    length_remediation(&failure_kinds)
                )],
                warnings: Vec::new(),
                notes: Vec::new(),
                noop: false,
            },
        };
    }

    let pre_loop_state = state.clone();
    let pre_fold_block_ids: HashSet<String> =
        state.blocks.iter().map(|block| block.block_id.clone()).collect();
    let mut blocks_created = 0usize;
    let mut tokens_compressed = 0usize;
    let mut apply_errors: Vec<String> = Vec::new();
    let mut warnings_base = warnings.len();

    for (range_index, spec) in ranges.iter().enumerate() {
        if skip_ranges.contains(&range_index) {
            continue;
        }
        let resolution = &resolutions[range_index];
        let resolved = match resolution {
            Resolution::Ok(resolved) => resolved.clone(),
            Resolution::Consumed(error) => {
                warnings.push(format!(
                    "Skipped range ({}..{}) — already compressed: {}; nothing to compress.",
                    spec.start_ref, spec.end_ref, error.message
                ));
                continue;
            }
            Resolution::Unknown(_) | Resolution::Invalid(_) => continue,
        };
        warnings.extend(resolved.snapped_boundaries.clone());
        if let Some(note) = &resolved.reversed_note {
            notes.push(note.clone());
        }
        let effective_start_ref = resolved
            .effective_start_ref
            .clone()
            .unwrap_or_else(|| spec.start_ref.clone());
        let effective_end_ref = resolved
            .effective_end_ref
            .clone()
            .unwrap_or_else(|| spec.end_ref.clone());

        let pre_existing_coverage: HashSet<String> = state.covered_message_ids();
        let (adjusted_start, adjusted_end) = adjust_boundaries_for_tool_pairs(
            resolved.start_index,
            resolved.end_index,
            entries,
            Some(&pair_extremes),
        );
        let mut direct_ids: Vec<String> = Vec::new();
        for index in adjusted_start..=adjusted_end.min(entries.len().saturating_sub(1)) {
            let entry = &entries[index];
            if is_rendered_summary_entry(entry) {
                continue;
            }
            let raw = entry.id.as_str().to_string();
            let reference = state.message_refs.by_raw.get(&raw).cloned();
            if let Some(reference) = &reference {
                if protected_refs.contains(reference) {
                    continue;
                }
            }
            if pre_existing_coverage.contains(&raw) && resolved.boundary_kind != BoundaryKind::Block {
                continue;
            }
            if !direct_ids.contains(&raw) {
                direct_ids.push(raw);
            }
        }

        let mut consumed_block_ids: Vec<String> = Vec::new();
        for block in state.active_blocks() {
            let block_covered: HashSet<&String> =
                block.effective_message_ids.iter().collect();
            let intersects = direct_ids
                .iter()
                .any(|id| block_covered.contains(id));
            let summary_in_range = index_by_id
                .get(&summary_message_id(&block.block_id))
                .map(|index| *index >= resolved.start_index && *index <= resolved.end_index)
                .unwrap_or(false);
            let fully_inside_block_range = resolved.boundary_kind == BoundaryKind::Block
                && block_visible_in_range(block, &index_by_id, resolved.start_index, resolved.end_index);
            if fully_inside_block_range || summary_in_range || (intersects && resolved.boundary_kind == BoundaryKind::Block) {
                consumed_block_ids.push(block.block_id.clone());
                direct_ids.retain(|id| !block_covered.contains(id));
            }
        }
        consumed_block_ids.sort_by_key(|id| {
            id.trim_start_matches('b').parse::<usize>().unwrap_or(0)
        });
        consumed_block_ids.dedup();

        let retired_consumed: Vec<&String> = consumed_block_ids
            .iter()
            .filter(|id| {
                state
                    .block_by_id(id)
                    .map(|block| block.retired)
                    .unwrap_or(false)
            })
            .collect();
        if !retired_consumed.is_empty() {
            apply_errors.push(range_error(
                spec,
                &format!(
                    "would consume retired block(s) {} — their summaries are out of the resident view by explicit user decision. Re-target the range excluding them, or call acp_restore({{ blockId }}) first if they should be foldable again.",
                    retired_consumed
                        .iter()
                        .map(|id| id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
            continue;
        }

        let folded_set: HashSet<EntryId> =
            direct_ids.iter().map(|id| EntryId::new(id.clone())).collect();
        let invisible_ids: HashSet<EntryId> = pre_existing_coverage
            .iter()
            .map(|id| EntryId::new(id.clone()))
            .collect();
        let withdrawals = compute_integrity_withdrawals(
            entries,
            &folded_set,
            Some(&invisible_ids),
        );
        let withdrawn_ids: HashSet<String> = withdrawals
            .withdrawn
            .iter()
            .map(|id| id.as_str().to_string())
            .collect();
        let original_direct_len = direct_ids.len();
        direct_ids.retain(|id| !withdrawn_ids.contains(id));
        if original_direct_len > 0 && direct_ids.is_empty() && consumed_block_ids.is_empty() {
            warnings.push(format!(
                "Range {}..{} folded nothing — the integrity gate keeps every visible tool call's reasoning run and its results together, and folding this range would split that turn at the protected-zone boundary, so the range was withdrawn in full instead of split. Nothing failed; do not resend this range as-is — it cannot fold until the whole turn ages out of the protected zone.",
                spec.start_ref, spec.end_ref
            ));
            continue;
        }
        if direct_ids.is_empty() && consumed_block_ids.is_empty() {
            warnings.push(format!(
                "Range {}..{} folded nothing — all of its content is protected or filtered (protected tool calls/results, media, or the recent-message zone), which always stays visible. Nothing failed; do not resend this range.",
                spec.start_ref, spec.end_ref
            ));
            continue;
        }
        if batch_floor_covered {
            // 批量摘要下限已在批次级验证，此处仅保留空/超长校验。
            if let Err((_, message)) = validate_summary_length(spec, config, true) {
                apply_errors.push(range_error(spec, &message));
                continue;
            }
        } else if let Err((_, message)) = validate_summary_length(spec, config, false) {
            apply_errors.push(range_error(spec, &message));
            continue;
        }

        let output_tier = match output_tier_for_range(
            &resolved.boundary_kind,
            &consumed_block_ids,
            &state,
            config,
        ) {
            Ok(tier) => tier,
            Err(message) => {
                apply_errors.push(range_error(spec, &message));
                continue;
            }
        };

        let mut compressed_tokens = 0usize;
        for id in &direct_ids {
            if let Some(entry) = entries.iter().find(|entry| entry.id.as_str() == id) {
                compressed_tokens += estimate_entry_tokens(entry);
            }
        }
        for consumed_id in &consumed_block_ids {
            if let Some(block) = state.block_by_id(consumed_id) {
                compressed_tokens += estimate_text_tokens(&block.summary);
            }
        }

        let effective_message_ids = {
            let mut ids = direct_ids.clone();
            for consumed_id in &consumed_block_ids {
                if let Some(block) = state.block_by_id(consumed_id) {
                    for id in &block.effective_message_ids {
                        if !ids.contains(id) {
                            ids.push(id.clone());
                        }
                    }
                }
            }
            ids
        };

        let block_id = state.allocate_block_id();
        let run_id = state.allocate_run_id();
        let block = CompressionBlock {
            block_id: block_id.clone(),
            run_id,
            tier: output_tier,
            topic: spec.topic.clone(),
            summary: spec.summary.clone(),
            direct_message_ids: direct_ids.clone(),
            effective_message_ids,
            direct_block_ids: consumed_block_ids.clone(),
            compressed_tokens,
            survived_count: 0,
            generation: BlockGeneration::Young,
            active: true,
            retired: false,
            restored_inline: false,
            previous_summary: None,
            compress_call_id: spec.compress_call_id.clone(),
            start_ref: Some(normalize_ref_text(&effective_start_ref)),
            end_ref: Some(normalize_ref_text(&effective_end_ref)),
        };
        state.blocks.push(block);
        for consumed_id in &consumed_block_ids {
            if let Some(block) = state.block_by_id_mut(consumed_id) {
                block.active = false;
            }
        }
        blocks_created += 1;
        tokens_compressed += compressed_tokens;
    }

    if !apply_errors.is_empty() {
        return ApplyCompressionResult {
            state: pre_loop_state,
            result: CompressResult {
                blocks_created: 0,
                tokens_compressed: 0,
                errors: vec![format!(
                    "Batch rejected before folding any range — {} of {} requested range(s) failed during application: {}. Nothing was folded, so no prefix was rewritten. Fix or drop the offending range(s), then resend the whole batch.",
                    apply_errors.len(),
                    ranges.len(),
                    apply_errors.join(" | ")
                )],
                warnings: warnings[..warnings_base].to_vec(),
                notes: Vec::new(),
                noop: false,
            },
        };
    }

    state.stats.compression_count += blocks_created;
    state.stats.tokens_compressed += tokens_compressed;

    if blocks_created > 0 {
        let pre_ids = pre_fold_block_ids.clone();
        let distilled = state
            .blocks
            .iter()
            .any(|block| !pre_ids.contains(&block.block_id) && block.tier > 1);
        state.nudge.last_per_message_tokens = 0;
        state.nudge.last_shown_tokens = 0;
        state.nudge.last_shown_by_tier = [0; 4];
        state.nudge.absorbed_debt = 0;
        state.nudge.absorb_count = 0;
        let fire_pending = state.nudge.last_t1_fire_pending.take();
        if distilled {
            state.nudge.t1_harvest_stall = false;
        } else if let Some(pending) = fire_pending {
            if pending > 0 {
                state.nudge.t1_harvest_stall = (tokens_compressed as f64) < 0.5 * pending as f64;
            }
        }
        state.orphan_clean_since_fold = 0;
        state.terminal_streak = 0;
        state.emergency_truncate_latch.clear();
    }

    if blocks_created > 0 {
        let mut fold_min_ref: Option<usize> = None;
        for block in &state.blocks {
            if pre_fold_block_ids.contains(&block.block_id) {
                continue;
            }
            for id in &block.effective_message_ids {
                if let Some(reference) = state.message_refs.by_raw.get(id) {
                    if let Some(num) = ref_num(Some(reference.as_str())) {
                        fold_min_ref = Some(match fold_min_ref {
                            Some(current) => current.min(num),
                            None => num,
                        });
                    }
                }
            }
        }
        if let Some(min_ref) = fold_min_ref {
            state.pending_orphan_sweep_min_ref = Some(match state.pending_orphan_sweep_min_ref {
                Some(current) => current.min(min_ref),
                None => min_ref,
            });
        }
    }

    let noop = blocks_created == 0 && errors.is_empty();
    ApplyCompressionResult {
        state,
        result: CompressResult {
            blocks_created,
            tokens_compressed,
            errors,
            warnings,
            notes,
            noop,
        },
    }
}

pub fn search_blocks<'a>(
    query: &str,
    state: &'a CompressionState,
) -> Vec<&'a CompressionBlock> {
    let terms: Vec<String> = query
        .to_lowercase()
        .split_whitespace()
        .filter(|term| !term.is_empty())
        .map(|term| term.to_string())
        .collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(usize, &CompressionBlock)> = state
        .active_blocks()
        .into_iter()
        .map(|block| {
            let haystack = format!(
                "{}\n{}",
                block.topic.clone().unwrap_or_default(),
                block.summary
            )
            .to_lowercase();
            let mut score = 0usize;
            for term in &terms {
                let occurrences = haystack.matches(term.as_str()).count();
                score += occurrences;
            }
            (score, block)
        })
        .filter(|(score, _)| *score > 0)
        .collect();
    scored.sort_by(|left, right| right.0.cmp(&left.0));
    scored.into_iter().map(|(_, block)| block).collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct AcpStatus {
    pub token_count: usize,
    pub model_context_limit: usize,
    pub context_usage: f64,
    pub active_blocks: usize,
    pub total_blocks: usize,
    pub tokens_compressed: usize,
    pub blocks: Vec<BlockStatus>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlockStatus {
    pub block_id: String,
    pub tier: u8,
    pub active: bool,
    pub retired: bool,
    pub topic: Option<String>,
    pub summary_chars: usize,
    pub compressed_tokens: usize,
    pub effective_messages: usize,
}

pub fn status_report(
    state: &CompressionState,
    token_count: usize,
    config: &CompressConfig,
) -> AcpStatus {
    let active = state.active_blocks();
    let usage = if config.model_context_limit > 0 {
        token_count as f64 / config.model_context_limit as f64
    } else {
        0.0
    };
    let blocks = state
        .blocks
        .iter()
        .map(|block| BlockStatus {
            block_id: block.block_id.clone(),
            tier: block.tier,
            active: block.active,
            retired: block.retired,
            topic: block.topic.clone(),
            summary_chars: block.summary.chars().count(),
            compressed_tokens: block.compressed_tokens,
            effective_messages: block.effective_message_ids.len(),
        })
        .collect();
    AcpStatus {
        token_count,
        model_context_limit: config.model_context_limit,
        context_usage: usage,
        active_blocks: active.len(),
        total_blocks: state.blocks.len(),
        tokens_compressed: state.stats.tokens_compressed,
        blocks,
    }
}

pub fn block_to_fold_group(block: &CompressionBlock) -> FoldGroup {
    let mut sources: Vec<FoldSource> = block
        .direct_message_ids
        .iter()
        .map(|id| FoldSource::Entry(EntryId::new(id.clone())))
        .collect();
    for block_id in &block.direct_block_ids {
        sources.push(FoldSource::Group(FoldId::new(block_id.clone())));
    }
    let summary_entry = summary_entry_for_block(block);
    FoldGroup {
        id: FoldId::new(block.block_id.clone()),
        sources,
        effective_entries: block
            .effective_message_ids
            .iter()
            .map(|id| EntryId::new(id.clone()))
            .collect(),
        summary: summary_entry,
        producer: SummaryProducer::Model,
        anchor_seq: 0,
    }
}

pub fn apply_fold_groups_for_replay(
    blocks: &[CompressionBlock],
) -> CompressionState {
    let mut state = CompressionState::default();
    for block in blocks {
        state.blocks.push(block.clone());
        if let Ok(num) = block.block_id.trim_start_matches('b').parse::<u64>() {
            state.next_block_id = state.next_block_id.max(num + 1);
        }
        if let Ok(num) = block.run_id.trim_start_matches('r').parse::<u64>() {
            state.next_run_id = state.next_run_id.max(num + 1);
        }
        for id in &block.effective_message_ids {
            state.message_refs.by_raw.insert(id.clone(), String::new());
        }
    }
    state
}

pub fn involved_call_ids(entries: &[Entry]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for entry in entries {
        if let Content::Parts(parts) = &entry.content {
            for part in parts {
                if let Part::ToolCall { id, name, .. } = part {
                    map.insert(id.clone(), name.clone());
                }
            }
        }
    }
    map
}

pub fn clone_reason_str(value: &str) -> String {
    clone_reason(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::entry::{EntryDraft, Origin, RenderRole};

    fn make_entry(id: &str, kind: EntryKind, text: &str) -> Entry {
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

    fn make_assistant_with_tools(id: &str, call_ids: &[&str]) -> Entry {
        let parts: Vec<Part> = call_ids
            .iter()
            .map(|call_id| Part::ToolCall {
                id: (*call_id).to_string(),
                name: "search".to_string(),
                arguments: "{}".to_string(),
            })
            .collect();
        Entry {
            id: EntryId::new(id),
            kind: EntryKind::Assistant,
            role: RenderRole::Assistant,
            content: Content::Parts(parts),
            tags: Vec::new(),
            origin: Origin::Scene,
            created_seq: 1,
            tokens_est: 1,
        }
    }

    fn make_tool_result(id: &str, call_id: &str, text: &str) -> Entry {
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
            tokens_est: estimate_text_tokens(text),
        }
    }

    fn tiny_config() -> CompressConfig {
        CompressConfig {
            min_compress_range: 0,
            min_summary_length: 1,
            max_summary_length: 1000,
            preserve_recent_messages: 0,
            preserve_recent_tokens: 0,
            ..CompressConfig::default()
        }
    }

    fn init_state(entries: &[Entry]) -> CompressionState {
        let mut state = CompressionState::default();
        assign_refs(entries, &mut state);
        state
    }

    #[test]
    fn folds_range_and_decompresses_one_tier() {
        let entries = vec![
            make_entry("a", EntryKind::ToolResult, "alpha content"),
            make_entry("b", EntryKind::ToolResult, "beta content"),
            make_entry("c", EntryKind::ToolResult, "gamma content"),
        ];
        let state = init_state(&entries);
        let config = tiny_config();
        let ranges = vec![CompressRangeSpec {
            start_ref: "m00001".into(),
            end_ref: "m00002".into(),
            summary: "summary of alpha and beta".into(),
            topic: Some("work".into()),
            compress_call_id: None,
            summary_max_chars: None,
        }];
        let applied = apply_compression(&ranges, &entries, &state, &config);
        assert_eq!(applied.result.errors, Vec::<String>::new());
        assert_eq!(applied.result.blocks_created, 1);
        let block = &applied.state.blocks[0];
        assert_eq!(block.tier, 1);
        assert_eq!(block.direct_message_ids, vec!["a", "b"]);
        let collected = collect_block_content(&applied.state, block, &entries, false);
        assert!(collected.text.contains("alpha content"));
        assert_eq!(collected.count, 2);
    }

    #[test]
    fn tier2_distills_tier1_and_decompress_returns_child_summary() {
        let entries = vec![
            make_entry("a", EntryKind::ToolResult, "alpha"),
            make_entry("b", EntryKind::ToolResult, "beta"),
        ];
        let state = init_state(&entries);
        let config = tiny_config();
        let first = apply_compression(
            &[CompressRangeSpec {
                start_ref: "m00001".into(),
                end_ref: "m00001".into(),
                summary: "t1 summary".into(),
                topic: None,
                compress_call_id: None,
                summary_max_chars: None,
            }],
            &entries,
            &state,
            &config,
        );
        assert_eq!(first.result.blocks_created, 1);
        let second_entries = entries.clone();
        let second = apply_compression(
            &[CompressRangeSpec {
                start_ref: "b1".into(),
                end_ref: "b1".into(),
                summary: "t2 distilled summary".into(),
                topic: None,
                compress_call_id: None,
                summary_max_chars: None,
            }],
            &second_entries,
            &first.state,
            &config,
        );
        assert_eq!(second.result.errors, Vec::<String>::new());
        assert_eq!(second.result.blocks_created, 1);
        let t2 = second.state.blocks.iter().find(|b| b.tier == 2).unwrap();
        assert_eq!(t2.direct_block_ids, vec!["b1"]);
        let child = second.state.block_by_id("b1").unwrap();
        assert!(!child.active);
        let collected = collect_block_content(&second.state, t2, &entries, false);
        assert!(collected.text.contains("t1 summary"));
    }

    #[test]
    fn compress_expands_tool_pairs_and_integrity_withdraws_split_turns() {
        let entries = vec![
            make_entry("u", EntryKind::User, "question"),
            make_assistant_with_tools("a", &["c1"]),
            make_tool_result("r1", "c1", "result"),
        ];
        let state = init_state(&entries);
        let config = CompressConfig {
            preserve_recent_messages: 0,
            ..tiny_config()
        };
        let expanded = apply_compression(
            &[CompressRangeSpec {
                start_ref: "m00002".into(),
                end_ref: "m00002".into(),
                summary: "only the call, not its result".into(),
                topic: None,
                compress_call_id: None,
                summary_max_chars: None,
            }],
            &entries,
            &state,
            &config,
        );
        assert_eq!(expanded.result.blocks_created, 1);
        let block = &expanded.state.blocks[0];
        assert!(block.direct_message_ids.contains(&"a".to_string()));
        assert!(block.direct_message_ids.contains(&"r1".to_string()));

        let protected_config = CompressConfig {
            preserve_recent_messages: 1,
            ..tiny_config()
        };
        let withdrawn = apply_compression(
            &[CompressRangeSpec {
                start_ref: "m00002".into(),
                end_ref: "m00003".into(),
                summary: "tries to fold call while result is protected".into(),
                topic: None,
                compress_call_id: None,
                summary_max_chars: None,
            }],
            &entries,
            &state,
            &protected_config,
        );
        assert_eq!(withdrawn.result.blocks_created, 0);
        assert!(withdrawn.state.blocks.is_empty());
        assert!(!withdrawn.result.warnings.is_empty());
    }

    #[test]
    fn compressed_range_cannot_be_recompressed_as_plain_messages() {
        let entries = vec![
            make_entry("a", EntryKind::ToolResult, "alpha"),
            make_entry("b", EntryKind::ToolResult, "beta"),
        ];
        let state = init_state(&entries);
        let config = tiny_config();
        let first = apply_compression(
            &[CompressRangeSpec {
                start_ref: "m00001".into(),
                end_ref: "m00002".into(),
                summary: "first summary".into(),
                topic: None,
                compress_call_id: None,
                summary_max_chars: None,
            }],
            &entries,
            &state,
            &config,
        );
        let second = apply_compression(
            &[CompressRangeSpec {
                start_ref: "m00001".into(),
                end_ref: "m00002".into(),
                summary: "second summary".into(),
                topic: None,
                compress_call_id: None,
                summary_max_chars: None,
            }],
            &entries,
            &first.state,
            &config,
        );
        assert_eq!(second.result.blocks_created, 0);
        assert!(second.result.noop);
        assert!(!second.result.warnings.is_empty());
    }

    #[test]
    fn summary_length_rules_reject_empty_and_too_long() {
        let spec = CompressRangeSpec {
            start_ref: "m00001".into(),
            end_ref: "m00001".into(),
            summary: "   ".into(),
            topic: None,
            compress_call_id: None,
            summary_max_chars: None,
        };
        let config = tiny_config();
        assert!(matches!(
            validate_summary_length(&spec, &config, false),
            Err((SummaryLengthKind::Empty, _))
        ));
        let too_long = CompressRangeSpec {
            summary: "x".repeat(2000),
            ..spec
        };
        assert!(matches!(
            validate_summary_length(&too_long, &config, false),
            Err((SummaryLengthKind::TooLong, _))
        ));
    }

    #[test]
    fn retire_restore_rewrite_roundtrip() {
        let entries = vec![make_entry("a", EntryKind::ToolResult, "alpha")];
        let state = init_state(&entries);
        let mut state = apply_compression(
            &[CompressRangeSpec {
                start_ref: "m00001".into(),
                end_ref: "m00001".into(),
                summary: "initial summary".into(),
                topic: None,
                compress_call_id: None,
                summary_max_chars: None,
            }],
            &entries,
            &state,
            &tiny_config(),
        )
        .state;
        let retired = retire_blocks(&mut state, &["b1".to_string()]);
        assert_eq!(retired.applied, vec!["b1"]);
        assert!(state.block_by_id("b1").unwrap().retired);
        let restored = restore_blocks(&mut state, &["b1".to_string()]);
        assert_eq!(restored.applied, vec!["b1"]);
        assert!(!state.block_by_id("b1").unwrap().retired);
        let rewritten = rewrite_block_summary(&mut state, "b1", "shorter");
        match rewritten {
            RewriteOutcome::Ok {
                block_id,
                prev_chars,
                new_chars,
            } => {
                assert_eq!(block_id, "b1");
                assert!(prev_chars > new_chars);
            }
            RewriteOutcome::Failed { .. } => panic!("rewrite should succeed"),
        }
        let block = state.block_by_id("b1").unwrap();
        assert_eq!(block.summary, "shorter");
        assert_eq!(block.previous_summary.as_deref(), Some("initial summary"));
    }

    #[test]
    fn boundary_resolution_normalizes_reversed_refs_and_clamps_phantom_end() {
        let entries = vec![
            make_entry("a", EntryKind::ToolResult, "alpha"),
            make_entry("b", EntryKind::ToolResult, "beta"),
        ];
        let state = init_state(&entries);
        let reversed = resolve_boundaries("m00002", "m00001", &entries, &state, None).unwrap();
        assert_eq!((reversed.start_index, reversed.end_index), (0, 1));
        assert!(reversed.reversed_note.is_some());
        let clamped = resolve_boundaries("m00001", "m00099", &entries, &state, None).unwrap();
        assert_eq!((clamped.start_index, clamped.end_index), (0, 1));
        assert_eq!(clamped.effective_end_ref.as_deref(), Some("m00002"));
    }

    #[test]
    fn search_and_status_report_blocks() {
        let entries = vec![
            make_entry("a", EntryKind::ToolResult, "attention matrix multiplication"),
            make_entry("b", EntryKind::ToolResult, "other"),
        ];
        let state = init_state(&entries);
        let applied = apply_compression(
            &[CompressRangeSpec {
                start_ref: "m00001".into(),
                end_ref: "m00002".into(),
                summary: "attention requires matrix multiplication".into(),
                topic: Some("attention".into()),
                compress_call_id: Some("call-1".into()),
                summary_max_chars: None,
            }],
            &entries,
            &state,
            &tiny_config(),
        );
        let hits = search_blocks("matrix multiplication", &applied.state);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].block_id, "b1");
        let report = status_report(&applied.state, 100, &tiny_config());
        assert_eq!(report.active_blocks, 1);
        assert_eq!(report.blocks.len(), 1);
        let fold = block_to_fold_group(&applied.state.blocks[0]);
        assert_eq!(fold.id.as_str(), "b1");
        let _ = EntryDraft::text(EntryKind::User, "unused");
    }
}
