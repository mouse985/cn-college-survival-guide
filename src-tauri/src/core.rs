//! `:core` 进程的 Rust 入口（路线 B）
//!
//! ## 为什么要第二个进程
//!
//! Tauri 的 Android 实现是 activity 驱动的：`WryActivity` 一销毁，`tauri::run()` 的
//! `RunEvent::Exit` 就到了，WebView、管道、runtime 全部收尾。而「从最近任务划掉应用」
//! 走的是 `removeTask(killProcess=true)`，是**进程级**动作，连 `onDestroy` 都不给。
//!
//! 所以只要刷课 worker 还挂在 Activity 的那个进程里，就必然被一起带走。
//! 方案是把刷课整体搬进 `android:process=":core"`：
//!
//! ```text
//!  主进程 (Tauri + WebView)                 :core 进程
//!  ─────────────────────────                ──────────────────────────────
//!  UI / 账号 / 签到 / 位置 / 任务点扫描  ──> StudyOverlayService (前台 specialUse)
//!                                            StudyAlarmReceiver (精确闹钟)
//!                                            JNI → 第二份 Rust runtime
//!                                                  └─ 刷课队列 worker
//! ```
//!
//! ## 跨进程通道为什么用文件而不是 Binder
//!
//! 主进程 ↔ `:core` 之间没有任何现成的 Tauri 通道：`run_on_main_thread` 是绕 Activity
//! 走的，`run_mobile_plugin` 也要有 Activity 才能发。Service 和 Activity 之间自己写
//! AIDL 又要多一份跨进程接口和生命周期管理。两边共享同一个应用私有目录，
//! 所以直接用文件做邮箱：
//!
//! | 文件 | 方向 | 语义 |
//! |---|---|---|
//! | `study_core_inbox/<id>.json` | 主 → core | 一条命令一个文件，按文件名（= 毫秒时间戳）排序消费 |
//! | `study_core_result_<id>.json` | core → 主 | 需要回执的命令（`start_queue`）写结果 |
//! | `study_core_state.json` | core → 主 | 全部队列快照，UI 轮询用 |
//! | `study_overlay_state.json` | core → Service | 悬浮窗帧，`seq` 单调递增 |
//! | `study_overlay_stop` | Service → core | 悬浮窗「停止」按钮落下的标志 |
//!
//! 写文件统一「先写 `.tmp` 再 `rename`」：`rename` 在同一文件系统内原子，
//! 否则读到半截 JSON 会把整条链路误判成失败。

use crate::ai_store::AiStore;
use crate::error::{AppError, Result};
use crate::models::{
    AnswerPace, AnswerQueueItem, AnswerQueueSnapshot, AnswerStatus, Course, HomeworkStatus,
    Platform, QueueStatus, QuizQueueSnapshot, RenCaiYaHomeworkQueueSnapshot,
    RenCaiYaStudyItem, RenCaiYaStudyQueueSnapshot, ReportChannel,
    StudyQueueItem, StudyQueueSnapshot, SurveyQueueSnapshot, VideoTask, WorkQueueItem,
    WorkQueueSnapshot,
};
use crate::queue;
use crate::queue_store::QueueStore;
use crate::state::{
    AccountSession, AnswerQueueState, AppState, HomeworkQueueState, QuizQueueState,
    StudyQueueState, SurveyQueueState, VideoScanState, WorkQueueState, lock_slot,
};
use crate::store::AccountStore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// 命令邮箱目录名（落在 `filesDir` 下）
const INBOX_DIR: &str = "study_core_inbox";

/// 需要回执的命令，回执文件的固定前缀
const RESULT_PREFIX: &str = "study_core_result";

/// `:core` 发布给主进程的队列快照
const CORE_STATE_FILE: &str = "study_core_state.json";

/// 命令轮询间隔
const CMD_POLL: Duration = Duration::from_millis(200);

/// 状态发布间隔
const PUBLISH_INTERVAL: Duration = Duration::from_millis(1000);

/// 队列快照的保鲜期
///
/// `publish_loop` 每秒重写一次 `study_core_state.json`。文件比这更旧，说明 `:core`
/// 已经不在了（被系统回收 / 崩溃），里面那些 `running: true` 只是上一世进程留下的
/// 残影：没有任何 worker 在推进，也没有任何代码会去改写它。此时必须当作「没有队列」，
/// 否则界面会永远停在「作答中」，用户点停止也只会把命令丢进没人读的邮箱。
const STATE_FRESH: Duration = Duration::from_secs(10);

/// 邮箱里一条命令最多等多久
///
/// 主进程投递命令时 `:core` 可能还没起来（Service 是异步拉起的），所以不能在启动时
/// 无条件清空邮箱。但超过这个时间还没被消费的命令，一定属于上一个 core 进程——
/// 进程已经重启，内存里的队列全没了，再执行它等于替用户做他没要求的事。
const STALE_COMMAND_AGE: Duration = Duration::from_secs(60);

/// 「扫描还活着吗」的超时
///
/// 主进程做任务点扫描时每扫到一页/一个任务点就会往邮箱丢一条 `scan_alive`。
/// 主进程被划掉后这些心跳立刻停止，队列不能无限期等下去（尤其是队列还空着的时候，
/// 会变成一个永远不退出的空转 worker）。60 秒足够覆盖正常的网络抖动与分页间隔。
const SCAN_GATE_TIMEOUT: Duration = Duration::from_secs(60);

/// 队列全部结束后的收尾宽限
///
/// `start_queue` 命令和 Service 启动是两个独立动作，中间有个几十毫秒的空档。
/// 如果队列一空就立刻写 `state=finished`，Service 会把刚建好的悬浮窗当成「已结束」关掉。
const IDLE_GRACE: Duration = Duration::from_secs(5);

/// 单条队列允许的自动续跑次数
///
/// 上报停滞说明 worker 已经不再推进（panic 之外的卡死），从落盘进度重开一次
/// 通常就能接上。但同一个任务点反复卡死时，无限重启只会把日志和电量耗光，
/// 所以最多两次，之后如实停在「上报已停」，交回用户判断。
#[cfg(target_os = "android")]
const MAX_HEAL_ROUNDS: u32 = 2;

/// 本进程是否已经启动过 core（JNI 会被 `onCreate` 和 `onStartCommand` 各调一次）
static STARTED: AtomicBool = AtomicBool::new(false);

/// `:core` 进程的 JVM。
///
/// 智能体要跑工具时必须由这里主动拉起 `:agent`：Rust 侧没有 Context，
/// 只能 attach 到 JVM 再调 Kotlin 的 `AgentLauncher.launch`。
#[cfg(target_os = "android")]
static JAVA_VM: OnceLock<jni::JavaVM> = OnceLock::new();

/// `AgentLauncher` 类的全局引用。
///
/// 必须在 `nativeStartCore`（Java 线程）里取：原生线程上 `FindClass` 用的是
/// bootstrap classloader，找不到 APK 里的类。
#[cfg(target_os = "android")]
static LAUNCHER_CLASS: OnceLock<jni::objects::GlobalRef> = OnceLock::new();

/// `StopController` 类的全局引用（统一停止：取消闹钟 + 结束 `:core` 进程）
#[cfg(target_os = "android")]
static STOP_CONTROLLER_CLASS: OnceLock<jni::objects::GlobalRef> = OnceLock::new();

/// core 的 tokio runtime
///
/// 必须活在静态里：`Runtime` 一旦 drop，它下面的 worker 线程与所有任务全部停止。
static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

/// 主进程发命令时用的自增序号，保证同一毫秒内的多条命令文件名不冲突
static CMD_SEQ: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// 协议
// ---------------------------------------------------------------------------

/// 邮箱里的一条命令
#[derive(Deserialize)]
struct CoreCommand {
    id: u64,
    op: String,
    #[serde(default)]
    payload: serde_json::Value,
}

/// `start_queue` 的载荷
#[derive(Deserialize)]
struct StartQueue {
    uid: String,
    course_id: i64,
    class_id: i64,
    cpi: i64,
    course_name: String,
    channel: ReportChannel,
    speed: f64,
    items: Vec<StudyQueueItem>,
    /// 主进程发起时扫描是否已经结束（扫描先于一键刷课完成时不会再有心跳）
    scan_finished: bool,
}

/// 带 `key` 的轻量载荷（`append_tasks` / `scan_alive` / `scan_done`）
#[derive(Deserialize)]
struct KeyPayload {
    key: String,
    #[serde(default)]
    tasks: Vec<VideoTask>,
}

/// `start_answer` 的载荷
///
/// 答题队列的扫描已经在主进程完成（扫描只读页面，不产生作答行为），
/// 这里只接收最终任务点列表。作答节奏由 `:core` 按题量与题型自行规划，
/// 主进程不再传频率参数。
#[derive(Deserialize)]
struct StartAnswer {
    uid: String,
    course_id: i64,
    class_id: i64,
    cpi: i64,
    course_name: String,
    /// "fast" / "human"，未知值直接报错
    pace: String,
    items: Vec<AnswerQueueItem>,
}

/// `start_homework` 的载荷
///
/// 作业的取卷、逐题解答与提交全部在 `:core` 里完成，主进程只递课程与活动标识。
#[derive(Deserialize)]
struct StartHomework {
    uid: String,
    course_id: String,
    course_name: String,
    activity_id: i64,
}

/// `start_rencaiya_study` 的载荷：主进程扫描好视频章节，`:core` 逐节上报
#[derive(Deserialize)]
struct StartRenCaiYaStudy {
    uid: String,
    course_id: i64,
    course_name: String,
    /// 播放倍速（1.0 / 1.5 / 2.0），启动时定死
    speed: f64,
    items: Vec<RenCaiYaStudyItem>,
}

/// `stop_rencaiya_study` 的载荷
#[derive(Deserialize)]
struct StopRenCaiYaStudy {
    uid: String,
    course_id: i64,
}

/// `start_work` 的载荷（学习通「作业/考试」）
///
/// 扫描已经在主进程完成（只读列表页，不产生作答行为），这里只接收选中的卡片：
/// 取题、作答、提交全部在 `:core` 里做，用户划掉应用也不会中断。
#[derive(Deserialize)]
struct StartWork {
    uid: String,
    course_id: i64,
    class_id: i64,
    course_name: String,
    items: Vec<WorkQueueItem>,
}

/// `start_survey` 的载荷：url 与课程名由主进程补好
#[derive(Deserialize)]
struct StartSurvey {
    uid: String,
    url: String,
    course_name: String,
}

/// `start_quiz` 的载荷：随堂练习页地址已由主进程补好
#[derive(Deserialize)]
struct StartQuiz {
    uid: String,
    course_id: i64,
    class_id: i64,
    active_id: i64,
    url: String,
    course_name: String,
}

/// 需要回执的命令写入的结果
#[derive(Serialize)]
struct CoreResult {
    id: u64,
    ok: bool,
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot: Option<StudyQueueSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    answer: Option<AnswerQueueSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    homework: Option<RenCaiYaHomeworkQueueSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    work: Option<WorkQueueSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    survey: Option<SurveyQueueSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quiz: Option<QuizQueueSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rencaiya_study: Option<RenCaiYaStudyQueueSnapshot>,
}

