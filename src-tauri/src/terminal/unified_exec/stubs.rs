// [qingqian] codex core 内部生态的本地薄占位层。
// Codex 的 unified_exec 深度依赖 Session/审批/插件/事件总线等 core 内部模块，青签均不存在。
// 这里的原则：
// 1) 会话（Session/StepContext/TurnContext）退化为最小纯数据，供轨迹与 env 注入使用；
// 2) 审批一律 bypass（DeferredNetworkApproval 恒已批准、stdin 审批恒不触发）；
// 3) 插件指标/归档恒 None，事件发射走 async_watcher 的 mpsc 通道；
// 4) 被剥离的远端执行器/守卫审批不在此伪装，由调用侧明确报错。

use std::sync::Arc;
use std::time::Duration;

use rand::Rng;
use rand::rng;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use codex_protocol::models::ActivePermissionProfile;
use codex_utils_path_uri::PathUri;

use crate::terminal::support::error::CodexErr;
use crate::terminal::support::output_truncation::TruncationPolicy;

use super::output::CapturedStream;
use super::UnifiedExecProcessManager;

/// 最小会话占位：只有线程 ID / 会话 ID / 服务柄。
/// Codex 的 Session 携带对话、审批、遥测等重状态，青签终端会话没有这些。
pub(crate) struct Session {
    pub(crate) thread_id: String,
    session_id: String,
    pub(crate) services: Arc<SessionServices>,
}

impl Session {
    pub(crate) fn new(services: Arc<SessionServices>) -> Self {
        let thread_id = format!("tty-{:06}", rng().random_range(0..1_000_000));
        Self {
            session_id: thread_id.clone(),
            thread_id,
            services,
        }
    }

    pub(crate) fn session_id(&self) -> String {
        self.session_id.clone()
    }

    /// 审批交付暂停状态：青签无审批交付，恒不暂停。
    pub(crate) fn subscribe_elicitation_pause_state(&self) -> watch::Receiver<bool> {
        self.services.elicitations.pause_state.subscribe()
    }

    /// 会话事件出口：青签没有 EventMsg 总线，终端交互事件发到本地通道。
    pub(crate) async fn send_event(&self, _turn: &TurnContext, event: TerminalInteractionEvent) {
        super::async_watcher::publish(TerminalEvent::Interaction(event)).await;
    }
}

/// 会话服务集：只保留 unified_exec 自身需要的两样。
pub(crate) struct SessionServices {
    pub(crate) unified_exec_manager: Arc<UnifiedExecProcessManager>,
    pub(crate) elicitations: Elicitations,
}

impl SessionServices {
    pub(crate) fn new(unified_exec_manager: Arc<UnifiedExecProcessManager>) -> Self {
        Self {
            unified_exec_manager,
            elicitations: Elicitations::default(),
        }
    }
}

/// 一次性执行用的交付/暂停信号：青签没有 steer 与执行预算暂停，恒 false。
pub(crate) struct Elicitations {
    pause_state: watch::Sender<bool>,
    /// 一次性命令的结果交付信号（占位，恒 false）。
    pub(crate) tool_results: watch::Sender<bool>,
    /// 一次性命令的超时信号（占位，恒 false）。
    pub(crate) command_timeouts: watch::Sender<bool>,
}

impl Default for Elicitations {
    fn default() -> Self {
        let (pause_state, _) = watch::channel(false);
        let (tool_results, _) = watch::channel(false);
        let (command_timeouts, _) = watch::channel(false);
        Self {
            pause_state,
            tool_results,
            command_timeouts,
        }
    }
}

/// 最小步进上下文：轨迹归因需要的回合句柄与模型信息。
pub(crate) struct StepContext {
    pub(crate) turn: Arc<TurnContext>,
    pub(crate) settings: Settings,
    /// 回合级取消令牌（青签由调用方注入；默认不取消）。
    pub(crate) turn_cancellation: CancellationToken,
}

impl Default for StepContext {
    fn default() -> Self {
        Self {
            turn: Arc::new(TurnContext::default()),
            settings: Settings::default(),
            turn_cancellation: CancellationToken::new(),
        }
    }
}

impl StepContext {
    /// Codex 里返回当前模型上下文；青签无模型上下文，占位空值。
    pub(crate) fn model_context(&self) -> ModelContext {
        ModelContext
    }
}

/// 模型信息占位：只保留输出截断策略。
#[derive(Default)]
pub(crate) struct Settings {
    pub(crate) model_info: Arc<ModelInfo>,
}

