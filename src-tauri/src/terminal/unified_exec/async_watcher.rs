// [qingqian] codex unified_exec/async_watcher 的本地薄版：mod.rs 的声明保持原名原位。
// 差异：Codex 把 ExecCommandOutputDelta / ExecCommandEnd 发进 EventMsg 会话总线，
// 青签没有会话总线，改为发进进程级 async_channel（TerminalEvent），cmd_terminal 层
// 可取 Receiver 实时转发给前端。流式输出的 UTF-8 边界缓冲与尾随宽限期逻辑原样保留。

use std::pin::Pin;
use std::sync::Arc;
use std::sync::OnceLock;

use tokio::sync::Mutex;
use tokio::time::Duration;
use tokio::time::Instant;
use tokio::time::Sleep;

use codex_utils_path_uri::PathUri;

use crate::exec::MAX_EXEC_OUTPUT_DELTAS_PER_CALL;
use crate::terminal::support::events::ExecDelta;
use crate::terminal::support::events::ExecOutputStream;

use super::stubs::PluginCommandAttribution;
use super::stubs::Session;
use super::stubs::TerminalEvent;
use super::stubs::TurnContext;
use super::stubs::finish_and_track_measurements;
use super::process::OutputBuffers;
use super::process::UnifiedExecProcess;
use super::SharedPluginMetricsSidecar;
use super::take_plugin_metrics_sidecar;

pub(crate) const TRAILING_OUTPUT_GRACE: Duration = Duration::from_millis(100);

/// 单个输出增量分片上限（照 Codex：下游 JSON 转发不宜处理任意大的 payload）。
const UNIFIED_EXEC_OUTPUT_DELTA_MAX_BYTES: usize = 8192;

fn event_channel()
-> &'static (
    async_channel::Sender<TerminalEvent>,
    async_channel::Receiver<TerminalEvent>,
) {
    static EVENT_CHANNEL: OnceLock<(
        async_channel::Sender<TerminalEvent>,
        async_channel::Receiver<TerminalEvent>,
    )> = OnceLock::new();
    EVENT_CHANNEL.get_or_init(|| async_channel::bounded::<TerminalEvent>(4096))
}

/// 取走终端事件接收端（rx 可 clone，供 cmd_terminal 层实时转发前端）。
pub(crate) fn take_event_receiver() -> Option<async_channel::Receiver<TerminalEvent>> {
    let (_tx, rx) = event_channel();
    Some(rx.clone())
}

/// 进程级发布口：通道满时丢弃事件并告警（不能让前端卡死进程驱动）。
pub(crate) async fn publish(event: TerminalEvent) {
    let (tx, _rx) = event_channel();
    if tx.try_send(event).is_err() {
        tracing::warn!("unified_exec: terminal event channel full or closed, event dropped");
    }
}

struct Emitter {
    remaining_deltas: usize,
    call_id: String,
}

struct Buffer<const MAX_BYTES: usize = UNIFIED_EXEC_OUTPUT_DELTA_MAX_BYTES> {
    pending: Vec<u8>,
    emitter: Emitter,
}

/// Spawn a background task that emits ExecDelta events on UTF‑8 boundaries.
pub(crate) fn start_streaming_output(process: &UnifiedExecProcess, context: &super::UnifiedExecContext) {
    let mut receiver = process.output_receiver();
    let output_drained = process.output_drained_notify();
    let exit_token = process.cancellation_token();
    let output_closed = process.output_handles().output_closed.clone();

    let emitter = Emitter {
        remaining_deltas: MAX_EXEC_OUTPUT_DELTAS_PER_CALL,
        call_id: context.call_id.clone(),
    };

    tokio::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;

        let mut output: Buffer = Buffer {
            pending: Vec::new(),
            emitter,
        };

        let mut grace_sleep: Option<Pin<Box<Sleep>>> = None;

        loop {
            tokio::select! {
                _ = exit_token.cancelled(), if grace_sleep.is_none() => {
                    let deadline = Instant::now() + TRAILING_OUTPUT_GRACE;
                    grace_sleep.replace(Box::pin(tokio::time::sleep_until(deadline)));
                }

                _ = async {
                    if let Some(sleep) = grace_sleep.as_mut() {
                        sleep.as_mut().await;
                    }
                }, if grace_sleep.is_some() => {
                    break;
                }

                _ = output_closed.cancelled(), if grace_sleep.is_some() => break,

                received = receiver.recv() => {
                    let chunk = match received {
                        Ok(chunk) => chunk,
                        Err(RecvError::Lagged(_)) => continue,
                        Err(RecvError::Closed) => break,
                    };

                    output.push(chunk).await;
                }
            }
        }

        // Closure can win the select while the receiver still has queued chunks.
        if output_closed.is_cancelled() {
            loop {
                let chunk = match receiver.try_recv() {
                    Ok(chunk) => chunk,
                    Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                    Err(
                        tokio::sync::broadcast::error::TryRecvError::Empty
                        | tokio::sync::broadcast::error::TryRecvError::Closed,
                    ) => break,
                };

                output.push(chunk).await;
            }
        }

        output.finish().await;
        output_drained.notify_one();
    });
}

