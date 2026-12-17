use rand::Rng;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::collections::HashSet;
use std::future::Future;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use tokio::sync::watch;
use tokio::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::task_tracker::TaskTrackerToken;
use tracing::Instrument;

use super::oneshot::Completion;
use super::process::OutputDrainPolicy;

// [qingqian] 以下引用全部换成本地层：
// - codex core 内部类型（Session/审批/插件/事件总线）→ stubs 占位；
// - codex_exec_server → exec_server_local（远端分支明确报错）；
// - ExecRequest 用 vendored sandboxing 的既有形状，exec_server_* 字段已随远端剥离。
use super::stubs::BackgroundTerminalInfo;
use super::stubs::CommandApprovalGuard;
use super::stubs::DeferredNetworkApproval;
use super::stubs::ExecCommandToolOutput;
use super::stubs::Environment;
use super::stubs::PluginCommandAttribution;
use super::stubs::PluginMetricsSidecar;
use super::stubs::TerminalInteractionEvent;
use super::stubs::ToolCtx;
use super::stubs::ToolEmitter;
use super::stubs::ToolError;
use super::stubs::ToolEventCtx;
use super::stubs::UnifiedExecAttempt;
use super::stubs::finish_and_track_measurements;
use super::stubs::finish_deferred_network_approval;
use super::stubs::strip_output_env;
use crate::exec::ExecCapturePolicy;
use crate::exec::ExecExpiration;
use crate::sandboxing::ExecRequest;
use crate::terminal::support::output_truncation::approx_tokens_from_byte_count;
use codex_sandboxing::SandboxManager;
use codex_sandboxing::SandboxType;
use codex_sandboxing::SandboxablePreference;
use codex_sandboxing::WindowsSandboxProxySettingsMode;
use codex_protocol::sandbox::effective_windows_sandbox_type;
use codex_protocol::shell_environment::CODEX_THREAD_ID_ENV_VAR;
use codex_protocol::shell_environment::set_tool_call_id_env_var;
use codex_utils_head_tail_buffer::HeadTailBuffer;
use codex_utils_path_uri::PathUri;

use super::async_watcher::emit_exec_end_for_unified_exec;
use super::async_watcher::emit_failed_exec_end_for_unified_exec;
use super::async_watcher::exit_watcher;
use super::async_watcher::start_streaming_output;
use super::exec_server_local::ExecEnvPolicy;
use super::exec_server_local::LOCAL_ENVIRONMENT_ID;
use super::errors::UnifiedExecError;
use super::output::CapturedStream;
use super::process::OutputBuffers;
use super::process::OutputHandles;
use super::process::UnifiedExecProcess;
use super::shell_snapshot::shell_snapshot_request;
use super::stdin_approval::TerminalPermissions;
use super::stdin_approval::TerminalSandboxSource;
use super::stubs::ShellEnvironmentInherit;
use super::stubs::ShellEnvironmentPolicy;

use super::clamp_yield_time;
use super::generate_chunk_id;
use super::take_plugin_metrics_sidecar;
use super::trace_id;
use super::ExecCommandRequest;
use super::MAX_UNIFIED_EXEC_PROCESSES;
use super::MAX_YIELD_TIME_MS;
use super::MIN_EMPTY_YIELD_TIME_MS;
use super::MIN_YIELD_TIME_MS;
use super::ProcessEntry;
use super::ProcessStore;
use super::TerminalSession;
use super::UNIFIED_EXEC_OUTPUT_MAX_BYTES;
use super::UnifiedExecContext;
use super::UnifiedExecProcessManager;
use super::WriteStdinRequest;
use super::WriteStdinInteractionEvent;

const UNIFIED_EXEC_ENV: [(&str, &str); 10] = [
    ("NO_COLOR", "1"),
    ("TERM", "dumb"),
    ("LANG", "C.UTF-8"),
    ("LC_CTYPE", "C.UTF-8"),
    ("LC_ALL", "C.UTF-8"),
    ("COLORTERM", ""),
    ("PAGER", "cat"),
    ("GIT_PAGER", "cat"),
    ("GH_PAGER", "cat"),
    ("CODEX_CI", "1"),
];
const NETWORK_ACCESS_DENIED_MESSAGE: &str =
    "Network access was denied by the sandbox network proxy.";
const LATE_NETWORK_DENIAL_GRACE_PERIOD: Duration = Duration::from_millis(100);
const POST_EXIT_CLOSE_WAIT_CAP: Duration = Duration::from_millis(50);
// [qingqian] stdin 审批的字节上限随审批流剥离，保留常量形以备审查流回归。
#[allow(dead_code)]
const MAX_STDIN_APPROVAL_BYTES: usize = 8_000;
const INTERRUPT: &str = "\u{3}";

// [qingqian] 本地 exec_env：codex core/src/exec_env.rs 的函数形状，供子进程 env 注入。
const CODEX_PERMISSION_PROFILE_ENV_VAR: &str = "CODEX_PERMISSION_PROFILE";
const CODEX_VERSION_ENV_VAR: &str = "CODEX_VERSION";
const CODEX_APPLY_PATCH_PRESERVE_LINE_ENDINGS_ENV_VAR: &str =
    "CODEX_APPLY_PATCH_PRESERVE_LINE_ENDINGS";
const CODEX_PLUGIN_METRICS_OUTPUT_ENV_VAR: &str = "CODEX_PLUGIN_METRICS_OUTPUT";

/// 按 shell 环境策略构造子进程 env。
///
/// [qingqian] 初版只实现了 set 注入，丢了 `inherit: All`（默认值）语义——
/// 子进程 env 只剩几个 CODEX_* 注入变量，powershell.exe 缺 SystemRoot/PATH/TEMP
/// 无法完成 .NET 托管加载，报「内部错误 8009001d」后秒退。
/// 现按上游 exec_env.rs 语义补齐：inherit: All → 继承父进程全量 env 再按
/// exclude 剔除；None → 空；IncludeOnly → 只取列出的。身份类变量
/// （NON_INHERITABLE_ENV_VARS）一律不继承。
fn create_env(
    policy: &ShellEnvironmentPolicy,
    _thread_id: Option<&str>,
) -> HashMap<String, String> {
    let mut env = match &policy.inherit {
        ShellEnvironmentInherit::All => std::env::vars()
            .filter(|(name, _)| {
                !codex_protocol::shell_environment::is_non_inheritable_env_var(name)
            })
            .collect::<HashMap<_, _>>(),
        ShellEnvironmentInherit::None => HashMap::new(),
        ShellEnvironmentInherit::IncludeOnly(keys) => std::env::vars()
            .filter(|(name, _)| keys.iter().any(|key| key.eq_ignore_ascii_case(name)))
            .collect(),
    };
    for key in &policy.exclude {
        env.retain(|name, _| !name.eq_ignore_ascii_case(key));
    }
    for (key, value) in &policy.r#set {
        env.insert(key.clone(), value.clone());
    }
    env
}

/// 暴露会话身份与版本号给 shell 命令。
fn inject_session_env(env: &mut HashMap<String, String>, session_id: String) {
    env.insert(
        codex_protocol::shell_environment::CODEX_SESSION_ID_ENV_VAR.to_string(),
        session_id,
    );
    if cfg!(windows) {
        env.retain(|key, _| !key.eq_ignore_ascii_case(CODEX_VERSION_ENV_VAR));
    }
    env.insert(CODEX_VERSION_ENV_VAR.to_string(), env!("CARGO_PKG_VERSION").to_string());
}

/// 把运行时选定的权限档案名注入 shell 环境。
fn inject_permission_profile_env(env: &mut HashMap<String, String>, profile: Option<&String>) {
    if cfg!(windows) {
        env.retain(|key, _| !key.eq_ignore_ascii_case(CODEX_PERMISSION_PROFILE_ENV_VAR));
    } else {
        env.remove(CODEX_PERMISSION_PROFILE_ENV_VAR);
    }
    if let Some(id) = profile {
        env.insert(CODEX_PERMISSION_PROFILE_ENV_VAR.to_string(), id.clone());
    }
}

