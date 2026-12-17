pub mod budget;
pub mod absorb;
pub mod compress;
pub mod compress_tools;
pub mod engine;
pub mod entry;
pub mod fold;
pub mod insights;
pub mod invariant;
pub mod journal;
pub mod nudge;
pub mod policy;
pub mod protected;
pub mod prune;
pub mod prune_guards;
pub mod render;
pub mod search;
pub mod tool_pairs;
pub mod truncate;
pub mod truncate_tools;
pub mod turn_integrity;

pub use budget::{Budget, Calibration, Usage};
pub use compress::{
    apply_compression, CompressConfig, CompressRangeSpec, CompressResult, CompressionBlock,
    CompressionState,
};
pub use compress_tools::{context_tool_definitions, execute_context_tool, parse_compress_args};
pub use engine::{ContextHandle, ContextReport, ContextToolOutcome, OverflowAction, PreparedContext};
pub use entry::{Content, Entry, EntryDraft, EntryId, EntryKind, Origin, Part, RenderRole, Tag};
pub use fold::{FoldGroup, FoldId, FoldSource, SummaryProducer};
pub use journal::{ContextOp, ExpireMode, JournalStore, JsonlJournal, MemoryJournal};
pub use nudge::{
    recommend_compressible_ranges, render_nudge_text, NudgeDecision, NudgePromptSections,
    RenderedNudge, COMPRESS_PHILOSOPHY, HOW_TO_COMPRESS_RULES, TIER2_DISTILL_RULES,
    TIER3_CONDENSE_RULES, WHEN_NOT_TO_COMPRESS,
};
pub use policy::{
    research_budget_for_window, CompressionProfile, ContextProfile, EmergencyTruncationProfile,
    KeepRule, PinRule, RenderRule, StorageRule,
};
pub use protected::{compute_protected_refs, entry_hard_protected_ids};
pub use prune::{
    hide_consumed_compress_calls, prune_entries, rebuild_compression_state, PruneOptions,
};
pub use render::{RenderMessage, RenderToolCall};
pub use search::SessionHit;