/// 一条命令要回给主进程的快照（刷课 / 答题 / 作业共用一个回执通道）
enum CoreSnapshot {
    Study(StudyQueueSnapshot),
    Answer(AnswerQueueSnapshot),
    Homework(RenCaiYaHomeworkQueueSnapshot),
    Work(WorkQueueSnapshot),
    Survey(SurveyQueueSnapshot),
    Quiz(QuizQueueSnapshot),
    RenCaiYaStudy(RenCaiYaStudyQueueSnapshot),
}

/// `:core` → 主进程的队列快照文件
#[derive(Serialize, Deserialize, Default)]
pub struct CoreStateFile {
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub queues: Vec<StudyQueueSnapshot>,
    /// 答题队列快照；旧版本 core 写的文件没有这个字段，靠 `default` 兼容读取
    #[serde(default)]
    pub answers: Vec<AnswerQueueSnapshot>,
    /// 人才呀作业队列快照
    #[serde(default)]
    pub homeworks: Vec<RenCaiYaHomeworkQueueSnapshot>,
    /// 学习通「作业/考试」队列快照
    #[serde(default)]
    pub works: Vec<WorkQueueSnapshot>,
    /// 问卷作答队列快照
    #[serde(default)]
    pub surveys: Vec<SurveyQueueSnapshot>,
    /// 随堂练习作答队列快照
    #[serde(default)]
    pub quizzes: Vec<QuizQueueSnapshot>,
    /// 人才呀刷课队列快照
    #[serde(default)]
    pub rencaiya_studies: Vec<RenCaiYaStudyQueueSnapshot>,
}

// ---------------------------------------------------------------------------
// :core 进程内共享上下文
// ---------------------------------------------------------------------------

struct CoreInner {
    state: AppState,
    files: PathBuf,
    /// key → 最近一次收到主进程扫描心跳的时刻
    scan_seen: Mutex<HashMap<String, Instant>>,
    /// 人才呀刷课队列：key = `uid:sopCourseId`
    rencaiya_studies: Mutex<
        HashMap<String, Arc<Mutex<crate::rencaiya_study_core::RenCaiYaStudyQueueState>>>,
    >,
}

// ---------------------------------------------------------------------------
// 主进程侧：发命令 / 读状态
// ---------------------------------------------------------------------------

/// 主进程侧解析出来的通道根目录
///
/// 安卓上 `filesDir` 得经插件绕到 Activity 的主线程去取，而扫描心跳每秒好几次，
/// 没必要每次都往返一趟；同一进程生命周期内这个目录不会变，缓存一次就够。
static ROOT_CACHE: OnceLock<PathBuf> = OnceLock::new();

/// 跨进程通道的根目录
///
/// Android 上必须由 Kotlin 给出 `filesDir`：Rust 算不出它。
/// 桌面端没有第二个进程，core 与主进程同进程、同目录，直接用 `app_data_dir`。
pub fn root(app: &tauri::AppHandle) -> Result<PathBuf> {
    if let Some(dir) = ROOT_CACHE.get() {
        return Ok(dir.clone());
    }
    let dir = resolve_root(app)?;
    Ok(ROOT_CACHE.get_or_init(|| dir).clone())
}

fn resolve_root(app: &tauri::AppHandle) -> Result<PathBuf> {
    #[cfg(target_os = "android")]
    {
        crate::study_overlay::files_dir(app)
    }
    #[cfg(not(target_os = "android"))]
    {
        use tauri::Manager;
        app.path()
            .app_data_dir()
            .map_err(|e| AppError::Store(format!("读取数据目录失败: {e}")))
    }
}

/// 投递一条无需回执的命令
pub fn send(app: &tauri::AppHandle, op: &str, payload: serde_json::Value) -> Result<()> {
    write_command(&root(app)?, op, payload).map(|_| ())
}

