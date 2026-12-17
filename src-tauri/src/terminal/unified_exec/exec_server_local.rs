// [qingqian] codex_exec_server 的本地薄替代：远端执行器协议栈（91K 行）不 vendor。
// 这里只保留 unified_exec 编译与本地分支所需的协议形状：
// - ExecProcess trait + 本地 PTY 实现（基于 vendored codex-utils-pty 的真实句柄）；
// - 事件回放日志 / read / write / signal 协议类型，形状照 exec-server/src/process.rs；
// - 远端执行器在青签不可用：Environment 相关入口在调用侧明确报错，不做假实现。

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use codex_sandboxing::SandboxType;
use tokio::sync::broadcast;

/// executor 进程 ID（本地分支 = "process-<n>" 形式）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessId(Arc<str>);

impl ProcessId {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for ProcessId {
    fn from(value: String) -> Self {
        Self(value.into())
    }
}

/// exec-server 协议的输出流（与 support::events::ExecOutputStream 形状一致但独立，
/// 协议层 chunk 需要携带 seq，语义层 ExecDelta 不需要）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExecOutputStream {
    Stdout,
    Stderr,
}

/// 单个输出分片的 owned 包装（照协议 Bytes 语义提供 into_inner）。
#[derive(Debug, Clone, Default)]
pub(crate) struct ChunkBytes(Vec<u8>);

impl ChunkBytes {
    pub(crate) fn into_inner(self) -> Vec<u8> {
        self.0
    }
}

impl From<Vec<u8>> for ChunkBytes {
    fn from(value: Vec<u8>) -> Self {
        Self(value)
    }
}

/// 协议输出分片（形状照 exec-server protocol::ProcessOutputChunk）。
#[derive(Debug, Clone)]
pub(crate) struct OutputChunk {
    pub(crate) seq: u64,
    pub(crate) stream: ExecOutputStream,
    pub(crate) chunk: ChunkBytes,
}

/// 推送的进程事件（形状照 exec-server ExecProcessEvent）。
#[derive(Debug, Clone)]
pub(crate) enum ExecProcessEvent {
    Output(OutputChunk),
    Exited {
        seq: u64,
        exit_code: i32,
        sandbox_denied: Option<bool>,
    },
    Closed {
        seq: u64,
    },
    Failed(String),
}

impl ExecProcessEvent {
    fn retained_len(&self) -> usize {
        match self {
            ExecProcessEvent::Output(chunk) => chunk.chunk.0.len(),
            ExecProcessEvent::Failed(message) => message.len(),
            ExecProcessEvent::Exited { .. } | ExecProcessEvent::Closed { .. } => 0,
        }
    }
}

/// 回放缓冲 + 实时扇出（照 exec-server ExecProcessEventLog 形状精简）。
#[derive(Clone)]
pub(crate) struct ExecProcessEventLog {
    inner: Arc<ExecProcessEventLogInner>,
}

struct ExecProcessEventLogInner {
    exit_reported: AtomicBool,
    history: StdMutex<ExecProcessEventHistory>,
    live_tx: broadcast::Sender<ExecProcessEvent>,
}

#[derive(Default)]
struct ExecProcessEventHistory {
    events: VecDeque<ExecProcessEvent>,
    retained_bytes: usize,
}

const EVENT_CAPACITY: usize = 1024;
const EVENT_BYTE_CAPACITY: usize = 4 * 1024 * 1024;

impl ExecProcessEventLog {
    pub(crate) fn new() -> Self {
        let (live_tx, _live_rx) = broadcast::channel(EVENT_CAPACITY);
        Self {
            inner: Arc::new(ExecProcessEventLogInner {
                exit_reported: AtomicBool::new(false),
                history: StdMutex::new(ExecProcessEventHistory::default()),
                live_tx,
            }),
        }
    }

    pub(crate) fn report_exit(&self) {
        self.inner.exit_reported.store(true, Ordering::Release);
    }

    pub(crate) fn exit_reported(&self) -> bool {
        self.inner.exit_reported.load(Ordering::Acquire)
    }

