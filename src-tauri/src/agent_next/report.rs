//! M7：单题诊断
//!
//! 诊断卡回答两个问题：这道题为什么慢、为什么没交。它不是 trace：
//! 一行摘要 + 退出码，足够让人在界面上直接定位，也足够让脚本做聚合。
//!
//! 失败码是契约：前端与日志都按这些常量对齐，改名会打断排查。

/// 正常交付
pub const EXIT_OK: &str = "ok";
/// 模型没有给出答案（轮数/工具耗尽）
pub const EXIT_NO_ANSWER: &str = "no_answer";
/// 超过本题时间上限
pub const EXIT_TIMEOUT: &str = "timeout";
/// 交付形态不合格且返工后仍不合格
pub const EXIT_VERIFY_FAIL: &str = "verify_fail";
/// 模型请求失败
pub const EXIT_MODEL_FAIL: &str = "model_fail";
/// 主控主动取消（过程中叫停）
pub const EXIT_CANCELLED: &str = "cancelled";

/// 一行诊断：`形态=document_image 轮数=5 ...`
pub fn diagnosis(
    deliverable: &str,
    exit: &str,
    steps: usize,
    tool_calls: usize,
    failures: usize,
    wall_ms: u128,
) -> String {
    format!(
        "形态={deliverable} 退出={exit} 轮数={steps} 工具={tool_calls} 失败={failures} 耗时={}s",
        wall_ms / 1000
    )
}