#[derive(Default)]
pub(crate) struct ModelInfo {
    pub(crate) truncation_policy: Option<TruncationPolicy>,
}

/// Codex 的模型上下文（供子代理/图片等），青签无此概念。
#[derive(Default)]
pub(crate) struct ModelContext;

/// 最小回合上下文。
#[derive(Default)]
pub(crate) struct TurnContext {
    /// 回合子 ID（进入轨迹字段，青签用 call_id 复用）。
    pub(crate) sub_id: String,
}

impl TurnContext {
    /// 青签无严格复审策略。
    pub(crate) fn strict_auto_review_enabled(&self) -> bool {
        false
    }
}

/// 环境身份数据（selection 子集）。
#[derive(Clone, Debug)]
pub(crate) struct EnvironmentSelection {
    pub(crate) environment_id: String,
    pub(crate) cwd: PathUri,
}

/// 最小回合环境：恒本地执行器、恒本地 shell 策略。
#[derive(Clone, Debug)]
pub(crate) struct TurnEnvironment {
    pub(crate) selection: EnvironmentSelection,
    /// 青签不支持 shell 快照回放（ShellSnapshotV2 剥离），恒 false。
    pub(crate) shell_snapshot_v2_supported: bool,
}

impl Default for TurnEnvironment {
    fn default() -> Self {
        Self {
            selection: EnvironmentSelection {
                environment_id: super::exec_server_local::LOCAL_ENVIRONMENT_ID.to_string(),
                // 仅供展示的占位 cwd；真实会话由 open 路径传入题述 cwd。
                cwd: PathUri::from_abs_path(
                    &codex_utils_absolute_path::AbsolutePathBuf::from_absolute_path(
                        std::env::temp_dir(),
                    )
                    .expect("TEMP directory is an absolute path"),
                ),
            },
            shell_snapshot_v2_supported: false,
        }
    }
}

impl TurnEnvironment {
    pub(crate) fn environment(&self) -> Environment {
        Environment
    }

    pub(crate) fn shell_environment_policy(&self) -> ShellEnvironmentPolicy {
        ShellEnvironmentPolicy::default()
    }

    /// 青签只有默认权限档案，无命名档案切换。
    pub(crate) fn active_permission_profile(&self) -> Option<ActivePermissionProfile> {
        None
    }
}

/// 执行器环境占位：恒本地（远端分支已剥离，调用侧明确报错）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Environment;

impl Environment {
    pub(crate) fn is_remote(&self) -> bool {
        false
    }
}

/// shell 环境策略子集（vendored protocol 未收录该类型，按 codex 形状落地）。
#[derive(Clone, Debug, Default)]
pub(crate) struct ShellEnvironmentPolicy {
    pub(crate) inherit: ShellEnvironmentInherit,
    pub(crate) ignore_default_excludes: bool,
    pub(crate) exclude: Vec<String>,
    pub(crate) r#set: std::collections::HashMap<String, String>,
    pub(crate) include_only: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) enum ShellEnvironmentInherit {
    /// 继承全部父进程环境，再按 exclude 剔除。
    #[default]
    All,
    /// 不继承任何环境。
    None,
    /// 只继承列出的变量。
    IncludeOnly(Vec<String>),
}

/// 命令解析结果子集：最终 argv。
#[derive(Debug, Clone)]
pub(crate) struct ResolvedCommand {
    pub(crate) command: Vec<String>,
}

/// 预备好的执行命令（形状照 codex tools::handlers::unified_exec::preparation，
/// 审批/权限推导字段随审批系统剥离）。
#[derive(Debug, Clone)]
pub(crate) struct PreparedExecCommand {
    pub(crate) turn_environment: TurnEnvironment,
    pub(crate) resolved: ResolvedCommand,
    pub(crate) hook_command: String,
    pub(crate) cwd: PathUri,
    pub(crate) tty: bool,
    // [qingqian] PTY 初始行列（真终端 UI 尺寸同步链的起点）
    pub(crate) size: codex_utils_pty::TerminalSize,
    // [qingqian] true = 首窗不套 Windows 10s 地板：人类终端页靠轮询流式上屏，
    // 不必等满；AI 工具会话保持上游行为（false）。
    pub(crate) bypass_windows_yield_floor: bool,
    pub(crate) yield_time_ms: u64,
    pub(crate) max_output_tokens: Option<usize>,
    /// Some = 一次性执行的总超时；None = 交互式可驻留会话。
    pub(crate) completion_timeout: Option<Duration>,
}

