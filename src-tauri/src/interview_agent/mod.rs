//! 面试助手智能体 V2：双智能体架构。
//!
//! - 主控智能体（coordinator）：拿全局信息（考官语音段 + 屏幕帧），快速意图分析，
//!   自主判断「说完了吗、是不是题」，说完了下发给面试者智能体；
//! - 面试者智能体（answerer）：接收主控下发的输入 + 主上下文，作答，输出文字；
//! - 输出口：悬浮窗（复用 interview.rs 的窗口与事件通道）。
//!
//! 输入源不变：环回 = 考官、麦克风 = 考生（capture.rs），屏幕帧按段抓取（screen.rs）。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use capture::{AudioDirection, AudioDeviceInfo, AudioSource, Segmenter, StreamRuntime};
use config::AgentKind;
use coordinator::Answered;
use crate::context_adapters::interview::Role;

pub mod answerer;
pub mod capture;
pub mod config;
pub mod coordinator;
pub mod openai_client;
pub mod screen;
pub mod tools;

use crate::error::{AppError, Result};

/* ---------- 会话状态 ---------- */

const OVERLAY_LABEL: &str = "interview-overlay";
const ANSWER_EVENT: &str = "interview://answer";
/// 作答草稿事件：答案还在流式生成时增量推送，答完由 ANSWER_EVENT 的
/// 完整列表接管（草稿随之清掉）
const ANSWER_PARTIAL_EVENT: &str = "interview://answer-partial";
/// 草稿推送限流：每 60ms 至多一条。限流不是"丢内容"——每次发的都是
/// 当前累积全文，只是把逐 token 的 IPC 压到约 16fps，肉眼已是连续流。
const PARTIAL_THROTTLE_MS: u128 = 60;
/// 悬浮窗回答流最多显示多少轮
const ANSWERS_MAX: usize = 12;

static RUNNING: AtomicBool = AtomicBool::new(false);
static SESSION: LazyLock<Mutex<Option<Session>>> = LazyLock::new(|| Mutex::new(None));
static LAST_ERROR: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));
/// 悬浮窗回答流（问答轮次），挂载时补拉、运行中走事件
static ANSWERS: LazyLock<Mutex<VecDeque<AnswerFlow>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

/// 悬浮窗上的一轮问答
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AnswerFlow {
    /// 本地时间 HH:MM:SS
    pub at: String,
    /// 主控判定的题目摘要
    pub question: String,
    /// 面试者的回答
    pub answer: String,
}

/// 作答草稿：面试者模型还在生成时的增量内容
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AnswerPartial {
    /// 主控判定的问题摘要
    pub question: String,
    /// 已生成的部分回答（空串 = 刚开跑，悬浮窗借此把问题先亮出来）
    pub text: String,
}

/// 会话内两个智能体的阶段状态，供状态灯显示。
pub struct SessionStatus {
    coordinator: Mutex<String>, // listening | analyzing
    answerer: Mutex<String>,    // idle | answering
}

impl SessionStatus {
    fn new() -> Self {
        Self {
            coordinator: Mutex::new("listening".into()),
            answerer: Mutex::new("idle".into()),
        }
    }

    pub fn set_coordinator(&self, state: &str) {
        *self.coordinator.lock().unwrap_or_else(|e| e.into_inner()) = state.to_string();
    }

    pub fn set_answerer(&self, state: &str) {
        *self.answerer.lock().unwrap_or_else(|e| e.into_inner()) = state.to_string();
    }

    fn snapshot(&self) -> (String, String) {
        (
            self.coordinator.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            self.answerer.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        )
    }
}

