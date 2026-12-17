// [qingqian] shell 快照（登录 shell 状态回放）随 codex 的 exec-server 会话体系剥离：
// 该功能的宿主（Session features/ShellSnapshotV2 开关、exec backend prewarm、
// TurnEnvironment 完整形态、Session::prewarm_shell_snapshot 预热）在青签均不存在。
// 处理：请求恒 None（明确不启用快照，走普通 shell 启动），不做假回放。

use std::convert::Infallible;

use super::stubs::PreparedExecCommand;
use super::UnifiedExecContext;

pub(super) fn shell_snapshot_request(
    _request: &PreparedExecCommand,
    _context: &UnifiedExecContext,
) -> Option<Infallible> {
    None
}
