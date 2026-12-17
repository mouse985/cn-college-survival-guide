// [qingqian] 本地事件子集：替代 codex_protocol::protocol 的 EventMsg/Event 事件总线。
// 一次性执行的输出增量走 async_channel 直接交给消费方（AI 工具面/前端），
// 不再经过 Codex 的事件循环。StdoutStream 句柄留在 exec.rs（与 Codex 原布局一致）。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecOutputStream {
    Stdout,
    Stderr,
}

/// 一次性执行期间实时吐出的输出增量（形状对应
/// codex_protocol::protocol::ExecCommandOutputDeltaEvent 的有用子集）。
#[derive(Debug, Clone)]
pub struct ExecDelta {
    pub call_id: String,
    pub stream: ExecOutputStream,
    pub chunk: Vec<u8>,
}
