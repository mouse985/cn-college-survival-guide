// [qingqian] stdin 审批流随 codex 的审批体系（ApprovalAction/guardian reviewer/
// Session::request_approval/Feature 开关）整体剥离。青签无沙箱审批流程：
// 按「已批准」处理，stdin 审查恒不触发（返回 None），权限快照保留壳形供存储。

use std::convert::Infallible;

use super::ProcessEntry;
use super::UnifiedExecContext;
use super::UnifiedExecError;

#[derive(Clone, Copy)]
pub(crate) enum TerminalSandboxSource {
    Native,
    Executor,
}

/// 启动权限快照的壳：原实现记录启动时的沙箱策略与保留授权用于后续输入审查，
/// 审查流剥离后不再承载策略数据。
#[derive(Clone, Copy)]
pub(crate) struct TerminalPermissions;

impl TerminalPermissions {
    pub(crate) fn for_launch(_sandbox_source: TerminalSandboxSource) -> Self {
        Self
    }
}

impl ProcessEntry {
    /// 审批 bypass：任何输入都不再要求审查。
    pub(super) fn stdin_approval(
        &self,
        _context: &UnifiedExecContext,
        _input: &str,
        _strict_auto_review: bool,
    ) -> Result<Option<Infallible>, UnifiedExecError> {
        Ok(None)
    }
}
