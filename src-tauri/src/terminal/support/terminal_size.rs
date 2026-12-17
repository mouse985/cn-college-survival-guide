//! [qingqian] PTY 行列的统一构造点：来源只有两个——前端实际布局（人类终端）
//! 与 AI 工具的固定宽幅。行列夹在安全区间，防溢出传给 ConPTY。

use codex_utils_pty::TerminalSize;

/// 人类终端：前端 fit 出来的行列（兜底 24×80，与 PTY 默认一致）
pub(crate) fn pty_size(rows: u16, cols: u16) -> TerminalSize {
    TerminalSize {
        rows: rows.clamp(2, 500),
        cols: cols.clamp(20, 1000),
    }
}

/// AI 工具会话：没有可视终端，用宽幅减少模型回执里的折行
pub(crate) fn ai_session_size() -> TerminalSize {
    TerminalSize { rows: 32, cols: 120 }
}
