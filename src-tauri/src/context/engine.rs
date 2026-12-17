use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::context::budget::{estimate_content_tokens, estimate_text_tokens, Calibration, Usage};
use crate::context::compress::{
    assign_refs, block_to_fold_group, deactivate_block, search_blocks, summary_message_id,
    BlockGeneration, CompressConfig, CompressionState, EmergencyTruncateLatchEntry,
    BLOCKED_REF, MAX_TRUNCATE_LATCH,
};
use crate::context::compress_tools::{context_tool_definitions_for, execute_context_tool_with_call};
use crate::context::entry::{
    clip_chars, Content, Entry, EntryDraft, EntryId, EntryKind, Origin, RenderRole, Tag,
};
use crate::context::fold::{
    anchor_seq_for, collect_effective, fold_view, FoldGroup, FoldId, FoldSource, SummaryProducer,
};
use crate::context::invariant::verify_entries_integrity;
use crate::context::journal::{ContextOp, ExpireMode, JournalStore};
use crate::context::nudge::{
    decide_nudge, render_nudge_text, stamp_nudge_state, NudgeDecision, NudgePromptSections,
};
use crate::context::policy::{ContextProfile, KeepRule, PinRule};
use crate::context::prune::{hide_consumed_compress_calls, prune_entries, PruneOptions};
use crate::context::render::{render_entry, RenderMessage};
use crate::context::search::{search_folded, SessionHit};
use crate::context::truncate_tools::{
    apply_replacements, truncate_large_tool_outputs, TruncateOptions,
};
use crate::context::ContextError;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverflowAction {
    Compress {
        block_ids: Vec<String>,
        sources: usize,
    },
    Absorb {
        records: usize,
    },
    Truncate {
        entries: Vec<EntryId>,
        saved_tokens: usize,
    },
    Nudge {
        tier: Option<u8>,
        reason: String,
    },
    Withdraw {
        block_ids: Vec<String>,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextReport {
    pub profile: &'static str,
    pub max_tokens: usize,
    pub limit: usize,
    pub overhead_tokens: usize,
    pub estimated_tokens: usize,
    pub raw_estimated_tokens: usize,
    pub over_budget: bool,
    pub over_budget_pinned: bool,
    pub pinned: Vec<EntryId>,
    pub kept: Vec<EntryId>,
    pub rendered: usize,
    pub actions: Vec<OverflowAction>,
    pub calibration_ratio: Option<f64>,
    pub context_usage: f64,
    pub nudge_tier: Option<u8>,
    pub nudge_reason: Option<String>,
    pub notices: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreparedContext {
    pub messages: Vec<RenderMessage>,
    pub report: ContextReport,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextToolOutcome {
    pub ok: bool,
    pub content: String,
    pub blocks_created: usize,
}

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    note_slots: HashMap<String, EntryId>,
    fold_groups: Vec<FoldGroup>,
    restored: HashSet<FoldId>,
    expired: Vec<EntryId>,
    next_entry_num: u64,
    next_seq: u64,
    next_fold_num: u64,
    calibration: Calibration,
    compression: CompressionState,
}

#[derive(Clone)]
struct RenderItem {
    entry: Entry,
    seq: u64,
    is_summary: bool,
}

pub struct ContextHandle {
    profile: ContextProfile,
    store: Box<dyn JournalStore>,
    state: State,
    last_raw_estimate: usize,
    reported_blocks: HashSet<String>,
    reported_absorbs: usize,
}

impl ContextHandle {
    pub fn new(
        profile: ContextProfile,
        mut store: Box<dyn JournalStore>,
    ) -> Result<Self, ContextError> {
        let ops = store.load()?;
        let snapshot = store.load_compression_state()?;
        let mut handle = Self {
            profile,
            store,
            state: State::default(),
            last_raw_estimate: 0,
            reported_blocks: HashSet::new(),
            reported_absorbs: 0,
        };
        for op in ops {
            handle.apply(op)?;
        }
        if let Some(state) = snapshot {
            handle.state.compression = state;
        } else {
            let config = handle.profile.compression.config.clone();
            let (rebuilt, _) = crate::context::prune::rebuild_compression_state(
                &CompressionState::default(),
                &handle.state.entries,
                &config,
            );
            handle.state.compression = rebuilt;
        }
        Ok(handle)
    }

    pub fn in_memory(profile: ContextProfile) -> Result<Self, ContextError> {
        Self::new(profile, Box::new(crate::context::journal::MemoryJournal::new()))
    }

    pub fn profile(&self) -> &ContextProfile {
        &self.profile
    }

    pub fn compression_state(&self) -> &CompressionState {
        &self.state.compression
    }

    pub fn compression_config(&self) -> &CompressConfig {
        &self.profile.compression.config
    }

    pub fn context_tool_definitions(&self) -> Vec<Value> {
        if !self.profile.compression.tools_enabled {
            return Vec::new();
        }
        context_tool_definitions_for(&self.profile.compression.config)
    }

    pub fn entries(&self) -> &[Entry] {
        &self.state.entries
    }

    pub fn fold_groups(&self) -> &[FoldGroup] {
        &self.state.fold_groups
    }

    pub fn journal_ops(&self) -> Result<Vec<ContextOp>, ContextError> {
        self.store.load()
    }

    pub fn append(&mut self, draft: EntryDraft) -> Result<EntryId, ContextError> {
        let (id, seq) = self.alloc_entry();
        let tokens_est = estimate_content_tokens(&draft.content);
        let entry = Entry {
            id: id.clone(),
            kind: draft.kind,
            role: draft.role,
            content: draft.content,
            tags: draft.tags,
            origin: draft.origin,
            created_seq: seq,
            tokens_est,
        };
        self.push_op(ContextOp::Append { entry })?;
        Ok(id)
    }

    pub fn update_note(
        &mut self,
        slot: impl Into<String>,
        text: impl Into<String>,
    ) -> Result<EntryId, ContextError> {
        let slot = slot.into();
        let text = text.into();
        self.push_op(ContextOp::UpdateNote {
            slot: slot.clone(),
            text,
        })?;
        self.state
            .note_slots
            .get(&slot)
            .cloned()
            .ok_or_else(|| ContextError::EntryNotFound(format!("note slot {slot}")))
    }

    pub fn fold_summary(
        &mut self,
        sources: Vec<FoldSource>,
        summary_text: impl Into<String>,
        producer: SummaryProducer,
    ) -> Result<FoldId, ContextError> {
        if sources.is_empty() {
            return Err(ContextError::EmptyFold);
        }
        let effective = collect_effective(
            &sources,
            &self.state.entries,
            &self.state.fold_groups,
            &self.state.restored,
        )
        .map_err(ContextError::InvalidFold)?;
        let anchor_seq = anchor_seq_for(&effective, &self.state.entries)
            .ok_or_else(|| ContextError::InvalidFold("empty effective entries".to_string()))?;
        let fold_id = self.alloc_fold_id();
        let (summary_id, summary_seq) = self.alloc_entry();
        let summary_text = summary_text.into();
        let summary = Entry {
            id: summary_id,
            kind: EntryKind::Summary,
            role: RenderRole::System,
            tokens_est: estimate_text_tokens(&summary_text),
            content: Content::Text(summary_text),
            tags: vec![Tag::new("summary")],
            origin: match producer {
                SummaryProducer::Machine => Origin::Machine,
                SummaryProducer::Model => Origin::Model,
            },
            created_seq: summary_seq,
        };
        let group = FoldGroup {
            id: fold_id.clone(),
            sources,
            effective_entries: effective,
            summary,
            producer,
            anchor_seq,
        };
        self.push_op(ContextOp::Fold { group })?;
        Ok(fold_id)
    }

    pub fn restore(&mut self, group: &FoldId) -> Result<(), ContextError> {
        if !self.state.fold_groups.iter().any(|item| &item.id == group) {
            return Err(ContextError::UnknownFold(group.to_string()));
        }
        self.push_op(ContextOp::Restore {
            group: group.clone(),
        })
    }

    pub fn expire(&mut self, entries: Vec<EntryId>, mode: ExpireMode) -> Result<(), ContextError> {
        for entry_id in &entries {
            if !self.state.entries.iter().any(|entry| &entry.id == entry_id) {
                return Err(ContextError::EntryNotFound(entry_id.to_string()));
            }
        }
        if entries.is_empty() {
            return Ok(());
        }
        self.push_op(ContextOp::Expire { entries, mode })
    }

    pub fn commit_usage(&mut self, usage: Usage) {
        self.state.calibration.record(usage, self.last_raw_estimate);
        if usage.prompt_tokens > 0 {
            self.state
                .compression
                .cache_samples
                .push(crate::context::compress::CacheSample {
                    prompt_tokens: usage.prompt_tokens,
                    cached_tokens: usage.cached_tokens,
                    completion_tokens: usage.completion_tokens,
                    total_tokens: usage.total_tokens,
                });
            let _ = self.store.save_compression_state(&self.state.compression);
        }
    }

    pub fn search_session(&self, query: &str) -> Vec<SessionHit> {
        let view = fold_view(&self.state.fold_groups, &self.state.restored);
        let expired: HashSet<EntryId> = self.state.expired.iter().cloned().collect();
        let truncations = HashMap::new();
        let mut hits = search_folded(&self.state.entries, &view, &expired, &truncations, query);
        for block in search_blocks(query, &self.state.compression) {
            hits.push(SessionHit {
                entry_id: EntryId::new(summary_message_id(&block.block_id)),
                fold_id: Some(FoldId::new(block.block_id.clone())),
                score: 1,
                snippet: block.summary.chars().take(120).collect(),
                tags: vec![Tag::new("summary")],
                created_seq: 0,
            });
        }
        hits
    }

    pub fn execute_context_tool(
        &mut self,
        tool_name: &str,
        arguments_json: &str,
        call_id: Option<&str>,
    ) -> Result<Option<ContextToolOutcome>, ContextError> {
        let config = self.profile.compression.config.clone();
        if !self.profile.compression.tools_enabled
            || !crate::context::compress_tools::is_context_tool_name_for(tool_name, &config)
        {
            return Ok(None);
        }
        assign_refs(&self.state.entries, &mut self.state.compression);
        let token_count = self
            .last_raw_estimate
            .max(self.estimate_entries_tokens() + self.profile.budget.overhead_tokens);
        let previous_ids: HashSet<String> = self
            .state
            .compression
            .blocks
            .iter()
            .map(|block| block.block_id.clone())
            .collect();
        let Some(execution) = execute_context_tool_with_call(
            tool_name,
            arguments_json,
            call_id,
            &self.state.entries,
            &self.state.compression,
            &config,
            token_count,
        ) else {
            return Ok(None);
        };
        let ok = execution.ok;
        self.state.compression = execution.state;
        let mut blocks_created = 0usize;
        let new_blocks: Vec<_> = self
            .state
            .compression
            .blocks
            .iter()
            .filter(|block| !previous_ids.contains(&block.block_id))
            .cloned()
            .collect();
        for block in new_blocks {
            blocks_created += 1;
            let group = block_to_fold_group(&block);
            self.push_op(ContextOp::Fold { group })?;
        }
        self.store.save_compression_state(&self.state.compression)?;
        Ok(Some(ContextToolOutcome {
            ok,
            content: execution.output.to_string(),
            blocks_created,
        }))
    }

    pub fn prepare(&mut self) -> Result<PreparedContext, ContextError> {
        let limit = self.profile.budget.limit();
        let overhead = self.profile.budget.overhead_tokens;
        let config = self.profile.compression.config.clone();
        let compression_on = self.profile.compression.tools_enabled
            || self.profile.compression.nudge_enabled
            || self.profile.compression.emergency.enabled
            || config.model_context_limit > 0;

        let mut actions: Vec<OverflowAction> = Vec::new();
        let mut notices: Vec<String> = Vec::new();

        if compression_on {
            assign_refs(&self.state.entries, &mut self.state.compression);
            let promotion = config.promotion_threshold;
            for block in self
                .state
                .compression
                .blocks
                .iter_mut()
                .filter(|block| block.active)
            {
                block.survived_count = block.survived_count.saturating_add(1);
                if block.survived_count >= promotion {
                    block.generation = BlockGeneration::Old;
                }
            }
        }

        let mut visible = self.project_visible(compression_on, &config, &mut actions);
        let mut withdrawal_guard = 0usize;
        while let Err(error) = verify_entries_integrity(&visible) {
            let active: Vec<String> = self
                .state
                .compression
                .blocks
                .iter()
                .filter(|block| block.active)
                .map(|block| block.block_id.clone())
                .collect();
            if active.is_empty() || withdrawal_guard >= active.len() {
                return Err(ContextError::InvalidFold(format!(
                    "出站配对完整性校验失败: {error}"
                )));
            }
            let victim = active.last().cloned().unwrap_or_default();
            self.state.compression =
                deactivate_block(&self.state.compression, &[victim.clone()], false);
            notices.push(format!("出站配对校验失败，已撤回压缩块 {victim}: {error}"));
            actions.push(OverflowAction::Withdraw {
                block_ids: vec![victim],
                reason: error,
            });
            visible = self.project_visible(compression_on, &config, &mut actions);
            withdrawal_guard += 1;
        }

        let emergency_enabled = self.profile.compression.emergency.enabled && compression_on;
        let model_limit = if config.model_context_limit > 0 {
            config.model_context_limit
        } else {
            limit
        };
        let mut stored_latch_len = 0usize;
        let mut latch_live: Vec<EmergencyTruncateLatchEntry> = Vec::new();
        if emergency_enabled {
            let stored = self.state.compression.emergency_truncate_latch.clone();
            stored_latch_len = stored.len();
            let live_refs: HashSet<String> = visible
                .iter()
                .filter_map(|entry| {
                    self.state
                        .compression
                        .message_refs
                        .by_raw
                        .get(entry.id.as_str())
                        .cloned()
                })
                .filter(|reference| reference != BLOCKED_REF)
                .collect();
            latch_live = stored
                .into_iter()
                .filter(|entry| live_refs.contains(entry.reference.as_str()))
                .collect();
            if !latch_live.is_empty() {
                let visible_ids: HashSet<&str> =
                    visible.iter().map(|entry| entry.id.as_str()).collect();
                let mut replacements: HashMap<EntryId, String> = HashMap::new();
                for clip in &latch_live {
                    if let Some(raw) = self
                        .state
                        .compression
                        .message_refs
                        .by_ref
                        .get(&clip.reference)
                    {
                        if visible_ids.contains(raw.as_str()) {
                            replacements.insert(EntryId::new(raw.clone()), clip.text.clone());
                        }
                    }
                }
                if !replacements.is_empty() {
                    visible = apply_replacements(&visible, &replacements);
                }
            }
        }

        let (mut raw_total, mut calibrated) = self.estimate_visible(&visible, overhead);
        let absorb_token_count = calibrated;

        let mut nudge_decision: Option<NudgeDecision> = None;
        if self.profile.compression.nudge_enabled
            && compression_on
            && config.model_context_limit > 0
        {
            let decision = decide_nudge(
                &visible,
                &mut self.state.compression,
                &config,
                calibrated,
                true,
            );
            stamp_nudge_state(&mut self.state.compression, &decision, calibrated);
            if decision.should_inject {
                actions.push(OverflowAction::Nudge {
                    tier: decision.tier,
                    reason: decision.reason.clone(),
                });
                nudge_decision = Some(decision);
            }
        }

        let absorb_prompts = if compression_on {
            crate::context::absorb::absorb_prompts_for_visible(
                &visible,
                &self.state.compression,
                &config,
                absorb_token_count,
            )
        } else {
            HashMap::new()
        };

        if emergency_enabled {
            let emergency = &self.profile.compression.emergency;
            let threshold = if emergency.threshold_ratio > 0.0 {
                emergency.threshold_ratio
            } else {
                config.truncate_threshold
            };
            let usage_ratio = if model_limit > 0 {
                calibrated as f64 / model_limit as f64
            } else {
                0.0
            };
            if model_limit > 0 && usage_ratio >= threshold {
                let options = TruncateOptions {
                    min_output_tokens: 1000,
                    keep_prefix_chars: 2000,
                    keep_suffix_chars: 2000,
                    protect_recent_messages: config.preserve_recent_messages,
                    include_text_messages: emergency.include_text_messages,
                };
                let truncated = truncate_large_tool_outputs(
                    &visible,
                    calibrated,
                    model_limit,
                    threshold,
                    estimate_text_tokens,
                    &options,
                );
                let min_benefit = nudge_decision
                    .as_ref()
                    .and_then(|decision| decision.breakdown.as_ref())
                    .map(|breakdown| breakdown.min_pressure_benefit)
                    .unwrap_or(0);
                let max_pending = nudge_decision
                    .as_ref()
                    .and_then(|decision| decision.breakdown.as_ref())
                    .map(|breakdown| breakdown.max_pending)
                    .unwrap_or(0);
                let no_viable_compression = nudge_decision.is_some()
                    && if min_benefit > 0 {
                        max_pending < min_benefit
                    } else {
                        max_pending == 0
                    };
                let stuck = no_viable_compression && truncated.saved_tokens == 0;
                let streak = if stuck {
                    self.state.compression.terminal_streak.saturating_add(1)
                } else {
                    0
                };
                let escape_after = config.truncate_terminal_escape_after;
                if stuck && escape_after > 0 && streak as usize >= escape_after {
                    notices.push(format!(
                        "上下文用量持续处于 {}%（{}/{} tokens）且没有可压缩或可截断的内容，压缩无法再降低本会话上下文；请开启新会话或使用原生压缩。",
                        (usage_ratio * 100.0).round() as usize,
                        calibrated,
                        model_limit
                    ));
                }
                self.state.compression.terminal_streak = streak;
                let mut clips: Vec<EmergencyTruncateLatchEntry> = Vec::new();
                for id in &truncated.truncated_ids {
                    let Some(text) = truncated.replacements.get(id) else {
                        continue;
                    };
                    let Some(reference) = self
                        .state
                        .compression
                        .message_refs
                        .by_raw
                        .get(id.as_str())
                    else {
                        continue;
                    };
                    if reference == BLOCKED_REF {
                        continue;
                    }
                    clips.push(EmergencyTruncateLatchEntry {
                        reference: reference.clone(),
                        text: text.clone(),
                    });
                }
                let clip_refs: HashSet<String> =
                    clips.iter().map(|clip| clip.reference.clone()).collect();
                let mut next_latch: Vec<EmergencyTruncateLatchEntry> = latch_live
                    .into_iter()
                    .filter(|entry| !clip_refs.contains(&entry.reference))
                    .collect();
                next_latch.extend(clips);
                if next_latch.len() > MAX_TRUNCATE_LATCH {
                    let excess = next_latch.len() - MAX_TRUNCATE_LATCH;
                    next_latch.drain(0..excess);
                }
                self.state.compression.emergency_truncate_latch = next_latch;
                if truncated.truncated_count > 0 {
                    visible = apply_replacements(&visible, &truncated.replacements);
                    let (new_raw, new_calibrated) =
                        self.estimate_visible(&visible, overhead);
                    raw_total = new_raw;
                    calibrated = new_calibrated;
                    actions.push(OverflowAction::Truncate {
                        entries: truncated.truncated_ids.clone(),
                        saved_tokens: truncated.saved_tokens,
                    });
                }
            } else if stored_latch_len > 0 || self.state.compression.terminal_streak > 0 {
                self.state.compression.terminal_streak = 0;
                self.state.compression.emergency_truncate_latch = latch_live;
            }
        }

        let items: Vec<RenderItem> = visible
            .iter()
            .map(|entry| RenderItem {
                entry: entry.clone(),
                seq: entry.created_seq,
                is_summary: crate::context::compress::is_rendered_summary_entry(entry)
                    || entry.kind == EntryKind::Summary,
            })
            .collect();
        let pinned = self.pinned_ids(&items);
        let kept = self.kept_ids(&items);
        let over_budget = calibrated > limit;
        let pinned_raw: usize = overhead
            + items
                .iter()
                .filter(|item| pinned.contains(&item.entry.id))
                .map(|item| estimate_content_tokens(&item.entry.content))
                .sum::<usize>();
        let over_budget_pinned = over_budget && self.state.calibration.apply(pinned_raw) > limit;

        let mut messages: Vec<RenderMessage> = Vec::with_capacity(visible.len());
        for entry in &visible {
            let mut message = render_entry(entry, &self.profile.render);
            if self.profile.render.render_refs && compression_on {
                apply_ref_prefix(&mut message, entry, &self.state.compression);
            }
            if let Some(suffix) = absorb_prompts.get(&entry.id) {
                message.content.push_str(suffix);
            }
            messages.push(message);
        }
        if let Some(decision) = &nudge_decision {
            let rendered = render_nudge_text(decision, &NudgePromptSections::default(), None);
            messages.push(RenderMessage {
                role: RenderRole::System,
                content: rendered.text,
                json_content: None,
                tool_calls: Vec::new(),
                tool_call_id: None,
                reasoning: None,
                extra: serde_json::Map::new(),
            });
        }

        let mut new_block_ids: Vec<String> = Vec::new();
        let mut new_sources = 0usize;
        for block in self
            .state
            .compression
            .blocks
            .iter()
            .filter(|block| block.active && !self.reported_blocks.contains(&block.block_id))
        {
            new_block_ids.push(block.block_id.clone());
            new_sources += block.effective_message_ids.len();
        }
        if !new_block_ids.is_empty() {
            for id in &new_block_ids {
                self.reported_blocks.insert(id.clone());
            }
            actions.push(OverflowAction::Compress {
                block_ids: new_block_ids,
                sources: new_sources,
            });
        }
        let absorb_count = self.state.compression.absorb_records.len();
        if absorb_count > self.reported_absorbs {
            actions.push(OverflowAction::Absorb {
                records: absorb_count - self.reported_absorbs,
            });
            self.reported_absorbs = absorb_count;
        }

        let pinned_order: Vec<EntryId> = items
            .iter()
            .filter(|item| pinned.contains(&item.entry.id))
            .map(|item| item.entry.id.clone())
            .collect();
        let kept_order: Vec<EntryId> = items
            .iter()
            .filter(|item| kept.contains(&item.entry.id))
            .map(|item| item.entry.id.clone())
            .collect();
        let context_usage = if config.model_context_limit > 0 {
            calibrated as f64 / config.model_context_limit as f64
        } else {
            0.0
        };
        let report = ContextReport {
            profile: self.profile.name,
            max_tokens: self.profile.budget.max_tokens,
            limit,
            overhead_tokens: overhead,
            estimated_tokens: calibrated,
            raw_estimated_tokens: raw_total,
            over_budget,
            over_budget_pinned,
            pinned: pinned_order,
            kept: kept_order,
            rendered: messages.len(),
            actions,
            calibration_ratio: self.state.calibration.ratio(),
            context_usage,
            nudge_tier: nudge_decision.as_ref().and_then(|decision| decision.tier),
            nudge_reason: nudge_decision.as_ref().map(|decision| decision.reason.clone()),
            notices,
        };
        self.last_raw_estimate = raw_total;
        if compression_on {
            self.store.save_compression_state(&self.state.compression)?;
        }
        Ok(PreparedContext { messages, report })
    }

    fn project_visible(
        &mut self,
        compression_on: bool,
        config: &CompressConfig,
        actions: &mut Vec<OverflowAction>,
    ) -> Vec<Entry> {
        let _ = actions;
        let base = if compression_on {
            let hidden = hide_consumed_compress_calls(&self.state.compression, &self.state.entries);
            self.state.compression.hidden_orphan_refs = hidden.hidden_orphan_refs.clone();
            let mut swept = self.state.compression.swept_orphan_call_ids.clone();
            for call_id in &hidden.newly_swept_call_ids {
                if !swept.contains(call_id) {
                    swept.push(call_id.clone());
                }
            }
            self.state.compression.swept_orphan_call_ids = swept;
            self.state.compression.pending_orphan_sweep_min_ref = None;
            let options = PruneOptions {
                inject_summaries: Some(true),
                head_summary_anchors: true,
                keep_compress_call_recent: config.compress_call_keep_recent,
            };
            prune_entries(&hidden.entries, &self.state.compression, &options)
        } else {
            self.state.entries.clone()
        };

        let block_ids: HashSet<&str> = self
            .state
            .compression
            .blocks
            .iter()
            .map(|block| block.block_id.as_str())
            .collect();
        let manual_groups: Vec<FoldGroup> = self
            .state
            .fold_groups
            .iter()
            .filter(|group| !block_ids.contains(group.id.as_str()))
            .cloned()
            .collect();
        let view = fold_view(&manual_groups, &self.state.restored);
        let expired: HashSet<&EntryId> = self.state.expired.iter().collect();
        let base_index: HashMap<&str, usize> = base
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.id.as_str(), index))
            .collect();
        let mut anchored: Vec<(usize, Entry)> = Vec::new();
        for group in &view.top_level {
            if expired.contains(&group.summary.id) {
                continue;
            }
            let insert_at = group
                .effective_entries
                .iter()
                .filter_map(|id| base_index.get(id.as_str()).copied())
                .min()
                .unwrap_or(base.len());
            anchored.push((insert_at, group.summary.clone()));
        }
        anchored.sort_by_key(|(index, _)| *index);
        let mut anchored_cursor = 0usize;
        let mut result: Vec<Entry> = Vec::with_capacity(base.len() + anchored.len());
        for index in 0..=base.len() {
            while anchored_cursor < anchored.len() && anchored[anchored_cursor].0 <= index {
                result.push(anchored[anchored_cursor].1.clone());
                anchored_cursor += 1;
            }
            if index == base.len() {
                break;
            }
            let entry = &base[index];
            if view.covered.contains(&entry.id) || expired.contains(&entry.id) {
                continue;
            }
            if entry.kind == EntryKind::Note && entry.content.plain_text().trim().is_empty() {
                continue;
            }
            result.push(entry.clone());
        }
        result
    }

    fn estimate_visible(&self, visible: &[Entry], overhead: usize) -> (usize, usize) {
        let body: usize = visible
            .iter()
            .map(|entry| estimate_content_tokens(&entry.content))
            .sum();
        let raw = overhead + body;
        (raw, self.state.calibration.apply(raw))
    }

    fn estimate_entries_tokens(&self) -> usize {
        self.state
            .entries
            .iter()
            .map(|entry| estimate_content_tokens(&entry.content))
            .sum()
    }

    fn pinned_ids(&self, items: &[RenderItem]) -> HashSet<EntryId> {
        let mut pinned = HashSet::new();
        for (index, item) in items.iter().enumerate() {
            if is_pinned(&self.profile.pin, items, index) {
                pinned.insert(item.entry.id.clone());
            }
        }
        pinned
    }

    fn kept_ids(&self, items: &[RenderItem]) -> HashSet<EntryId> {
        let mut kept = HashSet::new();
        for rule in &self.profile.keep {
            for (index, item) in items.iter().enumerate() {
                if item.is_summary {
                    continue;
                }
                if is_kept(rule, items, index) {
                    kept.insert(item.entry.id.clone());
                }
            }
        }
        kept
    }

    fn alloc_entry(&mut self) -> (EntryId, u64) {
        self.state.next_entry_num += 1;
        self.state.next_seq += 1;
        (
            EntryId(format!("e-{:06}", self.state.next_entry_num)),
            self.state.next_seq,
        )
    }

    fn alloc_fold_id(&mut self) -> FoldId {
        self.state.next_fold_num += 1;
        FoldId(format!("f-{:06}", self.state.next_fold_num))
    }

    fn push_op(&mut self, op: ContextOp) -> Result<(), ContextError> {
        self.store.append(&op)?;
        self.apply(op.clone())?;
        if let Some(targets) = op.purge_targets() {
            self.store.redact(targets)?;
        }
        Ok(())
    }

    fn apply(&mut self, op: ContextOp) -> Result<(), ContextError> {
        match op {
            ContextOp::Append { entry } => {
                self.bump_counters(&entry.id, entry.created_seq);
                self.state.entries.push(entry);
            }
            ContextOp::UpdateNote { slot, text } => {
                if let Some(existing) = self.state.note_slots.get(&slot).cloned() {
                    if let Some(entry) = self
                        .state
                        .entries
                        .iter_mut()
                        .find(|entry| entry.id == existing)
                    {
                        entry.content = Content::Text(text);
                        entry.tokens_est = estimate_content_tokens(&entry.content);
                    }
                } else {
                    let (id, seq) = self.alloc_entry();
                    let content = Content::Text(text);
                    let entry = Entry {
                        id: id.clone(),
                        kind: EntryKind::Note,
                        role: RenderRole::System,
                        tokens_est: estimate_content_tokens(&content),
                        content,
                        tags: vec![Tag::new("note"), Tag::new(slot.clone())],
                        origin: Origin::Machine,
                        created_seq: seq,
                    };
                    self.state.note_slots.insert(slot, id);
                    self.state.entries.push(entry);
                }
            }
            ContextOp::Fold { group } => {
                if let Ok(num) = group.id.as_str().trim_start_matches('f').trim_start_matches('-').parse::<u64>() {
                    self.state.next_fold_num = self.state.next_fold_num.max(num);
                }
                self.bump_counters(&group.summary.id, group.summary.created_seq);
                self.state.fold_groups.push(group);
            }
            ContextOp::Restore { group } => {
                self.state.restored.insert(group);
            }
            ContextOp::Expire { entries, mode } => {
                for entry_id in entries {
                    if !self.state.expired.contains(&entry_id) {
                        self.state.expired.push(entry_id.clone());
                    }
                    if mode == ExpireMode::Purge {
                        if let Some(entry) = self
                            .state
                            .entries
                            .iter_mut()
                            .find(|entry| entry.id == entry_id)
                        {
                            entry.content = Content::Text("[purged]".to_string());
                            entry.tokens_est = estimate_content_tokens(&entry.content);
                        }
                        let raw = entry_id.as_str().to_string();
                        for block in &mut self.state.compression.blocks {
                            if block.effective_message_ids.iter().any(|id| id == &raw) {
                                block.summary = "[purged]".to_string();
                                block.previous_summary = None;
                            }
                        }
                        for record in &mut self.state.compression.absorb_records {
                            if record.message_id.as_deref() == Some(raw.as_str())
                                || record.result_message_id.as_deref() == Some(raw.as_str())
                            {
                                record.summary = "[purged]".to_string();
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn bump_counters(&mut self, id: &EntryId, seq: u64) {
        if let Ok(num) = id.as_str().trim_start_matches("e-").parse::<u64>() {
            self.state.next_entry_num = self.state.next_entry_num.max(num);
        }
        self.state.next_seq = self.state.next_seq.max(seq);
    }
}

fn format_acp_tokens(tokens: usize) -> String {
    if tokens < 1000 {
        tokens.to_string()
    } else if tokens < 10_000 {
        format!("{:.1}K", tokens as f64 / 1000.0)
    } else {
        format!("{}K", (tokens as f64 / 1000.0).round() as usize)
    }
}

fn apply_ref_prefix(message: &mut RenderMessage, entry: &Entry, state: &CompressionState) {
    if message.json_content.is_some() {
        return;
    }
    let Some(reference) = state.message_refs.by_raw.get(entry.id.as_str()) else {
        return;
    };
    if reference.is_empty() || reference == BLOCKED_REF {
        return;
    }
    let type_name = match entry.kind {
        EntryKind::ToolResult => "tool-result",
        EntryKind::Assistant if !message.tool_calls.is_empty() => {
            message
                .tool_calls
                .first()
                .map(|call| call.name.as_str())
                .unwrap_or("tool-call")
        }
        _ => "text",
    };
    let tokens = estimate_text_tokens(&message.content);
    let tag = format!(
        "<acp tokens=\"{}\" type=\"{}\">{}</acp>\n",
        format_acp_tokens(tokens),
        type_name,
        reference
    );
    message.content = format!("{tag}{}", message.content);
}

fn is_pinned(rules: &[PinRule], items: &[RenderItem], index: usize) -> bool {
    let entry = &items[index].entry;
    for rule in rules {
        let matched = match rule {
            PinRule::Tag(tag) => entry.has_tag(tag),
            PinRule::AnyTag(tags) => tags.iter().any(|tag| entry.has_tag(tag)),
            PinRule::AllNotes => entry.kind == EntryKind::Note,
            PinRule::Kind(kind) => entry.kind == *kind,
            PinRule::FirstOfRole(role) => {
                entry.role == *role && !items[..index].iter().any(|item| item.entry.role == *role)
            }
        };
        if matched {
            return true;
        }
    }
    false
}

fn is_kept(rule: &KeepRule, items: &[RenderItem], index: usize) -> bool {
    let entry = &items[index].entry;
    match rule {
        KeepRule::LastEntries { count } => index >= items.len().saturating_sub(*count),
        KeepRule::LastOfKind { kind, count } => {
            if entry.kind != *kind {
                return false;
            }
            let positions: Vec<usize> = items
                .iter()
                .enumerate()
                .filter(|(_, item)| !item.is_summary && item.entry.kind == *kind)
                .map(|(pos, _)| pos)
                .collect();
            let rank = positions.iter().position(|pos| *pos == index);
            match rank {
                Some(rank) => rank >= positions.len().saturating_sub(*count),
                None => false,
            }
        }
        KeepRule::LastTurns { count } => match turn_threshold(items, *count) {
            Some(threshold) => items[index].seq >= threshold,
            None => true,
        },
        KeepRule::LastTagged { tag, count } => {
            if !entry.has_tag(tag) {
                return false;
            }
            let positions: Vec<usize> = items
                .iter()
                .enumerate()
                .filter(|(_, item)| !item.is_summary && item.entry.has_tag(tag))
                .map(|(pos, _)| pos)
                .collect();
            let rank = positions.iter().position(|pos| *pos == index);
            match rank {
                Some(rank) => rank >= positions.len().saturating_sub(*count),
                None => false,
            }
        }
    }
}

fn turn_threshold(items: &[RenderItem], count: usize) -> Option<u64> {
    let turns: Vec<u64> = items
        .iter()
        .filter(|item| !item.is_summary && item.entry.kind == EntryKind::Assistant)
        .map(|item| item.seq)
        .collect();
    if turns.len() <= count {
        None
    } else {
        Some(turns[turns.len() - count])
    }
}

#[allow(dead_code)]
fn keep_chars(value: &str, limit: usize) -> String {
    clip_chars(value, limit)
}