/// Build an owned watcher that waits for the PTY to exit and then emits a
/// single End event with the aggregated transcript.
#[allow(clippy::too_many_arguments)]
pub(crate) fn exit_watcher(
    process: Arc<UnifiedExecProcess>,
    context: &super::UnifiedExecContext,
    command: Vec<String>,
    cwd: PathUri,
    process_id: i32,
    plugin_attribution: Option<PluginCommandAttribution>,
    output_buffer: Arc<Mutex<OutputBuffers>>,
    started_at: Instant,
    network_denial_monitor: Option<tokio::task::JoinHandle<()>>,
    publication: Option<tokio_util::task::task_tracker::TaskTrackerToken>,
    plugin_metrics_sidecar: Option<SharedPluginMetricsSidecar>,
) -> impl Future<Output = ()> + Send + 'static + use<> {
    let session_ref = Arc::clone(&context.session);
    let turn_ref = Arc::clone(&context.step_context.turn);
    let model_context = context.step_context.model_context();
    let call_id = context.call_id.clone();
    let exit_token = process.cancellation_token();
    let output_drained = process.output_drained_notify();
    let interaction_lock = process.interaction_lock();

    async move {
        let _publication = publication;
        exit_token.cancelled().await;
        output_drained.notified().await;
        process.wait_for_graceful_termination().await;
        // Deferred network denial deliberately remains observable for a short
        // window after process exit. Do not classify the terminal event until
        // that monitor has settled, even when output closes immediately.
        if let Some(network_denial_monitor) = network_denial_monitor {
            let _ = network_denial_monitor.await;
        }
        let _interaction_guard = interaction_lock.lock_owned().await;

        let duration = Instant::now().saturating_duration_since(started_at);
        let plugin_metrics_sidecar = plugin_metrics_sidecar
            .as_ref()
            .and_then(take_plugin_metrics_sidecar);
        if let Some(message) = process.failure_message() {
            drop(plugin_metrics_sidecar);
            emit_failed_exec_end_for_unified_exec(
                &process,
                session_ref,
                turn_ref,
                call_id,
                command,
                cwd,
                Some(process_id.to_string()),
                plugin_attribution,
                output_buffer,
                String::new(),
                message,
                duration,
            )
            .await;
        } else {
            let exit_code = process.exit_code().unwrap_or(-1);
            let timed_out = process.timed_out();
            finish_and_track_measurements(
                plugin_metrics_sidecar,
                exit_code,
                &session_ref,
                &turn_ref,
                &model_context,
                &call_id,
            )
            .await;
            emit_exec_end_for_unified_exec(
                &process,
                session_ref,
                turn_ref,
                call_id,
                command,
                cwd,
                Some(process_id.to_string()),
                plugin_attribution,
                output_buffer,
                "",
                exit_code,
                duration,
                timed_out,
            )
            .await;
        }
    }
}

impl<const MAX_BYTES: usize> Buffer<MAX_BYTES> {
    async fn push(&mut self, mut bytes: Vec<u8>) {
        const {
            assert!(
                MAX_BYTES >= char::MAX.len_utf8(),
                "a frame must fit one UTF-8 scalar"
            )
        };
        let Self { pending, emitter } = self;

        // Reuse a producer chunk when it fits, retaining only an incomplete
        // UTF-8 suffix for the next push.
        if pending.is_empty() && bytes.len() <= MAX_BYTES {
            emitter
                .emit(|| {
                    let complete = utf8_boundary(&bytes);
                    pending.extend(bytes.drain(complete..));
                    bytes
                })
                .await;
            return;
        }

        let mut bytes = bytes.as_slice();
        let mut next_chunk = || {
            let space = MAX_BYTES.saturating_sub(pending.len());
            let (prefix, rest) = bytes.split_at_checked(space).unwrap_or((bytes, &[]));
            let mut chunk = Vec::with_capacity(pending.len().saturating_add(prefix.len()));
            chunk.append(pending); // Empties pending.
            chunk.extend_from_slice(prefix);
            bytes = rest;

            let complete = utf8_boundary(&chunk);
            // Only the incomplete suffix passes through pending.
            pending.extend(chunk.drain(complete..));
            chunk
        };
        while emitter.emit(&mut next_chunk).await {}
    }

