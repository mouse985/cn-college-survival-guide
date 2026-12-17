// [qingqian] 对外全局会话管理器：tokio 静态单例门面，包住原样移植的
// UnifiedExecProcessManager 编排层。Codex 里 unified_exec 由工具处理器逐次构造
// 请求（Session/审批/事件总线都是 core 内部生态），青签没有工具循环生态，cmd 层
// 需要一个固定形状的入口：open / write_stdin / read / close。
// 进程上限沿用 MAX_UNIFIED_EXEC_PROCESSES（64，与原实现一致）；审批/沙箱策略
// 沿用 open_session_with_sandbox 的默认档案（受限令牌 + workspace-write 形态）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;

use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;
use tokio_util::sync::CancellationToken;

use super::ExecCommandRequest;
use super::MIN_YIELD_TIME_MS;
use super::MAX_UNIFIED_EXEC_PROCESSES;
use super::UnifiedExecContext;
use super::WriteStdinInteractionEvent;
use super::WriteStdinRequest;
use super::generate_chunk_id;
use super::output::CapturedStream;
use super::process::OutputHandles;
use super::stubs::PreparedExecCommand;
use super::stubs::ResolvedCommand;
use super::stubs::Session;
use super::stubs::SessionServices;
use super::stubs::StepContext;
use super::stubs::TurnEnvironment;
use super::UnifiedExecProcessManager;
use crate::terminal::support::output_truncation::TruncationPolicy;

/// 会话句柄：就是 unified_exec 内部的 process_id（Codex 亦以 process_id 充当
/// 对外的 session_id，见 UnifiedExecError::UnknownProcessId 的注释）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(pub i32);

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// 一次写入或拉取得到的增量输出与进程状态。
#[derive(Debug, Clone)]
pub struct TerminalOutput {
    /// 本窗口的增量文本（read 拉增量；进程退出后的最后一次 read 返回收尾 transcript）。
    pub output: String,
    /// 进程是否已退出。
    pub exited: bool,
    /// 退出码（未退出或尚未上报时为 None）。
    pub exit_code: Option<i32>,
}

/// 对外门面的错误类型。
#[derive(Debug, thiserror::Error)]
pub enum TerminalSessionError {
    #[error("unknown terminal session id {0}")]
    UnknownSession(i32),
    #[error("{0}")]
    Failed(String),
}

/// 会话记录：进程从内部 store 移除（退出清理）后，门面仍凭这份记录让
/// read 拉到最终 transcript。OutputHandles 是轻量克隆（Arc 句柄），不持
/// UnifiedExecProcess 本体，避免在其 Drop 路径上重复 terminate。
struct SessionRecord {
    handles: OutputHandles,
    hook_command: String,
    #[allow(dead_code)]
    cwd: PathUri,
}

/// 打开会话的回执：会话句柄 + 初始输出（首窗收集到的 shell 启动横幅/提示符）。
///
/// [qingqian] 初始输出必须交给前端上屏：ConPTY 是差分渲染，它默认对端屏幕
/// 已含此前发过的内容；丢掉初始帧，后续增量全部落在错位状态上——提示符
/// 不显示、PSReadLine 重绘画出漂浮乱字（实测见终端页）。
#[derive(Debug, Clone)]
pub struct OpenedSession {
    pub session_id: SessionId,
    pub output: TerminalOutput,
}

/// 全局终端会话管理器。
pub struct UnifiedExecSessions {
    manager: Arc<UnifiedExecProcessManager>,
    session: Arc<Session>,
    step_context: Arc<StepContext>,
    sessions: Mutex<HashMap<i32, SessionRecord>>,
}

static UNIFIED_EXEC_SESSIONS: OnceLock<UnifiedExecSessions> = OnceLock::new();

/// 取全局单例（首次调用时构建 manager + 会话占位）。
pub fn unified_exec_sessions() -> &'static UnifiedExecSessions {
    UNIFIED_EXEC_SESSIONS.get_or_init(|| {
        let manager = Arc::new(UnifiedExecProcessManager::default());
        let session = Arc::new(Session::new(Arc::new(SessionServices::new(Arc::clone(&manager)))));
        UnifiedExecSessions {
            manager,
            session,
            step_context: Arc::new(StepContext::default()),
            sessions: Mutex::new(HashMap::new()),
        }
    })
}

/// 人类终端页的首窗：只等够抓一帧初始画面（横幅/提示符），剩余输出由前端
/// 轮询补齐。AI 工具会话不走这个值，仍用 Windows 10s 地板（clamp_yield_time）。
const UI_FIRST_WINDOW_MS: u64 = 800;

impl UnifiedExecSessions {
    fn context(&self) -> UnifiedExecContext {
        UnifiedExecContext::new(
            Arc::clone(&self.session),
            Arc::clone(&self.step_context),
            CancellationToken::new(),
            generate_chunk_id(),
        )
    }