/// 投递一条需要回执的命令并同步等结果
///
/// 只在「用户点了一键刷课」这种低频动作上用，所以同步轮询可以接受；
/// 高频的扫描心跳一律走 `send`。
pub async fn send_and_wait(
    app: &tauri::AppHandle,
    op: &str,
    payload: serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value> {
    wait_for_field(app, op, payload, timeout, "snapshot").await
}

/// 投递答题类命令并取出 `answer` 字段
///
/// 回执结构是同一个 `CoreResult`，两类队列各占一个可选字段；
/// 分开取值可以让调用方直接反序列化成自己的快照类型，不必在 UI 层做类型判断。
pub async fn send_and_wait_answer(
    app: &tauri::AppHandle,
    op: &str,
    payload: serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value> {
    wait_for_field(app, op, payload, timeout, "answer").await
}

/// 投递作业类命令并取出 `homework` 字段
pub async fn send_and_wait_homework(
    app: &tauri::AppHandle,
    op: &str,
    payload: serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value> {
    wait_for_field(app, op, payload, timeout, "homework").await
}

/// 投递作业类命令并取出 `work` 字段
pub async fn send_and_wait_work(
    app: &tauri::AppHandle,
    op: &str,
    payload: serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value> {
    wait_for_field(app, op, payload, timeout, "work").await
}

/// 投递问卷命令并取出 `survey` 字段
pub async fn send_and_wait_survey(
    app: &tauri::AppHandle,
    op: &str,
    payload: serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value> {
    wait_for_field(app, op, payload, timeout, "survey").await
}

/// 投递随堂练习命令并取出 `quiz` 字段
pub async fn send_and_wait_quiz(
    app: &tauri::AppHandle,
    op: &str,
    payload: serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value> {
    wait_for_field(app, op, payload, timeout, "quiz").await
}

/// 投递人才呀刷课命令并取出 `rencaiya_study` 字段
pub async fn send_and_wait_rencaiya_study(
    app: &tauri::AppHandle,
    op: &str,
    payload: serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value> {
    wait_for_field(app, op, payload, timeout, "rencaiya_study").await
}

async fn wait_for_field(
    app: &tauri::AppHandle,
    op: &str,
    payload: serde_json::Value,
    timeout: Duration,
    field: &str,
) -> Result<serde_json::Value> {
    let dir = root(app)?;
    let id = write_command(&dir, op, payload)?;
    let result_path = dir.join(format!("{RESULT_PREFIX}_{id}.json"));
    let deadline = Instant::now() + timeout;
    loop {
        if result_path.exists() {
            let text = std::fs::read_to_string(&result_path)
                .map_err(|e| AppError::Store(format!("读取核心进程回执失败: {e}")))?;
            let _ = std::fs::remove_file(&result_path);
            let value: serde_json::Value = serde_json::from_str(&text)
                .map_err(|e| AppError::Store(format!("回执不是合法 JSON: {e}")))?;
            if value.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
                return Ok(value.get(field).cloned().unwrap_or(serde_json::Value::Null));
            }
            let reason = value
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("核心进程没有说明原因")
                .to_string();
            return Err(AppError::Api(reason));
        }
        if Instant::now() >= deadline {
            return Err(AppError::Api(
                "刷课进程没有响应：请确认已授予「显示在其他应用上层」权限，并允许应用后台运行"
                    .into(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// 读当前全部队列快照；`:core` 还没起来时返回空表而不是报错
pub fn read_state(app: &tauri::AppHandle) -> Result<CoreStateFile> {
    let dir = root(app)?;
    Ok(read_state_at(&dir))
}

pub fn read_state_at(dir: &Path) -> CoreStateFile {
    let path = dir.join(CORE_STATE_FILE);
    // 先看新鲜度再解析：`:core` 每秒发布一次，超时没更新说明发布者已经不在。
    // 这一步是「状态说实话」的关键——旧文件里的 running 没有任何意义。
    let fresh = std::fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| SystemTime::now().duration_since(at).ok())
        .is_some_and(|age| age < STATE_FRESH);
    if !fresh {
        return CoreStateFile::default();
    }
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => CoreStateFile::default(),
    }
}

/// 扫描心跳：告诉 `:core` 主进程的扫描还活着
pub fn publish_scan_alive(app: &tauri::AppHandle, key: &str) {
    let Ok(dir) = root(app) else { return };
    let _ = write_command(&dir, "scan_alive", serde_json::json!({ "key": key }));
}

/// 扫描增量：把新发现的任务点追加进 `:core` 里正在跑的队列
pub fn publish_scan_tasks(app: &tauri::AppHandle, key: &str, tasks: &[VideoTask]) {
    let Ok(dir) = root(app) else { return };
    let _ = write_command(
        &dir,
        "append_tasks",
        serde_json::json!({ "key": key, "tasks": tasks }),
    );
}

/// 扫描结束：放开队列的「等任务点」闸门
pub fn publish_scan_done(app: &tauri::AppHandle, key: &str) {
    let Ok(dir) = root(app) else { return };
    let _ = write_command(&dir, "scan_done", serde_json::json!({ "key": key }));
}

/// 写一条命令到邮箱，返回命令 id
fn write_command(dir: &Path, op: &str, payload: serde_json::Value) -> Result<u64> {
    let inbox = dir.join(INBOX_DIR);
    std::fs::create_dir_all(&inbox)
        .map_err(|e| AppError::Store(format!("创建命令邮箱失败: {e}")))?;
    let millis = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let seq = CMD_SEQ.fetch_add(1, Ordering::Relaxed);
    let id = millis * 1_000_000 + (seq % 1_000_000);
    let body = serde_json::json!({ "id": id, "op": op, "payload": payload });
    let tmp = inbox.join(format!("{id:020}.tmp"));
    std::fs::write(&tmp, body.to_string())
        .map_err(|e| AppError::Store(format!("写入命令失败: {e}")))?;
    // 原子交接：只有 `rename` 成功后 core 才会看到这个文件名，永远读不到半截内容
    std::fs::rename(&tmp, inbox.join(format!("{id:020}.json")))
        .map_err(|e| AppError::Store(format!("投递命令失败: {e}")))?;
    Ok(id)
}

// ---------------------------------------------------------------------------
// 启动
// ---------------------------------------------------------------------------

/// 启动 core（幂等）
///
/// `files`：Kotlin 的 `filesDir`（跨进程通道 + 悬浮窗状态都放这里）
/// `data` ：Tauri 的 `app_data_dir()`，即 `context.dataDir`（账号库、断点缓存）
/// `cache`：应用缓存目录（Android `context.cacheDir` / 桌面 `app_cache_dir`）。
///          智能体产物与页面原文放这里——系统管家的「清理缓存」能直接扫掉。
/// `log`  ：诊断日志目录（外部 files/Documents，方便 `adb pull`）
/// `dek`  ：Android Keystore 解包出来的数据密钥；桌面端与主进程同进程，传 None
pub fn start(files: &Path, data: &Path, cache: &Path, log: &Path, dek: Option<&str>) -> Result<()> {
    if STARTED.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    match init_core(files, data, cache, log, dek) {
        Ok(()) => Ok(()),
        Err(e) => {
            // 初始化失败必须把这个标记退回去：Kotlin 侧拿到 false 会让闹钟下一轮
            // 重新拉起 Service 再调一次 `nativeStartCore`；若这里留着 true，
            // 重试会直接 `return Ok(())`，等于谎报「core 已经起来了」，
            // 于是 `RuntimeState.ready` 被置真，闹钟从此不再尝试复活。
            STARTED.store(false, Ordering::SeqCst);
            Err(e)
        }
    }
}

fn init_core(files: &Path, data: &Path, cache: &Path, log: &Path, dek: Option<&str>) -> Result<()> {
    crate::diag::init(log).map_err(|e| AppError::Store(format!("初始化诊断日志失败: {e}")))?;
    crate::install_panic_hook();
    std::fs::create_dir_all(files.join(INBOX_DIR))
        .map_err(|e| AppError::Store(format!("创建命令邮箱失败: {e}")))?;
    // 上一世（崩溃 / 被系统回收）留下的东西必须在这里作废：
    // 1. 队列快照：内存里的队列已经随进程消失，文件里残留的 `running: true`
    //    会让界面永远停在「作答中」——在 publish_loop 第一次改写它之前，
    //    主进程每秒读到的都是这份残影。
    // 2. 命令邮箱：里面是用户在旧进程里点过的动作，现在执行等于替用户做他没要求的事
    //    （最典型的是重启一份已经交掉的作业）。
    write_json_atomic(&files.join(CORE_STATE_FILE), &CoreStateFile::default());
    prune_stale_commands(&files.join(INBOX_DIR));
    // 智能体产物（docx/图片）与作业页原文统一落在 `<cache>/tools`：
    // 本次启动前残留的产物不主动删除：清理交给用户在系统管家里做，
    // 我们只保证这些东西落在缓存目录里、能被扫到。
    // 目录本身按平台账号在各自的队列启动处按需创建（`paths::tools_root`）。
    #[cfg(target_os = "android")]
    crate::study_overlay::set_overlay_dir(files);

    // 凭证加密的钥匙必须先就位：AppState 里的 AccountStore / AiStore 随时会读盘
    if let Some(dek) = dek {
        crate::secret::install(dek)?;
    }
    // 数据目录总表就位：首次启动在这里清掉旧布局的文件。
    // 必须在凭证钥匙之后：清理时要判断哪些旧文件是加密凭证。
    crate::paths::init(data, cache)?;
    // 参数包缓存由主进程写入，这里只负责读取
    crate::params::init(&crate::paths::shared()?);
    crate::runtime_policy::init(&crate::paths::shared()?);

    let state = AppState::new(AccountStore::new(), QueueStore::new(), AiStore::new());
    let inner = Arc::new(CoreInner {
        state,
        files: files.to_path_buf(),
        scan_seen: Mutex::new(HashMap::new()),
        rencaiya_studies: Mutex::new(HashMap::new()),
    });

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("qingqian-core")
        .enable_all()
        .build()
        .map_err(|e| AppError::Store(format!("创建 core runtime 失败: {e}")))?;

    runtime.spawn(command_loop(inner.clone()));
    runtime.spawn(publish_loop(inner.clone()));
    // 冷启动时如果上一次是被系统杀掉的（悬浮窗状态还停在 running），自动续跑
    if should_resume(files) {
        crate::diag::log("core", "检测到未结束的刷课队列，开始续跑");
        runtime.spawn(resume_queues(inner.clone()));
    }
    RUNTIME
        .set(runtime)
        .map_err(|_| AppError::Store("core runtime 重复初始化".into()))?;
    crate::diag::log(
        "core",
        &format!(
            "core 已启动 pid={} files={}",
            std::process::id(),
            files.display()
        ),
    );
    Ok(())
}

/// 上一次是否是在刷课中途被打断
///
/// 判据是 core 每秒写的 `study_overlay_state.json`（Service 只读不写）：
/// - `state == "running"` 表示当时还有队列在跑；
/// - 修改时间在 24 小时内，排除「很久以前残留的旧文件」；
/// - 用户主动停止时 core 会写 `state = "finished"`，所以主动停止不会被误续。
fn should_resume(files: &Path) -> bool {
    let path = files.join(crate::study_overlay::STATE_FILE);
    let Ok(meta) = std::fs::metadata(&path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    let fresh = SystemTime::now()
        .duration_since(modified)
        .map(|age| age < Duration::from_secs(24 * 3600))
        .unwrap_or(false);
    if !fresh {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    value.get("state").and_then(|s| s.as_str()) == Some("running")
}

// ---------------------------------------------------------------------------
// 命令循环
// ---------------------------------------------------------------------------

async fn command_loop(inner: Arc<CoreInner>) {
    let inbox = inner.files.join(INBOX_DIR);
    loop {
        tokio::time::sleep(CMD_POLL).await;
        let Ok(entries) = std::fs::read_dir(&inbox) else {
            continue;
        };
        // 文件名是 20 位零填充的毫秒时间戳，字典序 == 投递顺序
        let mut names: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".json"))
            .collect();
        names.sort();
        for name in names {
            let path = inbox.join(&name);
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            // 先删后处理：同一条命令绝不重复执行
            let _ = std::fs::remove_file(&path);
            match serde_json::from_str::<CoreCommand>(&text) {
                Ok(cmd) => handle_command(&inner, cmd),
                Err(e) => crate::diag::log("core", &format!("命令解析失败 {name}: {e}")),
            }
        }
    }
}

fn handle_command(inner: &Arc<CoreInner>, cmd: CoreCommand) {
    let result = match cmd.op.as_str() {
        "start_queue" => handle_start_queue(inner, cmd.id, cmd.payload),
        "append_tasks" => handle_append_tasks(inner, cmd.payload),
        "scan_alive" => handle_scan_alive(inner, cmd.payload),
        "scan_done" => handle_scan_done(inner, cmd.payload),
        "stop_queue" => handle_stop_queue(inner, cmd.id, cmd.payload),
        "start_answer" => handle_start_answer(inner, cmd.id, cmd.payload),
        "stop_answer" => handle_stop_answer(inner, cmd.payload),
        "start_homework" => handle_start_homework(inner, cmd.id, cmd.payload),
        "stop_homework" => handle_stop_homework(inner, cmd.payload),
        "start_work" => handle_start_work(inner, cmd.id, cmd.payload),
        "stop_work" => handle_stop_work(inner, cmd.payload),
        "start_survey" => handle_start_survey(inner, cmd.id, cmd.payload),
        "stop_survey" => handle_stop_survey(inner, cmd.payload),
        "start_quiz" => handle_start_quiz(inner, cmd.id, cmd.payload),
        "stop_quiz" => handle_stop_quiz(inner, cmd.payload),
        "start_rencaiya_study" => handle_start_rencaiya_study(inner, cmd.id, cmd.payload),
        "stop_rencaiya_study" => handle_stop_rencaiya_study(inner, cmd.payload),
        "stop_all" => {
            stop_all(inner);
            Ok(None)
        }
        other => Err(AppError::Api(format!("未知的 core 命令: {other}"))),
    };
    match result {
        Ok(snapshot) => write_result(inner, cmd.id, Ok(snapshot)),
        Err(e) => write_result(inner, cmd.id, Err(e.to_string())),
    }

    // 所有停止类命令（悬浮窗「停止」、UI 的「停止刷课/停止刷题」…）收口到这里：
    // 光把队列 stop 置真不够——worker 可能正卡在一次模型请求或工具调用里，
    // 用户看到的是「点了没反应、后台还在跑」。回执写完就彻底结束后台。
    if cmd.op.starts_with("stop_") {
        schedule_hard_stop(&cmd.op);
    }
}

fn write_result(
    inner: &CoreInner,
    id: u64,
    outcome: std::result::Result<Option<CoreSnapshot>, String>,
) {
    let (snapshot, answer, homework, work, survey, quiz) = match &outcome {
        Ok(Some(CoreSnapshot::Study(snapshot))) => {
            (Some(snapshot.clone()), None, None, None, None, None)
        }
        Ok(Some(CoreSnapshot::Answer(snapshot))) => {
            (None, Some(snapshot.clone()), None, None, None, None)
        }
        Ok(Some(CoreSnapshot::Homework(snapshot))) => {
            (None, None, Some(snapshot.clone()), None, None, None)
        }
        Ok(Some(CoreSnapshot::Work(snapshot))) => {
            (None, None, None, Some(snapshot.clone()), None, None)
        }
        Ok(Some(CoreSnapshot::Survey(snapshot))) => {
            (None, None, None, None, Some(snapshot.clone()), None)
        }
        Ok(Some(CoreSnapshot::Quiz(snapshot))) => {
            (None, None, None, None, None, Some(snapshot.clone()))
        }
        _ => (None, None, None, None, None, None),
    };
    let rencaiya_study = match &outcome {
        Ok(Some(CoreSnapshot::RenCaiYaStudy(snapshot))) => Some(snapshot.clone()),
        _ => None,
    };
    let payload = match outcome {
        Ok(_) => CoreResult {
            id,
            ok: true,
            error: None,
            snapshot,
            answer,
            homework,
            work,
            survey,
            quiz,
            rencaiya_study,
        },
        Err(error) => CoreResult {
            id,
            ok: false,
            error: Some(error),
            snapshot: None,
            answer: None,
            homework: None,
            work: None,
            survey: None,
            quiz: None,
            rencaiya_study: None,
        },
    };
    let path = inner.files.join(format!("{RESULT_PREFIX}_{id}.json"));
    let tmp = inner.files.join(format!("{RESULT_PREFIX}_{id}.json.tmp"));
    if let Ok(text) = serde_json::to_string(&payload) {
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

fn handle_start_queue(
    inner: &Arc<CoreInner>,
    _id: u64,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    let req: StartQueue = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("start_queue 参数不合法: {e}")))?;
    let key = crate::state::video_scan_key(&req.uid, req.class_id, req.course_id);

    // 同一条队列已经在跑：直接回它的快照（前端重复点击不报错）
    if let Some(slot) = inner.state.study_queue_slot(&key) {
        let guard = slot.lock().unwrap();
        if guard.running {
            return Ok(Some(CoreSnapshot::Study(guard.snapshot())));
        }
    }
    // 刷课 / 答题互斥：同一账号同时在学习页与作业页产生行为，是最典型的风控特征
    if let Some(running) = inner.state.running_answer_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在答题「{}」，同一账号同一时间只能跑一项任务，请等答题结束后再开始代看",
            running.course_name
        )));
    }
    if let Some(running) = inner.state.running_homework_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在做人才呀作业「{}」，同一账号同一时间只能跑一项任务，请等它结束后再开始代看",
            running.homework_name
        )));
    }
    if let Some(running) = inner.state.running_work_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在做学习通作业「{}」，同一账号同一时间只能跑一项任务，请等它结束后再开始代看",
            running.course_name
        )));
    }
    if let Some(running) = inner.state.running_study_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在代看「{}」，同一账号同一时间只能跑一门课，请等它结束后再开始",
            running.course_name
        )));
    }
    // 问卷/随堂练习也在 :core，必须一起参与互斥
    ensure_uid_free(inner, &req.uid)?;
    if !matches!(req.speed, 1.0 | 1.5 | 2.0) {
        return Err(AppError::Api(format!(
            "倍速只支持 1.0 / 1.5 / 2.0，收到 {}",
            req.speed
        )));
    }

    let session = load_session(&inner.state, &req.uid)?;
    let course = Course {
        class_id: req.class_id,
        course_id: req.course_id,
        cpi: req.cpi,
        name: req.course_name.clone(),
        teacher: String::new(),
        image_url: String::new(),
        ended: false,
    };
    let slot = Arc::new(Mutex::new(StudyQueueState::new(
        &req.uid,
        &course,
        req.channel,
        req.speed,
        req.items,
    )));

    // 扫描闸门：主进程还在扫就置 running，队列不会因为暂时跑空就收工
    let mut gate = VideoScanState::new();
    if req.scan_finished {
        gate.running = false;
        gate.finished = true;
    }
    let gate = Arc::new(Mutex::new(gate));
    inner.state.put_video_scan(key.clone(), gate.clone());
    if !req.scan_finished {
        inner
            .scan_seen
            .lock()
            .unwrap()
            .insert(key.clone(), Instant::now());
    }
    inner.state.put_study_queue(key, slot.clone());

    tokio::spawn(queue::run(
        session,
        course.clone(),
        req.uid.clone(),
        inner.state.queue_store.clone(),
        slot.clone(),
        Some(gate),
    ));

    // 「交付即存活」：worker 已经被安排上，第一件事就是确认存活并挂上 Drop 守卫。
    // 在这里同步置真，是为了让 start 命令的返回值立即反映真实状态——
    // 否则前端会有一拍看到「没在刷」，用户还能再点一次启动，拉起第二条 worker。
    // 如果 worker 立刻收工或 panic，它自己（或守卫）会马上把 running 置回 false。
    let snapshot = {
        let mut guard = slot.lock().unwrap();
        guard.running = true;
        guard.snapshot()
    };

    crate::diag::log(
        "core",
        &format!(
            "队列启动：uid={} 课程={} 通道={:?} 倍速={} 任务点={}",
            req.uid,
            req.course_name,
            req.channel,
            req.speed,
            snapshot.items.len()
        ),
    );
    Ok(Some(CoreSnapshot::Study(snapshot)))
}

