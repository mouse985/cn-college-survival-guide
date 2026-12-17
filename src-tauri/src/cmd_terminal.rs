//! 终端：人类路线的命令行入口（桌面端）
//!
//! 地基是 codex 执行栈 + 沙箱（见 `src/terminal/`），这里只做参数收集与
//! 回执整形，不做执行逻辑。安卓没有终端地基，所有命令返回 `null`，
//! 界面据此不显示入口。
//!
//! - `terminal_run`：一次性执行（跑完拿输出，进程结束）；
//! - 会话命令（打开/写/读/关）走 unified_exec 的持久 PTY 会话，见同文件下方。

use crate::error::Result;
use serde::Serialize;

#[cfg_attr(target_os = "android", allow(dead_code))]
#[derive(Serialize)]
pub(crate) struct RunReceipt {
    exit_code: i32,
    stdout: String,
    stderr: String,
    timed_out: bool,
    duration_ms: u64,
    truncated: bool,
}

/// 一次性执行：默认可写根 = cwd + TEMP + 共享 Python 依赖目录
#[cfg_attr(target_os = "android", allow(dead_code))]
#[tauri::command(async)]
pub(crate) async fn terminal_run(
    command: String,
    cwd: String,
    timeout_ms: Option<u64>,
) -> Result<Option<RunReceipt>> {
    #[cfg(target_os = "android")]
    {
        let _ = (command, cwd, timeout_ms);
        Ok(None)
    }
    #[cfg(not(target_os = "android"))]
    {
        let command = command.trim().to_string();
        if command.is_empty() {
            return Err(crate::error::AppError::Api("命令不能为空".into()));
        }
        let cwd = if cwd.trim().is_empty() {
            match std::env::var("USERPROFILE") {
                Ok(profile) => std::path::PathBuf::from(profile),
                Err(_) => std::env::current_dir()?,
            }
        } else {
            std::path::PathBuf::from(cwd.trim())
        };
        if !cwd.is_dir() {
            return Err(crate::error::AppError::Api(format!(
                "工作目录不存在: {}",
                cwd.display()
            )));
        }
        let mut writable_roots = Vec::new();
        if let Ok(pyenv) = crate::tools::python_runner::env_dir() {
            writable_roots.push(pyenv.to_path_buf());
        }
        let output = crate::terminal::run(crate::terminal::RunRequest {
            command,
            cwd,
            timeout_ms: timeout_ms.unwrap_or(120_000).clamp(1_000, 600_000),
            writable_roots,
        })
        .await
        .map_err(|err| crate::error::AppError::LocalShell(err.to_string()))?;
        Ok(Some(RunReceipt {
            exit_code: output.exit_code,
            stdout: output.stdout.text,
            stderr: output.stderr.text,
            timed_out: output.timed_out,
            duration_ms: output.duration.as_millis() as u64,
            truncated: output.stdout.truncated_after_lines.is_some()
                || output.stderr.truncated_after_lines.is_some(),
        }))
    }
}

/* ── 持久 PTY 会话（unified_exec）────────────────────────────────────────── */

/// 会话回执：拉到的增量 + 是否已退出
#[cfg_attr(target_os = "android", allow(dead_code))]
#[derive(Serialize)]
pub(crate) struct SessionOutput {
    output: String,
    exited: bool,
    exit_code: Option<i32>,
}

fn session_error(err: crate::terminal::unified_exec::TerminalSessionError) -> crate::error::AppError {
    crate::error::AppError::LocalShell(err.to_string())
}

/// 打开会话的回执：会话 id + 初始输出（首窗收集的 shell 启动横幅/提示符）
#[cfg_attr(target_os = "android", allow(dead_code))]
#[derive(Serialize)]
pub(crate) struct OpenReceipt {
    session_id: i32,
    output: String,
}