/// 保留 apply-patch 的行尾规范化兼容行为。
fn inject_apply_patch_env(env: &mut HashMap<String, String>) {
    env.retain(|key, _| {
        !key.eq_ignore_ascii_case(CODEX_APPLY_PATCH_PRESERVE_LINE_ENDINGS_ENV_VAR)
    });
    env.insert(
        CODEX_APPLY_PATCH_PRESERVE_LINE_ENDINGS_ENV_VAR.to_string(),
        "1".to_string(),
    );
}

/// Test-only override for deterministic unified exec process IDs.
///
/// In production builds this value should remain at its default (`false`) and
/// must not be toggled.
static FORCE_DETERMINISTIC_PROCESS_IDS: AtomicBool = AtomicBool::new(false);

pub(super) fn set_deterministic_process_ids_for_tests(enabled: bool) {
    FORCE_DETERMINISTIC_PROCESS_IDS.store(enabled, Ordering::Relaxed);
}

fn deterministic_process_ids_forced_for_tests() -> bool {
    FORCE_DETERMINISTIC_PROCESS_IDS.load(Ordering::Relaxed)
}

pub(super) fn should_use_deterministic_process_ids() -> bool {
    cfg!(test) || deterministic_process_ids_forced_for_tests()
}

pub(super) fn apply_unified_exec_env(mut env: HashMap<String, String>) -> HashMap<String, String> {
    for (key, value) in UNIFIED_EXEC_ENV {
        env.insert(key.to_string(), value.to_string());
    }
    env
}

pub(crate) fn exec_env_policy_from_shell_policy(
    policy: &ShellEnvironmentPolicy,
) -> ExecEnvPolicy {
    let mut exclude = policy
        .exclude
        .iter()
        .map(std::string::ToString::to_string)
        .collect::<Vec<_>>();
    exclude.extend([
        CODEX_PERMISSION_PROFILE_ENV_VAR.to_string(),
        CODEX_VERSION_ENV_VAR.to_string(),
        CODEX_APPLY_PATCH_PRESERVE_LINE_ENDINGS_ENV_VAR.to_string(),
        CODEX_PLUGIN_METRICS_OUTPUT_ENV_VAR.to_string(),
    ]);
    let mut r#set = policy.r#set.clone();
    r#set.retain(|key, _| {
        ![
            CODEX_PERMISSION_PROFILE_ENV_VAR,
            CODEX_VERSION_ENV_VAR,
            CODEX_APPLY_PATCH_PRESERVE_LINE_ENDINGS_ENV_VAR,
            CODEX_PLUGIN_METRICS_OUTPUT_ENV_VAR,
        ]
        .iter()
        .any(|runtime_key| key.eq_ignore_ascii_case(runtime_key))
            && !codex_protocol::shell_environment::is_non_inheritable_env_var(key)
    });
    ExecEnvPolicy {
        inherit: policy.inherit.clone(),
        ignore_default_excludes: policy.ignore_default_excludes,
        exclude,
        r#set,
        include_only: policy
            .include_only
            .iter()
            .map(std::string::ToString::to_string)
            .collect(),
    }
}

/// Borrowed process state prepared for a `write_stdin` or poll operation.
struct PreparedProcessHandles {
    process: Arc<UnifiedExecProcess>,
    output: OutputHandles,
    pause_state: Option<watch::Receiver<bool>>,
    network_approval: Option<DeferredNetworkApproval>,
    call_id: String,
    hook_command: String,
    tool_cwd: Option<PathUri>,
    process_id: i32,
    tty: bool,
}

pub(super) enum ExecMode<'a, 'b> {
    Resumable { publishing: &'a AtomicBool },
    OneShot(&'a mut Completion<'b>),
}

struct InitialExecCommandGuard {
    active: Option<Arc<AtomicBool>>,
    metrics_sidecar: Option<PluginMetricsSidecar>,
    collection_finished: CancellationToken,
}

impl InitialExecCommandGuard {
    async fn finish_plugin_metrics(&mut self, context: &UnifiedExecContext, exit_code: i32) {
        let model_context = context.step_context.model_context();
        finish_and_track_measurements(
            self.metrics_sidecar.take(),
            exit_code,
            &context.session,
            &context.step_context.turn,
            &model_context,
            &context.call_id,
        )
        .await;
    }
}

impl Drop for InitialExecCommandGuard {
    fn drop(&mut self) {
        if let Some(active) = self.active.as_ref() {
            active.store(false, Ordering::Release);
        }
        self.collection_finished.cancel();
    }
}

fn unregister_network_approval_for_entry(entry: &ProcessEntry) {
    if let Some(network_approval) = entry.network_approval.as_ref() {
        let _ = network_approval.finish();
    }
}

async fn finish_network_approval_after_process_exit_for_entry(
    entry: &ProcessEntry,
) -> Result<(), String> {
    finish_deferred_network_approval_after_process_exit(entry.network_approval.clone()).await
}

fn finish_network_approval(deferred: Option<DeferredNetworkApproval>) -> Result<(), String> {
    finish_deferred_network_approval(deferred).map_err(network_approval_error_message)
}

fn network_approval_error_message(err: ToolError) -> String {
    match err {
        ToolError::Rejected(message) => message,
        ToolError::Codex(err) => err.to_string(),
    }
}

fn network_denial_message(deferred: Option<DeferredNetworkApproval>) -> String {
    match finish_deferred_network_approval(deferred) {
        Ok(()) => NETWORK_ACCESS_DENIED_MESSAGE.to_string(),
        Err(err) => network_approval_error_message(err),
    }
}

async fn wait_for_late_network_denial(network_cancelled: &CancellationToken) -> bool {
    tokio::time::timeout(
        LATE_NETWORK_DENIAL_GRACE_PERIOD,
        network_cancelled.cancelled(),
    )
    .await
    .is_ok()
}

async fn finish_deferred_network_approval_after_process_exit(
    deferred: Option<DeferredNetworkApproval>,
) -> Result<(), String> {
    if let Some(approval) = &deferred {
        let network_cancelled = approval.cancellation_token();
        // Finishing below unregisters the call before we report the outcome.
        tokio::select! {
            biased;
            _ = approval.remote_decisions_drained() => {}
            _ = wait_for_late_network_denial(&network_cancelled) => {}
        }
    }
    finish_network_approval(deferred)
}

fn fail_process_with_message(process: &UnifiedExecProcess, message: String) -> UnifiedExecError {
    if let Some(message) = process.failure_message() {
        process.terminate();
        return UnifiedExecError::process_failed(message);
    }

    process.fail_and_terminate(message.clone());
    UnifiedExecError::process_failed(process.failure_message().unwrap_or(message))
}

#[allow(clippy::too_many_arguments)]
async fn emit_failed_initial_exec_end_if_unstored(
    process_stored: bool,
    process: &UnifiedExecProcess,
    context: &UnifiedExecContext,
    request: &ExecCommandRequest,
    cwd: PathUri,
    plugin_attribution: Option<PluginCommandAttribution>,
    output_buffer: Arc<tokio::sync::Mutex<OutputBuffers>>,
    fallback_output: String,
    message: String,
    wall_time: Duration,
) {
    if process_stored {
        return;
    }

    emit_failed_exec_end_for_unified_exec(
        process,
        Arc::clone(&context.session),
        Arc::clone(&context.step_context.turn),
        context.call_id.clone(),
        request.prepared.resolved.command.clone(),
        cwd,
        Some(request.process_id.to_string()),
        plugin_attribution,
        output_buffer,
        fallback_output,
        message,
        wall_time,
    )
    .await;
}

fn terminate_process_on_network_denial(
    process: &Arc<UnifiedExecProcess>,
    deferred: DeferredNetworkApproval,
) -> tokio::task::JoinHandle<()> {
    let network_cancelled = deferred.cancellation_token();
    let process_exited = process.cancellation_token();
    // Startup and the terminal registry own the process; observing it must not keep it alive.
    let process = Arc::downgrade(process);
    tokio::spawn(async move {
        let denied = tokio::select! {
            _ = network_cancelled.cancelled() => true,
            _ = process_exited.cancelled() => {
                if process.upgrade().is_none() {
                    return;
                }
                // A yielded process stays registered until its next poll.
                wait_for_late_network_denial(&network_cancelled).await
            }
        };
        if !denied {
            return;
        }
        let message = network_denial_message(Some(deferred));
        if let Some(process) = process.upgrade() {
            process.fail_and_terminate(message);
        }
    })
}

impl UnifiedExecProcessManager {
    pub(crate) async fn allocate_process_id(&self) -> i32 {
        loop {
            let mut store = self.process_store.lock().await;

            let process_id = if should_use_deterministic_process_ids() {
                // test or deterministic mode
                store
                    .reserved_process_ids
                    .iter()
                    .copied()
                    .max()
                    .map(|m| std::cmp::max(m, 999) + 1)
                    .unwrap_or(1000)
            } else {
                // production mode → random
                rand::rng().random_range(1_000..100_000)
            };

            if store.reserved_process_ids.contains(&process_id) {
                continue;
            }

            store.reserved_process_ids.insert(process_id);
            return process_id;
        }
    }