    pub(crate) fn publish(&self, event: ExecProcessEvent) {
        let mut history = self
            .inner
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        history.retained_bytes += event.retained_len();
        history.events.push_back(event.clone());
        while history.events.len() > EVENT_CAPACITY
            || history.retained_bytes > EVENT_BYTE_CAPACITY
        {
            let Some(evicted) = history.events.pop_front() else {
                break;
            };
            history.retained_bytes = history
                .retained_bytes
                .saturating_sub(evicted.retained_len());
        }
        let _ = self.inner.live_tx.send(event);
    }

    pub(crate) fn subscribe(&self) -> ExecProcessEventReceiver {
        let history = self
            .inner
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let live_rx = self.inner.live_tx.subscribe();
        let replay = history.events.iter().cloned().collect();
        ExecProcessEventReceiver {
            replay,
            live_rx,
            _keepalive: None,
        }
    }

    /// 供 read(after_seq) 从回放历史按序号过滤。
    fn snapshot_after(&self, after_seq: Option<u64>) -> Vec<ExecProcessEvent> {
        let history = self
            .inner
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        history
            .events
            .iter()
            .filter(|event| match event.seq() {
                Some(seq) => after_seq.is_none_or(|last| seq > last),
                None => true,
            })
            .cloned()
            .collect()
    }
}

impl ExecProcessEvent {
    /// `Failed` 由客户端合成，无序号。
    pub(crate) fn seq(&self) -> Option<u64> {
        match self {
            ExecProcessEvent::Output(chunk) => Some(chunk.seq),
            ExecProcessEvent::Exited { seq, .. } | ExecProcessEvent::Closed { seq } => Some(*seq),
            ExecProcessEvent::Failed(_) => None,
        }
    }
}

pub(crate) struct ExecProcessEventReceiver {
    replay: VecDeque<ExecProcessEvent>,
    live_rx: broadcast::Receiver<ExecProcessEvent>,
    _keepalive: Option<broadcast::Sender<ExecProcessEvent>>,
}

impl ExecProcessEventReceiver {
    pub(crate) async fn recv(&mut self) -> Result<ExecProcessEvent, broadcast::error::RecvError> {
        if let Some(event) = self.replay.pop_front() {
            return Ok(event);
        }
        self.live_rx.recv().await
    }
}

/// 保留读响应（形状照 exec-server protocol::ReadResponse）。
#[derive(Debug, Default)]
pub(crate) struct ReadResponse {
    pub(crate) chunks: Vec<OutputChunk>,
    pub(crate) next_seq: u64,
    pub(crate) exited: bool,
    pub(crate) exit_code: Option<i32>,
    pub(crate) closed: bool,
    pub(crate) failure: Option<String>,
    pub(crate) sandbox_denied: bool,
}

/// stdin 写入结果（形状照 exec-server protocol::WriteResponse）。
#[derive(Debug)]
pub(crate) struct WriteResponse {
    pub(crate) status: WriteStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteStatus {
    Accepted,
    UnknownProcess,
    StdinClosed,
    Starting,
}

/// 协议信号子集（unified_exec 只用 Interrupt）。
#[derive(Debug, Clone, Copy)]
pub(crate) enum ProcessSignal {
    Interrupt,
}

pub(crate) type ExecProcessFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, ExecServerError>> + Send + 'a>>;

/// executor 托管进程句柄 trait（形状照 exec-server ExecProcess）。
pub(crate) trait ExecProcess: Send + Sync {
    fn process_id(&self) -> &ProcessId;

    /// executor 是否已报告退出（即使输出仍在回放）。
    fn exit_reported(&self) -> bool {
        false
    }

    fn subscribe_events(&self) -> ExecProcessEventReceiver;

    fn read(
        &self,
        after_seq: Option<u64>,
        _max_bytes: Option<usize>,
        _wait_ms: Option<u64>,
    ) -> ExecProcessFuture<'_, ReadResponse>;

    fn write(&self, chunk: Vec<u8>) -> ExecProcessFuture<'_, WriteResponse>;

    fn signal(&self, signal: ProcessSignal) -> ExecProcessFuture<'_, ()>;

    fn terminate(&self) -> ExecProcessFuture<'_, ()>;

