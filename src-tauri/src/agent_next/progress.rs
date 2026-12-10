//! 做题循环的观测出口
//!
//! 主控要「工具级实时监控」，但不能反过来影响循环：这里只定义一个只读回调，
//! 默认实现是空操作。`engine::run` 保持原签名，`engine::run_with` 才接收
//! 观测器与取消信号。
//!
//! 事件刻意保持最小：模型回合、工具调用、验证结果、提示。轨迹文件
//! （`trajectory.jsonl`）仍然是权威记录，这里只是把它同步给主控。

/// 做题循环事件
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentEvent {
    /// 模型流式输出的一段正文（逐 token / 逐小段）
    Token { text: String },
    /// 模型流式输出的思考原文（reasoning_content）
    ///
    /// 思考开着时模型先写推理再给正文，这一段过去完全不展示，
    /// 悬浮窗上就只剩「等很久然后突然出结果」；现在逐段送出去。
    Think { text: String },
    /// 一回合模型返回
    ModelTurn { step: usize, elapsed_ms: u64 },
    /// 一次工具调用结束
    ToolCall {
        step: usize,
        name: String,
        /// 调用参数原文（已截断）：这是模型「决定做什么」的凭据
        args: String,
        ok: bool,
        productive: bool,
        elapsed_ms: u64,
        artifacts: usize,
        /// 执行回执摘要（stdout 尾部 / 错误原因）
        detail: String,
    },
    /// 结构验证
    Verify { ok: bool, detail: String },
    /// 循环内部提示（催收口、关工具等）
    Notice { text: String },
}

/// 观测器
///
/// 实现必须是同步且非阻塞的：调用点在循环主路径上，写日志、发通道都在这里完成。
pub trait ProgressSink: Send + Sync {
    fn on(&self, event: AgentEvent);
}

/// 默认空实现：不观测时零开销
pub struct NoopSink;

impl ProgressSink for NoopSink {
    fn on(&self, _event: AgentEvent) {}
}