    async fn finish(self) {
        let Self {
            pending,
            mut emitter,
        } = self;
        debug_assert!(
            pending.len() < char::MAX.len_utf8(),
            "only an incomplete UTF-8 scalar can remain"
        );
        emitter.emit(|| pending).await;
    }
}

impl Emitter {
    /// Build a frame only while quota remains. Returns whether a nonempty frame was sent.
    async fn emit(&mut self, make_chunk: impl FnOnce() -> Vec<u8>) -> bool {
        let Self {
            remaining_deltas,
            call_id,
        } = self;
        let Some(remaining) = remaining_deltas.checked_sub(1) else {
            return false;
        };
        let chunk = make_chunk();
        let emit = !chunk.is_empty();
        if emit {
            let event = ExecDelta {
                call_id: call_id.clone(),
                stream: ExecOutputStream::Stdout,
                chunk,
            };
            publish(TerminalEvent::Delta(event)).await;
            *remaining_deltas = remaining;
        }
        emit
    }
}

/// Emit an End event for a unified exec session, using the transcript
/// as the primary source of aggregated_output and falling back to the provided
/// text when the transcript is empty.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn emit_exec_end_for_unified_exec(
    process: &UnifiedExecProcess,
    _session_ref: Arc<Session>,
    _turn_ref: Arc<TurnContext>,
    call_id: String,
    command: Vec<String>,
    cwd: PathUri,
    process_id: Option<String>,
    plugin_attribution: Option<PluginCommandAttribution>,
    output_buffer: Arc<Mutex<OutputBuffers>>,
    fallback_output: &str,
    exit_code: i32,
    duration: Duration,
    timed_out: bool,
) {
    let _ = (process, plugin_attribution, duration);
    let aggregated_output = resolve_aggregated_output(&output_buffer, fallback_output).await;
    publish(TerminalEvent::End {
        call_id,
        command,
        cwd,
        process_id,
        exit_code,
        duration,
        timed_out,
        aggregated_output,
    })
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn emit_failed_exec_end_for_unified_exec(
    process: &UnifiedExecProcess,
    _session_ref: Arc<Session>,
    _turn_ref: Arc<TurnContext>,
    call_id: String,
    command: Vec<String>,
    cwd: PathUri,
    process_id: Option<String>,
    plugin_attribution: Option<PluginCommandAttribution>,
    output_buffer: Arc<Mutex<OutputBuffers>>,
    fallback_output: String,
    message: String,
    duration: Duration,
) {
    let _ = (process, plugin_attribution, duration);
    let stdout = if fallback_output.is_empty() {
        resolve_aggregated_output(&output_buffer, &fallback_output).await
    } else {
        fallback_output
    };
    let aggregated_output = if stdout.is_empty() {
        message.clone()
    } else {
        format!("{stdout}\n{message}")
    };
    publish(TerminalEvent::Failed {
        call_id,
        command,
        cwd,
        process_id,
        message,
        aggregated_output,
    })
    .await;
}

/// Keep only a potentially incomplete UTF-8 suffix; malformed bytes remain raw.
/// A UTF-8 scalar spans at most four bytes, so its incomplete tail fits in three.
fn utf8_boundary(bytes: &[u8]) -> usize {
    let mut boundary = bytes.len().saturating_sub(char::MAX.len_utf8() - 1);
    while boundary < bytes.len() {
        match std::str::from_utf8(&bytes[boundary..]) {
            Ok(s) => return boundary + s.len(),
            Err(error) => {
                boundary += error.valid_up_to();
                if let Some(invalid_len) = error.error_len() {
                    boundary += invalid_len;
                } else {
                    return boundary;
                }
            }
        }
    }
    bytes.len()
}

async fn resolve_aggregated_output(
    output_buffer: &Arc<Mutex<OutputBuffers>>,
    fallback: &str,
) -> String {
    let guard = output_buffer.lock().await;
    if guard.transcript.retained_bytes() == 0 {
        return fallback.to_owned();
    }

    String::from_utf8_lossy(&guard.transcript.to_bytes_with_omission_marker()).to_string()
}