fn handle_append_tasks(
    inner: &Arc<CoreInner>,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    let req: KeyPayload = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("append_tasks 参数不合法: {e}")))?;
    inner
        .scan_seen
        .lock()
        .unwrap()
        .insert(req.key.clone(), Instant::now());

    if let Some(gate) = inner.state.video_scan_slot(&req.key) {
        let mut guard = gate.lock().unwrap();
        for task in &req.tasks {
            if !guard.items.iter().any(|t| t.object_id == task.object_id) {
                guard.items.push(task.clone());
            }
        }
    }
    let mut snapshot = None;
    if let Some(slot) = inner.state.study_queue_slot(&req.key) {
        let mut guard = slot.lock().unwrap();
        let added = queue::append_tasks(&mut guard, &req.tasks);
        if added {
            let uid = guard.uid.clone();
            queue::persist(&inner.state.queue_store, &uid, &guard);
        }
        snapshot = Some(guard.snapshot());
    }
    Ok(snapshot.map(CoreSnapshot::Study))
}

fn handle_scan_alive(
    inner: &Arc<CoreInner>,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    let req: KeyPayload = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("scan_alive 参数不合法: {e}")))?;
    inner
        .scan_seen
        .lock()
        .unwrap()
        .insert(req.key, Instant::now());
    Ok(None)
}

fn handle_scan_done(
    inner: &Arc<CoreInner>,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    let req: KeyPayload = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("scan_done 参数不合法: {e}")))?;
    inner.scan_seen.lock().unwrap().remove(&req.key);
    if let Some(gate) = inner.state.video_scan_slot(&req.key) {
        let mut guard = gate.lock().unwrap();
        guard.running = false;
        guard.finished = true;
    }
    Ok(None)
}

fn handle_stop_queue(
    inner: &Arc<CoreInner>,
    _id: u64,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    #[derive(Deserialize)]
    struct StopQueue {
        uid: String,
        course_id: i64,
        class_id: i64,
    }
    let req: StopQueue = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("stop_queue 参数不合法: {e}")))?;
    let key = crate::state::video_scan_key(&req.uid, req.class_id, req.course_id);
    let Some(slot) = inner.state.study_queue_slot(&key) else {
        return Ok(None);
    };
    let guard = slot.lock().unwrap();
    guard.stop.store(true, Ordering::Relaxed);
    Ok(Some(CoreSnapshot::Study(guard.snapshot())))
}

/// 启动答题队列
///
/// 互斥在这里是硬闸门：前端禁用按钮只能挡住正常操作，主进程与 `:core` 是两条
/// 独立命令通道，只有 core 内的判定才是最终防线。
fn handle_start_answer(
    inner: &Arc<CoreInner>,
    _id: u64,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    let req: StartAnswer = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("start_answer 参数不合法: {e}")))?;
    let key = crate::state::video_scan_key(&req.uid, req.class_id, req.course_id);

    // 同一门课已经在答题：直接回快照，重复点击不报错
    if let Some(slot) = inner.state.answer_queue_slot(&key) {
        let guard = slot.lock().unwrap();
        if guard.running {
            return Ok(Some(CoreSnapshot::Answer(guard.snapshot())));
        }
    }
    if let Some(running) = inner.state.running_study_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在代看「{}」，同一账号同一时间只能跑一项任务，请等代看结束后再开始答题",
            running.course_name
        )));
    }
    if let Some(running) = inner.state.running_answer_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在答题「{}」，同一账号同一时间只能跑一门课，请等它结束后再开始",
            running.course_name
        )));
    }
    if let Some(running) = inner.state.running_homework_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在做人才呀作业「{}」，同一账号同一时间只能跑一项任务，请等它结束后再开始",
            running.homework_name
        )));
    }
    if let Some(running) = inner.state.running_work_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在做学习通作业「{}」，同一账号同一时间只能跑一项任务，请等它结束后再开始",
            running.course_name
        )));
    }
    // 问卷/随堂练习也在 :core，必须一起参与互斥
    ensure_uid_free(inner, &req.uid)?;
    // 节奏未知时直接拒绝：猜一个默认值会让「快速/拟人」的开关失去意义
    let pace = AnswerPace::parse(&req.pace).ok_or_else(|| {
        AppError::Api(format!(
            "未知的答题节奏：{}（只支持 fast / human）",
            req.pace
        ))
    })?;

    // AI 配置在 core 里重新读一次：用户可能刚在主进程保存了新 Key
    let ai = inner.state.ai_store.load()?;
    let session = load_session(&inner.state, &req.uid)?;
    let course = Course {
        class_id: req.class_id,
        course_id: req.course_id,
        cpi: req.cpi,
        name: req.course_name.clone(),
        teacher: String::new(),
        image_url: String::new(),
        ended: false,
    };
    let total = req.items.len();
    // 继承上一次运行的完成状态：已交卷 / 服务端判定已完成的作业直接沿用，
    // 这一轮不再打开它的作业页——既省掉每个任务点两次页面请求，
    // 也不会把已经批改过的作业重新拉起来问模型。
    let mut items = req.items;
    if let Some(previous) = inner.state.answer_queue_slot(&key) {
        let previous = previous.lock().unwrap();
        for item in items.iter_mut() {
            let Some(old) = previous
                .items
                .iter()
                .find(|old| old.work_id == item.work_id)
            else {
                continue;
            };
            if matches!(old.status, AnswerStatus::Done | AnswerStatus::Skipped) {
                item.status = old.status;
                item.total = old.total;
                item.answered = old.answered;
                item.score = old.score.clone();
                item.updated_at = old.updated_at;
            }
        }
    }
    let slot = Arc::new(Mutex::new(AnswerQueueState::new(
        &req.uid, &course, pace, &ai.solver_worker.model_id, items,
    )));
    // 「交付即存活」：先把 running 置真再 spawn，
    // 否则 worker 如果启动瞬间就失败，这里的置真会把它留下的失败状态覆盖掉。
    let snapshot = {
        let mut guard = slot.lock().unwrap();
        guard.running = true;
        guard.snapshot()
    };
    inner.state.put_answer_queue(key, slot.clone());

    // 智能体产物目录：按平台账号分开（`<cache>/tools/<平台>/<账号>/agent`）
    let artifact_dir = crate::paths::tools_root(Platform::Chaoxing, &req.uid)?.join("agent");
    tokio::spawn(crate::answer_queue::run(
        session,
        course.clone(),
        req.uid.clone(),
        ai,
        artifact_dir,
        slot.clone(),
    ));

    crate::diag::log(
        "core",
        &format!(
            "答题队列启动：uid={} 课程={} 节奏={} 任务点={}",
            req.uid,
            req.course_name,
            pace.key(),
            total
        ),
    );
    Ok(Some(CoreSnapshot::Answer(snapshot)))
}

fn handle_stop_answer(
    inner: &Arc<CoreInner>,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    #[derive(Deserialize)]
    struct StopAnswer {
        uid: String,
        course_id: i64,
        class_id: i64,
    }
    let req: StopAnswer = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("stop_answer 参数不合法: {e}")))?;
    let key = crate::state::video_scan_key(&req.uid, req.class_id, req.course_id);
    let Some(slot) = inner.state.answer_queue_slot(&key) else {
        return Ok(None);
    };
    let guard = slot.lock().unwrap();
    guard.stop.store(true, Ordering::Relaxed);
    Ok(Some(CoreSnapshot::Answer(guard.snapshot())))
}

/// 启动（或复用）一份人才呀作业的 AI 答题队列
///
/// 互斥与刷课/刷题一致，最终判定集中在 `:core`：主进程的按钮禁用挡不住另一条命令通道。
fn handle_start_homework(
    inner: &Arc<CoreInner>,
    _id: u64,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    let req: StartHomework = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("start_homework 参数不合法: {e}")))?;
    let key = crate::state::homework_queue_key(&req.uid, req.activity_id);

    // 同一份作业已经在跑：直接回快照，重复点击不报错
    if let Some(slot) = inner.state.homework_queue_slot(&key) {
        let guard = slot.lock().unwrap();
        if guard.running {
            return Ok(Some(CoreSnapshot::Homework(guard.snapshot())));
        }
    }
    if let Some(running) = inner.state.running_study_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在代看「{}」，同一账号同一时间只能跑一项任务，请等代看结束后再开始作业",
            running.course_name
        )));
    }
    if let Some(running) = inner.state.running_answer_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在答题「{}」，同一账号同一时间只能跑一项任务，请等答题结束后再开始作业",
            running.course_name
        )));
    }
    if let Some(running) = inner.state.running_homework_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在做作业「{}」，同一账号同一时间只能跑一项任务，请等它结束后再开始",
            running.homework_name
        )));
    }
    if let Some(running) = inner.state.running_work_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在做学习通作业「{}」，同一账号同一时间只能跑一项任务，请等它结束后再开始",
            running.course_name
        )));
    }

    // 问卷/随堂练习也在 :core，必须一起参与互斥
    ensure_uid_free(inner, &req.uid)?;
    let ai = inner.state.ai_store.load()?;
    let token = load_rencaiya_token(&inner.state, &req.uid)?;
    let client = crate::api::rencaiya::RenCaiYaClient::new(token)?;

    let slot = Arc::new(Mutex::new(HomeworkQueueState::new(
        &req.uid,
        &req.course_id,
        &req.course_name,
        req.activity_id,
        &ai.solver_worker.model_id,
    )));
    // 「交付即存活」：先把 running 置真再 spawn，
    // 否则 worker 启动瞬间失败留下的失败状态会被这里的置真覆盖
    let snapshot = {
        let mut guard = slot.lock().unwrap();
        guard.running = true;
        guard.status = HomeworkStatus::Running;
        guard.updated_at = crate::store::now_unix();
        guard.snapshot()
    };
    inner.state.put_homework_queue(key, slot.clone());

    tokio::spawn(crate::homework_queue::run(
        client,
        ai,
        crate::paths::tools_root(Platform::RenCaiYa, &req.uid)?.join("agent"),
        slot,
    ));

    crate::diag::log(
        "core",
        &format!(
            "作业队列启动：uid={} 课程={} 活动={}",
            req.uid, req.course_name, req.activity_id
        ),
    );
    Ok(Some(CoreSnapshot::Homework(snapshot)))
}

