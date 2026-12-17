//! 主控层（ControlAgent）
//!
//! 与 `crate::agent` / `crate::agent_next` 分层：主控负责取题、归一化、
//! 附件供给、交付形态判断（`judge`）、调度与回填；做题只发生在唯一的
//! `AnswerAgent`。六个输入口全部经主控驱动：批量整卷走 [`runner::ControlAgent::run`]，
//! 逐页/交互流程走驱动模式（`solve_driven` / `answer_driven`）。
//!
//! 职责划分：
//!
//! | 角色 | 职责 | 是否 LLM |
//! |---|---|---|
//! | ControlAgent | 取题、归一化、供给附件、审题判断、调度、监控、回填 | 是（审题 + 页面抽取） |
//! | AnswerAgent | 只接收结构化题目，产出答案 | 是（唯一做题智能体） |

pub mod adapters;
pub mod backend;
pub mod batch;
pub mod emit;
pub mod extract;
pub mod gather;
pub mod ir;
pub mod judge;
pub mod monitor;
pub mod normalize;
pub mod prompt;
pub mod provision;
pub mod ratelimit;
pub mod runner;
pub mod schedule;
pub mod sink;

pub use backend::SolveBackend;
pub use batch::{Batch, BatchClass};
pub use extract::{ExtractReport, Extractor, LlmExtractor, PageSnapshot};
pub use ir::{
    Attachment, AttachmentKind, Media, OptionIR, QuestionIR, QuestionMeta, Site, SourceRef,
    StarterCode,
};
pub use judge::{ControlJudge, FixedJudge, JudgeFlow};
pub use provision::{AttachmentProvisioner, ChaoxingProvisioner, NoopProvisioner};
pub use monitor::{
    ControlEvent, NoopEmitter, ProgressEmitter, ProgressPayload, RunSummary,
};
pub use runner::{ControlAgent, ControlConfig};
pub use schedule::{Phase, Scheduler, Workbench};

/// 错误类型随主控一起导出，便于回放/自检实现 `SolveBackend`
pub use crate::error::{AppError, Result};