/// 受管网络的延迟审批：青签无受管网络代理，全部按已批准处理。
#[derive(Clone, Debug)]
pub(crate) struct DeferredNetworkApproval;

impl DeferredNetworkApproval {
    /// 审批收口：恒成功（bypass）。
    pub(crate) fn finish(&self) -> Result<(), ToolError> {
        Ok(())
    }

    /// 取消令牌：永不取消（无网络审批裁决者）。
    pub(crate) fn cancellation_token(&self) -> CancellationToken {
        CancellationToken::new()
    }

    /// 远端裁决排空信号：青签没有远端裁决者，pending 恒挂起（等价于已排空）。
    pub(crate) async fn remote_decisions_drained(&self) {
        std::future::pending::<()>().await;
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        false
    }
}

/// 网络审批收口（bypass：恒成功）。
pub(crate) fn finish_deferred_network_approval(
    _deferred: Option<DeferredNetworkApproval>,
) -> Result<(), ToolError> {
    Ok(())
}

/// 工具沙箱错误（照 codex tools::sandboxing::ToolError 的两变体）。
#[derive(Debug)]
pub(crate) enum ToolError {
    Rejected(String),
    Codex(CodexErr),
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ToolError::Rejected(message) => write!(f, "{message}"),
            ToolError::Codex(err) => write!(f, "{err}"),
        }
    }
}

/// 工具名占位（保留 plain 构造形状）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolName(pub(crate) String);

impl ToolName {
    pub(crate) fn plain(name: &str) -> Self {
        Self(name.to_string())
    }
}

/// 插件指标侧车占位：青签无插件系统。
#[derive(Debug, Clone, Default)]
pub(crate) struct PluginMetricsSidecar;

/// 插件命令归档占位：青签无插件系统。
#[derive(Debug, Clone, Default)]
pub(crate) struct PluginCommandAttribution;

/// 插件输出变量剥离（青签无插件输出，no-op 保形状）。
pub(crate) fn strip_output_env(_env: &mut std::collections::HashMap<String, String>) {}

/// 插件指标聚合（青签无插件系统，no-op 保调用形状）。
pub(crate) async fn finish_and_track_measurements(
    _sidecar: Option<PluginMetricsSidecar>,
    _exit_code: i32,
    _session: &Arc<Session>,
    _turn: &Arc<TurnContext>,
    _model_context: &ModelContext,
    _call_id: &str,
) {
}

/// exec-server 启动守卫占位：本地路径无需交接（handoff 恒 None）。
#[derive(Debug, Default)]
pub(crate) struct CommandApprovalGuard;

impl CommandApprovalGuard {
    /// Codex 里交接审批发布权（返回提案时间戳与发布令牌）；青签无审批，恒 None。
    pub(crate) fn handoff(
        &mut self,
    ) -> Option<(u64, tokio_util::task::task_tracker::TaskTrackerToken)> {
        None
    }

    pub(crate) async fn fail(&mut self) {}
}

/// 工具调用上下文壳（形状照 codex tools::sandboxing::ToolCtx 的必要子集）。
pub(crate) struct ToolCtx {
    pub(crate) session: Arc<Session>,
    pub(crate) step_context: Arc<StepContext>,
    pub(crate) cancellation_token: CancellationToken,
    pub(crate) call_id: String,
    pub(crate) tool_name: ToolName,
}

/// 打开的会话尝试（形状照 codex tools::runtimes::unified_exec）。
pub(crate) struct UnifiedExecAttempt {
    pub(crate) command_approval: CommandApprovalGuard,
    pub(crate) process: super::process::UnifiedExecProcess,
    pub(crate) metrics_sidecar: Option<PluginMetricsSidecar>,
    pub(crate) permissions: super::stdin_approval::TerminalPermissions,
}

/// 工具事件发射器占位：begin 只往本地通道发 Started 事实，不做审批/持久化。
pub(crate) struct ToolEmitter {
    call_id: String,
    command: Vec<String>,
    cwd: PathUri,
    process_id: Option<String>,
}

impl ToolEmitter {
    pub(crate) fn unified_exec(
        command: &[String],
        cwd: PathUri,
        _source: ExecCommandSource,
        process_id: Option<String>,
        _attribution: Option<PluginCommandAttribution>,
    ) -> Self {
        Self {
            call_id: String::new(),
            command: command.to_vec(),
            cwd,
            process_id,
        }
    }