fn handle_stop_homework(
    inner: &Arc<CoreInner>,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    #[derive(Deserialize)]
    struct StopHomework {
        uid: String,
        activity_id: i64,
    }
    let req: StopHomework = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("stop_homework 参数不合法: {e}")))?;
    let key = crate::state::homework_queue_key(&req.uid, req.activity_id);
    let Some(slot) = inner.state.homework_queue_slot(&key) else {
        return Ok(None);
    };
    let guard = slot.lock().unwrap();
    guard.stop.store(true, Ordering::Relaxed);
    Ok(Some(CoreSnapshot::Homework(guard.snapshot())))
}

/// 启动（或复用）学习通「作业/考试」作答队列
///
/// 与其它三类队列同样按 uid 互斥：同一账号同时在课程页和作业页产生行为，
/// 是最典型的风控特征。最终判定必须在 `:core` 里做——主进程的按钮状态挡不住并发命令。
fn handle_start_work(
    inner: &Arc<CoreInner>,
    _id: u64,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    let req: StartWork = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("start_work 参数不合法: {e}")))?;
    if req.items.is_empty() {
        return Err(AppError::Api("没有选中任何作业".into()));
    }
    let key = crate::state::video_scan_key(&req.uid, req.class_id, req.course_id);

    // 同一门课的作业队列已经在跑：直接回快照，重复点击不报错
    if let Some(slot) = inner.state.work_queue_slot(&key) {
        let guard = slot.lock().unwrap();
        if guard.running {
            return Ok(Some(CoreSnapshot::Work(guard.snapshot())));
        }
    }
    if let Some(running) = inner.state.running_study_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在代看「{}」，同一账号同一时间只能跑一项任务，请等代看结束后再开始作业",
            running.course_name
        )));
    }
    if let Some(running) = inner.state.running_answer_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在答题「{}」，同一账号同一时间只能跑一项任务，请等答题结束后再开始作业",
            running.course_name
        )));
    }
    if let Some(running) = inner.state.running_homework_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在做人才呀作业「{}」，同一账号同一时间只能跑一项任务，请等它结束后再开始",
            running.homework_name
        )));
    }
    if let Some(running) = inner.state.running_work_queue_of(&req.uid) {
        return Err(AppError::Api(format!(
            "该账号正在做作业「{}」，同一账号同一时间只能跑一项任务，请等它结束后再开始",
            running.course_name
        )));
    }

    // 问卷/随堂练习也在 :core，必须一起参与互斥
    ensure_uid_free(inner, &req.uid)?;
    let ai = inner.state.ai_store.load()?;
    let session = load_session(&inner.state, &req.uid)?;

    let slot = Arc::new(Mutex::new(WorkQueueState::new(
        &req.uid,
        req.course_id,
        req.class_id,
        &req.course_name,
        req.items,
        &ai.solver_worker.model_id,
    )));
    // 「交付即存活」：先置真再 spawn，避免 worker 瞬时失败留下的状态被这里覆盖
    let snapshot = {
        let mut guard = slot.lock().unwrap();
        guard.running = true;
        guard.snapshot()
    };
    inner.state.put_work_queue(key, slot.clone());

    let tools = crate::paths::tools_root(Platform::Chaoxing, &req.uid)?;
    let dump = crate::paths::platform_work_dir(Platform::Chaoxing, &req.uid, "homework")?;
    tokio::spawn(crate::work_queue::run(
        session,
        ai,
        tools.join("agent"),
        dump,
        slot,
    ));

    crate::diag::log(
        "core",
        &format!(
            "作业队列启动：uid={} 课程={} 作业数={}",
            req.uid,
            req.course_name,
            snapshot.items.len()
        ),
    );
    Ok(Some(CoreSnapshot::Work(snapshot)))
}

fn handle_stop_work(
    inner: &Arc<CoreInner>,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    #[derive(Deserialize)]
    struct StopWork {
        uid: String,
        course_id: i64,
        class_id: i64,
    }
    let req: StopWork = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("stop_work 参数不合法: {e}")))?;
    let key = crate::state::video_scan_key(&req.uid, req.class_id, req.course_id);
    let Some(slot) = inner.state.work_queue_slot(&key) else {
        return Ok(None);
    };
    let mut guard = slot.lock().unwrap();
    guard.stop.store(true, Ordering::Relaxed);
    // 立刻把「停止中」反馈给 UI：worker 要等当前那次模型调用走完才会真正停，
    // 这几十秒里用户得看到按钮已经变状态，否则只会当成「点了没反应」再点一遍
    guard.stopping = true;
    Ok(Some(CoreSnapshot::Work(guard.snapshot())))
}

/// 同一账号同一时间只允许一项 AI 任务在推进
///
/// 各队列的启动命令共用这套互斥：问卷、随堂练习、作业、刷课、章节答题、人才呀作业
/// 任何两项同时产生行为都是最明显的脚本特征。
fn ensure_uid_free(inner: &Arc<CoreInner>, uid: &str) -> Result<()> {
    if let Some(running) = inner.state.running_study_queue_of(uid) {
        return Err(AppError::Api(format!(
            "该账号正在代看「{}」，同一账号同一时间只能跑一项任务",
            running.course_name
        )));
    }
    if let Some(running) = inner.state.running_answer_queue_of(uid) {
        return Err(AppError::Api(format!(
            "该账号正在答题「{}」，同一账号同一时间只能跑一项任务",
            running.course_name
        )));
    }
    if let Some(running) = inner.state.running_homework_queue_of(uid) {
        return Err(AppError::Api(format!(
            "该账号正在做人才呀作业「{}」，同一账号同一时间只能跑一项任务",
            running.homework_name
        )));
    }
    if let Some(running) = inner.state.running_work_queue_of(uid) {
        return Err(AppError::Api(format!(
            "该账号正在做作业「{}」，同一账号同一时间只能跑一项任务",
            running.course_name
        )));
    }
    if let Some(running) = inner.state.running_survey_queue_of(uid) {
        return Err(AppError::Api(format!(
            "该账号正在作答「{}」的问卷，同一账号同一时间只能跑一项任务",
            running.course_name
        )));
    }
    if let Some(running) = inner.state.running_quiz_queue_of(uid) {
        return Err(AppError::Api(format!(
            "该账号正在作答「{}」的随堂练习，同一账号同一时间只能跑一项任务",
            running.course_name
        )));
    }
    // 人才呀刷课队列不在 AppState 里（key 与生命周期都在 CoreInner），单独查
    let rencaiya = {
        let map = inner
            .rencaiya_studies
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.values().find_map(|slot| {
            let guard = lock_slot(slot);
            if guard.running {
                Some(guard.course_name.clone())
            } else {
                None
            }
        })
    };
    if let Some(course_name) = rencaiya {
        return Err(AppError::Api(format!(
            "该账号正在刷人才呀课程「{course_name}」，同一账号同一时间只能跑一项任务"
        )));
    }
    Ok(())
}

fn handle_start_survey(
    inner: &Arc<CoreInner>,
    _id: u64,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    let req: StartSurvey = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("start_survey 参数不合法: {e}")))?;
    let key = crate::state::survey_queue_key(&req.uid, &req.url);

    if let Some(slot) = inner.state.survey_queue_slot(&key) {
        let guard = lock_slot(&slot);
        if guard.running {
            return Ok(Some(CoreSnapshot::Survey(guard.snapshot())));
        }
    }
    ensure_uid_free(inner, &req.uid)?;

    let ai = inner.state.ai_store.load()?;
    let session = load_session(&inner.state, &req.uid)?;
    let slot = Arc::new(Mutex::new(SurveyQueueState::new(
        &req.uid,
        &req.url,
        &req.course_name,
        &ai.solver_worker.model_id,
    )));
    let snapshot = {
        let mut guard = lock_slot(&slot);
        guard.running = true;
        guard.snapshot()
    };
    inner.state.put_survey_queue(key, slot.clone());

    tokio::spawn(crate::survey_queue::run(
        session,
        ai,
        crate::paths::tools_root(Platform::Chaoxing, &req.uid)?.join("survey"),
        slot,
    ));

    crate::diag::log(
        "core",
        &format!("问卷队列启动：uid={} 课程={}", req.uid, req.course_name),
    );
    Ok(Some(CoreSnapshot::Survey(snapshot)))
}

fn handle_stop_survey(
    inner: &Arc<CoreInner>,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    #[derive(Deserialize)]
    struct StopSurvey {
        uid: String,
        url: String,
    }
    let req: StopSurvey = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("stop_survey 参数不合法: {e}")))?;
    let key = crate::state::survey_queue_key(&req.uid, &req.url);
    let Some(slot) = inner.state.survey_queue_slot(&key) else {
        return Ok(None);
    };
    let guard = lock_slot(&slot);
    guard.stop.store(true, Ordering::Relaxed);
    Ok(Some(CoreSnapshot::Survey(guard.snapshot())))
}

fn handle_start_quiz(
    inner: &Arc<CoreInner>,
    _id: u64,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    let req: StartQuiz = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("start_quiz 参数不合法: {e}")))?;
    let key = crate::state::quiz_queue_key(&req.uid, req.course_id, req.class_id, req.active_id);

    if let Some(slot) = inner.state.quiz_queue_slot(&key) {
        let guard = lock_slot(&slot);
        if guard.running {
            return Ok(Some(CoreSnapshot::Quiz(guard.snapshot())));
        }
    }
    ensure_uid_free(inner, &req.uid)?;

    let ai = inner.state.ai_store.load()?;
    let session = load_session(&inner.state, &req.uid)?;
    let slot = Arc::new(Mutex::new(QuizQueueState::new(
        &req.uid,
        &req.url,
        req.course_id,
        req.class_id,
        req.active_id,
        &req.course_name,
        &ai.solver_worker.model_id,
    )));
    let snapshot = {
        let mut guard = lock_slot(&slot);
        guard.running = true;
        guard.snapshot()
    };
    inner.state.put_quiz_queue(key, slot.clone());

    tokio::spawn(crate::quiz_queue::run(
        session,
        ai,
        crate::paths::tools_root(Platform::Chaoxing, &req.uid)?.join("quiz"),
        slot,
    ));

    crate::diag::log(
        "core",
        &format!(
            "随堂练习队列启动：uid={} 课程={} active={}",
            req.uid, req.course_name, req.active_id
        ),
    );
    Ok(Some(CoreSnapshot::Quiz(snapshot)))
}

