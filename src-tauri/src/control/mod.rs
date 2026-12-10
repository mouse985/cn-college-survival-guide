//! 主控层（ControlAgent，开发中，未接入业务）
//!
//! 与 `crate::agent` / `crate::agent_next` 完全隔离：业务代码在验收前不引用本模块，
//! 因此新增/修改不会改变 APP 的任何行为。设计见 `docs/主控智能体-设计.md`。
//!
//! 职责划分：
//!
//! | 角色 | 职责 | 是否 LLM |
//! |---|---|---|
//! | ControlAgent | 取题、归一化、调度、监控、回填 | 是（只在语义判断点） |
//! | AnswerAgent | 只接收结构化题目，产出答案 | 是（唯一做题智能体） |
//!
//! 当前实现进度（P1）：契约、批次策略、归一化、限频、监控、调度骨架。
//! 采集适配（API/DOM）与回填适配在后续阶段接入，届时通过 [`gather::Gather`]
//! 与 [`sink::Sink`] 两个 trait 完成，不影响本层其余模块。

pub mod adapters;
pub mod backend;
pub mod batch;
pub mod emit;
pub mod extract;
pub mod gather;
pub mod ir;
pub mod monitor;
pub mod normalize;
pub mod prompt;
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
pub use monitor::{
    ControlEvent, NoopEmitter, ProgressEmitter, ProgressPayload, RunSummary,
};
pub use runner::{ControlAgent, ControlConfig};
pub use schedule::{Phase, Scheduler, Workbench};

/// 错误类型随主控一起导出，便于回放/自检实现 `SolveBackend`
pub use crate::error::{AppError, Result};
