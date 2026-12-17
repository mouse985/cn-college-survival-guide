use crate::context::budget::Budget;
use crate::context::compress::CompressConfig;
use crate::context::entry::{EntryKind, RenderRole, Tag};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinRule {
    Tag(Tag),
    AnyTag(Vec<Tag>),
    AllNotes,
    FirstOfRole(RenderRole),
    Kind(EntryKind),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeepRule {
    LastOfKind { kind: EntryKind, count: usize },
    LastEntries { count: usize },
    LastTurns { count: usize },
    LastTagged { tag: Tag, count: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageRule {
    Memory,
    File,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderRule {
    pub include_citation_tags: bool,
    pub tool_result_first_line: bool,
    pub render_refs: bool,
}

impl Default for RenderRule {
    fn default() -> Self {
        Self {
            include_citation_tags: true,
            tool_result_first_line: false,
            render_refs: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct EmergencyTruncationProfile {
    pub enabled: bool,
    pub threshold_ratio: f64,
    pub preserve_recent_messages: usize,
    pub preserve_recent_tokens: usize,
    pub include_text_messages: bool,
    pub max_keep_ratio: f64,
}

impl Default for EmergencyTruncationProfile {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold_ratio: 0.95,
            preserve_recent_messages: 3,
            preserve_recent_tokens: 5000,
            include_text_messages: false,
            max_keep_ratio: 0.8,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompressionProfile {
    pub tools_enabled: bool,
    pub config: CompressConfig,
    pub nudge_enabled: bool,
    pub emergency: EmergencyTruncationProfile,
}

impl CompressionProfile {
    pub fn disabled() -> Self {
        Self {
            tools_enabled: false,
            config: CompressConfig {
                model_context_limit: 0,
                ..CompressConfig::default()
            },
            nudge_enabled: false,
            emergency: EmergencyTruncationProfile {
                enabled: false,
                ..EmergencyTruncationProfile::default()
            },
        }
    }

    pub fn research_default(max_tokens: usize) -> Self {
        Self {
            tools_enabled: true,
            config: CompressConfig {
                model_context_limit: max_tokens,
                band_base_limit: max_tokens,
                ..CompressConfig::default()
            },
            nudge_enabled: true,
            emergency: EmergencyTruncationProfile::default(),
        }
    }

    pub fn answer_default(max_tokens: usize) -> Self {
        Self {
            tools_enabled: false,
            config: CompressConfig {
                model_context_limit: max_tokens,
                band_base_limit: max_tokens,
                min_compress_range: 5000,
                ..CompressConfig::default()
            },
            nudge_enabled: false,
            emergency: EmergencyTruncationProfile::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextProfile {
    pub name: &'static str,
    pub budget: Budget,
    pub pin: Vec<PinRule>,
    pub keep: Vec<KeepRule>,
    pub storage: StorageRule,
    pub render: RenderRule,
    pub compression: CompressionProfile,
}

const RESEARCH_WINDOW_RATIO: f64 = 0.75;

pub fn research_budget_for_window(window_tokens: usize) -> usize {
    if window_tokens == 0 {
        return 24_000;
    }
    ((window_tokens as f64 * RESEARCH_WINDOW_RATIO).floor() as usize).max(24_000)
}

impl ContextProfile {
    pub fn research_standard() -> Self {
        Self::research_with_budget(24_000)
    }

    pub fn research_with_budget(max_tokens: usize) -> Self {
        let max_tokens = max_tokens.max(1);
        let budget = Budget {
            max_tokens,
            overhead_tokens: 1024,
            safety_ratio: 0.9,
        };
        Self {
            name: "research",
            budget,
            pin: vec![
                PinRule::FirstOfRole(RenderRole::System),
                PinRule::Tag(Tag::new("plan")),
                PinRule::Kind(EntryKind::Assistant),
            ],
            keep: vec![
                KeepRule::LastOfKind {
                    kind: EntryKind::ToolResult,
                    count: 4,
                },
                KeepRule::LastTurns { count: 4 },
            ],
            storage: StorageRule::File,
            render: RenderRule::default(),
            compression: CompressionProfile::research_default(budget.max_tokens),
        }
    }

    pub fn with_compression_tools(mut self, enabled: bool) -> Self {
        self.compression.tools_enabled = enabled;
        self
    }

    pub fn with_nudge_enabled(mut self, enabled: bool) -> Self {
        self.compression.nudge_enabled = enabled;
        self
    }

    pub fn compression_tools_enabled(&self) -> bool {
        self.compression.tools_enabled
    }
}