struct Session {
    started_ms: u64,
    stop: Arc<AtomicBool>,
    status: Arc<SessionStatus>,
    streams: Vec<Arc<StreamRuntime>>,
    captures: Vec<std::thread::JoinHandle<()>>,
    task: tauri::async_runtime::JoinHandle<()>,
    aec_flag: bool,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn set_error(msg: String) {
    *LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
}

fn clear_error() {
    *LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/* ---------- 请求/状态类型 ---------- */

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct IaStartRequest {
    pub output_device: Option<String>,
    pub input_device: Option<String>,
    /// 是否启用回声消除，默认开启
    #[serde(default = "default_true")]
    pub aec: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct IaStreamStatus {
    pub source: AudioSource,
    pub role: String,
    pub device: String,
    /// 0–1000 的 dBFS 电平
    pub level: u32,
    pub packets: u64,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct IaStatus {
    pub running: bool,
    pub aec: bool,
    pub seconds: u64,
    /// listening | analyzing
    pub coordinator_state: String,
    /// idle | answering
    pub answerer_state: String,
    pub streams: Vec<IaStreamStatus>,
    pub error: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct IaSummary {
    pub seconds: u64,
}

/* ---------- 命令 ---------- */

#[tauri::command]
pub async fn ia_devices(direction: AudioDirection) -> Result<Vec<AudioDeviceInfo>> {
    // 同步命令会占住主线程；枚举丢进 blocking 线程池，COM 初始化在 devices() 内部的专用线程里完成
    tauri::async_runtime::spawn_blocking(move || capture::devices(direction))
        .await
        .map_err(|e| AppError::Platform(format!("设备枚举任务失败: {e}")))?
}

#[tauri::command]
pub async fn ia_start(app: AppHandle, request: IaStartRequest) -> Result<()> {
    // 配置必须先齐：主控要听音频、面试者要作答，缺一不可
    let coordinator_cfg = config::load_agent_config(&app, AgentKind::Coordinator)?;
    let answerer_cfg = config::load_agent_config(&app, AgentKind::Answerer)?;
    let tools = tools::ToolSetup::load()?;
    start_session(app, coordinator_cfg, answerer_cfg, request, tools).await
}

#[tauri::command]
pub async fn ia_stop() -> Result<IaSummary> {
    stop_session().await
}

#[tauri::command]
pub fn ia_status() -> Result<IaStatus> {
    let running = RUNNING.load(Ordering::SeqCst);
    let guard = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    let (aec, started, streams, states) = match guard.as_ref() {
        Some(session) => (
            session.aec_flag,
            session.started_ms,
            session
                .streams
                .iter()
                .map(|s| IaStreamStatus {
                    source: s.source,
                    role: s.source.role().to_string(),
                    device: s.device(),
                    level: s.level.load(Ordering::SeqCst),
                    packets: s.packets.load(Ordering::SeqCst),
                })
                .collect(),
            Some(session.status.snapshot()),
        ),
        None => (false, 0, Vec::new(), None),
    };
    drop(guard);
    let seconds = if running && started > 0 {
        now_ms().saturating_sub(started) / 1000
    } else {
        0
    };
    let (coordinator_state, answerer_state) = states
        .unwrap_or_else(|| ("idle".into(), "idle".into()));
    Ok(IaStatus {
        running,
        aec,
        seconds,
        coordinator_state,
        answerer_state,
        streams,
        error: LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()).clone(),
    })
}

#[tauri::command]
pub fn ia_answers() -> Result<Vec<AnswerFlow>> {
    Ok(ANSWERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .cloned()
        .collect())
}

/* ---------- 会话编排 ---------- */

#[cfg(windows)]
async fn start_session(
    app: AppHandle,
    coordinator_cfg: config::AgentModelConfig,
    answerer_cfg: config::AgentModelConfig,
    request: IaStartRequest,
    tools: tools::ToolSetup,
) -> Result<()> {
    use capture::ChannelBuffer;

    if RUNNING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(AppError::Platform("面试助手已经在运行".into()));
    }
    // 上一段会话可能还在收尾：彻底停掉再开新的
    let stale = SESSION.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(mut old) = stale {
        old.stop.store(true, Ordering::SeqCst);
        let captures = std::mem::take(&mut old.captures);
        let join = tauri::async_runtime::spawn_blocking(move || {
            for handle in captures {
                let _ = handle.join();
            }
        });
        let _ = tokio::time::timeout(Duration::from_secs(2), join).await;
        let _ = tokio::time::timeout(Duration::from_secs(3), old.task).await;
    }
    clear_error();
    ANSWERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();

    let stop = Arc::new(AtomicBool::new(false));
    let status = Arc::new(SessionStatus::new());

    let lo_device = request.output_device.unwrap_or_default();
    let mic_device = request.input_device.unwrap_or_default();
    let loopback = Arc::new(StreamRuntime::new(AudioSource::Loopback));
    let mic = Arc::new(StreamRuntime::new(AudioSource::Microphone));
    let far = Arc::new(capture::FarEnd::default());

    // 512 包 = 10 秒缓冲：主控做意图分析期间采集线程靠它背压，不至于立刻顶满
    let (lo_tx, lo_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(512);
    let (mic_tx, mic_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(512);
    let (ready_lo_tx, ready_lo_rx) = std::sync::mpsc::channel::<std::result::Result<(), String>>();
    let (ready_mic_tx, ready_mic_rx) =
        std::sync::mpsc::channel::<std::result::Result<(), String>>();

    let device_arg = |name: &str| {
        if name.is_empty() {
            None
        } else {
            Some(name.to_string())
        }
    };

    let lo_result = capture::spawn_capture(
        AudioSource::Loopback,
        device_arg(&lo_device),
        loopback.clone(),
        Some(far.clone()),
        false,
        Arc::new(ChannelBuffer::new()),
        lo_tx,
        ready_lo_tx,
        stop.clone(),
    );
    let mic_result = capture::spawn_capture(
        AudioSource::Microphone,
        device_arg(&mic_device),
        mic.clone(),
        Some(far.clone()),
        request.aec,
        Arc::new(ChannelBuffer::new()),
        mic_tx,
        ready_mic_tx,
        stop.clone(),
    );
    let (lo_handle, mic_handle) = match (lo_result, mic_result) {
        (Ok(lo), Ok(mic)) => (lo, mic),
        (Err(e), _) | (_, Err(e)) => {
            RUNNING.store(false, Ordering::SeqCst);
            return Err(AppError::Platform(format!("启动采集线程失败: {e}")));
        }
    };

    for (name, rx) in [("环回", &ready_lo_rx), ("麦克风", &ready_mic_rx)] {
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                stop.store(true, Ordering::SeqCst);
                let _ = lo_handle.join();
                let _ = mic_handle.join();
                RUNNING.store(false, Ordering::SeqCst);
                return Err(AppError::Platform(format!("{name}采集启动失败: {e}")));
            }
            Err(_) => {
                stop.store(true, Ordering::SeqCst);
                let _ = lo_handle.join();
                let _ = mic_handle.join();
                RUNNING.store(false, Ordering::SeqCst);
                return Err(AppError::Platform(format!("{name}采集启动超时")));
            }
        }
    }

    // 主控任务：消费考官通道 → VAD 切段 → 意图分析 → 下发作答 → 悬浮窗
    let coordinator_app = app.clone();
    let coordinator_status = status.clone();
    let coordinator_stop = stop.clone();
    let co_model = coordinator_cfg.model_id.clone();
    let an_model = answerer_cfg.model_id.clone();
    let task = tauri::async_runtime::spawn(async move {
        crate::diag::log("interview", "任务已启动，开始消费环回通道");
        run_coordinator(
            coordinator_app,
            coordinator_cfg,
            answerer_cfg,
            lo_rx,
            mic_rx,
            coordinator_status,
            coordinator_stop,
            tools,
        )
        .await;
        // panic 时这行不会出现：配合「任务已启动」可以区分没跑起来 vs 跑起来后死
        crate::diag::log("interview", "任务已退出");
        RUNNING.store(false, Ordering::SeqCst);
    });

    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = Some(Session {
        started_ms: now_ms(),
        stop,
        status,
        streams: vec![loopback, mic],
        captures: vec![lo_handle, mic_handle],
        task,
        aec_flag: request.aec,
    });
    crate::diag::log(
        "interview",
        &format!(
            "面试助手已开始（AEC={}）：主控={} 面试者={}",
            request.aec, co_model, an_model
        ),
    );
    Ok(())
}

#[cfg(not(windows))]
async fn start_session(
    _app: AppHandle,
    _coordinator_cfg: config::AgentModelConfig,
    _answerer_cfg: config::AgentModelConfig,
    _request: IaStartRequest,
    _tools: tools::ToolSetup,
) -> Result<()> {
    Err(AppError::Platform("面试助手仅支持 Windows".into()))
}

async fn run_coordinator(
    app: AppHandle,
    coordinator_cfg: config::AgentModelConfig,
    answerer_cfg: config::AgentModelConfig,
    mut lo_rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    mut mic_rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    status: Arc<SessionStatus>,
    stop: Arc<AtomicBool>,
    tools: tools::ToolSetup,
) {
    // 麦克风通道：V1 只保电平与缓冲，包直接丢（接收方是未来的声纹/答题扩展点）。
    // 与主控任务同一个 runtime（tauri async_runtime），避免跨 runtime 上下文的坑。
    let mic_drain = tauri::async_runtime::spawn(async move {
        while mic_rx.recv().await.is_some() {}
    });

    let provider = coordinator::NoopProvider;
    let mut segmenter = Segmenter::new();
    let mut failures = 0u32;

    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Some(packet) = lo_rx.recv().await else {
            break; // 采集端已关闭
        };
        let samples: Vec<i16> = packet
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        let level = capture::rms_level(&samples);
        let Some(pcm) = segmenter.feed(&samples, level) else {
            continue;
        };
        // 切出一段考官语音：交给主控分析
        let segment_ms = (pcm.len() as u64 * 1000) / capture::TARGET_RATE as u64;
        crate::diag::log(
            "interview",
            &format!("[主控] 切到语音段 {segment_ms}ms，开始意图分析"),
        );
        // 草稿推送：首条（text 空）必发把问题亮出来，之后限流
        let mut last_partial = None::<std::time::Instant>;
        let mut on_partial = |question: &str, text: &str| {
            let now = std::time::Instant::now();
            if !text.is_empty() {
                if let Some(at) = last_partial {
                    if now.duration_since(at).as_millis() < PARTIAL_THROTTLE_MS {
                        return;
                    }
                }
            }
            last_partial = Some(now);
            let payload = AnswerPartial {
                question: question.to_string(),
                text: text.to_string(),
            };
            // 全局广播：悬浮窗与控制台都要看到逐字生成。
            // 原来 emit_to 只发悬浮窗，主窗口的草稿卡片永远收不到。
            let _ = app.emit(ANSWER_PARTIAL_EVENT, &payload);
        };
        match coordinator::process_segment(
            &coordinator_cfg,
            &answerer_cfg,
            &pcm,
            &provider,
            &status,
            &app,
            &tools,
            &mut on_partial,
        )
        .await
        {
            Ok(Some(answered)) => {
                failures = 0;
                clear_error();
                let flow = push_answer(answered);
                emit_answers(&app);
                crate::diag::log(
                    "interview",
                    &format!(
                        "[主控] 本轮完成：问题={} 回答长度={}",
                        flow.question,
                        flow.answer.chars().count()
                    ),
                );
            }
            Ok(None) => {
                failures = 0;
                clear_error();
            }
            Err(e) => {
                failures += 1;
                crate::diag::log("interview", &format!("本段处理失败：{e}"));
                set_error(format!("主控/面试者调用失败：{e}"));
                if failures >= 3 {
                    crate::diag::log("interview", "连续 3 段处理失败，停止会话");
                    break;
                }
            }
        }
    }
    mic_drain.abort();
}

fn push_answer(answered: Answered) -> AnswerFlow {
    let at = chrono::Local::now().format("%H:%M:%S").to_string();
    let flow = AnswerFlow {
        at,
        question: answered.summary,
        answer: answered.answer,
    };
    crate::context_adapters::interview::push_new(Role::Candidate, "answer", flow.answer.clone());
    let mut list = ANSWERS.lock().unwrap_or_else(|e| e.into_inner());
    list.push_back(flow.clone());
    while list.len() > ANSWERS_MAX {
        list.pop_front();
    }
    drop(list);
    flow
}

fn emit_answers(app: &AppHandle) {
    let flows: Vec<AnswerFlow> = ANSWERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .cloned()
        .collect();
    // 悬浮窗没开时发事件只会丢，这是正常情况：前端挂载时用 ia_answers 补拉
    let _ = app.emit_to(OVERLAY_LABEL, ANSWER_EVENT, &flows);
}

async fn stop_session() -> Result<IaSummary> {
    let taken = SESSION.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(mut session) = taken else {
        return Ok(IaSummary { seconds: 0 });
    };
    RUNNING.store(false, Ordering::SeqCst);
    session.stop.store(true, Ordering::SeqCst);

    let captures = std::mem::take(&mut session.captures);
    let join = tauri::async_runtime::spawn_blocking(move || {
        for handle in captures {
            let _ = handle.join();
        }
    });
    if tokio::time::timeout(Duration::from_secs(2), join).await.is_err() {
        crate::diag::log("interview", "采集线程 2 秒内未退出，已放弃等待");
    }
    let _ = tokio::time::timeout(Duration::from_secs(3), session.task).await;

    let seconds = now_ms().saturating_sub(session.started_ms) / 1000;
    crate::diag::log("interview", &format!("面试助手已停止：{seconds}s"));
    Ok(IaSummary { seconds })
}