    pub(crate) async fn release_process_id(&self, process_id: i32) {
        self.release_process(process_id, /*expected_process*/ None)
            .await;
    }

    async fn release_process(
        &self,
        process_id: i32,
        expected_process: Option<&Arc<UnifiedExecProcess>>,
    ) {
        let removed = {
            let mut store = self.process_store.lock().await;
            if let Some(expected) = expected_process
                && !store
                    .processes
                    .get(&process_id)
                    .is_some_and(|entry| Arc::ptr_eq(&entry.process, expected))
            {
                return;
            }
            store.remove(process_id)
        };
        if let Some(entry) = removed {
            unregister_network_approval_for_entry(&entry);
        }
    }

    #[tracing::instrument(
        name = "unified_exec.exec_command",
        level = "info",
        skip_all,
        fields(
            conversation.id = %context.session.thread_id,
            turn_id = trace_id(&context.step_context.turn.sub_id),
            call_id = trace_id(&context.call_id),
            unified_exec_process_id = request.process_id,
            mode = "resumable",
            outcome = tracing::field::Empty,
        )
    )]
    pub(crate) async fn exec_command(
        &self,
        request: ExecCommandRequest,
        context: &UnifiedExecContext,
    ) -> Result<ExecCommandToolOutput, UnifiedExecError> {
        // Dispatch can disappear while a start or end event is being written.
        // Keep driving the same future only while it owns that publication.
        let dropped = CancellationToken::new();
        let _cancel_on_drop = dropped.clone().drop_guard();
        let child = UnifiedExecContext {
            cancellation_token: context.cancellation_token.child_token(),
            ..context.clone()
        };
        let task = async move {
            let manager = &child.session.services.unified_exec_manager;
            if manager.startup_publications.is_closed() {
                manager.release_process_id(request.process_id).await;
                return Err(UnifiedExecError::Cancelled);
            }
            // Both branches run on this task. The flag never crosses tasks.
            let publishing = AtomicBool::new(false);
            let mode = ExecMode::Resumable {
                publishing: &publishing,
            };
            let mut command = Box::pin(manager.exec_command_inner(request, &child, mode));
            tokio::select! {
                biased;
                _ = dropped.cancelled() => {
                    if !publishing.load(Ordering::Relaxed) {
                        return Err(UnifiedExecError::Cancelled);
                    }
                    child.cancellation_token.cancel();
                    command.await
                }
                result = &mut command => result,
            }
        };
        let result = self
            .startup_publications
            .spawn(task.in_current_span())
            .await
            .map_err(|err| UnifiedExecError::process_failed(err.to_string()))?;
        let outcome = match &result {
            Ok(output) if output.process_id.is_some() => "yielded",
            Ok(_) => "exited",
            Err(_) if context.cancellation_token.is_cancelled() => "cancelled",
            Err(_) => "failed",
        };
        tracing::Span::current().record("outcome", outcome);
        result
    }

    pub(super) async fn exec_command_inner(
        &self,
        request: ExecCommandRequest,
        context: &UnifiedExecContext,
        mode: ExecMode<'_, '_>,
    ) -> Result<ExecCommandToolOutput, UnifiedExecError> {
        let (mut completion, publishing) = match mode {
            ExecMode::Resumable { publishing } => (None, Some(publishing)),
            ExecMode::OneShot(completion) => (Some(completion), None),
        };
        let prepared = &request.prepared;
        let command = &prepared.resolved.command;
        let cwd = prepared.cwd.clone();
        let process = self.open_session_with_sandbox(&request, context).await;

        let (attempt, mut deferred_network_approval) = match process {
            Ok((attempt, deferred_network_approval)) => (attempt, deferred_network_approval),
            Err(err) => {
                self.release_process_id(request.process_id).await;
                return Err(err);
            }
        };
        let UnifiedExecAttempt {
            mut command_approval,
            process,
            mut metrics_sidecar,
            permissions,
        } = attempt;
        let process = Arc::new(process);
        // Once a process takes over an open item, cancellation must drive its
        // completion even if the optional attribution lookup is still pending.
        let (started_at_ms, publication) = command_approval.handoff().unzip();
        if let Some(publishing) = publishing.filter(|_| publication.is_some()) {
            publishing.store(true, Ordering::Relaxed);
        }
        if let Some(completion) = completion.as_ref() {
            completion.publish_process(&process);
        }
        let network_denial_monitor = deferred_network_approval
            .as_ref()
            .map(|deferred| terminate_process_on_network_denial(&process, deferred.clone()));

        let output_buffer = Arc::clone(&process.output_handles().output_buffer);
        // Stop a live resumable shell only until registration.
        let resumable = completion.is_none();
        let mut stopped = false;
        let mut stop_if_cancelled = || {
            if resumable
                && !stopped
                && (self.startup_publications.is_closed()
                    || (context.cancellation_token.is_cancelled() && !process.exit_reported()))
            {
                stopped = true;
                process.abandon_start();
            }
            stopped
        };
        let mut stop_on_cancel = async || {
            context.cancellation_token.cancelled().await;
            stop_if_cancelled()
        };
        // [qingqian] 插件归档查找（plugin attribution lookup）随插件系统剥离：恒无归档。
        let attribution_interrupted = false;
        let plugin_attribution: Option<PluginCommandAttribution> = None;
        let emitter = ToolEmitter::unified_exec(
            command,
            cwd.clone(),
            super::stubs::ExecCommandSource::UnifiedExecStartup,
            Some(request.process_id.to_string()),
            plugin_attribution.clone(),
        );
        if let Some(publishing) = publishing {
            publishing.store(true, Ordering::Relaxed);
        }
        let mut publication = publication.filter(|_| attribution_interrupted);
        let mut begin = {
            let context = context.clone();
            let process = Arc::clone(&process);
            Box::pin(async move {
                let model_context = context.step_context.model_context();
                let mut event_ctx = ToolEventCtx::new(
                    context.session.as_ref(),
                    context.step_context.turn.as_ref(),
                    &context.step_context.settings.model_info,
                    &context.call_id,
                    /*turn_diff_tracker*/ None,
                );
                event_ctx.model_context = Some(&model_context);
                event_ctx.proposal_started_at_ms = started_at_ms;
                emitter.begin(event_ctx).await;
                // Serialize remote collection with later polls and final transcript publication.
                let interaction = if process.output_handles().drain_policy
                    == OutputDrainPolicy::WaitForOutputClosure
                {
                    Some(process.interaction_lock().lock_owned().await)
                } else {
                    None
                };
                start_streaming_output(&process, &context);
                interaction
            })
        };
        // If Stop wins, transfer Begin (including any write in progress) to the
        // tracked publisher before dispatch can drop it.
        let (pending_begin, _interaction_guard) = tokio::select! {
            biased;
            true = stop_on_cancel(), if resumable => (Some(begin), None),
            interaction = &mut begin => (None, interaction),
        };
        let start = Instant::now();
        // Persist live sessions and remote output that remains pollable after an early exit.
        let process_stored = (!process.has_exited() && process.exit_code().is_none())
            || (process.output_handles().drain_policy == OutputDrainPolicy::WaitForOutputClosure
                && !process.output_handles().output_closed.is_cancelled());
        let mut initial_exec_command_guard = InitialExecCommandGuard {
            active: None,
            metrics_sidecar,
            collection_finished: process.output_handles().collection_finished.clone(),
        };
        let mut store = if process_stored {
            tokio::select! {
                biased;
                true = stop_on_cancel(), if resumable => None,
                store = self.process_store.lock() => Some(store),
            }
        } else {
            None
        };
        if stop_if_cancelled() {
            store = None;
        }
        if stopped || process_stored {
            let initial_exec_command_active = Arc::new(AtomicBool::new(true));
            initial_exec_command_guard.active = Some(Arc::clone(&initial_exec_command_active));
            Self::handoff_to_exit_watcher(
                store,
                pending_begin,
                Arc::clone(&process),
                context,
                command,
                prepared.hook_command.clone(),
                cwd.clone(),
                prepared.turn_environment.selection.environment_id.clone(),
                permissions,
                plugin_attribution.clone(),
                start,
                request.process_id,
                prepared.tty,
                deferred_network_approval.clone(),
                network_denial_monitor,
                publication.take(),
                initial_exec_command_guard
                    .metrics_sidecar
                    .take()
                    .filter(|_| !stopped),
                Arc::clone(&output_buffer),
                Arc::clone(&initial_exec_command_active),
            );
            if stopped {
                return Err(UnifiedExecError::Cancelled);
            }
            if resumable && context.cancellation_token.is_cancelled() && process.exit_reported() {
                // Only replay remains. Release the shared proxy after the normal
                // denial grace period, even if remote output is still open.
                let _ =
                    finish_deferred_network_approval_after_process_exit(deferred_network_approval)
                        .await;
                return Err(UnifiedExecError::Cancelled);
            }
            if let Some(publishing) = publishing {
                publishing.store(false, Ordering::Relaxed);
            }
        }

        // [qingqian] 人类终端页绕开 Windows 首窗地板（界面靠轮询流式上屏，
        // 无需等满 10s）；AI 会话保持上游行为。
        let yield_time_ms = if prepared.bypass_windows_yield_floor {
            prepared
                .yield_time_ms
                .clamp(MIN_YIELD_TIME_MS, super::MAX_YIELD_TIME_MS)
        } else {
            clamp_yield_time(prepared.yield_time_ms)
        };
        // For the initial exec_command call, we both stream output to events
        // (via start_streaming_output above) and collect a snapshot here for
        // the tool response body.
        let wait = completion.as_ref().map_or_else(
            || Duration::from_millis(yield_time_ms),
            |completion| completion.timeout,
        );
        let deadline = start
            .checked_add(wait)
            .ok_or_else(|| UnifiedExecError::process_failed("timeout_ms is too large".into()))?;
        let elicitations = &context.session.services.elicitations;
        let delivery = (!attribution_interrupted).then(|| elicitations.tool_results.subscribe());
        let collected_output = if let Some(completion) = completion.as_mut() {
            let output = Self::collect_one_shot_output(
                &process,
                delivery,
                elicitations.command_timeouts.subscribe(),
                deadline,
            )
            .await;
            completion.timed_out = process.timed_out();
            output
        } else if let Some(output) = tokio::select! {
            biased;
            _ = context.cancellation_token.cancelled() => None,
            output = Self::collect_output_until_deadline(
                process.output_handles(),
                delivery,
                deadline,
            ) => Some(output),
        } {
            output
        } else if process_stored {
            return Err(UnifiedExecError::Cancelled);
        } else {
            process.output_drained_notify().notified().await;
            HeadTailBuffer::default()
        };
        let wall_time = Instant::now().saturating_duration_since(start);

        let original_token_count = usize::try_from(approx_tokens_from_byte_count(
            collected_output.total_bytes(),
        ))
        .unwrap_or(usize::MAX);
        let output_omitted_bytes = NonZeroUsize::new(collected_output.omitted_bytes());
        let collected = CapturedStream::from(&collected_output);
        let chunk_id = generate_chunk_id();
        if deferred_network_approval
            .as_ref()
            .is_some_and(DeferredNetworkApproval::is_cancelled)
        {
            let message = network_denial_message(deferred_network_approval.take());
            emit_failed_initial_exec_end_if_unstored(
                process_stored,
                &process,
                context,
                &request,
                cwd.clone(),
                plugin_attribution.clone(),
                Arc::clone(&output_buffer),
                collected.text,
                message.clone(),
                wall_time,
            )
            .await;
            self.release_process_id(request.process_id).await;
            return Err(fail_process_with_message(process.as_ref(), message));
        }
        if let Some(message) = process.failure_message() {
            let finish_result = finish_network_approval(deferred_network_approval.take());
            emit_failed_initial_exec_end_if_unstored(
                process_stored,
                &process,
                context,
                &request,
                cwd.clone(),
                plugin_attribution.clone(),
                Arc::clone(&output_buffer),
                collected.text,
                message.clone(),
                wall_time,
            )
            .await;
            self.release_process_id(request.process_id).await;
            if let Err(message) = finish_result {
                return Err(fail_process_with_message(process.as_ref(), message));
            }
            return Err(UnifiedExecError::process_failed(message));
        }
        let process_id = request.process_id;
        let (response_process_id, exit_code) = if process_stored {
            let retention = if completion.is_some() {
                OutputRetention::UntilExit
            } else {
                OutputRetention::UntilCollected
            };
            match self
                .refresh_process_state(process_id, &process, retention)
                .await
            {
                ProcessStatus::Alive { process_id, .. } => (Some(process_id), None),
                ProcessStatus::Exited { exit_code, entry } => {
                    entry.process.cancellation_token().cancel();
                    if let Err(message) = finish_deferred_network_approval_after_process_exit(
                        deferred_network_approval.take(),
                    )
                    .await
                    {
                        return Err(fail_process_with_message(entry.process.as_ref(), message));
                    }
                    if !completion
                        .as_ref()
                        .is_some_and(|completion| completion.timed_out)
                    {
                        process
                            .check_for_sandbox_denial_with_text(&collected.text)
                            .await
                            .map_err(|err| {
                                err.with_output_collection_metadata(
                                    original_token_count,
                                    output_omitted_bytes,
                                )
                            })?;
                    }
                    let metrics_sidecar = entry
                        .plugin_metrics_sidecar
                        .as_ref()
                        .and_then(take_plugin_metrics_sidecar);
                    finish_and_track_measurements(
                        metrics_sidecar,
                        exit_code.unwrap_or(-1),
                        &context.session,
                        &context.step_context.turn,
                        &context.step_context.model_context(),
                        &context.call_id,
                    )
                    .await;
                    (None, exit_code)
                }
                ProcessStatus::Unknown => {
                    return Err(UnifiedExecError::UnknownProcessId { process_id });
                }
            }
        } else {
            // Short-lived command: emit the completed command item immediately
            // using the same helper as the background watcher.
            let finish_result = finish_deferred_network_approval_after_process_exit(
                deferred_network_approval.take(),
            )
            .await;
            if let Err(message) = finish_result {
                emit_failed_initial_exec_end_if_unstored(
                    process_stored,
                    &process,
                    context,
                    &request,
                    cwd.clone(),
                    plugin_attribution.clone(),
                    Arc::clone(&output_buffer),
                    collected.text,
                    message.clone(),
                    wall_time,
                )
                .await;
                self.release_process_id(request.process_id).await;
                return Err(fail_process_with_message(process.as_ref(), message));
            }
            let exit_code = process.exit_code();
            let exit = exit_code.unwrap_or(-1);
            tokio::select! {
                biased;
                _ = context.cancellation_token.cancelled(), if resumable => {}
                () = initial_exec_command_guard.finish_plugin_metrics(context, exit) => {}
            }
            emit_exec_end_for_unified_exec(
                &process,
                Arc::clone(&context.session),
                Arc::clone(&context.step_context.turn),
                context.call_id.clone(),
                command.clone(),
                cwd.clone(),
                Some(process_id.to_string()),
                plugin_attribution.clone(),
                Arc::clone(&output_buffer),
                &collected.text,
                exit,
                wall_time,
                process.timed_out(),
            )
            .await;

            self.release_process_id(request.process_id).await;
            if resumable && context.cancellation_token.is_cancelled() {
                return Err(UnifiedExecError::Cancelled);
            }
            process
                .check_for_sandbox_denial_with_text(&collected.text)
                .await
                .map_err(|err| {
                    err.with_output_collection_metadata(original_token_count, output_omitted_bytes)
                })?;
            (None, exit_code)
        };

        let response = ExecCommandToolOutput {
            event_call_id: context.call_id.clone(),
            chunk_id,
            wall_time,
            raw_output: collected,
            // [qingqian] 截断策略在本地是 Option（无 model_info 全集），直接克隆。
            truncation_policy: context.step_context.settings.model_info.truncation_policy.clone(),
            max_output_tokens: prepared.max_output_tokens,
            process_id: response_process_id,
            exit_code,
            original_token_count: Some(original_token_count),
            hook_command: Some(prepared.hook_command.clone()),
            tool_cwd: (!prepared.turn_environment.environment().is_remote())
                .then(|| prepared.cwd.clone()),
        };

        Ok(response)
    }

    #[tracing::instrument(
        name = "unified_exec.write_stdin",
        level = "info",
        skip_all,
        fields(
            conversation.id = %context.session.thread_id,
            turn_id = trace_id(&context.step_context.turn.sub_id),
            call_id = trace_id(&context.call_id),
            original_exec_call_id = tracing::field::Empty,
            unified_exec_process_id = request.terminal.process_id,
            interaction = if request.input.is_empty() { "poll" } else { "write" },
            outcome = tracing::field::Empty,
        )
    )]
    pub(crate) async fn write_stdin(
        &self,
        context: &UnifiedExecContext,
        request: WriteStdinRequest<'_>,
    ) -> Result<ExecCommandToolOutput, UnifiedExecError> {
        let result = self.write_stdin_inner(context, request).await;
        let outcome = match &result {
            Ok(output) if output.process_id.is_some() => "yielded",
            Ok(_) => "exited",
            Err(UnifiedExecError::Cancelled) => "cancelled",
            Err(_) if context.cancellation_token.is_cancelled() => "cancelled",
            Err(_) => "failed",
        };
        tracing::Span::current().record("outcome", outcome);
        result
    }

    async fn write_stdin_inner(
        &self,
        context: &UnifiedExecContext,
        request: WriteStdinRequest<'_>,
    ) -> Result<ExecCommandToolOutput, UnifiedExecError> {
        let process_id = request.terminal.process_id;
        let locked_process = &request.terminal.process;
        if let Some(call_id) = trace_id(&request.terminal.call_id) {
            tracing::Span::current().record("original_exec_call_id", call_id);
        }
        // Serialize writes and polls on the original terminal.
        let _interaction_guard = locked_process.interaction_lock().lock_owned().await;
        // A queued write must observe strict review enabled while it was waiting.
        let strict_auto_review = context.step_context.turn.strict_auto_review_enabled();
        let approval = {
            let store = self.process_store.lock().await;
            let entry = store
                .processes
                .get(&process_id)
                .filter(|entry| Arc::ptr_eq(&entry.process, locked_process))
                .ok_or(UnifiedExecError::UnknownProcessId { process_id })?;
            entry.stdin_approval(context, request.input, strict_auto_review)?
        };
        if let Some(_unreviewable) = approval {
            // [qingqian] stdin 审批流剥离：stdin_approval 恒 None（见 stdin_approval.rs），
            // 该分支不可达；不做守卫审查、不伪装批准结果。
            match _unreviewable {}
        }

        // Revalidate the identity after approval: a removed process ID can be reused.
        let PreparedProcessHandles {
            process,
            output,
            pause_state,
            network_approval,
            call_id,
            hook_command,
            tool_cwd,
            process_id,
            tty,
            ..
        } = self
            .prepare_process_handles(process_id, locked_process)
            .await?;
        // A Code Mode callback can outlive its turn while approval is pending.
        // Cancel before a write can consume the final output of an exited remote process.
        let has_input = !request.input.is_empty();
        if has_input
            && (context.cancellation_token.is_cancelled()
                || context.step_context.turn_cancellation.is_cancelled())
        {
            return Err(UnifiedExecError::Cancelled);
        }

        let remote_exited =
            process.has_exited() && output.drain_policy == OutputDrainPolicy::WaitForOutputClosure;
        if has_input && !remote_exited {
            if !tty {
                if request.input == INTERRUPT {
                    process.interrupt().await?;
                } else {
                    return Err(UnifiedExecError::StdinClosed);
                }
            } else if let Err(err) = process.write(request.input.as_bytes()).await
                && !process.has_exited()
            {
                if matches!(err, UnifiedExecError::ProcessFailed { .. }) {
                    process.terminate();
                    self.release_process(process_id, Some(locked_process)).await;
                }
                return Err(err);
            }
        }

        let yield_time_ms = {
            // Empty polls use configurable background timeout bounds. Non-empty
            // writes keep a fixed max cap so interactive stdin remains responsive.
            let time_ms = request.yield_time_ms.max(MIN_YIELD_TIME_MS);
            if !has_input {
                time_ms.clamp(MIN_EMPTY_YIELD_TIME_MS, self.max_write_stdin_yield_time_ms)
            } else {
                time_ms.min(MAX_YIELD_TIME_MS)
            }
        };
        let start = Instant::now();
        let deadline = start + Duration::from_millis(yield_time_ms);
        let collected_output =
            Self::collect_output_until_deadline(&output, pause_state, deadline).await;
        let wall_time = Instant::now().saturating_duration_since(start);

        let original_token_count = usize::try_from(approx_tokens_from_byte_count(
            collected_output.total_bytes(),
        ))
        .unwrap_or(usize::MAX);
        let collected = CapturedStream::from(&collected_output);
        let chunk_id = generate_chunk_id();
        if network_approval
            .as_ref()
            .is_some_and(DeferredNetworkApproval::is_cancelled)
        {
            let message = network_denial_message(network_approval.clone());
            self.release_process(process_id, Some(locked_process)).await;
            return Err(fail_process_with_message(process.as_ref(), message));
        }
        if let Some(message) = process.failure_message() {
            let finish_result = finish_network_approval(network_approval.clone());
            self.release_process(process_id, Some(locked_process)).await;
            if let Err(message) = finish_result {
                return Err(fail_process_with_message(process.as_ref(), message));
            }
            return Err(UnifiedExecError::process_failed(message));
        }

        // Only finalize remote sessions after both process exit and output collection.
        let status = self
            .refresh_process_state(process_id, locked_process, OutputRetention::UntilCollected)
            .await;
        let (process_id, exit_code, event_call_id) = match status {
            ProcessStatus::Alive {
                call_id,
                process_id,
            } => (Some(process_id), None, call_id),
            ProcessStatus::Exited { exit_code, entry } => {
                entry.process.cancellation_token().cancel();
                let call_id = entry.call_id.clone();
                if let Err(message) =
                    finish_network_approval_after_process_exit_for_entry(&entry).await
                {
                    return Err(fail_process_with_message(entry.process.as_ref(), message));
                }
                (None, exit_code, call_id)
            }
            ProcessStatus::Unknown => {
                if process.has_exited() {
                    process.wait_for_graceful_termination().await;
                    (None, process.exit_code(), call_id)
                } else {
                    return Err(UnifiedExecError::UnknownProcessId { process_id });
                }
            }
        };

        let response = ExecCommandToolOutput {
            event_call_id,
            chunk_id,
            wall_time,
            raw_output: collected,
            // [qingqian] 截断策略在本地是 Option（无 model_info 全集），包装为 Some。
            truncation_policy: Some(request.truncation_policy),
            max_output_tokens: request.max_output_tokens,
            process_id,
            exit_code,
            original_token_count: Some(original_token_count),
            hook_command: Some(hook_command),
            tool_cwd,
        };

        let should_emit_interaction = has_input || response.process_id.is_some();
        if should_emit_interaction
            && let Some(WriteStdinInteractionEvent { session, turn }) = request.interaction_event
        {
            let interaction = TerminalInteractionEvent {
                call_id: response.event_call_id.clone(),
                process_id: response
                    .process_id
                    .unwrap_or(request.terminal.process_id)
                    .to_string(),
                stdin: request.input.to_string(),
            };
            // [qingqian] 无 EventMsg 总线：交互事件发到本地终端事件通道。
            session.send_event(turn.as_ref(), interaction).await;
        }

        Ok(response)
    }

    /// [qingqian] 仅写入 stdin，不进输出收集窗口——人类终端 UI 专用。
    ///
    /// write_stdin 的收集窗口（≥250ms）与前端轮询同抢输出缓冲：并发键入时
    /// 窗口各收走一块增量，回显/退格序列被拆散乱序（表现为键入删不掉、显示
    /// 卡顿）。UI 路径走这里纯写入，输出唯一出口留给 read 轮询（单消费者）；
    /// AI 工具路径仍用 write_stdin（拿窗口合并输出，异步无妨）。
    pub(crate) async fn write_input_only(
        &self,
        process_id: i32,
        input: &str,
    ) -> Result<(), UnifiedExecError> {
        if input.is_empty() {
            return Ok(());
        }
        let terminal = self.resolve_terminal(process_id).await?;
        let process = terminal.process;
        if process.has_exited() {
            return Err(UnifiedExecError::UnknownProcessId { process_id });
        }
        process.write(input.as_bytes()).await
    }

    async fn refresh_process_state(
        &self,
        process_id: i32,
        expected_process: &Arc<UnifiedExecProcess>,
        retention: OutputRetention,
    ) -> ProcessStatus {
        let mut store = self.process_store.lock().await;
        let Some(entry) = store
            .processes
            .get_mut(&process_id)
            .filter(|entry| Arc::ptr_eq(&entry.process, expected_process))
        else {
            return ProcessStatus::Unknown;
        };

        let process_id = entry.process_id;

        if entry.process.has_exited() {
            let output = entry.process.output_handles();
            // Never wait for output under the shared process-store lock. Retain busy output
            // for another poll; closed, empty output cannot grow again.
            if retention == OutputRetention::UntilCollected
                && output.drain_policy == OutputDrainPolicy::WaitForOutputClosure
                && !entry.process.termination_requested.load(Ordering::Acquire)
                && (!output.output_closed.is_cancelled()
                    || output
                        .output_buffer
                        .try_lock()
                        .map_or(true, |buffer| buffer.pending.total_bytes() > 0))
            {
                return ProcessStatus::Alive {
                    call_id: entry.call_id.clone(),
                    process_id,
                };
            }
            let Some(entry) = store.remove(process_id) else {
                return ProcessStatus::Unknown;
            };
            ProcessStatus::Exited {
                exit_code: entry.process.exit_code(),
                entry: Box::new(entry),
            }
        } else {
            ProcessStatus::Alive {
                call_id: entry.call_id.clone(),
                process_id,
            }
        }
    }

    async fn prepare_process_handles(
        &self,
        process_id: i32,
        expected_process: &Arc<UnifiedExecProcess>,
    ) -> Result<PreparedProcessHandles, UnifiedExecError> {
        let mut store = self.process_store.lock().await;
        let entry = store
            .processes
            .get_mut(&process_id)
            .ok_or(UnifiedExecError::UnknownProcessId { process_id })?;
        if !Arc::ptr_eq(&entry.process, expected_process) {
            return Err(UnifiedExecError::UnknownProcessId { process_id });
        }
        entry.last_used = Instant::now();
        let output = entry.process.output_handles().clone();
        let pause_state = entry
            .session
            .upgrade()
            .map(|session| session.subscribe_elicitation_pause_state());
        Ok(PreparedProcessHandles {
            process: Arc::clone(&entry.process),
            output,
            pause_state,
            network_approval: entry.network_approval.clone(),
            call_id: entry.call_id.clone(),
            hook_command: entry.hook_command.clone(),
            // Capture the original process's locality before it can be removed
            // from the store. A later turn may select a different environment.
            tool_cwd: (entry.environment_id == LOCAL_ENVIRONMENT_ID).then(|| entry.cwd.clone()),
            process_id: entry.process_id,
            tty: entry.tty,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn handoff_to_exit_watcher(
        store: Option<tokio::sync::MutexGuard<'_, ProcessStore>>,
        pending_begin: Option<impl Future + Send + 'static>,
        process: Arc<UnifiedExecProcess>,
        context: &UnifiedExecContext,
        command: &[String],
        hook_command: String,
        cwd: PathUri,
        environment_id: String,
        permissions: TerminalPermissions,
        plugin_attribution: Option<PluginCommandAttribution>,
        started_at: Instant,
        process_id: i32,
        tty: bool,
        network_approval: Option<DeferredNetworkApproval>,
        network_denial_monitor: Option<tokio::task::JoinHandle<()>>,
        publication: Option<TaskTrackerToken>,
        metrics_sidecar: Option<PluginMetricsSidecar>,
        output_buffer: Arc<tokio::sync::Mutex<OutputBuffers>>,
        initial_exec_command_active: Arc<AtomicBool>,
    ) {
        let _ = &hook_command;
        let plugin_metrics_sidecar =
            metrics_sidecar.map(|sidecar| Arc::new(std::sync::Mutex::new(Some(sidecar))));
        let entry = ProcessEntry {
            process: Arc::clone(&process),
            plugin_metrics_sidecar: plugin_metrics_sidecar.clone(),
            call_id: context.call_id.clone(),
            process_id,
            cwd: cwd.clone(),
            initial_exec_command_active,
            hook_command,
            tty,
            environment_id,
            permissions,
            network_approval,
            session: Arc::downgrade(&context.session),
            last_used: started_at,
        };
        let stopped = store.is_none();
        let pruned_entry = store.and_then(|mut store| {
            let pruned_entry = Self::prune_processes_if_needed(&mut store);
            store.processes.insert(process_id, entry);
            process.mark_managed();
            pruned_entry
        });
        let watcher = exit_watcher(
            Arc::clone(&process),
            context,
            command.to_vec(),
            cwd,
            process_id,
            plugin_attribution,
            output_buffer,
            started_at,
            network_denial_monitor,
            publication,
            plugin_metrics_sidecar,
        );
        if stopped {
            let session = Arc::clone(&context.session);
            let publish = async move {
                if let Some(begin) = pending_begin {
                    begin.await;
                }
                watcher.await;
                let manager = &session.services.unified_exec_manager;
                let mut store = manager.process_store.lock().await;
                if !store.processes.contains_key(&process_id) {
                    store.remove(process_id);
                }
            };
            context
                .session
                .services
                .unified_exec_manager
                .startup_publications
                .spawn(publish.in_current_span());
        } else {
            tokio::spawn(watcher);
        }
        // Install the watcher before cancellable cleanup, and outside the process-store lock.
        if let Some(pruned_entry) = pruned_entry {
            unregister_network_approval_for_entry(&pruned_entry);
            pruned_entry.process.terminate();
        }
    }

    /// Local launcher: prepare the default permission profile and spawn the PTY
    /// through the sandbox backend selected by `SandboxManager`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn open_session_with_prepared_exec_env(
        &self,
        process_id: i32,
        request: &ExecRequest,
        _tty_context: Option<&ToolCtx>,
        _windows_sandbox_proxy_settings_mode: WindowsSandboxProxySettingsMode,
        tty: bool,
        size: codex_utils_pty::TerminalSize,
        _environment: &Environment,
    ) -> Result<UnifiedExecProcess, UnifiedExecError> {
        // [qingqian] 远端执行器分支随 exec-server 剥离（exec_server_* 字段已从
        // vendored ExecRequest 删除）：青签只支持本地 PTY/管道进程。
        let _ = process_id;

        // TODO(anp): Keep PathUri through the local PTY/process launch boundary.
        let native_cwd = request
            .cwd()
            .to_abs_path()
            .map_err(|_| UnifiedExecError::ForeignPath {
                path: request.cwd().clone(),
            })?;

        let (program, args) = request
            .program_and_args()
            .ok_or(UnifiedExecError::MissingCommandLine)?;
        let network_proxy_restricting_sid = {
            #[cfg(target_os = "windows")]
            {
                if let Some(launch) = request.native_windows() {
                    launch
                        .network
                        .as_ref()
                        .map(|network| {
                            network
                                .network_proxy_restricting_sid(
                                    launch.network_environment_id.as_deref(),
                                )
                                .ok_or_else(|| {
                                    UnifiedExecError::create_process(
                                        "managed Windows proxy route is missing its restricting SID"
                                            .to_string(),
                                    )
                                })
                        })
                        .transpose()?
                } else {
                    None
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                None::<String>
            }
        };
        let windows_sandbox = request
            .native_windows()
            .map(|launch| codex_sandboxing::WindowsSandboxSpawnRequest {
                permission_profile: &launch.permission_profile,
                workspace_roots: &request.windows_sandbox_workspace_roots,
                windows_sandbox_level: launch.windows_sandbox_level,
                proxy_enforced: request.has_network_proxy(),
                network_proxy_restricting_sid: network_proxy_restricting_sid.as_deref(),
                proxy_settings_mode: _windows_sandbox_proxy_settings_mode,
                filesystem_overrides: request.windows_sandbox_filesystem_overrides.as_ref(),
            });
        let spawn_result = codex_sandboxing::spawn_process(codex_sandboxing::SpawnRequest {
            program,
            args,
            cwd: native_cwd.as_path(),
            env: request.env(),
            arg0: request.arg0(),
            sandbox: request.sandbox(),
            windows_sandbox,
            tty,
            stdin_open: tty,
            size,
            inherited_fds: codex_utils_pty::ChildFds::Attached(request.attachments()),
        })
        .await;
        let spawned =
            spawn_result.map_err(|err| UnifiedExecError::create_process(err.to_string()))?;
        Ok(UnifiedExecProcess::from_spawned(spawned, request.sandbox()))
    }

    /// Startup entry: no approval orchestrator in qingqian — build the local
    /// sandbox request with the default permission profile and launch directly.
    pub(super) async fn open_session_with_sandbox(
        &self,
        request: &ExecCommandRequest,
        context: &UnifiedExecContext,
    ) -> Result<(UnifiedExecAttempt, Option<DeferredNetworkApproval>), UnifiedExecError> {
        let prepared = &request.prepared;
        let shell_environment_policy = prepared.turn_environment.shell_environment_policy();
        let local_policy_env = create_env(&shell_environment_policy, /*thread_id*/ None);
        let mut env = local_policy_env.clone();
        #[cfg(windows)]
        env.retain(|name, _| !name.eq_ignore_ascii_case(CODEX_THREAD_ID_ENV_VAR));
        env.insert(
            CODEX_THREAD_ID_ENV_VAR.to_string(),
            context.session.thread_id.to_string(),
        );
        set_tool_call_id_env_var(&mut env, Some(&context.call_id));
        inject_session_env(&mut env, context.session.session_id());
        inject_apply_patch_env(&mut env);
        let active_permission_profile = prepared.turn_environment.active_permission_profile();
        inject_permission_profile_env(
            &mut env,
            active_permission_profile.as_ref().map(|profile| profile.id.clone()).as_ref(),
        );
        let mut env = apply_unified_exec_env(env);
        strip_output_env(&mut env);
        let mut explicit_env_overrides = shell_environment_policy.r#set.clone();
        strip_output_env(&mut explicit_env_overrides);
        let _ = explicit_env_overrides;
        let shell_snapshot = shell_snapshot_request(prepared, context);
        let _ = shell_snapshot;
        // [qingqian] 无审批编排器/插件指标/受管网络：按默认权限档案 + 默认 Windows 沙箱档位
        // 直接准备本地沙箱请求。
        let cwd_abs = prepared
            .cwd
            .to_abs_path()
            .map_err(|_| UnifiedExecError::ForeignPath {
                path: prepared.cwd.clone(),
            })?;
        let permission_profile =
            crate::terminal::default_permission_profile(cwd_abs.as_path(), &[]);
        let windows_sandbox_level = crate::terminal::default_windows_sandbox_level();
        let windows_sandbox_type = effective_windows_sandbox_type(
            SandboxType::None,
            windows_sandbox_level,
        );
        let sandbox = SandboxManager::new().select_initial(
            &permission_profile,
            SandboxablePreference::Auto,
            windows_sandbox_type,
            /*has_managed_network_requirements*/ false,
        );
        let expiration = ExecExpiration::Cancellation(context.cancellation_token.child_token());
        let exec_request = ExecRequest::new(
            prepared.resolved.command.clone(),
            cwd_abs,
            env,
            expiration,
            ExecCapturePolicy::ShellTool,
            sandbox,
            Vec::new(),
            windows_sandbox_level,
            permission_profile,
            /*arg0*/ None,
        );
        let process = self
            .open_session_with_prepared_exec_env(
                request.process_id,
                &exec_request,
                /*tty_context*/ None,
                WindowsSandboxProxySettingsMode::default(),
                prepared.tty,
                prepared.size,
                &Environment,
            )
            .await?;
        let permissions =
            TerminalPermissions::for_launch(TerminalSandboxSource::Native);
        Ok((
            UnifiedExecAttempt {
                command_approval: CommandApprovalGuard,
                process,
                metrics_sidecar: None,
                permissions,
            },
            // [qingqian] 无受管网络审批：恒 None。
            None,
        ))
    }

    #[tracing::instrument(
        name = "unified_exec.collect_output",
        level = "info",
        skip_all,
        fields(
            outcome = tracing::field::Empty,
            stop_reason = tracing::field::Empty,
            exit_signaled = tracing::field::Empty,
            output_closed = tracing::field::Empty,
        )
    )]
    pub(super) async fn collect_output_until_deadline<const MAX_BYTES: usize>(
        output: &OutputHandles<MAX_BYTES>,
        mut pause_state: Option<watch::Receiver<bool>>,
        mut deadline: Instant,
    ) -> HeadTailBuffer<MAX_BYTES> {
        enum StopReason {
            OutputClosed,
            Deadline,
            PostExitDeadline,
        }

        let OutputHandles {
            output_buffer,
            output_notify,
            output_closed,
            cancellation_token,
            ..
        } = output;
        let mut collected = HeadTailBuffer::default();
        let mut post_exit_deadline: Option<Instant> = None;
        let stop_reason = loop {
            if let Some(receiver) = pause_state.as_mut() {
                let paused_for = Self::wait_while_paused(receiver).await;
                deadline += paused_for;
                if let Some(post_exit) = post_exit_deadline.as_mut() {
                    *post_exit += paused_for;
                }
            }
            // Subscribe before draining. If closure races the drain, wake and
            // drain again so the last chunk cannot land between an empty read and exit.
            let notified = output_notify.notified();
            let closed = output_closed.is_cancelled();
            let drained_output = std::mem::take(&mut output_buffer.lock().await.pending);
            if drained_output.total_bytes() == 0 {
                let exit_signal_received = cancellation_token.is_cancelled();
                if exit_signal_received && closed {
                    break StopReason::OutputClosed;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining == Duration::ZERO {
                    break StopReason::Deadline;
                }

                if exit_signal_received {
                    let now = Instant::now();
                    let close_wait_deadline = *post_exit_deadline
                        .get_or_insert_with(|| now + remaining.min(POST_EXIT_CLOSE_WAIT_CAP));
                    let close_wait_remaining = close_wait_deadline.saturating_duration_since(now);
                    if close_wait_remaining == Duration::ZERO {
                        break StopReason::PostExitDeadline;
                    }
                    tokio::select! {
                        _ = notified => {}
                        _ = output_closed.cancelled() => {}
                        _ = tokio::time::sleep(close_wait_remaining) => break StopReason::PostExitDeadline,
                        _ = Self::wait_for_pause_change(pause_state.as_ref()) => {}
                    }
                    continue;
                }

                tokio::select! {
                    _ = notified => {}
                    _ = cancellation_token.cancelled() => {}
                    _ = tokio::time::sleep(remaining) => break StopReason::Deadline,
                    _ = Self::wait_for_pause_change(pause_state.as_ref()) => {}
                }
                continue;
            }

            collected.push_buffer(drained_output);

            if Instant::now() >= deadline {
                break StopReason::Deadline;
            }
        };

        // [qingqian] 超时分支直接 break，等通知期间到达的字节会留在 pending：
        // 初始窗口会因此漏掉 shell 提示符（表现为必须按键触发重绘才出现）。
        // 返回前补取一次，保证已产生的输出不带出去。
        collected.push_buffer(std::mem::take(&mut output_buffer.lock().await.pending));

        let span = tracing::Span::current();
        span.record(
            "stop_reason",
            match stop_reason {
                StopReason::OutputClosed => "output_closed",
                StopReason::Deadline => "deadline",
                StopReason::PostExitDeadline => "post_exit_deadline",
            },
        );
        span.record("exit_signaled", cancellation_token.is_cancelled());
        span.record("output_closed", output_closed.is_cancelled());
        span.record("outcome", "completed");
        collected
    }

    pub(super) async fn collect_one_shot_output(
        process: &UnifiedExecProcess,
        delivery: Option<watch::Receiver<bool>>,
        mut pause: watch::Receiver<bool>,
        mut deadline: Instant,
    ) -> HeadTailBuffer<UNIFIED_EXEC_OUTPUT_MAX_BYTES> {
        // A steer can release result delivery while the execution budget is still paused.
        // The process buffers output independently, so wait for exit or the execution limit.
        let _ = delivery;
        let timeout = async {
            loop {
                deadline += Self::wait_while_paused(&mut pause).await;
                tokio::select! {
                    biased;
                    _ = pause.changed() => {}
                    _ = tokio::time::sleep_until(deadline) => break,
                }
            }
        };
        tokio::select! {
            biased;
            () = process.wait_for_exit() => {}
            () = timeout => {}
        }

        // A remote exit can precede its ordered output replay. Bound that drain even
        // if the original deadline elapsed during review.
        let drain_deadline = deadline.max(Instant::now() + POST_EXIT_CLOSE_WAIT_CAP);
        if !process.has_exited() && process.exit_reported() {
            let _ = tokio::time::timeout_at(drain_deadline, process.wait_for_exit()).await;
        }
        if !process.has_exited() {
            process.mark_timed_out();
            if let Err(err) = process.terminate_confirmed().await {
                process.fail_and_terminate(err.to_string());
            }
        }
        Self::collect_output_until_deadline(process.output_handles(), delivery, drain_deadline)
            .await
    }

    async fn wait_while_paused(receiver: &mut watch::Receiver<bool>) -> Duration {
        if !*receiver.borrow_and_update() {
            return Duration::ZERO;
        }
        let paused_at = Instant::now();
        let _ = receiver.wait_for(|paused| !*paused).await;
        paused_at.elapsed()
    }

    async fn wait_for_pause_change(pause_state: Option<&watch::Receiver<bool>>) {
        match pause_state {
            Some(pause_state) => {
                let mut receiver = pause_state.clone();
                let _ = receiver.changed().await;
            }
            None => std::future::pending::<()>().await,
        }
    }

    fn prune_processes_if_needed(store: &mut ProcessStore) -> Option<ProcessEntry> {
        if store.processes.len() < MAX_UNIFIED_EXEC_PROCESSES {
            return None;
        }

        let mut meta: Vec<(i32, Instant, bool)> = store
            .processes
            .iter()
            .map(|(id, entry)| (*id, entry.last_used, entry.process.has_exited()))
            .collect();
        let mut found_locked_exited_process = false;

        while let Some(process_id) = Self::process_id_to_prune_from_meta(&meta) {
            let candidate_process = store
                .processes
                .get(&process_id)
                .map(|entry| Arc::clone(&entry.process));
            let candidate_has_exited = candidate_process
                .as_ref()
                .is_some_and(|process| process.has_exited());
            if found_locked_exited_process && !candidate_has_exited {
                // The store may temporarily exceed its soft cap while an exited
                // process is publishing its terminal event. Do not evict a live
                // process just because that exited process is briefly locked.
                return None;
            }

            // Do not prune processes while write_stdin or terminal event
            // publication holds their interaction lock.
            if let Some(interaction_lock) = candidate_process
                .as_ref()
                .map(|process| process.interaction_lock())
                && let Ok(_interaction_guard) = interaction_lock.try_lock_owned()
            {
                return store.remove(process_id);
            }
            found_locked_exited_process |= candidate_has_exited
                || candidate_process.is_some_and(|process| process.has_exited());
            meta.retain(|(id, _, _)| *id != process_id);
        }

        None
    }

    // Centralized pruning policy so we can easily swap strategies later.
    fn process_id_to_prune_from_meta(meta: &[(i32, Instant, bool)]) -> Option<i32> {
        if meta.is_empty() {
            return None;
        }

        let mut by_recency = meta.to_vec();
        by_recency.sort_by_key(|(_, last_used, _)| Reverse(*last_used));
        let protected: HashSet<i32> = by_recency
            .iter()
            .take(8)
            .map(|(process_id, _, _)| *process_id)
            .collect();

        let mut lru = meta.to_vec();
        lru.sort_by_key(|(_, last_used, _)| *last_used);

        if let Some((process_id, _, _)) = lru
            .iter()
            .find(|(process_id, _, exited)| !protected.contains(process_id) && *exited)
        {
            return Some(*process_id);
        }

        lru.into_iter()
            .find(|(process_id, _, _)| !protected.contains(process_id))
            .map(|(process_id, _, _)| process_id)
    }

    /// Exited processes can still have output waiting for a later write_stdin.
    pub(crate) async fn has_processes(&self) -> bool {
        let store = self.process_store.lock().await;
        !store.processes.is_empty() || !self.startup_publications.is_empty()
    }

    pub(crate) async fn terminate_all_processes(&self, graceful: bool) {
        let entries: Vec<ProcessEntry> = {
            let mut processes = self.process_store.lock().await;
            let entries: Vec<ProcessEntry> = processes
                .processes
                .drain()
                .map(|(_, entry)| entry)
                .collect();
            processes.reserved_process_ids.clear();
            entries
        };

        futures::future::join_all(entries.into_iter().map(|entry| async move {
            unregister_network_approval_for_entry(&entry);
            if graceful {
                entry.process.terminate_gracefully().await;
            } else {
                entry.process.terminate();
            }
        }))
        .await;
    }

    pub(crate) async fn resolve_terminal(
        &self,
        process_id: i32,
    ) -> Result<TerminalSession, UnifiedExecError> {
        let store = self.process_store.lock().await;
        let entry = store
            .processes
            .get(&process_id)
            .ok_or(UnifiedExecError::UnknownProcessId { process_id })?;
        Ok(TerminalSession {
            process_id,
            process: Arc::clone(&entry.process),
            call_id: entry.call_id.clone(),
            environment_id: entry.environment_id.clone(),
        })
    }

    pub(crate) async fn list_processes(&self) -> Vec<BackgroundTerminalInfo> {
        let store = self.process_store.lock().await;
        let mut entries = store
            .processes
            .values()
            .filter(|entry| !entry.process.has_exited())
            .collect::<Vec<_>>();
        entries.sort_by_key(|entry| entry.process_id);
        entries
            .into_iter()
            .map(|entry| BackgroundTerminalInfo {
                item_id: entry.call_id.clone(),
                process_id: entry.process_id.to_string(),
                command: entry.hook_command.clone(),
                cwd: entry.cwd.clone(),
            })
            .collect()
    }

    pub(crate) async fn terminate_process(&self, process_id: i32) -> bool {
        let (process, already_exited) = {
            let store = self.process_store.lock().await;
            let Some(entry) = store.processes.get(&process_id) else {
                return false;
            };
            (Arc::clone(&entry.process), entry.process.has_exited())
        };

        if already_exited {
            // Stop the output producer even when only its inherited pipes remain open.
            process.terminate();
        } else if process.terminate_confirmed().await.is_err() {
            return false;
        }

        let entry = {
            let mut store = self.process_store.lock().await;
            let Some(entry) = store.processes.get(&process_id) else {
                return true;
            };
            if !Arc::ptr_eq(&entry.process, &process) {
                return true;
            }
            if entry.initial_exec_command_active.load(Ordering::Acquire) {
                return true;
            }
            let Some(entry) = store.remove(process_id) else {
                return false;
            };
            entry
        };

        unregister_network_approval_for_entry(&entry);
        true
    }
}

#[derive(PartialEq, Eq)]
enum OutputRetention {
    UntilExit,
    UntilCollected,
}

enum ProcessStatus {
    Alive {
        call_id: String,
        process_id: i32,
    },
    Exited {
        exit_code: Option<i32>,
        entry: Box<ProcessEntry>,
    },
    Unknown,
}