    fn terminate_gracefully(&self) -> ExecProcessFuture<'_, ()> {
        self.terminate()
    }

    /// 调用方放弃等待时自行收尾未注册的进程。
    fn abandon_start(self: Arc<Self>)
    where
        Self: 'static,
    {
        tokio::spawn(async move {
            let _ = self.terminate().await;
        });
    }
}

/// 已启动的 executor 进程（形状照 exec-server StartedExecProcess）。
pub(crate) struct StartedExecProcess {
    pub(crate) process: Arc<dyn ExecProcess>,
    /// None 表示 executor 未报告沙箱类型。
    pub(crate) sandbox_type: Option<SandboxType>,
}

/// 执行器错误子集（远端分支统一报“不可用”）。
#[derive(Debug, thiserror::Error)]
pub(crate) enum ExecServerError {
    #[error("启动在连接建立后被取消")]
    StartCancelled,
    #[error("远端执行器在青签不可用")]
    RemoteUnavailable,
    #[error("协议错误: {0}")]
    Protocol(String),
}

/// 单次启动的可选项（形状照 exec-server ExecStartOptions；青签恒 Default）。
#[derive(Default)]
pub(crate) struct ExecStartOptions {
    pub(crate) network_policy_decider: Option<Arc<dyn NetworkPolicyDecider>>,
    pub(crate) cancel_before_start: Option<tokio_util::sync::CancellationToken>,
}

/// 受管网络裁决者占位：青签无受管网络，永不构造。
pub(crate) trait NetworkPolicyDecider: Send + Sync {}

/// shell 环境策略子集（形状照 exec-server protocol::ExecEnvPolicy）。
#[derive(Debug, Clone)]
pub(crate) struct ExecEnvPolicy {
    pub(crate) inherit: super::stubs::ShellEnvironmentInherit,
    pub(crate) ignore_default_excludes: bool,
    pub(crate) exclude: Vec<String>,
    pub(crate) r#set: std::collections::HashMap<String, String>,
    pub(crate) include_only: Vec<String>,
}

/// 本地环境 ID（照 exec-server LOCAL_ENVIRONMENT_ID）。
pub(crate) const LOCAL_ENVIRONMENT_ID: &str = "local";

/// 共享事件序号器：输出/退出事件在此取号，保证 read/回放全序。
#[derive(Clone)]
struct SharedSeq(Arc<StdMutex<u64>>);

impl SharedSeq {
    fn new() -> Self {
        Self(Arc::new(StdMutex::new(0)))
    }

    fn next(&self) -> u64 {
        let mut seq = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *seq += 1;
        *seq
    }