    /// 打开会话（AI 工具路径）：首窗沿用上游 Windows 10s 地板，让模型回执里
    /// 带上 shell 启动输出；`size` 传宽幅以减少折行。
    pub async fn open(
        &self,
        cwd: PathBuf,
        size: codex_utils_pty::TerminalSize,
    ) -> Result<OpenedSession, TerminalSessionError> {
        self.open_with_window(cwd, size, MIN_YIELD_TIME_MS, /*bypass_windows_floor*/ true)
            .await
    }

    /// 打开会话（人类终端页路径）：首窗压到 [`UI_FIRST_WINDOW_MS`] 且不套
    /// Windows 地板——界面立刻显示，剩余输出由前端轮询流入。
    pub async fn open_interactive(
        &self,
        cwd: PathBuf,
        size: codex_utils_pty::TerminalSize,
    ) -> Result<OpenedSession, TerminalSessionError> {
        self.open_with_window(cwd, size, UI_FIRST_WINDOW_MS, /*bypass_windows_floor*/ true)
            .await
    }

    /// 建会话的共同实现：`first_window_ms` 是首窗收集时长。首窗收集到的初始
    /// 输出随回执返回，调用方必须上屏。
    async fn open_with_window(
        &self,
        cwd: PathBuf,
        size: codex_utils_pty::TerminalSize,
        first_window_ms: u64,
        bypass_windows_floor: bool,
    ) -> Result<OpenedSession, TerminalSessionError> {
        let cwd_abs = AbsolutePathBuf::from_absolute_path(&cwd)
            .map_err(|err| TerminalSessionError::Failed(err.to_string()))?;
        let cwd_uri = PathUri::from_abs_path(&cwd_abs);
        let shell = crate::terminal::shell::default_user_shell();
        let hook_command = shell.shell_path.to_string_lossy().to_string();
        let prepared = PreparedExecCommand {
            turn_environment: TurnEnvironment::default(),
            resolved: ResolvedCommand {
                // 交互 shell：直接启动 shell 本体（无 -c 包装），PTY 提供行编辑与回显。
                command: vec![hook_command.clone()],
            },
            hook_command: hook_command.clone(),
            cwd: cwd_uri.clone(),
            tty: true,
            size,
            bypass_windows_yield_floor: bypass_windows_floor,
            yield_time_ms: first_window_ms,
            max_output_tokens: None,
            completion_timeout: None,
        };
        self.reserve_session_slot()?;
        let process_id = self.manager.allocate_process_id().await;
        let request = ExecCommandRequest {
            prepared,
            process_id,
            network: None,
        };
        let context = self.context();
        let output = self
            .manager
            .exec_command(request, &context)
            .await
            .map_err(|err| TerminalSessionError::Failed(err.to_string()))?;
        let process_id = output.process_id.ok_or_else(|| {
            TerminalSessionError::Failed(format!(
                "interactive shell exited immediately: {}",
                output.raw_output.render(None, None),
            ))
        })?;
        let terminal = self
            .manager
            .resolve_terminal(process_id)
            .await
            .map_err(|err| TerminalSessionError::Failed(err.to_string()))?;
        self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(
            process_id,
            SessionRecord {
                handles: terminal.process.output_handles().clone(),
                hook_command,
                cwd: cwd_uri,
            },
        );
        Ok(OpenedSession {
            session_id: SessionId(process_id),
            output: TerminalOutput {
                output: output.raw_output.render(None, None),
                exited: false,
                exit_code: None,
            },
        })
    }

    /// 向会话写入 stdin 并在短窗口内收集输出（慢命令的后续输出用 [`Self::read`] 拉）。
    pub async fn write_stdin(
        &self,
        session_id: SessionId,
        input: &str,
    ) -> Result<TerminalOutput, TerminalSessionError> {
        let terminal = match self.manager.resolve_terminal(session_id.0).await {
            Ok(terminal) => terminal,
            Err(_) => {
                // 内部 store 已清理（进程退出）：退回最终 transcript。
                return match self.final_output(session_id.0).await {
                    Some(output) => Ok(output),
                    None => Err(TerminalSessionError::UnknownSession(session_id.0)),
                };
            }
        };
        let context = self.context();
        let request = WriteStdinRequest {
            terminal: &terminal,
            input,
            yield_time_ms: MIN_YIELD_TIME_MS,
            max_output_tokens: None,
            truncation_policy: TruncationPolicy::Bytes(super::UNIFIED_EXEC_OUTPUT_MAX_BYTES),
            interaction_event: Some(WriteStdinInteractionEvent {
                session: &self.session,
                turn: &self.step_context.turn,
            }),
        };
        let output = match self.manager.write_stdin(&context, request).await {
            Ok(output) => output,
            Err(err) => {
                // 写入时进程刚退出并被内部 store 清理：退回最终 transcript。
                if matches!(err, super::errors::UnifiedExecError::UnknownProcessId { .. }) {
                    return match self.final_output(session_id.0).await {
                        Some(output) => Ok(output),
                        None => Err(TerminalSessionError::UnknownSession(session_id.0)),
                    };
                }
                return Err(TerminalSessionError::Failed(err.to_string()));
            }
        };
        Ok(TerminalOutput {
            output: output.raw_output.render(None, None),
            exited: output.process_id.is_none(),
            exit_code: output.exit_code,
        })
    }