fn handle_stop_quiz(
    inner: &Arc<CoreInner>,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    #[derive(Deserialize)]
    struct StopQuiz {
        uid: String,
        course_id: i64,
        class_id: i64,
        active_id: i64,
    }
    let req: StopQuiz = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("stop_quiz 参数不合法: {e}")))?;
    let key = crate::state::quiz_queue_key(&req.uid, req.course_id, req.class_id, req.active_id);
    let Some(slot) = inner.state.quiz_queue_slot(&key) else {
        return Ok(None);
    };
    let guard = lock_slot(&slot);
    guard.stop.store(true, Ordering::Relaxed);
    Ok(Some(CoreSnapshot::Quiz(guard.snapshot())))
}

/// 人才呀刷课队列的 key（同一用户、同一门旧版学院课程）
fn rencaiya_study_key(uid: &str, course_id: i64) -> String {
    format!("{uid}:{course_id}")
}

/// 收集全部人才呀刷课队列快照（主进程 UI 与悬浮窗共用）
fn rencaiya_study_snapshots(inner: &CoreInner) -> Vec<RenCaiYaStudyQueueSnapshot> {
    let map = inner
        .rencaiya_studies
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.values()
        .map(|slot| lock_slot(slot).snapshot())
        .collect()
}

/// 启动人才呀刷课队列
///
/// 章节清单由主进程扫描后随命令下发；`:core` 只负责逐节上报，
/// 主进程被划掉后仍会继续，并复用同一个前台服务与系统悬浮窗。
fn handle_start_rencaiya_study(
    inner: &Arc<CoreInner>,
    _id: u64,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    let req: StartRenCaiYaStudy = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("start_rencaiya_study 参数不合法: {e}")))?;
    if req.items.is_empty() {
        return Err(AppError::Api("没有需要刷的视频章节".into()));
    }
    if !matches!(req.speed, 1.0 | 1.5 | 2.0) {
        return Err(AppError::Api(format!(
            "倍速只支持 1.0 / 1.5 / 2.0，收到 {}",
            req.speed
        )));
    }
    let key = rencaiya_study_key(&req.uid, req.course_id);

    // 同一门课已经在跑：直接回快照，重复点击不报错
    {
        let map = inner
            .rencaiya_studies
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(slot) = map.get(&key) {
            let guard = lock_slot(slot);
            if guard.running {
                return Ok(Some(CoreSnapshot::RenCaiYaStudy(guard.snapshot())));
            }
        }
    }

    ensure_uid_free(inner, &req.uid)?;

    let user_id: i64 = req
        .uid
        .parse()
        .map_err(|_| AppError::Api("人才呀用户 ID 不是数字，无法上报进度".into()))?;
    let token = load_rencaiya_token(&inner.state, &req.uid)?;
    let client = crate::api::rencaiya::RenCaiYaClient::new(token)?;

    let slot = Arc::new(Mutex::new(
        crate::rencaiya_study_core::RenCaiYaStudyQueueState::new(
            &req.uid,
            req.course_id,
            &req.course_name,
            req.speed,
            req.items,
        ),
    ));
    // 「交付即存活」：先把 running 置真再 spawn，
    // 否则 worker 启动瞬间失败留下的状态会被这里的置真覆盖
    let snapshot = {
        let mut guard = lock_slot(&slot);
        guard.running = true;
        guard.status = "running".to_string();
        guard.updated_at = crate::store::now_unix();
        guard.snapshot()
    };
    inner
        .rencaiya_studies
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key, slot.clone());

    tokio::spawn(crate::rencaiya_study_core::run(
        client,
        user_id,
        req.course_id,
        req.speed,
        slot,
    ));

    crate::diag::log(
        "core",
        &format!(
            "人才呀刷课队列启动：uid={} 课程={} 章节={}",
            req.uid,
            req.course_name,
            snapshot.total
        ),
    );
    Ok(Some(CoreSnapshot::RenCaiYaStudy(snapshot)))
}

fn handle_stop_rencaiya_study(
    inner: &Arc<CoreInner>,
    payload: serde_json::Value,
) -> Result<Option<CoreSnapshot>> {
    let req: StopRenCaiYaStudy = serde_json::from_value(payload)
        .map_err(|e| AppError::Api(format!("stop_rencaiya_study 参数不合法: {e}")))?;
    let key = rencaiya_study_key(&req.uid, req.course_id);
    let map = inner
        .rencaiya_studies
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(slot) = map.get(&key) else {
        return Ok(None);
    };
    let guard = lock_slot(slot);
    guard.stop.store(true, Ordering::Relaxed);
    Ok(Some(CoreSnapshot::RenCaiYaStudy(guard.snapshot())))
}

/// 人才呀 token：`:core` 没有主进程的内存 token 表，直接读账号库
fn load_rencaiya_token(state: &AppState, uid: &str) -> Result<String> {
    let data = state.store.load()?;
    data.accounts
        .iter()
        .find(|a| a.platform == Platform::RenCaiYa && a.uid == uid)
        .and_then(|a| a.cookies.get("token").cloned())
        .ok_or_else(|| AppError::Session(format!("人才呀账号 {uid} 无 token，请重新登录")))
}

fn stop_all(inner: &Arc<CoreInner>) {
    // 这里跑在发布循环里，取锁一律走 `lock_slot`：某个 worker 在持锁时 panic
    // 不能把「停止」这条路径也一起带死——那正是用户点了停止却毫无反应的原因之一。
    let study = inner.state.study_queues_handle();
    let study_slots: Vec<Arc<Mutex<StudyQueueState>>> =
        lock_slot(&study).values().cloned().collect();
    for slot in study_slots {
        lock_slot(&slot).stop.store(true, Ordering::Relaxed);
    }
    // 悬浮窗「停止」按钮必须同时覆盖两类队列：互斥只保证不会同时推进，
    // 但用户看到的是唯一的窗口，不能出现「停了刷课、答题还在跑」的情况。
    let answer = inner.state.answer_queues_handle();
    let answer_slots: Vec<Arc<Mutex<AnswerQueueState>>> =
        lock_slot(&answer).values().cloned().collect();
    for slot in answer_slots {
        lock_slot(&slot).stop.store(true, Ordering::Relaxed);
    }
    // 作业队列同样归唯一的悬浮窗管：停止按钮必须一次停干净
    let homework = inner.state.homework_queues_handle();
    let homework_slots: Vec<Arc<Mutex<HomeworkQueueState>>> =
        lock_slot(&homework).values().cloned().collect();
    for slot in homework_slots {
        lock_slot(&slot).stop.store(true, Ordering::Relaxed);
    }
    // 学习通作业队列：中途停止只暂存已答的题，不会交半份卷子
    let work = inner.state.work_queues_handle();
    let work_slots: Vec<Arc<Mutex<WorkQueueState>>> = lock_slot(&work).values().cloned().collect();
    for slot in work_slots {
        lock_slot(&slot).stop.store(true, Ordering::Relaxed);
    }
    let survey = inner.state.survey_queues_handle();
    let survey_slots: Vec<Arc<Mutex<SurveyQueueState>>> =
        lock_slot(&survey).values().cloned().collect();
    for slot in survey_slots {
        lock_slot(&slot).stop.store(true, Ordering::Relaxed);
    }
    let quiz = inner.state.quiz_queues_handle();
    let quiz_slots: Vec<Arc<Mutex<QuizQueueState>>> = lock_slot(&quiz).values().cloned().collect();
    for slot in quiz_slots {
        lock_slot(&slot).stop.store(true, Ordering::Relaxed);
    }
    // 人才呀刷课同样归唯一的悬浮窗管
    let rencaiya_slots: Vec<_> = {
        let map = inner
            .rencaiya_studies
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.values().cloned().collect()
    };
    for slot in rencaiya_slots {
        lock_slot(&slot).stop.store(true, Ordering::Relaxed);
    }
}

/// 从账号库取会话，取不到就按 Cookie 现场重建
///
/// core 是独立进程，没有主进程的 `list_accounts` 帮它填会话表。
/// 每次建队列现读一次磁盘：主进程可能刚做过人脸识别/重新登录，Cookie 已经更新。
fn load_session(state: &AppState, uid: &str) -> Result<Arc<AccountSession>> {
    if let Ok(session) = state.session(uid) {
        return Ok(session);
    }
    let data = state.store.load()?;
    let stored = data
        .accounts
        .into_iter()
        .find(|a| a.platform == Platform::Chaoxing && a.uid == uid)
        .ok_or_else(|| AppError::Session(format!("账号 {uid} 不在账号库中，请先刷新账号列表")))?;
    let session = crate::cmd_accounts::build_session(
        crate::cmd_accounts::WEB_SOURCE,
        stored.cookies,
        stored.name.clone(),
        Platform::Chaoxing,
    )?;
    let real_uid = session.info.uid.clone();
    state.upsert_session(session);
    state.session(&real_uid)
}

// ---------------------------------------------------------------------------
// 续跑
// ---------------------------------------------------------------------------

async fn resume_queues(inner: Arc<CoreInner>) {
    let data = match inner.state.queue_store.load() {
        Ok(data) => data,
        Err(e) => {
            crate::diag::log("core", &format!("读取断点缓存失败，放弃续跑: {e}"));
            return;
        }
    };
    for stored in data.queues {
        // 全部任务点都已完成的不再续跑
        if stored
            .items
            .iter()
            .all(|item| item.status == QueueStatus::Done)
        {
            continue;
        }
        let session = match load_session(&inner.state, &stored.uid) {
            Ok(session) => session,
            Err(e) => {
                crate::diag::log(
                    "core",
                    &format!(
                        "续跑跳过 uid={} 课程={}: {e}",
                        stored.uid, stored.course_name
                    ),
                );
                continue;
            }
        };
        let course = Course {
            class_id: stored.class_id,
            course_id: stored.course_id,
            cpi: stored.cpi.unwrap_or(0),
            name: stored.course_name.clone(),
            teacher: String::new(),
            image_url: String::new(),
            ended: false,
        };
        // 上次被打断时停在 Running / Resting 的条目只是临时态，退回 Pending 重新推进
        let mut items = stored.items;
        for item in &mut items {
            if matches!(item.status, QueueStatus::Running | QueueStatus::Resting) {
                item.status = QueueStatus::Pending;
            }
        }
        let key = crate::state::video_scan_key(&stored.uid, stored.class_id, stored.course_id);
        let slot = Arc::new(Mutex::new(StudyQueueState::new(
            &stored.uid,
            &course,
            stored.channel.unwrap_or(ReportChannel::Web),
            stored.speed.unwrap_or(1.0),
            items,
        )));
        // 续跑时主进程已经没了，扫描不可能再继续，闸门直接放开
        let gate = Arc::new(Mutex::new({
            let mut state = VideoScanState::new();
            state.running = false;
            state.finished = true;
            state
        }));
        inner.state.put_video_scan(key.clone(), gate.clone());
        inner.state.put_study_queue(key, slot.clone());
        crate::diag::log(
            "core",
            &format!("续跑队列 uid={} 课程={}", stored.uid, stored.course_name),
        );
        tokio::spawn(queue::run(
            session,
            course,
            stored.uid,
            inner.state.queue_store.clone(),
            slot,
            Some(gate),
        ));
    }
}