    fn current(&self) -> u64 {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// 用 vendored PTY 的真实句柄实现 ExecProcess 的本地分支。
/// 青签当前所有 unified exec 会话都直接走 `ProcessHandle::Local`，
/// 该实现用于保持协议层完整，并可供后续本地驱动型后端复用。
pub(crate) struct LocalExecProcess {
    process_id: ProcessId,
    handle: codex_utils_pty::ExecCommandSession,
    log: ExecProcessEventLog,
    next_seq: SharedSeq,
}

impl LocalExecProcess {
    /// 从一个本地 PTY 产出构造 executor 风格的进程句柄，并把输出/退出接进事件日志。
    pub(crate) fn from_spawned(
        process_id: ProcessId,
        spawned: codex_utils_pty::SpawnedProcess,
    ) -> StartedExecProcess {
        let codex_utils_pty::SpawnedProcess {
            session,
            mut stdout_rx,
            mut stderr_rx,
            exit_rx,
        } = spawned;
        let log = ExecProcessEventLog::new();
        let next_seq = SharedSeq::new();

        for (mut rx, stream) in [
            (stdout_rx, ExecOutputStream::Stdout),
            (stderr_rx, ExecOutputStream::Stderr),
        ] {
            let log = log.clone();
            let next_seq = next_seq.clone();
            tokio::spawn(async move {
                while let Some(bytes) = rx.recv().await {
                    let seq = next_seq.next();
                    log.publish(ExecProcessEvent::Output(OutputChunk {
                        seq,
                        stream,
                        chunk: ChunkBytes(bytes),
                    }));
                }
            });
        }
        {
            let log = log.clone();
            let next_seq = next_seq.clone();
            tokio::spawn(async move {
                let exit_code = exit_rx.await.unwrap_or(-1);
                let seq = next_seq.next();
                log.report_exit();
                log.publish(ExecProcessEvent::Exited {
                    seq,
                    exit_code,
                    sandbox_denied: None,
                });
                let seq = next_seq.next();
                log.publish(ExecProcessEvent::Closed { seq });
            });
        }

        StartedExecProcess {
            process: Arc::new(Self {
                process_id,
                handle: session,
                log,
                next_seq,
            }),
            // 本地分支的沙箱类型由调用方在 spawn 时确定；executor 协议层不重复报告。
            sandbox_type: None,
        }
    }
}

impl ExecProcess for LocalExecProcess {
    fn process_id(&self) -> &ProcessId {
        &self.process_id
    }

    fn exit_reported(&self) -> bool {
        self.log.exit_reported()
    }

    fn subscribe_events(&self) -> ExecProcessEventReceiver {
        self.log.subscribe()
    }

    fn read(
        &self,
        after_seq: Option<u64>,
        _max_bytes: Option<usize>,
        wait_ms: Option<u64>,
    ) -> ExecProcessFuture<'_, ReadResponse> {
        let log = self.log.clone();
        Box::pin(async move {
            let mut response = ReadResponse::default();
            let events = log.snapshot_after(after_seq);
            if events.is_empty() {
                if let Some(wait_ms) = wait_ms.filter(|wait| *wait > 0) {
                    // [qingqian] 本地实现无独立唤醒通道，退化为有限轮询等待新事件。
                    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
                    while tokio::time::Instant::now() < deadline {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                        let fresh = log.snapshot_after(after_seq);
                        if !fresh.is_empty() {
                            break;
                        }
                    }
                }
            }
            let events = if events.is_empty() {
                log.snapshot_after(after_seq)
            } else {
                events
            };
            for event in events {
                match event {
                    ExecProcessEvent::Output(chunk) => {
                        response.next_seq = response.next_seq.max(chunk.seq + 1);
                        response.chunks.push(chunk);
                    }
                    ExecProcessEvent::Exited {
                        seq,
                        exit_code,
                        sandbox_denied,
                    } => {
                        response.next_seq = response.next_seq.max(seq + 1);
                        response.exited = true;
                        response.exit_code = Some(exit_code);
                        response.sandbox_denied |= sandbox_denied.unwrap_or(false);
                    }
                    ExecProcessEvent::Closed { seq } => {
                        response.next_seq = response.next_seq.max(seq + 1);
                        response.closed = true;
                    }
                    ExecProcessEvent::Failed(message) => {
                        response.failure = Some(message);
                    }
                }
            }
            response.next_seq = response.next_seq.max(self.next_seq.current() + 1);
            Ok(response)
        })
    }

    fn write(&self, chunk: Vec<u8>) -> ExecProcessFuture<'_, WriteResponse> {
        let handle = &self.handle;
        Box::pin(async move {
            match handle.writer_sender().send(chunk).await {
                Ok(()) => Ok(WriteResponse {
                    status: WriteStatus::Accepted,
                }),
                Err(_) => {
                    if handle.has_exited() {
                        Ok(WriteResponse {
                            status: WriteStatus::StdinClosed,
                        })
                    } else {
                        Err(ExecServerError::Protocol("stdin writer closed".to_string()))
                    }
                }
            }
        })
    }

    fn signal(&self, signal: ProcessSignal) -> ExecProcessFuture<'_, ()> {
        let handle = &self.handle;
        Box::pin(async move {
            let pty_signal = match signal {
                ProcessSignal::Interrupt => codex_utils_pty::ProcessSignal::Interrupt,
            };
            handle
                .signal(pty_signal)
                .map_err(|err| ExecServerError::Protocol(err.to_string()))
        })
    }

    fn terminate(&self) -> ExecProcessFuture<'_, ()> {
        let handle = &self.handle;
        Box::pin(async move {
            if !handle.has_exited() {
                handle.terminate();
            }
            Ok(())
        })
    }
}