/// 打开持久会话：默认交互 shell + PTY + 默认沙箱档；行列来自前端实际布局
#[cfg_attr(target_os = "android", allow(dead_code))]
#[tauri::command(async)]
pub(crate) async fn terminal_open(
    cwd: String,
    rows: Option<u16>,
    cols: Option<u16>,
) -> Result<Option<OpenReceipt>> {
    #[cfg(target_os = "android")]
    {
        let _ = (cwd, rows, cols);
        Ok(None)
    }
    #[cfg(not(target_os = "android"))]
    {
        let dir = if cwd.trim().is_empty() {
            match std::env::var("USERPROFILE") {
                Ok(profile) => std::path::PathBuf::from(profile),
                Err(_) => std::env::current_dir()?,
            }
        } else {
            std::path::PathBuf::from(cwd.trim())
        };
        let size = crate::terminal::support::terminal_size::pty_size(
            rows.unwrap_or(24),
            cols.unwrap_or(80),
        );
        // 人类终端页：短首窗、不等 Windows 10s 地板，界面立刻显示
        let opened = crate::terminal::unified_exec::unified_exec_sessions()
            .open_interactive(dir, size)
            .await
            .map_err(session_error)?;
        Ok(Some(OpenReceipt {
            session_id: opened.session_id.0,
            output: opened.output.output,
        }))
    }
}

/// 窗口尺寸变化时同步 PTY 行列（PSReadLine 按新宽度重新排版）
#[cfg_attr(target_os = "android", allow(dead_code))]
#[tauri::command(async)]
pub(crate) async fn terminal_resize(
    session_id: i32,
    rows: u16,
    cols: u16,
) -> Result<()> {
    #[cfg(target_os = "android")]
    {
        let _ = (session_id, rows, cols);
        Ok(())
    }
    #[cfg(not(target_os = "android"))]
    {
        crate::terminal::unified_exec::unified_exec_sessions()
            .resize(
                crate::terminal::unified_exec::SessionId(session_id),
                crate::terminal::support::terminal_size::pty_size(rows, cols),
            )
            .await
            .map_err(session_error)?;
        Ok(())
    }
}

/// 向会话喂输入（纯写入，不进收集窗口）。
///
/// [qingqian] 输出唯一出口是 terminal_read 轮询：write 与 read 同抢输出缓冲
/// 会让回显/退格序列被拆散乱序（键入删不掉、显示卡顿）的根因就在这。
#[cfg_attr(target_os = "android", allow(dead_code))]
#[tauri::command(async)]
pub(crate) async fn terminal_write(session_id: i32, stdin: String) -> Result<()> {
    #[cfg(target_os = "android")]
    {
        let _ = (session_id, stdin);
        Ok(())
    }
    #[cfg(not(target_os = "android"))]
    {
        crate::terminal::unified_exec::unified_exec_sessions()
            .write_only(crate::terminal::unified_exec::SessionId(session_id), &stdin)
            .await
            .map_err(session_error)?;
        Ok(())
    }
}

/// 拉走自上次以来的输出增量；退出后返回收尾输出
#[cfg_attr(target_os = "android", allow(dead_code))]
#[tauri::command(async)]
pub(crate) async fn terminal_read(session_id: i32) -> Result<Option<SessionOutput>> {
    #[cfg(target_os = "android")]
    {
        let _ = session_id;
        Ok(None)
    }
    #[cfg(not(target_os = "android"))]
    {
        let output = crate::terminal::unified_exec::unified_exec_sessions()
            .read(crate::terminal::unified_exec::SessionId(session_id))
            .await
            .map_err(session_error)?;
        Ok(Some(SessionOutput {
            output: output.output,
            exited: output.exited,
            exit_code: output.exit_code,
        }))
    }
}

/// 关闭会话：杀进程树
#[cfg_attr(target_os = "android", allow(dead_code))]
#[tauri::command(async)]
pub(crate) async fn terminal_close(session_id: i32) -> Result<()> {
    #[cfg(target_os = "android")]
    {
        let _ = session_id;
        Ok(())
    }
    #[cfg(not(target_os = "android"))]
    {
        crate::terminal::unified_exec::unified_exec_sessions()
            .close(crate::terminal::unified_exec::SessionId(session_id))
            .await
            .map_err(session_error)?;
        Ok(())
    }
}
