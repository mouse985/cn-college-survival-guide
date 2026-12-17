use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::Path;

#[cfg(windows)]
use anyhow::Context;
use anyhow::Result;
use codex_protocol::config_types::WindowsSandboxLevel;
use codex_protocol::models::PermissionProfile;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_pty::SpawnedProcess;
use codex_utils_pty::TerminalSize;

use crate::SandboxType;
use crate::WindowsSandboxFilesystemOverrides;
use crate::WindowsSandboxProxySettingsMode;

/// Terminal and standard I/O options for a prepared command.
pub struct SpawnOptions<'a> {
    pub tty: bool,
    pub stdin_open: bool,
    pub inherited_fds: codex_utils_pty::ChildFds<'a>,
}
/// Windows-specific inputs for an executor-native process spawn.
// TODO(anp): Reconcile the Windows backend copy with the supplied sandbox
// context (TurnEnvironment::sandbox_context for turns), preserving this launch snapshot.
pub struct WindowsSandboxSpawnRequest<'a> {
    pub permission_profile: &'a PermissionProfile,
    pub workspace_roots: &'a [AbsolutePathBuf],
    pub windows_sandbox_level: WindowsSandboxLevel,
    pub proxy_enforced: bool,
    pub network_proxy_restricting_sid: Option<&'a str>,
    pub proxy_settings_mode: WindowsSandboxProxySettingsMode,
    pub filesystem_overrides: Option<&'a WindowsSandboxFilesystemOverrides>,
}

/// Executor-native process launch request shared by local and exec-server execution.
pub struct SpawnRequest<'a> {
    pub program: &'a OsStr,
    pub args: &'a [String],
    pub cwd: &'a Path,
    pub env: &'a HashMap<String, String>,
    pub arg0: &'a Option<String>,
    pub sandbox: SandboxType,
    pub windows_sandbox: Option<WindowsSandboxSpawnRequest<'a>>,
    pub tty: bool,
    pub stdin_open: bool,
    // [qingqian] PTY 初始尺寸：真终端 UI 必须按前端实际行列建 PTY，否则
    // ConPTY 的 80×24 排版与显示区宽度不一致，横幅折行后行号整体错位
    // （PSReadLine 重绘跳行、退格残影删不掉）。
    pub size: TerminalSize,
    pub inherited_fds: codex_utils_pty::ChildFds<'a>,
}

/// Spawn a process using the backend selected by the prepared sandbox request.
#[tracing::instrument(name = "codex.process.spawn", skip_all)]
pub async fn spawn_process(request: SpawnRequest<'_>) -> Result<SpawnedProcess> {
    // [qingqian] 不再代答终端查询（DSR 6n / 窗口尺寸 18t / DECRQM）。
    // 上游代答是为「输出给模型」的会话准备的，固定假坐标（1,1）对模型无感；
    // 青签的 tty 会话输出接入 xterm.js 真终端渲染，PSReadLine 依赖 6n 的
    // 真实光标坐标做重绘定位，假坐标会让重绘画到错误的行、退格按错坐标
    // 擦除（实测：键入多字符跳行、残影删不掉、提示符堆叠）。
    // 查询原样透传，由 xterm.js 真实应答。
    let finish_spawn = |spawned| spawned;

    if request.sandbox == SandboxType::WindowsRestrictedToken {
        #[cfg(target_os = "windows")]
        {
            let windows = request
                .windows_sandbox
                .context("missing Windows sandbox spawn request")?;
            let codex_home = codex_utils_home_dir::find_codex_home()
                .context("windows sandbox: failed to resolve codex_home")?;
            let empty_paths = &[];
            let overrides = windows.filesystem_overrides;

            return codex_windows_sandbox::spawn_windows_sandbox_session_for_level(
                codex_windows_sandbox::WindowsSandboxSessionRequest {
                    permission_profile: windows.permission_profile,
                    workspace_roots: windows.workspace_roots,
                    codex_home: codex_home.as_path(),
                    command: std::iter::once(
                        request
                            .program
                            .to_str()
                            .context("Windows sandbox program path is not UTF-8")?
                            .to_owned(),
                    )
                    .chain(request.args.iter().cloned())
                    .collect(),
                    cwd: request.cwd,
                    env_map: request.env.clone(),
                    windows_sandbox_level: windows.windows_sandbox_level,
                    proxy_enforced: windows.proxy_enforced,
                    network_proxy_restricting_sid: windows
                        .network_proxy_restricting_sid
                        .map(str::to_owned),
                    proxy_settings_mode: windows.proxy_settings_mode,
                    timeout_ms: None,
                    read_roots_override: overrides
                        .and_then(|value| value.read_roots_override.as_deref()),
                    read_roots_include_platform_defaults: overrides
                        .is_some_and(|value| value.read_roots_include_platform_defaults),
                    write_roots_override: overrides
                        .and_then(|value| value.write_roots_override.as_deref()),
                    deny_read_paths_override: overrides.map_or(empty_paths, |value| {
                        value.additional_deny_read_paths.as_slice()
                    }),
                    deny_write_paths_override: overrides.map_or(empty_paths, |value| {
                        value.additional_deny_write_paths.as_slice()
                    }),
                    tty: request.tty,
                    stdin_open: request.stdin_open,
                },
            )
            .await
            .map(finish_spawn);
        }

        #[cfg(not(target_os = "windows"))]
        anyhow::bail!("Windows sandbox process spawn is unavailable on this platform");
    }

    let spawned = if request.tty {
        codex_utils_pty::pty::spawn_process(
            request.program,
            request.args,
            request.cwd,
            request.env,
            request.arg0,
            request.size,
            request.inherited_fds,
        )
        .await
    } else if request.stdin_open {
        codex_utils_pty::pipe::spawn_process(
            request.program,
            request.args,
            request.cwd,
            request.env,
            request.arg0,
            request.inherited_fds.as_slice(),
        )
        .await
    } else {
        codex_utils_pty::pipe::spawn_process_no_stdin(
            request.program,
            request.args,
            request.cwd,
            request.env,
            request.arg0,
            request.inherited_fds.as_slice(),
        )
        .await
    };
    spawned.map(finish_spawn)
}