    /// 事件开始事实进通道（真实事实，供前端展示），不伪装模型输出。
    pub(crate) async fn begin(&self, ctx: ToolEventCtx<'_>) {
        super::async_watcher::publish(TerminalEvent::Started {
            call_id: ctx.call_id.clone(),
            command: self.command.clone(),
            cwd: self.cwd.clone(),
            process_id: self.process_id.clone(),
        })
        .await;
    }
}

/// Codex 的命令来源枚举子集（只保留 unified exec 用到的变体）。
#[derive(Debug, Clone, Copy)]
pub(crate) enum ExecCommandSource {
    UnifiedExecStartup,
}

/// 工具事件上下文占位（只保留调用方会赋值的字段）。
pub(crate) struct ToolEventCtx<'a> {
    pub(crate) call_id: String,
    pub(crate) model_context: Option<&'a ModelContext>,
    pub(crate) proposal_started_at_ms: Option<u64>,
}

impl<'a> ToolEventCtx<'a> {
    pub(crate) fn new(
        _session: &Session,
        _turn: &TurnContext,
        _model_info: &Arc<ModelInfo>,
        call_id: &str,
        _turn_diff_tracker: Option<bool>,
    ) -> Self {
        Self {
            call_id: call_id.to_string(),
            model_context: None,
            proposal_started_at_ms: None,
        }
    }
}

/// 终端交互事件（替代 codex_protocol::protocol::TerminalInteractionEvent）。
#[derive(Debug, Clone)]
pub(crate) struct TerminalInteractionEvent {
    pub(crate) call_id: String,
    pub(crate) process_id: String,
    pub(crate) stdin: String,
}

/// 本地终端事件流（替代 EventMsg 总线，经 async_watcher 的 mpsc 通道投递）。
#[derive(Debug, Clone)]
pub(crate) enum TerminalEvent {
    /// 输出增量（照 support::events::ExecDelta 形状）。
    Delta(crate::terminal::support::events::ExecDelta),
    Started {
        call_id: String,
        command: Vec<String>,
        cwd: PathUri,
        process_id: Option<String>,
    },
    Interaction(TerminalInteractionEvent),
    End {
        call_id: String,
        command: Vec<String>,
        cwd: PathUri,
        process_id: Option<String>,
        exit_code: i32,
        duration: Duration,
        timed_out: bool,
        aggregated_output: String,
    },
    Failed {
        call_id: String,
        command: Vec<String>,
        cwd: PathUri,
        process_id: Option<String>,
        message: String,
        aggregated_output: String,
    },
}

/// exec_command 工具输出（形状照 codex tools::context::ExecCommandToolOutput）。
#[derive(Debug)]
pub(crate) struct ExecCommandToolOutput {
    pub(crate) event_call_id: String,
    pub(crate) chunk_id: String,
    pub(crate) wall_time: Duration,
    pub(crate) raw_output: CapturedStream,
    pub(crate) truncation_policy: Option<TruncationPolicy>,
    pub(crate) max_output_tokens: Option<usize>,
    pub(crate) process_id: Option<i32>,
    pub(crate) exit_code: Option<i32>,
    pub(crate) original_token_count: Option<usize>,
    pub(crate) hook_command: Option<String>,
    pub(crate) tool_cwd: Option<PathUri>,
}

/// 后台终端信息（照 codex codex_thread::BackgroundTerminalInfo）。
#[derive(Debug, Clone)]
pub(crate) struct BackgroundTerminalInfo {
    pub(crate) item_id: String,
    pub(crate) process_id: String,
    pub(crate) command: String,
    pub(crate) cwd: PathUri,
}

/// 命令会话快照（照 codex context::world_state）。
#[derive(Debug, Clone)]
pub(crate) struct CommandSession {
    pub(crate) session_id: i32,
    pub(crate) status: CommandSessionStatus,
    pub(crate) in_use: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommandSessionStatus {
    Running,
    Exited,
}

#[derive(Debug, Default)]
pub(crate) struct CommandSessionsState {
    pub(crate) sessions: Vec<CommandSession>,
}

impl CommandSessionsState {
    pub(crate) fn new(sessions: impl IntoIterator<Item = CommandSession>) -> Self {
        Self {
            sessions: sessions.into_iter().collect(),
        }
    }
}

/// shell 快照文件占位：青签不支持快照回放，仅保留字段形状。
#[derive(Debug)]
pub(crate) struct ShellSnapshotFile;