// ---------------------------------------------------------------------------
// 状态发布
// ---------------------------------------------------------------------------

/// 上报停滞超时的自愈
///
/// 分两拍，不能一步完成：
/// 1. **先请老 worker 退出**：只把 `stop` 置真，不碰 `running`。
///    worker 会在下一个 1 秒切片里看到停止位并正常收尾，收尾时自己把 `running` 置 false；
///    万一是 panic，`queue::ActiveGuard` 的 Drop 也会纠正。
/// 2. **确认它真的退出后再拉起**：看到 `running == false && healing == true`，
///    才重建一个干净的停止位、把 Running 条目退回 Pending（进度保留），
///    然后用落盘进度重新 spawn。
///
/// 如果一步到位（先置 running=false 再立刻 spawn），老 worker 收尾时那句
/// `running = false` 会把新 worker 的存活声明一起抹掉，界面会莫名变成「已停止」。
#[cfg(target_os = "android")]
fn heal_stalled_queues(inner: &Arc<CoreInner>, now: i64) {
    let slots: Vec<(String, Arc<Mutex<StudyQueueState>>)> = {
        let handle = inner.state.study_queues_handle();
        let guard = lock_slot(&handle);
        guard.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    for (key, slot) in slots {
        // 任何会阻塞的活（读账号库、spawn）都放到锁外，先只算「该不该动手」
        let respawn = {
            let mut state = lock_slot(&slot);
            let uid = state.uid.clone();
            let course = Course {
                class_id: state.class_id,
                course_id: state.course_id,
                cpi: state.cpi,
                name: state.course_name.clone(),
                teacher: String::new(),
                image_url: String::new(),
                ended: false,
            };
            if !state.running {
                // 没有在等重启，就是正常收工（或用户停止），不该插手
                if !state.healing {
                    continue;
                }
                state.healing = false;
                state.heal_rounds += 1;
                state.stop = Arc::new(AtomicBool::new(false));
                state.error = None;
                for item in &mut state.items {
                    if item.status == QueueStatus::Running {
                        item.status = QueueStatus::Pending;
                    }
                }
                crate::diag::log("heal", &format!("{key} 已重启第 {} 轮", state.heal_rounds));
                // 通道与倍速由 worker 从 state 里读，不在这里重复传
                Some((uid, course))
            } else {
                // 队列在「等扫描补任务点」时 current_index 为空，这不是停滞，跳过
                let Some(index) = state.current_index else {
                    continue;
                };
                let (interval, age) = {
                    let Some(item) = state.items.get(index) else {
                        continue;
                    };
                    if item.status != QueueStatus::Running
                        || crate::study_overlay::beat_fresh(item, now)
                    {
                        continue;
                    }
                    let interval = if item.report_interval > 0 {
                        item.report_interval
                    } else {
                        60
                    };
                    (interval, (now - item.last_beat_at).max(0))
                };
                // 信任窗口是 2×间隔+10；这里再多给一个间隔，
                // 避免刚好卡在窗口边缘抖动时白白重启一次
                if age <= 3 * interval + 10 || state.healing || state.heal_rounds >= MAX_HEAL_ROUNDS
                {
                    continue;
                }
                state.healing = true;
                state.stop.store(true, Ordering::Relaxed);
                state.error = Some(format!("上报已停 {age}s，正在自动续跑"));
                crate::diag::log(
                    "heal",
                    &format!(
                        "{key} 上报已停 {age}s（心跳间隔 {interval}s），等老 worker 退出后重启"
                    ),
                );
                None
            }
        };

        let Some((uid, course)) = respawn else {
            continue;
        };
        let session = match load_session(&inner.state, &uid) {
            Ok(session) => session,
            Err(e) => {
                let mut state = lock_slot(&slot);
                state.healing = false;
                state.error = Some(format!("自动续跑失败: {e}"));
                crate::diag::log("heal", &format!("{key} 自动续跑失败: {e}"));
                continue;
            }
        };
        // 续跑时主进程可能早就不在了，扫描闸门按「已结束」处理
        let gate = inner.state.video_scan_slot(&key).unwrap_or_else(|| {
            Arc::new(Mutex::new({
                let mut state = VideoScanState::new();
                state.running = false;
                state.finished = true;
                state
            }))
        });
        tokio::spawn(queue::run(
            session,
            course,
            uid,
            inner.state.queue_store.clone(),
            slot,
            Some(gate),
        ));
    }
}

async fn publish_loop(inner: Arc<CoreInner>) {
    let mut seq: u64 = 0;
    let mut last_running = Instant::now();
    let mut finished_written = false;
    // 用于只在「上报活着 ↔ 停了」切换时记一次日志，避免每秒刷屏
    #[cfg(target_os = "android")]
    let mut last_fresh = true;
    loop {
        tokio::time::sleep(PUBLISH_INTERVAL).await;

        // 1. 悬浮窗上的「停止」按钮
        #[cfg(target_os = "android")]
        if crate::study_overlay::take_stop_request() {
            crate::diag::log("core", "收到悬浮窗停止请求");
            stop_all(&inner);
        }

        // 2. 主进程消失后，扫描闸门必须有超时兜底
        expire_scan_gates(&inner);

        // 2.5 上报停滞超过信任窗口的自愈：先请老 worker 退出，确认退出后再拉起
        #[cfg(target_os = "android")]
        heal_stalled_queues(&inner, crate::store::now_unix());

        // 3. 队列快照：主进程 UI 与悬浮窗都读它
        let snapshots = inner.state.study_queue_snapshots();
        let answers = inner.state.answer_queue_snapshots();
        let homeworks = inner.state.homework_queue_snapshots();
        let works = inner.state.work_queue_snapshots();
        let surveys = inner.state.survey_queue_snapshots();
        let quizzes = inner.state.quiz_queue_snapshots();
        let rencaiya_studies = rencaiya_study_snapshots(&inner);
        seq += 1;
        write_json_atomic(
            &inner.files.join(CORE_STATE_FILE),
            &CoreStateFile {
                seq,
                queues: snapshots.clone(),
                answers: answers.clone(),
                homeworks: homeworks.clone(),
                works: works.clone(),
                surveys: surveys.clone(),
                quizzes: quizzes.clone(),
                rencaiya_studies: rencaiya_studies.clone(),
            },
        );

        // 进程活着 ≠ 业务活着：`running` 只说明 worker 还没返回，
        // 真活性证据是「最近一次心跳还落在信任窗口内」。
        // 两种状态都要写帧（保持 seq 增长，窗口不会被进程看门狗误判成已死），
        // 但帧里的 `state` 会区分 running / stalled，让窗口说实话。
        #[cfg(target_os = "android")]
        let now = crate::store::now_unix();
        let any_study = snapshots.iter().any(|s| s.running);
        let any_answer = answers.iter().any(|a| a.running);
        let any_homework = homeworks.iter().any(|h| h.running);
        let any_work = works.iter().any(|w| w.running);
        let any_survey = surveys.iter().any(|s| s.running);
        let any_quiz = quizzes.iter().any(|q| q.running);
        let any_rencaiya = rencaiya_studies.iter().any(|r| r.running);
        if any_study {
            last_running = Instant::now();
            finished_written = false;
            #[cfg(target_os = "android")]
            if let Some(snapshot) = snapshots.iter().find(|s| s.running) {
                let fresh = snapshot.items.iter().any(|i| {
                    i.status == QueueStatus::Running && crate::study_overlay::beat_fresh(i, now)
                });
                if fresh != last_fresh {
                    last_fresh = fresh;
                    if fresh {
                        crate::diag::log("publish", "心跳恢复，悬浮窗回到推进状态");
                    } else {
                        let age = snapshot
                            .items
                            .iter()
                            .filter(|i| i.status == QueueStatus::Running)
                            .map(|i| (now - i.last_beat_at).max(0))
                            .max()
                            .unwrap_or(0);
                        crate::diag::log(
                            "publish",
                            &format!("队列仍在跑，但上报已停 {age}s，悬浮窗标记为 stalled"),
                        );
                    }
                }
                if let Err(e) = crate::study_overlay::write_state(
                    crate::study_overlay::overlay_payload(snapshot, seq),
                ) {
                    crate::diag::log("core", &format!("写悬浮窗状态失败: {e}"));
                }
            }
        } else if any_answer {
            // 互斥保证答题与刷课不会同时推进，这里用 else-if 只是让窗口渲染有明确优先级
            last_running = Instant::now();
            finished_written = false;
            #[cfg(target_os = "android")]
            {
                last_fresh = true;
                if let Some(snapshot) = answers.iter().find(|a| a.running) {
                    if let Err(e) = crate::study_overlay::write_state(
                        crate::study_overlay::answer_payload(snapshot, seq),
                    ) {
                        crate::diag::log("core", &format!("写答题悬浮窗状态失败: {e}"));
                    }
                }
            }
        } else if any_homework {
            last_running = Instant::now();
            finished_written = false;
            #[cfg(target_os = "android")]
            {
                last_fresh = true;
                if let Some(snapshot) = homeworks.iter().find(|h| h.running) {
                    if let Err(e) = crate::study_overlay::write_state(
                        crate::study_overlay::homework_payload(snapshot, seq),
                    ) {
                        crate::diag::log("core", &format!("写作业悬浮窗状态失败: {e}"));
                    }
                }
            }
        } else if any_work {
            last_running = Instant::now();
            finished_written = false;
            #[cfg(target_os = "android")]
            {
                last_fresh = true;
                if let Some(snapshot) = works.iter().find(|w| w.running) {
                    if let Err(e) = crate::study_overlay::write_state(
                        crate::study_overlay::work_payload(snapshot, seq),
                    ) {
                        crate::diag::log("core", &format!("写作业悬浮窗状态失败: {e}"));
                    }
                }
            }
        } else if any_survey {
            last_running = Instant::now();
            finished_written = false;
            #[cfg(target_os = "android")]
            {
                last_fresh = true;
                if let Some(snapshot) = surveys.iter().find(|s| s.running) {
                    if let Err(e) = crate::study_overlay::write_state(
                        crate::study_overlay::survey_payload(snapshot, seq),
                    ) {
                        crate::diag::log("core", &format!("写问卷悬浮窗状态失败: {e}"));
                    }
                }
            }
        } else if any_quiz {
            last_running = Instant::now();
            finished_written = false;
            #[cfg(target_os = "android")]
            {
                last_fresh = true;
                if let Some(snapshot) = quizzes.iter().find(|q| q.running) {
                    if let Err(e) = crate::study_overlay::write_state(
                        crate::study_overlay::quiz_payload(snapshot, seq),
                    ) {
                        crate::diag::log("core", &format!("写随堂练习悬浮窗状态失败: {e}"));
                    }
                }
            }
        } else if any_rencaiya {
            last_running = Instant::now();
            finished_written = false;
            #[cfg(target_os = "android")]
            {
                last_fresh = true;
                if let Some(snapshot) = rencaiya_studies.iter().find(|r| r.running) {
                    if let Err(e) = crate::study_overlay::write_state(
                        crate::study_overlay::rencaiya_study_payload(snapshot, seq),
                    ) {
                        crate::diag::log("core", &format!("写人才呀刷课悬浮窗状态失败: {e}"));
                    }
                }
            }
        } else if !finished_written && last_running.elapsed() >= IDLE_GRACE {
            // 队列全部收工：写 finished，Service 读到后撤窗并 stopSelf
            #[cfg(target_os = "android")]
            {
                last_fresh = true;
            }
            #[cfg(target_os = "android")]
            if let Err(e) = crate::study_overlay::write_state(
                serde_json::json!({ "seq": 0, "state": "finished" }),
            ) {
                crate::diag::log("core", &format!("写悬浮窗结束状态失败: {e}"));
            }
            finished_written = true;
        }
    }
}

fn expire_scan_gates(inner: &CoreInner) {
    let now = Instant::now();
    let expired: Vec<String> = {
        let seen = inner.scan_seen.lock().unwrap();
        seen.iter()
            .filter(|(_, at)| now.duration_since(**at) > SCAN_GATE_TIMEOUT)
            .map(|(key, _)| key.clone())
            .collect()
    };
    for key in expired {
        if let Some(gate) = inner.state.video_scan_slot(&key) {
            let mut guard = lock_slot(&gate);
            guard.running = false;
            guard.finished = true;
        }
        inner.scan_seen.lock().unwrap().remove(&key);
        crate::diag::log("core", &format!("扫描心跳超时，放开队列闸门：{key}"));
    }
}

/// 清掉上一个 core 进程遗留的命令（含没写完的 `.tmp`）
///
/// 启动时调用：邮箱是跨进程、跨重启持久化的，不清就会把「上一世」点击的
/// 启动/停止动作当成新命令执行一遍。
fn prune_stale_commands(inbox: &Path) {
    let Ok(entries) = std::fs::read_dir(inbox) else {
        return;
    };
    let now = SystemTime::now();
    let mut dropped = 0usize;
    for entry in entries.flatten() {
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(_) => continue,
        };
        let age = meta
            .modified()
            .ok()
            .and_then(|at| now.duration_since(at).ok())
            .unwrap_or_default();
        if age <= STALE_COMMAND_AGE {
            continue;
        }
        if std::fs::remove_file(entry.path()).is_ok() {
            dropped += 1;
        }
    }
    if dropped > 0 {
        crate::diag::log("core", &format!("清掉上一进程遗留的 {dropped} 条命令"));
    }
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) {
    let tmp = path.with_extension("json.tmp");
    let Ok(text) = serde_json::to_string(value) else {
        return;
    };
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

// ---------------------------------------------------------------------------
// JNI 入口（Android only）
// ---------------------------------------------------------------------------

/// `CoreBridge.nativeStartCore(filesDir, dataDir, cacheDir, logDir, dekBase64): Boolean`
///
/// 由 `:core` 进程的 `StudyOverlayService` 调用。返回 true 表示 core 已经起来了；
/// 返回 false 时 Kotlin 侧不会把 `RuntimeState.ready` 置真，闹钟复活链会继续尝试。
///
/// 注意这里只做「启动」，不阻塞：真正的执行在 runtime 的 worker 线程里，
/// JNI 立即返回，Service 的 `onCreate` 不会被拖住（超过 5 秒不 `startForeground`
/// 会直接触发 ANR）。
#[cfg(target_os = "android")]
// edition 2024 起 `no_mangle` 属于 unsafe attribute：符号名会影响链接期行为，
// 编译器要求显式承认这一点
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_qingqian_app_CoreBridge_nativeStartCore(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    files_dir: jni::objects::JString,
    data_dir: jni::objects::JString,
    cache_dir: jni::objects::JString,
    log_dir: jni::objects::JString,
    dek: jni::objects::JString,
) -> jni::sys::jboolean {
    let files = read_java_string(&mut env, &files_dir);
    let data = read_java_string(&mut env, &data_dir);
    let cache = read_java_string(&mut env, &cache_dir);
    let log = read_java_string(&mut env, &log_dir);
    let dek = read_java_string(&mut env, &dek);
    let (Some(files), Some(data), Some(cache), Some(log), Some(dek)) =
        (files, data, cache, log, dek)
    else {
        crate::diag::log("core", "JNI 入参为空，拒绝启动");
        return jni::sys::JNI_FALSE;
    };
    // 这里在 Java 线程上，必须趁现在把 JVM 与 AgentLauncher 类固定下来，
    // 之后工具调用是从 tokio 的原生线程发起的，那里 FindClass 不可用
    if let Ok(vm) = env.get_java_vm() {
        let _ = JAVA_VM.set(vm);
    }
    match env.find_class("com/qingqian/app/AgentLauncher") {
        Ok(class) => match env.new_global_ref(class) {
            Ok(global) => {
                let _ = LAUNCHER_CLASS.set(global);
            }
            Err(e) => crate::diag::log("core", &format!("缓存 AgentLauncher 失败: {e}")),
        },
        Err(e) => crate::diag::log("core", &format!("找不到 AgentLauncher: {e}")),
    }
    match env.find_class("com/qingqian/app/StopController") {
        Ok(class) => match env.new_global_ref(class) {
            Ok(global) => {
                let _ = STOP_CONTROLLER_CLASS.set(global);
            }
            Err(e) => crate::diag::log("core", &format!("缓存 StopController 失败: {e}")),
        },
        Err(e) => crate::diag::log("core", &format!("找不到 StopController: {e}")),
    }

    match start(
        Path::new(&files),
        Path::new(&data),
        Path::new(&cache),
        Path::new(&log),
        Some(&dek),
    ) {
        Ok(()) => jni::sys::JNI_TRUE,
        Err(e) => {
            crate::diag::log("core", &format!("core 启动失败: {e}"));
            jni::sys::JNI_FALSE
        }
    }
}

#[cfg(target_os = "android")]
fn read_java_string(env: &mut jni::JNIEnv, value: &jni::objects::JString) -> Option<String> {
    env.get_string(value).ok().map(Into::into)
}

/// 拉起一次 `:agent` 工具进程（跑完一个工具它会自己 `stopSelf`）
///
/// 走 `AgentLauncher.launch` 而不是自己拼 Intent：`:core` 里没有 Context，
/// 只有 Kotlin 侧握着 applicationContext。
#[cfg(target_os = "android")]
pub fn launch_tool_process(request_path: &str) -> Result<()> {
    let vm = JAVA_VM
        .get()
        .ok_or_else(|| AppError::Store("JVM 未就绪，无法启动工具进程".into()))?;
    let class_ref = LAUNCHER_CLASS
        .get()
        .ok_or_else(|| AppError::Store("找不到 AgentLauncher，无法启动工具进程".into()))?;
    let mut env = vm
        .attach_current_thread()
        .map_err(|e| AppError::Store(format!("attach 线程到 JVM 失败: {e}")))?;
    let arg = env
        .new_string(request_path)
        .map_err(|e| AppError::Store(format!("构造 JNI 参数失败: {e}")))?;
    // 类引用是启动时缓存的全局引用，这里只借用，不接管所有权
    let class = unsafe { jni::objects::JClass::from_raw(class_ref.as_obj().as_raw()) };
    let value = env
        .call_static_method(
            class,
            "launch",
            "(Ljava/lang/String;)Z",
            &[jni::objects::JValue::Object(&arg)],
        )
        .map_err(|e| AppError::Store(format!("调用 AgentLauncher.launch 失败: {e}")))?;
    if value.z().unwrap_or(false) {
        Ok(())
    } else {
        Err(AppError::Store(
            "工具进程启动被系统拒绝，请允许应用后台运行".into(),
        ))
    }
}

/// 停掉 `:agent` 工具进程。
///
/// 只用在工具调用超时的兜底路径：安卓工具进程卡死时 `halt`，
/// 但如果连看门狗都没起来（JNI 卡在初始化），这里至少让服务停下来，
/// 下一次调用重新冷启动，不至于把后续所有工具调用一起拖死。
#[cfg(target_os = "android")]
pub fn stop_tool_process() -> Result<()> {
    let vm = JAVA_VM
        .get()
        .ok_or_else(|| AppError::Store("JVM 未就绪，无法停止工具进程".into()))?;
    let class_ref = LAUNCHER_CLASS
        .get()
        .ok_or_else(|| AppError::Store("找不到 AgentLauncher，无法停止工具进程".into()))?;
    let mut env = vm
        .attach_current_thread()
        .map_err(|e| AppError::Store(format!("attach 线程到 JVM 失败: {e}")))?;
    let class = unsafe { jni::objects::JClass::from_raw(class_ref.as_obj().as_raw()) };
    let value = env
        .call_static_method(class, "stop", "()Z", &[])
        .map_err(|e| AppError::Store(format!("调用 AgentLauncher.stop 失败: {e}")))?;
    if value.z().unwrap_or(false) {
        Ok(())
    } else {
        Err(AppError::Store("停止工具进程失败".into()))
    }
}

/// 彻底结束后台（等价系统「强行停止」）
///
/// 由 Kotlin 的 `StopController` 完成：取消精确闹钟、解绑 `:py`、写结束帧、
/// 结束当前 `:core` 进程。桌面端与主进程同进程、没有独立后台要收，
/// 这里什么都不做——停队列本身就够了。
#[cfg(target_os = "android")]
pub fn hard_stop_process(reason: &str) {
    let Some(vm) = JAVA_VM.get() else {
        crate::diag::log("core", "JVM 未就绪，无法彻底停止");
        return;
    };
    let Some(class_ref) = STOP_CONTROLLER_CLASS.get() else {
        crate::diag::log("core", "找不到 StopController，无法彻底停止");
        return;
    };
    let attached = vm.attach_current_thread();
    let mut env = match attached {
        Ok(env) => env,
        Err(e) => {
            crate::diag::log("core", &format!("attach 线程到 JVM 失败: {e}"));
            return;
        }
    };
    let arg = match env.new_string(reason) {
        Ok(arg) => arg,
        Err(e) => {
            crate::diag::log("core", &format!("构造 JNI 参数失败: {e}"));
            return;
        }
    };
    let class = unsafe { jni::objects::JClass::from_raw(class_ref.as_obj().as_raw()) };
    if let Err(e) = env.call_static_method(
        class,
        "hardStop",
        "(Ljava/lang/String;)V",
        &[jni::objects::JValue::Object(&arg)],
    ) {
        crate::diag::log("core", &format!("调用 StopController.hardStop 失败: {e}"));
    }
}

#[cfg(not(target_os = "android"))]
pub fn hard_stop_process(_reason: &str) {}

/// 停止类命令执行完之后，统一彻底结束后台
///
/// 回执必须先写出去（UI 靠它更新状态），所以这里延迟一小段时间再杀进程；
/// 用户要的是「真的停」，等待窗口只够写文件，不会因为 worker 没退出而延长。
fn schedule_hard_stop(reason: &str) {
    let reason = reason.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(600)).await;
        crate::diag::log("core", &format!("统一停止：{reason}"));
        hard_stop_process(&reason);
    });
}
