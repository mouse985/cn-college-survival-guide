// [qingqian] terminal 地基：终端执行栈复制自 codex-rs（见
// .trae/documents/Codex终端地基复制集成计划.md）。
// 形态 = Codex 主力执行路径：spawn → 沙箱选择（Windows 受限令牌/直通）→ 消费输出。
// 对外两原语：run（一次性执行）与 unified_exec（交互式 PTY 会话，见 unified_exec/）。
//
// 模块映射与 codex core 的对应关系（跨模块引用 `crate::exec`/`crate::spawn` 等
// 通过 lib.rs 的 crate 根重导出保持零改动）：
//   exec.rs           ← core/src/exec.rs
//   spawn.rs          ← core/src/spawn.rs
//   shell.rs          ← core/src/shell.rs
//   shell_detect.rs   ← shell-command/src/shell_detect.rs
//   sandboxing.rs     ← core/src/sandboxing/mod.rs
//   unified_exec/     ← core/src/unified_exec/
//   support/          ← 本地占位层（错误子集/事件子集/codex_home）

pub mod exec;
pub mod sandboxing;
pub mod shell;
pub mod shell_detect;
pub mod spawn;
pub mod support;
pub mod unified_exec;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use codex_protocol::config_types::WindowsSandboxLevel;
use codex_protocol::exec_output::ExecToolCallOutput;
use codex_protocol::models::PermissionProfile;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_utils_absolute_path::AbsolutePathBuf;

use crate::terminal::exec::ExecCapturePolicy;
use crate::terminal::exec::ExecExpiration;
use crate::terminal::exec::ExecParams;
use crate::terminal::exec::StdoutStream;
use crate::terminal::shell::default_user_shell;
use crate::terminal::support::error::Result;

/// 一次性执行请求。
#[derive(Debug, Clone)]
pub struct RunRequest {
    /// 原始命令字符串（会被 shell 包装，如 `powershell -NoProfile -Command`）。
    pub command: String,
    /// 工作目录，同时是默认的可写根。
    pub cwd: PathBuf,
    /// 超时毫秒；到时杀进程树并返回超时错误。
    pub timeout_ms: u64,
    /// 额外可写根（在 cwd/TEMP 之外）。例：把 Python 环境目录传进来才能全局 pip 装包。
    pub writable_roots: Vec<PathBuf>,
}

/// 一次性执行：沙箱内跑完命令并收齐输出（超 1MiB 截断，与 Codex 一致）。
pub async fn run(request: RunRequest) -> Result<ExecToolCallOutput> {
    run_with_stream(request, None).await
}

/// 同 [`run`]，附带实时输出增量通道。
pub async fn run_with_stream(
    request: RunRequest,
    stdout_stream: Option<StdoutStream>,
) -> Result<ExecToolCallOutput> {
    let cwd = AbsolutePathBuf::from_absolute_path(&request.cwd)
        .map_err(|err| crate::terminal::support::error::CodexErr::InvalidRequest(err.to_string()))?;
    let shell = default_user_shell();
    let command = shell.derive_exec_args(&request.command, /*use_login_shell*/ false);

    // 继承当前进程 env，剔除不可继承变量（CODEX_* 身份类，照 codex shell_environment 规则）。
    let env: HashMap<String, String> = std::env::vars()
        .filter(|(name, _)| !codex_protocol::shell_environment::is_non_inheritable_env_var(name))
        .collect();

    let permission_profile = default_permission_profile(&request.cwd, &request.writable_roots);
    let params = ExecParams {
        command,
        cwd,
        expiration: ExecExpiration::Timeout(Duration::from_millis(request.timeout_ms)),
        capture_policy: ExecCapturePolicy::ShellTool,
        env,
        network: None,
        network_environment_id: None,
        sandbox_permissions: codex_protocol::models::SandboxPermissions::UseDefault,
        windows_sandbox_level: default_windows_sandbox_level(),
        justification: None,
        arg0: None,
    };

    let self_exe = std::env::current_exe().ok();
    crate::terminal::exec::process_exec_tool_call(
        params,
        &permission_profile,
        &AbsolutePathBuf::from_absolute_path(&request.cwd)
            .map_err(|err| {
                crate::terminal::support::error::CodexErr::InvalidRequest(err.to_string())
            })?,
        &[],
        &None,
        &self_exe,
        /*use_legacy_landlock*/ false,
        stdout_stream,
    )
    .await
}

/// 默认权限档案：workspace-write 形态——可写根 = cwd + TEMP/TMP + 调用方追加的根；
/// 全盘只读；网络放开（做题/科研 pip 需要网）。
pub fn default_permission_profile(
    cwd: &std::path::Path,
    extra_writable_roots: &[PathBuf],
) -> PermissionProfile {
    let mut writable_roots = Vec::new();
    for root in extra_writable_roots {
        if let Ok(root) = AbsolutePathBuf::from_absolute_path(root) {
            writable_roots.push(root);
        }
    }
    if let Some(tmp) = std::env::var_os("TEMP")
        && let Ok(root) = AbsolutePathBuf::from_absolute_path(PathBuf::from(tmp))
    {
        writable_roots.push(root);
    }
    if let Some(tmp) = std::env::var_os("TMP")
        && let Ok(root) = AbsolutePathBuf::from_absolute_path(PathBuf::from(tmp))
    {
        writable_roots.push(root);
    }
    let _ = cwd;
    PermissionProfile::workspace_write_with(
        &writable_roots,
        NetworkSandboxPolicy::Enabled,
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    )
}

/// 默认沙箱档位：直通（与 Codex 官方默认一致）。
///
/// [qingqian] Windows 受限令牌会把 PowerShell/.NET 掐死：.NET 初始化要写用户
/// 加密密钥容器/HKCU，受限令牌全部拒绝 → NTE_BAD_KEYSET(8009001d) → 秒退/卡死
/// （实测见 ~/.codex/.sandbox 日志，exit code -65536）。Codex 官方也因此默认
/// Disabled、RestrictedToken 仅作实验性 opt-in，青签照此办理：
/// 设 `QINGQIAN_SANDBOX=restricted-token` 可显式开启实验。
pub fn default_windows_sandbox_level() -> WindowsSandboxLevel {
    match std::env::var("QINGQIAN_SANDBOX").as_deref() {
        Ok("restricted-token") => WindowsSandboxLevel::RestrictedToken,
        Ok("elevated") => WindowsSandboxLevel::Elevated,
        _ => WindowsSandboxLevel::Disabled,
    }
}