#[derive(thiserror::Error, Debug, Clone, PartialEq, Eq)]
pub enum ContextError {
    #[error("journal io: {0}")]
    JournalIo(String),
    #[error("journal decode: {0}")]
    JournalDecode(String),
    #[error("unknown fold group: {0}")]
    UnknownFold(String),
    #[error("empty fold sources")]
    EmptyFold,
    #[error("invalid fold: {0}")]
    InvalidFold(String),
    #[error("entry not found: {0}")]
    EntryNotFound(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::entry::clip_chars;

    fn tiny_profile() -> ContextProfile {
        ContextProfile {
            name: "test",
            budget: Budget {
                max_tokens: 1000,
                overhead_tokens: 0,
                safety_ratio: 1.0,
            },
            pin: vec![PinRule::Tag(Tag::new("problem"))],
            keep: vec![KeepRule::LastOfKind {
                kind: EntryKind::ToolResult,
                count: 1,
            }],
            storage: StorageRule::Memory,
            render: RenderRule {
                include_citation_tags: true,
                tool_result_first_line: false,
                render_refs: false,
            },
            compression: CompressionProfile::disabled(),
        }
    }

    fn compress_profile(max_tokens: usize) -> ContextProfile {
        let mut profile = tiny_profile();
        profile.compression = CompressionProfile {
            tools_enabled: true,
            nudge_enabled: false,
            config: CompressConfig {
                min_compress_range: 0,
                min_summary_length: 1,
                preserve_recent_messages: 0,
                preserve_recent_tokens: 0,
                model_context_limit: max_tokens,
                ..CompressConfig::default()
            },
            emergency: EmergencyTruncationProfile {
                enabled: false,
                ..EmergencyTruncationProfile::default()
            },
        };
        profile
    }

    fn temp_journal_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qingqian-context-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn append_renders_in_order() {
        let mut handle = ContextHandle::in_memory(tiny_profile()).unwrap();
        let first = handle
            .append(
                EntryDraft::text(EntryKind::System, "sys")
                    .with_tag("system")
                    .with_origin(Origin::Scene),
            )
            .unwrap();
        let second = handle
            .append(EntryDraft::text(EntryKind::User, "题目").with_tag("problem"))
            .unwrap();
        assert_eq!(first.as_str(), "e-000001");
        assert_eq!(second.as_str(), "e-000002");
        let prepared = handle.prepare().unwrap();
        assert_eq!(prepared.messages.len(), 2);
        assert_eq!(prepared.messages[0].role, RenderRole::System);
        assert_eq!(prepared.messages[1].content, "题目");
    }

    #[test]
    fn update_note_replaces_in_place() {
        let mut handle = ContextHandle::in_memory(tiny_profile()).unwrap();
        let first = handle.update_note("progress", "1. a").unwrap();
        let second = handle.update_note("progress", "1. a\n2. b").unwrap();
        assert_eq!(first, second);
        assert_eq!(handle.entries().len(), 1);
        assert_eq!(handle.entries()[0].content.plain_text(), "1. a\n2. b");
        let prepared = handle.prepare().unwrap();
        assert_eq!(prepared.messages.len(), 1);
        assert!(prepared.messages[0].content.starts_with("1. a"));
    }

    #[test]
    fn empty_progress_note_hidden_and_kept_after_problem() {
        let mut handle = ContextHandle::in_memory(tiny_profile()).unwrap();
        handle
            .append(EntryDraft::text(EntryKind::System, "sys"))
            .unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "题面").with_tag("problem"))
            .unwrap();
        handle.update_note("progress", "").unwrap();
        assert_eq!(handle.prepare().unwrap().messages.len(), 2);
        handle.update_note("progress", "1. 已查资料").unwrap();
        let prepared = handle.prepare().unwrap();
        assert_eq!(prepared.messages.len(), 3);
        assert_eq!(prepared.messages[2].role, RenderRole::System);
        assert!(prepared.messages[2].content.contains("已查资料"));
    }

    #[test]
    fn fold_and_restore_roundtrip() {
        let mut handle = ContextHandle::in_memory(tiny_profile()).unwrap();
        let a = handle
            .append(EntryDraft::text(EntryKind::ToolResult, "结果 A"))
            .unwrap();
        let b = handle
            .append(EntryDraft::text(EntryKind::ToolResult, "结果 B"))
            .unwrap();
        let fold = handle
            .fold_summary(
                vec![FoldSource::Entry(a.clone()), FoldSource::Entry(b.clone())],
                "A+B 摘要",
                SummaryProducer::Machine,
            )
            .unwrap();
        let prepared = handle.prepare().unwrap();
        assert_eq!(prepared.messages.len(), 1);
        assert_eq!(prepared.messages[0].content, "A+B 摘要");
        assert_eq!(prepared.report.rendered, 1);

        handle.restore(&fold).unwrap();
        let prepared = handle.prepare().unwrap();
        assert_eq!(prepared.messages.len(), 2);
        assert_eq!(prepared.messages[0].content, "结果 A");
        assert_eq!(prepared.messages[1].content, "结果 B");
    }

    #[test]
    fn nested_fold_supersedes_child_summary() {
        let mut handle = ContextHandle::in_memory(tiny_profile()).unwrap();
        let a = handle
            .append(EntryDraft::text(EntryKind::ToolResult, "A"))
            .unwrap();
        let b = handle
            .append(EntryDraft::text(EntryKind::ToolResult, "B"))
            .unwrap();
        let inner = handle
            .fold_summary(vec![FoldSource::Entry(a)], "inner", SummaryProducer::Machine)
            .unwrap();
        let outer = handle
            .fold_summary(
                vec![FoldSource::Group(inner.clone()), FoldSource::Entry(b)],
                "outer",
                SummaryProducer::Model,
            )
            .unwrap();
        let prepared = handle.prepare().unwrap();
        assert_eq!(prepared.messages.len(), 1);
        assert_eq!(prepared.messages[0].content, "outer");
        handle.restore(&outer).unwrap();
        let prepared = handle.prepare().unwrap();
        assert_eq!(prepared.messages.len(), 2);
        assert_eq!(prepared.messages[0].content, "inner");
        assert_eq!(prepared.messages[1].content, "B");
    }

    #[test]
    fn pinned_over_budget_is_reported() {
        let mut profile = tiny_profile();
        profile.budget.max_tokens = 4;
        let mut handle = ContextHandle::in_memory(profile).unwrap();
        handle
            .append(
                EntryDraft::text(EntryKind::User, "这是一道很长很长的题目")
                    .with_tag("problem"),
            )
            .unwrap();
        let prepared = handle.prepare().unwrap();
        assert!(prepared.report.over_budget);
        assert!(prepared.report.over_budget_pinned);
        assert_eq!(prepared.messages.len(), 1);
    }

    #[test]
    fn prepare_is_deterministic_for_same_state() {
        let mut handle = ContextHandle::in_memory(tiny_profile()).unwrap();
        handle
            .append(EntryDraft::text(EntryKind::System, "sys"))
            .unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "题面").with_tag("problem"))
            .unwrap();
        handle.update_note("progress", "step1").unwrap();
        let first = handle.prepare().unwrap();
        let second = handle.prepare().unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn compress_tool_hides_range_and_renders_summary_and_refs() {
        let mut profile = compress_profile(1000);
        profile.render.render_refs = true;
        let mut handle = ContextHandle::in_memory(profile).unwrap();
        handle
            .append(
                EntryDraft::text(EntryKind::User, "problem body").with_tag("problem"),
            )
            .unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "alpha content"))
            .unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "beta content"))
            .unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "gamma"))
            .unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "latest user question"))
            .unwrap();
        let outcome = handle
            .execute_context_tool(
                "compress",
                r#"{"content":[{"startRef":"m00002","endRef":"m00003","summary":"alpha 与 beta 的合并摘要"}]}"#,
                Some("call-compress-1"),
            )
            .unwrap()
            .expect("compress tool outcome");
        assert!(outcome.ok);
        assert_eq!(outcome.blocks_created, 1);
        assert_eq!(handle.compression_state().blocks.len(), 1);
        assert!(handle
            .journal_ops()
            .unwrap()
            .iter()
            .any(|op| matches!(op, ContextOp::Fold { .. })));

        let prepared = handle.prepare().unwrap();
        let texts: Vec<&str> = prepared.messages.iter().map(|m| m.content.as_str()).collect();
        assert!(!texts.iter().any(|text| text.contains("alpha content")));
        assert!(!texts.iter().any(|text| text.contains("beta content")));
        assert!(texts
            .iter()
            .any(|text| text.contains("[Compressed conversation section]")));
        assert!(texts
            .iter()
            .any(|text| text.contains("<acp tokens=") && text.contains("m00004")));
        assert!(prepared.report.actions.iter().any(|action| matches!(
            action,
            OverflowAction::Compress { block_ids, .. } if block_ids == &vec!["b1".to_string()]
        )));
    }

    #[test]
    fn block_ops_retire_restore_rewrite_change_view() {
        let mut profile = compress_profile(1000);
        profile.compression.config.block_ops_enabled = true;
        profile.compression.config.absorb_enabled = true;
        let mut handle = ContextHandle::in_memory(profile).unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "problem body").with_tag("problem"))
            .unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "alpha content"))
            .unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "beta content"))
            .unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "gamma"))
            .unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "latest user question"))
            .unwrap();
        handle
            .execute_context_tool(
                "compress",
                r#"{"content":[{"startRef":"m00002","endRef":"m00003","summary":"原始摘要内容"}]}"#,
                Some("c1"),
            )
            .unwrap()
            .unwrap();
        let retired = handle
            .execute_context_tool("acp_retire", r#"{"blockId":"b1"}"#, Some("c2"))
            .unwrap()
            .unwrap();
        assert!(retired.ok);
        assert!(handle.compression_state().blocks[0].retired);
        let prepared = handle.prepare().unwrap();
        assert!(!prepared
            .messages
            .iter()
            .any(|m| m.content.contains("[Compressed conversation section]")));
        let restored = handle
            .execute_context_tool("acp_restore", r#"{"blockId":"b1"}"#, Some("c3"))
            .unwrap()
            .unwrap();
        assert!(restored.ok);
        assert!(!handle.compression_state().blocks[0].retired);
        let rewritten = handle
            .execute_context_tool(
                "acp_rewrite",
                r#"{"blockId":"b1","summary":"改写后的更短摘要"}"#,
                Some("c4"),
            )
            .unwrap()
            .unwrap();
        assert!(rewritten.ok);
        assert_eq!(
            handle.compression_state().blocks[0].previous_summary.as_deref(),
            Some("原始摘要内容")
        );
        let prepared = handle.prepare().unwrap();
        assert!(prepared
            .messages
            .iter()
            .any(|m| m.content.contains("改写后的更短摘要")));
    }

    #[test]
    fn absorb_tool_replaces_tool_result_with_summary() {
        let mut profile = compress_profile(1000);
        profile.compression.config.absorb_enabled = true;
        let mut handle = ContextHandle::in_memory(profile).unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "problem body").with_tag("problem"))
            .unwrap();
        handle
            .append(EntryDraft::parts(
                EntryKind::Assistant,
                RenderRole::Assistant,
                vec![Part::ToolCall {
                    id: "call-1".into(),
                    name: "search_literature".into(),
                    arguments: "{}".into(),
                }],
            ))
            .unwrap();
        handle
            .append(EntryDraft::parts(
                EntryKind::ToolResult,
                RenderRole::Tool,
                vec![Part::ToolResult {
                    call_id: "call-1".into(),
                    text: "huge tool output body".into(),
                }],
            ))
            .unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "latest question"))
            .unwrap();
        let prepared = handle.prepare().unwrap();
        let refs: Vec<String> = handle
            .compression_state()
            .message_refs
            .by_raw
            .values()
            .cloned()
            .collect();
        assert!(refs.contains(&"m00003".to_string()));
        assert!(prepared.messages.len() >= 3);
        let outcome = handle
            .execute_context_tool(
                "absorb",
                r#"{"ref":"m00003","summary":"工具结果的要点"}"#,
                Some("absorb-call"),
            )
            .unwrap()
            .unwrap();
        assert!(outcome.ok);
        assert_eq!(handle.compression_state().absorb_records.len(), 1);
        assert!(handle.compression_state().nudge.absorbed_debt > 0);
        let prepared = handle.prepare().unwrap();
        assert!(!prepared
            .messages
            .iter()
            .any(|m| m.content.contains("huge tool output body")));
        assert!(prepared
            .messages
            .iter()
            .any(|m| m.content.contains("[ACP absorbed]") && m.content.contains("工具结果的要点")));
    }

    #[test]
    fn emergency_truncation_shrinks_oversized_tool_result() {
        let mut profile = tiny_profile();
        profile.budget.max_tokens = 100_000;
        profile.compression = CompressionProfile {
            tools_enabled: false,
            nudge_enabled: false,
            config: CompressConfig {
                model_context_limit: 200,
                truncate_threshold: 0.95,
                preserve_recent_messages: 0,
                preserve_recent_tokens: 0,
                ..CompressConfig::default()
            },
            emergency: EmergencyTruncationProfile {
                enabled: true,
                threshold_ratio: 0.95,
                preserve_recent_messages: 0,
                include_text_messages: true,
                ..EmergencyTruncationProfile::default()
            },
        };
        let mut handle = ContextHandle::in_memory(profile).unwrap();
        handle
            .append(
                EntryDraft::text(EntryKind::User, "problem body").with_tag("problem"),
            )
            .unwrap();
        handle
            .append(EntryDraft::parts(
                EntryKind::Assistant,
                RenderRole::Assistant,
                vec![Part::ToolCall {
                    id: "call-big".into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                }],
            ))
            .unwrap();
        let huge = format!("HEAD{}TAIL", "甲".repeat(4000));
        handle
            .append(EntryDraft::parts(
                EntryKind::ToolResult,
                RenderRole::Tool,
                vec![Part::ToolResult {
                    call_id: "call-big".into(),
                    text: huge,
                }],
            ))
            .unwrap();
        let prepared = handle.prepare().unwrap();
        assert!(prepared.report.actions.iter().any(|action| matches!(
            action,
            OverflowAction::Truncate { entries, .. } if !entries.is_empty()
        )));
        let tool_text = prepared
            .messages
            .iter()
            .find(|message| message.role == RenderRole::Tool)
            .map(|message| message.content.as_str())
            .unwrap_or("");
        assert!(tool_text.contains("truncated for context space"));
        assert!(tool_text.chars().count() < 6000);
    }

    #[test]
    fn absorb_prompt_is_appended_and_removed_after_absorb() {
        let mut profile = compress_profile(1000);
        profile.compression.config.absorb_enabled = true;
        profile.compression.config.absorb_min_tokens = 1;
        let mut handle = ContextHandle::in_memory(profile).unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "problem body").with_tag("problem"))
            .unwrap();
        handle
            .append(EntryDraft::parts(
                EntryKind::Assistant,
                RenderRole::Assistant,
                vec![Part::ToolCall {
                    id: "call-1".into(),
                    name: "search_literature".into(),
                    arguments: "{}".into(),
                }],
            ))
            .unwrap();
        handle
            .append(EntryDraft::parts(
                EntryKind::ToolResult,
                RenderRole::Tool,
                vec![Part::ToolResult {
                    call_id: "call-1".into(),
                    text: "large tool output body".into(),
                }],
            ))
            .unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "latest question"))
            .unwrap();
        let prepared = handle.prepare().unwrap();
        let prompted = prepared
            .messages
            .iter()
            .find(|message| message.content.contains("[ACP absorb]"));
        assert!(prompted.is_some());
        assert!(prompted.unwrap().content.contains("m00003"));
        let outcome = handle
            .execute_context_tool(
                "absorb",
                r#"{"ref":"m00003","summary":"工具结果的要点"}"#,
                Some("absorb-call"),
            )
            .unwrap()
            .unwrap();
        assert!(outcome.ok);
        let prepared = handle.prepare().unwrap();
        assert!(!prepared
            .messages
            .iter()
            .any(|message| message.content.contains("[ACP absorb]")));
    }

    #[test]
    fn absorb_prompt_skips_protected_and_acp_results() {
        let mut profile = compress_profile(1000);
        profile.compression.config.absorb_enabled = true;
        profile.compression.config.absorb_min_tokens = 1;
        profile.compression.config.protected_tools = vec!["read_file".into()];
        let mut handle = ContextHandle::in_memory(profile).unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "problem body").with_tag("problem"))
            .unwrap();
        for (call_id, name) in [("call-read", "read_file"), ("call-compress", "compress")] {
            handle
                .append(EntryDraft::parts(
                    EntryKind::Assistant,
                    RenderRole::Assistant,
                    vec![Part::ToolCall {
                        id: call_id.into(),
                        name: name.into(),
                        arguments: "{}".into(),
                    }],
                ))
                .unwrap();
            handle
                .append(EntryDraft::parts(
                    EntryKind::ToolResult,
                    RenderRole::Tool,
                    vec![Part::ToolResult {
                        call_id: call_id.into(),
                        text: "large tool output body".into(),
                    }],
                ))
                .unwrap();
        }
        handle
            .append(EntryDraft::text(EntryKind::User, "latest question"))
            .unwrap();
        let prepared = handle.prepare().unwrap();
        assert!(!prepared
            .messages
            .iter()
            .any(|message| message.content.contains("[ACP absorb]")));
    }

    #[test]
    fn emergency_truncation_latch_replays_same_clip_across_turns() {
        let mut profile = tiny_profile();
        profile.budget.max_tokens = 100_000;
        profile.compression = CompressionProfile {
            tools_enabled: false,
            nudge_enabled: false,
            config: CompressConfig {
                model_context_limit: 200,
                truncate_threshold: 0.95,
                preserve_recent_messages: 0,
                preserve_recent_tokens: 0,
                ..CompressConfig::default()
            },
            emergency: EmergencyTruncationProfile {
                enabled: true,
                threshold_ratio: 0.95,
                preserve_recent_messages: 0,
                include_text_messages: true,
                ..EmergencyTruncationProfile::default()
            },
        };
        let mut handle = ContextHandle::in_memory(profile).unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "problem body").with_tag("problem"))
            .unwrap();
        handle
            .append(EntryDraft::parts(
                EntryKind::Assistant,
                RenderRole::Assistant,
                vec![Part::ToolCall {
                    id: "call-big".into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                }],
            ))
            .unwrap();
        let huge = format!("HEAD{}TAIL", "甲".repeat(4000));
        handle
            .append(EntryDraft::parts(
                EntryKind::ToolResult,
                RenderRole::Tool,
                vec![Part::ToolResult {
                    call_id: "call-big".into(),
                    text: huge,
                }],
            ))
            .unwrap();
        let first = handle.prepare().unwrap();
        let first_text = first
            .messages
            .iter()
            .find(|message| message.role == RenderRole::Tool)
            .map(|message| message.content.clone())
            .unwrap();
        assert_eq!(handle.compression_state().emergency_truncate_latch.len(), 1);
        let second = handle.prepare().unwrap();
        let second_text = second
            .messages
            .iter()
            .find(|message| message.role == RenderRole::Tool)
            .map(|message| message.content.clone())
            .unwrap();
        assert_eq!(first_text, second_text);
        assert_eq!(handle.compression_state().emergency_truncate_latch.len(), 1);
        assert!(second_text.contains("truncated for context space"));
    }

    #[test]
    fn nudge_injects_tier_one_guidance() {
        let mut profile = tiny_profile();
        profile.budget.max_tokens = 10_000;
        profile.pin = vec![PinRule::Tag(Tag::new("problem"))];
        profile.compression = CompressionProfile {
            tools_enabled: true,
            nudge_enabled: true,
            config: CompressConfig {
                model_context_limit: 1000,
                band_base_limit: 1000,
                min_compress_range: 0,
                preserve_recent_messages: 0,
                preserve_recent_tokens: 0,
                nudge_growth_floor: 10,
                nudge_growth_cap: 100,
                nudge_min_growth_floor: 0,
                nudge_min_growth_ratio: 0.1,
                tiers_enabled: false,
                ..CompressConfig::default()
            },
            emergency: EmergencyTruncationProfile {
                enabled: false,
                ..EmergencyTruncationProfile::default()
            },
        };
        let mut handle = ContextHandle::in_memory(profile).unwrap();
        handle
            .append(EntryDraft::text(EntryKind::User, "problem body").with_tag("problem"))
            .unwrap();
        for index in 0..3 {
            handle
                .append(EntryDraft::text(
                    EntryKind::User,
                    format!("{index}{}", "长文本".repeat(80)),
                ))
                .unwrap();
        }
        let prepared = handle.prepare().unwrap();
        assert_eq!(prepared.report.nudge_tier, Some(1));
        let last = prepared.messages.last().unwrap();
        assert_eq!(last.role, RenderRole::System);
        assert!(last.content.contains("efficiency nudge"));
        assert!(prepared
            .report
            .actions
            .iter()
            .any(|action| matches!(action, OverflowAction::Nudge { tier: Some(1), .. })));
    }

    #[test]
    fn search_finds_folded_content() {
        let mut handle = ContextHandle::in_memory(tiny_profile()).unwrap();
        let a = handle
            .append(EntryDraft::text(
                EntryKind::ToolResult,
                "注意力机制需要矩阵乘法计算",
            ))
            .unwrap();
        let b = handle
            .append(EntryDraft::text(EntryKind::ToolResult, "其他内容"))
            .unwrap();
        handle
            .fold_summary(
                vec![FoldSource::Entry(a.clone()), FoldSource::Entry(b)],
                "折叠摘要",
                SummaryProducer::Machine,
            )
            .unwrap();
        let hits = handle.search_session("矩阵乘法");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry_id, a);
        assert!(hits[0].fold_id.is_some());
        assert!(hits[0].snippet.contains("矩阵乘法"));
        assert!(handle.search_session("不存在的词").is_empty());
    }

    #[test]
    fn jsonl_journal_replays_and_purges() {
        let dir = temp_journal_dir("replay");
        let path = dir.join("journal.jsonl");
        let mut profile = tiny_profile();
        profile.storage = StorageRule::File;
        {
            let store = Box::new(JsonlJournal::new(&path).unwrap());
            let mut handle = ContextHandle::new(profile.clone(), store).unwrap();
            handle
                .append(EntryDraft::text(EntryKind::User, "秘密内容").with_tag("problem"))
                .unwrap();
            handle.update_note("progress", "笔记").unwrap();
            let first = handle
                .append(EntryDraft::text(EntryKind::ToolResult, "工具回执"))
                .unwrap();
            let _fold = handle
                .fold_summary(
                    vec![FoldSource::Entry(first.clone())],
                    "摘要",
                    SummaryProducer::Machine,
                )
                .unwrap();
            let prepared = handle.prepare().unwrap();
            assert_eq!(prepared.messages.len(), 3);
            assert_eq!(handle.fold_groups().len(), 1);
        }
        let store = Box::new(JsonlJournal::new(&path).unwrap());
        let mut replayed = ContextHandle::new(profile.clone(), store).unwrap();
        let prepared = replayed.prepare().unwrap();
        assert_eq!(prepared.messages.len(), 3);
        assert_eq!(prepared.messages[0].content, "秘密内容");
        assert_eq!(prepared.messages[1].content, "笔记");
        assert!(prepared.messages[2].content.contains("摘要"));

        let store = Box::new(JsonlJournal::new(&path).unwrap());
        let mut handle = ContextHandle::new(profile, store).unwrap();
        let target = handle.entries()[0].id.clone();
        handle.expire(vec![target.clone()], ExpireMode::Purge).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("秘密内容"));
        assert!(raw.contains("purged"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compression_state_snapshot_replays_and_old_journal_rebuilds() {
        let dir = temp_journal_dir("snapshot");
        let path = dir.join("journal.jsonl");
        let profile = {
            let mut profile = compress_profile(1000);
            profile.name = "test-compress";
            profile
        };
        let frame =
            r#"{"content":[{"startRef":"m00002","endRef":"m00003","summary":"merged summary"}]}"#;
        {
            let store = Box::new(JsonlJournal::new(&path).unwrap());
            let mut handle = ContextHandle::new(profile.clone(), store).unwrap();
            handle
                .append(EntryDraft::text(EntryKind::User, "problem body").with_tag("problem"))
                .unwrap();
            handle
                .append(EntryDraft::text(EntryKind::User, "alpha content"))
                .unwrap();
            handle
                .append(EntryDraft::text(EntryKind::User, "beta content"))
                .unwrap();
            handle
                .append(EntryDraft::text(EntryKind::User, "gamma"))
                .unwrap();
            handle
                .append(EntryDraft::text(EntryKind::User, "latest user question"))
                .unwrap();
            handle
                .append(EntryDraft::parts(
                    EntryKind::Assistant,
                    RenderRole::Assistant,
                    vec![Part::ToolCall {
                        id: "call-c".into(),
                        name: "compress".into(),
                        arguments: frame.to_string(),
                    }],
                ))
                .unwrap();
            handle
                .append(EntryDraft::parts(
                    EntryKind::ToolResult,
                    RenderRole::Tool,
                    vec![Part::ToolResult {
                        call_id: "call-c".into(),
                        text: r#"{"ok":true,"blocksCreated":1}"#.into(),
                    }],
                ))
                .unwrap();
            let outcome = handle
                .execute_context_tool("compress", frame, Some("call-c"))
                .unwrap()
                .unwrap();
            assert!(outcome.ok);
            assert_eq!(handle.compression_state().blocks.len(), 1);
        }
        let snapshot = path.with_file_name("compression_state.json");
        assert!(snapshot.exists());
        {
            let store = Box::new(JsonlJournal::new(&path).unwrap());
            let mut replayed = ContextHandle::new(profile.clone(), store).unwrap();
            assert_eq!(replayed.compression_state().blocks.len(), 1);
            assert_eq!(replayed.compression_state().blocks[0].block_id, "b1");
            let prepared = replayed.prepare().unwrap();
            assert!(prepared
                .messages
                .iter()
                .any(|message| message.content.contains("merged summary")));
        }
        std::fs::remove_file(&snapshot).unwrap();
        {
            let store = Box::new(JsonlJournal::new(&path).unwrap());
            let mut rebuilt = ContextHandle::new(profile, store).unwrap();
            assert_eq!(rebuilt.compression_state().blocks.len(), 1);
            assert_eq!(rebuilt.compression_state().blocks[0].block_id, "b1");
            let prepared = rebuilt.prepare().unwrap();
            assert!(prepared
                .messages
                .iter()
                .any(|message| message.content.contains("merged summary")));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clip_keeps_short_text() {
        assert_eq!(clip_chars("abc", 5), "abc");
        assert_eq!(clip_chars("abcdef", 3), "abc…");
    }
}