    /// [qingqian] 纯写入（人类终端 UI 用）：只把字节送进 PTY，不进收集窗口。
    /// 输出唯一出口是 [`Self::read`] 轮询——单消费者，回显顺序有保证。
    pub async fn write_only(
        &self,
        session_id: SessionId,
        input: &str,
    ) -> Result<(), TerminalSessionError> {
        match self.manager.write_input_only(session_id.0, input).await {
            Ok(()) => Ok(()),
            Err(super::errors::UnifiedExecError::UnknownProcessId { .. }) => {
                Err(TerminalSessionError::UnknownSession(session_id.0))
            }
            Err(err) => Err(TerminalSessionError::Failed(err.to_string())),
        }
    }

    /// 拉取自上次以来的增量输出（不等待；无新输出返回空串）。
    pub async fn read(&self, session_id: SessionId) -> Result<TerminalOutput, TerminalSessionError> {
        let record = self
            .session_record(session_id.0)
            .ok_or(TerminalSessionError::UnknownSession(session_id.0))?;
        let exited = match self.manager.resolve_terminal(session_id.0).await {
            Ok(terminal) => terminal.process.has_exited(),
            // 内部 store 已清理（退出后首次 write_stdin 会移除），进程必然已结束。
            Err(_) => true,
        };
        let pending = {
            let mut buffer = record.handles.output_buffer.lock().await;
            std::mem::take(&mut buffer.pending)
        };
        let output = if pending.total_bytes() > 0 {
            CapturedStream::from(&pending).text
        } else if exited {
            // 进程已结束且无待拉增量：返回收尾 transcript（内部 1 MiB 头尾保留）。
            let transcript = record.handles.output_buffer.lock().await.transcript.to_bytes_with_omission_marker();
            String::from_utf8_lossy(&transcript).into_owned()
        } else {
            String::new()
        };
        Ok(TerminalOutput {
            output,
            exited,
            exit_code: if exited {
                self.manager
                    .resolve_terminal(session_id.0)
                    .await
                    .ok()
                    .and_then(|terminal| terminal.process.exit_code())
            } else {
                None
            },
        })
    }

    /// [qingqian] 调整会话的 PTY 行列（真终端 UI 窗口尺寸变化时调用）。
    /// PSReadLine 收到尺寸变化会按新宽度重新排版，行号保持对齐。
    pub async fn resize(
        &self,
        session_id: SessionId,
        size: codex_utils_pty::TerminalSize,
    ) -> Result<(), TerminalSessionError> {
        let terminal = self
            .manager
            .resolve_terminal(session_id.0)
            .await
            .map_err(|_| TerminalSessionError::UnknownSession(session_id.0))?;
        terminal
            .process
            .resize(size)
            .map_err(|err| TerminalSessionError::Failed(err.to_string()))
    }

    /// 终止会话进程并移除门面记录。返回内部 store 是否找到了该进程。
    pub async fn close(&self, session_id: SessionId) -> Result<bool, TerminalSessionError> {
        self.session_record(session_id.0)
            .ok_or(TerminalSessionError::UnknownSession(session_id.0))?;
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&session_id.0);
        Ok(self.manager.terminate_process(session_id.0).await)
    }

    fn session_record(&self, process_id: i32) -> Option<SessionRecord> {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let record = guard.get(&process_id)?;
        Some(SessionRecord {
            handles: record.handles.clone(),
            hook_command: record.hook_command.clone(),
            cwd: record.cwd.clone(),
        })
    }

    /// 会话结束后的最终输出（transcript 尾部）。退出码拿不到：内部 store
    /// 移除条目时一并带走了 exit_code，这里如实返回 None。
    async fn final_output(&self, process_id: i32) -> Option<TerminalOutput> {
        let record = self.session_record(process_id)?;
        let transcript = record
            .handles
            .output_buffer
            .lock()
            .await
            .transcript
            .to_bytes_with_omission_marker();
        Some(TerminalOutput {
            output: String::from_utf8_lossy(&transcript).into_owned(),
            exited: true,
            exit_code: None,
        })
    }

    /// 门面记录上限：与内部 store 的 64 进程上限对齐。只回收已退出会话腾位；
    /// 没有可回收会话时明确报错，不静默挤掉活跃会话（内部 store 的 prune
    /// 仍会按最久未用策略终止最老进程，那是 Codex 原行为）。
    fn reserve_session_slot(&self) -> Result<(), TerminalSessionError> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() < MAX_UNIFIED_EXEC_PROCESSES {
            return Ok(());
        }
        let dead_id = guard
            .iter()
            .find(|(_, record)| record.handles.cancellation_token.is_cancelled())
            .map(|(id, _)| *id);
        match dead_id {
            Some(id) => {
                guard.remove(&id);
                Ok(())
            }
            None => Err(TerminalSessionError::Failed(format!(
                "too many terminal sessions (limit {MAX_UNIFIED_EXEC_PROCESSES}), close one first"
            ))),
        }
    }
}
