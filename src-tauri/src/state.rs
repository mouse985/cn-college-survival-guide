use crate::ai_store::AiStore;
use crate::api::client::ChaoxingClient;
use crate::error::{AppError, Result};
use crate::models::{
    AccountInfo, AccountIssue, AnswerPace, AnswerQueueItem, AnswerQueueSnapshot, Course, FaceLock,
    HomeworkStatus, LocationActivity, Platform, QuizQueueAnswer, QuizQueueSnapshot, RenCaiYaCourse,
    RenCaiYaHomeworkAnswer, RenCaiYaHomeworkQueueSnapshot, ReportChannel, SignNotice,
    StudyQueueItem, StudyQueueSnapshot, SurveyQueueSnapshot, VideoScanSnapshot, VideoTask,
    WorkQueueItem, WorkQueueSnapshot,
};
use crate::queue_store::QueueStore;
use crate::store::AccountStore;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 主动扫描未完成作业的冷却窗口。
///
/// 60 秒是刻意取的：一轮十几门课的串行扫描本身就要十几秒，
/// 冷却期能覆盖「用户手快连点两次」和「刚扫完又立刻重扫」两种最坏情况。
const RENCAIYA_PENDING_COOLDOWN: Duration = Duration::from_secs(60);

/// 学习通签到「全量扫描」的冷却窗口。
///
/// 一次全量扫描要遍历所有未结课课程，连点会成倍放大请求量。
/// 30 秒与单课程扫描缓存的有效期对齐：冷却期内点第二次没有意义。
const SIGN_FULL_SCAN_COOLDOWN: Duration = Duration::from_secs(30);

/// 签到全量扫描的运行状态：是否在跑 + 上一次结束时刻（冷却起点）
struct SignFullScanState {
    running: bool,
    last_finished: Option<Instant>,
}

/// 取队列槽位的锁；被 worker panic 污染过的锁也必须能拿到
///
/// 队列快照由 `:core` 每秒发布一次，读取方是发布循环本身。worker 在持锁期间 panic
/// 会把 mutex 标记为 poisoned，若这里直接 `unwrap()`，panic 会顺着锁传染给发布循环——
/// 一旦发布循环死掉，所有队列的进度（不只是出问题的那一条）都会停在最后一帧。
/// 状态是「读到最后已知值」就够，毒化标记在这里没有意义。
pub(crate) fn lock_slot<T>(slot: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 单个账号的运行时会话：凭证客户端 + 课程缓存
pub struct AccountSession {
    pub info: AccountInfo,
    pub client: ChaoxingClient,
    /// 课程列表缓存（backclazzdata 网页通道有频率敏感，60s 内直接用缓存）
    courses_cache: Mutex<Option<(Instant, Vec<Course>)>>,
}

impl AccountSession {
    pub fn new(info: AccountInfo, client: ChaoxingClient) -> Self {
        Self {
            info,
            client,
            courses_cache: Mutex::new(None),
        }
    }

    /// 取缓存中的课程（未过期才返回）
    pub fn cached_courses(&self) -> Option<Vec<Course>> {
        let guard = self.courses_cache.lock().unwrap();
        let (at, courses) = guard.as_ref()?;
        if at.elapsed() < Duration::from_secs(60) {
            Some(courses.clone())
        } else {
            None
        }
    }

    pub fn store_courses(&self, courses: Vec<Course>) {
        *self.courses_cache.lock().unwrap() = Some((Instant::now(), courses));
    }
}

/// 后台视频任务点扫描的共享状态
///
/// 扫描任务持有这个 Arc，前端只读快照；因此用户切走页面扫描不会中断，
/// 回来后接着轮询同一份状态即可看到增量结果。
pub struct VideoScanState {
    pub running: bool,
    pub finished: bool,
    pub current: usize,
    pub total: usize,
    pub items: Vec<VideoTask>,
    pub captcha_url: Option<String>,
    pub face_locked: Vec<FaceLock>,
    pub error: Option<String>,
    /// 取消位：用户点「重新扫描」时先把上一轮的扫描停掉。
    ///
    /// 没有它的话，重复点重扫会同时留下多个 worker，同一个账号的请求量成倍放大——
    /// 这比单次扫描本身更容易触发验证码。
    pub cancel: Arc<AtomicBool>,
}

impl VideoScanState {
    pub fn new() -> Self {
        Self {
            running: true,
            finished: false,
            current: 0,
            total: 0,
            items: Vec::new(),
            captcha_url: None,
            face_locked: Vec::new(),
            error: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 请求取消本轮扫描（幂等）
    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> VideoScanSnapshot {
        VideoScanSnapshot {
            running: self.running,
            finished: self.finished,
            current: self.current,
            total: self.total,
            items: self.items.clone(),
            captcha_url: self.captcha_url.clone(),
            face_locked: self.face_locked.clone(),
            error: self.error.clone(),
        }
    }
}

/// 后台代看队列的共享状态
///
/// worker 持有这个 Arc，前端只读快照；关掉页面不影响队列推进，
/// 关掉软件则由 `queue_store` 落盘的 `progress` 续跑。
pub struct StudyQueueState {
    pub running: bool,
    pub finished: bool,
    pub uid: String,
    pub course_id: i64,
    pub class_id: i64,
    pub course_name: String,
    /// 课程 `cpi`（学习通的课程标识），断点缓存续跑时要用它重建 Course
    pub cpi: i64,
    /// 本条队列的上报通道，启动时定死，运行中切换必须重新建队列
    pub channel: ReportChannel,
    /// 本条队列的播放倍速（1.0 / 1.5 / 2.0），启动时定死，运行中不可改
    pub speed: f64,
    pub items: Vec<StudyQueueItem>,
    pub current_index: Option<usize>,
    pub captcha_url: Option<String>,
    /// 强制休息截止时间（unix 秒）
    pub rest_until: Option<i64>,
    /// 队列级阻塞原因（今日达上限等）
    pub blocked_reason: Option<String>,
    pub error: Option<String>,
    /// 用户点了停止：worker 在每个心跳之间检查，命中即收尾
    pub stop: Arc<AtomicBool>,
    /// 已自动续跑次数（每条队列最多 2 次，防止无限重启）
    ///
    /// 只有安卓的 `:core` 会做停滞自愈（桌面端没有第二个进程，也没有悬浮窗窗口），
    /// 所以桌面编译时这两个字段是「写了不读」，用 allow 标注而不是删掉。
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub heal_rounds: u32,
    /// 已发出「停下来」的信号、正在等老 worker 退出，随后重新拉起
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub healing: bool,
}

impl StudyQueueState {
    pub fn new(
        uid: &str,
        course: &Course,
        channel: ReportChannel,
        speed: f64,
        items: Vec<StudyQueueItem>,
    ) -> Self {
        Self {
            // 构造时队列还没开始跑：`running` 是「worker 正在推进」的活体声明，
            // 只能由 worker 自己置真。把它写死成 true 等于给出生的条目发一张
            // 永远不会失效的存活证明——worker panic 后没人改回来，界面与悬浮窗
            // 就会一直以为还在刷课。
            running: false,
            finished: false,
            uid: uid.to_string(),
            course_id: course.course_id,
            class_id: course.class_id,
            course_name: course.name.clone(),
            cpi: course.cpi,
            channel,
            speed,
            items,
            current_index: None,
            captcha_url: None,
            rest_until: None,
            blocked_reason: None,
            error: None,
            stop: Arc::new(AtomicBool::new(false)),
            heal_rounds: 0,
            healing: false,
        }
    }

    pub fn snapshot(&self) -> StudyQueueSnapshot {
        StudyQueueSnapshot {
            uid: self.uid.clone(),
            course_id: self.course_id,
            class_id: self.class_id,
            course_name: self.course_name.clone(),
            channel: self.channel,
            speed: self.speed,
            running: self.running,
            finished: self.finished,
            items: self.items.clone(),
            current_index: self.current_index,
            captcha_url: self.captcha_url.clone(),
            rest_until: self.rest_until,
            blocked_reason: self.blocked_reason.clone(),
            error: self.error.clone(),
        }
    }

    pub fn should_stop(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// 后台答题队列的共享状态
///
/// 与代看队列同构：worker 持有 Arc，前端轮询快照；停止位由用户/悬浮窗/互斥逻辑写入。
/// 答题是「一次性」任务（每个作业交一次卷），所以没有断点续跑，
/// 关掉软件后重新扫描即可，避免把「答了一半」的卷子当成未完成反复提交。
pub struct AnswerQueueState {
    pub running: bool,
    pub finished: bool,
    pub uid: String,
    pub course_id: i64,
    pub class_id: i64,
    pub course_name: String,
    /// 本次队列的答题节奏（快速 / 拟人）
    pub pace: AnswerPace,
    pub ai_model: String,
    pub items: Vec<AnswerQueueItem>,
    pub current_index: Option<usize>,
    pub captcha_url: Option<String>,
    pub error: Option<String>,
    /// 本次跳过的题数（手机端能力不足）：大于 0 时不自动交卷
    pub skipped: usize,
    /// 用户点了停止 / 互斥逻辑要求让路：worker 在题目之间检查
    pub stop: Arc<AtomicBool>,
}

impl AnswerQueueState {
    pub fn new(
        uid: &str,
        course: &Course,
        pace: AnswerPace,
        ai_model: &str,
        items: Vec<AnswerQueueItem>,
    ) -> Self {
        Self {
            // 同代看队列：存活声明只能由 worker 自己置真
            running: false,
            finished: false,
            uid: uid.to_string(),
            course_id: course.course_id,
            class_id: course.class_id,
            course_name: course.name.clone(),
            pace,
            ai_model: ai_model.to_string(),
            items,
            current_index: None,
            captcha_url: None,
            error: None,
            skipped: 0,
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn snapshot(&self) -> AnswerQueueSnapshot {
        AnswerQueueSnapshot {
            uid: self.uid.clone(),
            course_id: self.course_id,
            class_id: self.class_id,
            course_name: self.course_name.clone(),
            running: self.running,
            finished: self.finished,
            items: self.items.clone(),
            current_index: self.current_index,
            pace: self.pace,
            ai_model: self.ai_model.clone(),
            captcha_url: self.captcha_url.clone(),
            error: self.error.clone(),
            skipped: self.skipped,
        }
    }

    pub fn should_stop(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// 人才呀作业 AI 答题队列的共享状态
///
/// 一次只推进一份作业：取卷、逐题问模型、最后一次提交。
/// 停止位在题目之间检查；用户中途停止不会提交半份卷子。
pub struct HomeworkQueueState {
    pub uid: String,
    pub course_id: String,
    pub course_name: String,
    pub activity_id: i64,
    pub homework_name: String,
    pub running: bool,
    pub finished: bool,
    pub status: HomeworkStatus,
    pub total: usize,
    pub answered: usize,
    pub submitted: bool,
    pub ai_model: String,
    pub answers: Vec<RenCaiYaHomeworkAnswer>,
    /// 主观作业（交文件）的当前阶段，客观作业为空
    pub stage: String,
    /// 已经上传成功的附件文件名
    pub files: Vec<String>,
    pub error: Option<String>,
    pub updated_at: i64,
    /// 用户点了停止：worker 在题目之间检查
    pub stop: Arc<AtomicBool>,
}

impl HomeworkQueueState {
    pub fn new(
        uid: &str,
        course_id: &str,
        course_name: &str,
        activity_id: i64,
        ai_model: &str,
    ) -> Self {
        Self {
            uid: uid.to_string(),
            course_id: course_id.to_string(),
            course_name: course_name.to_string(),
            activity_id,
            homework_name: String::new(),
            // 同代看/答题队列：存活声明只能由 worker 自己置真
            running: false,
            finished: false,
            status: HomeworkStatus::Pending,
            total: 0,
            answered: 0,
            submitted: false,
            ai_model: ai_model.to_string(),
            answers: Vec::new(),
            stage: String::new(),
            files: Vec::new(),
            error: None,
            updated_at: 0,
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn snapshot(&self) -> RenCaiYaHomeworkQueueSnapshot {
        RenCaiYaHomeworkQueueSnapshot {
            uid: self.uid.clone(),
            course_id: self.course_id.clone(),
            course_name: self.course_name.clone(),
            activity_id: self.activity_id,
            homework_name: self.homework_name.clone(),
            running: self.running,
            finished: self.finished,
            status: self.status,
            total: self.total,
            answered: self.answered,
            submitted: self.submitted,
            ai_model: self.ai_model.clone(),
            answers: self.answers.clone(),
            stage: self.stage.clone(),
            files: self.files.clone(),
            error: self.error.clone(),
            updated_at: self.updated_at,
        }
    }

    pub fn should_stop(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// 学习通「作业/考试」队列的共享状态
///
/// 与人才呀作业队列同构：一次推进一门课的全部作业，
/// 停止位在「题目之间」和「作业之间」都检查——中途停止只暂存已答的题，
/// 绝不把半份卷子正式提交。
pub struct WorkQueueState {
    pub uid: String,
    pub course_id: i64,
    pub class_id: i64,
    pub course_name: String,
    pub running: bool,
    pub finished: bool,
    pub items: Vec<WorkQueueItem>,
    pub current_index: Option<usize>,
    pub ai_model: String,
    pub error: Option<String>,
    /// 本次跳过的题数：大于 0 时不自动交卷
    pub skipped: usize,
    /// 停止已发出、worker 正在当前题收尾：UI 用它把「停」变成「停…」，
    /// 否则模型调用期间（几十秒）用户看不出停止有没有生效，只会反复点
    pub stopping: bool,
    pub stop: Arc<AtomicBool>,
}

impl WorkQueueState {
    pub fn new(
        uid: &str,
        course_id: i64,
        class_id: i64,
        course_name: &str,
        items: Vec<WorkQueueItem>,
        ai_model: &str,
    ) -> Self {
        Self {
            uid: uid.to_string(),
            course_id,
            class_id,
            course_name: course_name.to_string(),
            // 存活声明只能由 worker 自己置真
            running: false,
            finished: false,
            items,
            current_index: None,
            ai_model: ai_model.to_string(),
            error: None,
            skipped: 0,
            stopping: false,
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn snapshot(&self) -> WorkQueueSnapshot {
        WorkQueueSnapshot {
            uid: self.uid.clone(),
            course_id: self.course_id,
            class_id: self.class_id,
            course_name: self.course_name.clone(),
            running: self.running,
            finished: self.finished,
            items: self.items.clone(),
            current_index: self.current_index,
            ai_model: self.ai_model.clone(),
            error: self.error.clone(),
            skipped: self.skipped,
            stopping: self.stopping,
        }
    }

    pub fn should_stop(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// 问卷队列状态：一份问卷一条队列
pub struct SurveyQueueState {
    pub uid: String,
    pub url: String,
    pub course_name: String,
    pub running: bool,
    pub finished: bool,
    pub total: usize,
    pub answered: usize,
    pub submitted: bool,
    pub already: bool,
    pub stopped: bool,
    pub current_index: Option<usize>,
    pub ai_model: String,
    pub error: Option<String>,
    /// 本次跳过的题数：大于 0 时不自动提交
    pub skipped: usize,
    pub stop: Arc<AtomicBool>,
}

impl SurveyQueueState {
    pub fn new(uid: &str, url: &str, course_name: &str, ai_model: &str) -> Self {
        Self {
            uid: uid.to_string(),
            url: url.to_string(),
            course_name: course_name.to_string(),
            running: false,
            finished: false,
            total: 0,
            answered: 0,
            submitted: false,
            already: false,
            stopped: false,
            current_index: None,
            ai_model: ai_model.to_string(),
            error: None,
            skipped: 0,
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn snapshot(&self) -> SurveyQueueSnapshot {
        SurveyQueueSnapshot {
            uid: self.uid.clone(),
            url: self.url.clone(),
            course_name: self.course_name.clone(),
            running: self.running,
            finished: self.finished,
            total: self.total,
            answered: self.answered,
            submitted: self.submitted,
            already: self.already,
            stopped: self.stopped,
            current_index: self.current_index,
            ai_model: self.ai_model.clone(),
            error: self.error.clone(),
            skipped: self.skipped,
        }
    }
}

/// 随堂练习队列状态：一份练习一条队列
pub struct QuizQueueState {
    pub uid: String,
    pub url: String,
    pub course_id: i64,
    pub class_id: i64,
    pub active_id: i64,
    pub course_name: String,
    pub running: bool,
    pub finished: bool,
    pub total: usize,
    pub answered: usize,
    pub submitted: bool,
    pub already: bool,
    pub stage: String,
    pub message: String,
    pub current_index: Option<usize>,
    pub ai_model: String,
    pub answers: Vec<QuizQueueAnswer>,
    pub error: Option<String>,
    /// 本次跳过的题数：大于 0 时不自动提交
    pub skipped: usize,
    pub stop: Arc<AtomicBool>,
}

impl QuizQueueState {
    pub fn new(
        uid: &str,
        url: &str,
        course_id: i64,
        class_id: i64,
        active_id: i64,
        course_name: &str,
        ai_model: &str,
    ) -> Self {
        Self {
            uid: uid.to_string(),
            url: url.to_string(),
            course_id,
            class_id,
            active_id,
            course_name: course_name.to_string(),
            running: false,
            finished: false,
            total: 0,
            answered: 0,
            submitted: false,
            already: false,
            stage: "fetching".to_string(),
            message: "正在读取随堂练习题目…".to_string(),
            current_index: None,
            ai_model: ai_model.to_string(),
            answers: Vec::new(),
            error: None,
            skipped: 0,
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn snapshot(&self) -> QuizQueueSnapshot {
        QuizQueueSnapshot {
            uid: self.uid.clone(),
            course_id: self.course_id,
            class_id: self.class_id,
            active_id: self.active_id,
            course_name: self.course_name.clone(),
            running: self.running,
            finished: self.finished,
            total: self.total,
            answered: self.answered,
            submitted: self.submitted,
            already: self.already,
            stage: self.stage.clone(),
            message: self.message.clone(),
            current_index: self.current_index,
            ai_model: self.ai_model.clone(),
            answers: self.answers.clone(),
            error: self.error.clone(),
            skipped: self.skipped,
        }
    }
}

/// 全局状态：uid → 会话。每个账号独立 Cookie，互不串号
pub struct AppState {
    sessions: Mutex<HashMap<String, Arc<AccountSession>>>,
    /// 博思账号的 token 表（uid → Bearer token），与学习通会话分开存避免 uid 撞号
    rencaiya_tokens: Mutex<HashMap<String, String>>,
    /// 最近一次位置签到扫描结果（active_id → 活动），start_location_sync 取坐标用
    location_scan: Mutex<HashMap<i64, LocationActivity>>,
    /// 本轮扫描到的「进行中签到」通知列表
    notices: Mutex<Vec<SignNotice>>,
    /// 已提醒过的通知 key，避免同一条签到反复打扰
    notified: Mutex<HashSet<String>>,
    /// 监控发现的凭证问题（`platform:uid` → 问题），成功后自动清除
    credential_issues: Mutex<HashMap<String, AccountIssue>>,
    /// 博思课程列表监控缓存（uid → 列表）。
    ///
    /// 课程清单几小时都不会变，而 `getAllCourse` 是每轮签到扫描的前置请求：
    /// 每轮都拉等于在发现签到之前先白等一个 RTT。10 分钟内复用，既缩短一轮耗时，
    /// 也少打一次带 token 的正式接口。
    rencaiya_courses: Mutex<HashMap<String, (Instant, Vec<RenCaiYaCourse>)>>,
    /// 学习通签到全量扫描的运行状态（uid → 状态）
    ///
    /// 全量扫描按课程串行打 `taskactivelist`，按钮连点会把整轮请求翻倍。
    /// 这里同时拦住「运行中的第二轮」和「结束后 30 秒内的重试」。
    sign_full_scans: Mutex<HashMap<String, SignFullScanState>>,
    /// 博思「主动扫描未完成作业」的最近一次开始时间（uid → Instant）
    ///
    /// 逐门课拉作业列表是带 token 的正式接口，短时间内重复扫描很容易触发
    /// 人机验证。这里做 60 秒冷却：前端按钮即便被连点，也不会真的发出第二轮。
    rencaiya_pending_scans: Mutex<HashMap<String, Instant>>,
    /// 后台视频扫描任务（key → 实时状态），key 见 video_scan_key
    video_scans: Mutex<HashMap<String, Arc<Mutex<VideoScanState>>>>,
    /// 正在扫描作业任务点的课程 key
    ///
    /// 答题扫描没有后台 worker，命令本身就是扫描：重复进入页面、连点「重新扫描」
    /// 都会并发发出两份一模一样的请求序列。这里做单飞，同一门课只允许一轮在扫。
    work_scans: Mutex<HashSet<String>>,
    /// 后台代看队列（key 同 video_scan_key）
    ///
    /// 用 Arc 包住：扫描 worker 也要共享这张表，这样「扫描中途才点一键刷课」
    /// 新发现的任务点仍能追加进队列。
    study_queues: Arc<Mutex<HashMap<String, Arc<Mutex<StudyQueueState>>>>>,
    /// 后台答题队列（key 同 video_scan_key）
    ///
    /// 答题与代看必须互斥：同一账号同时刷课和答题，服务端会看到
    /// 同一 userid 在学习页和作业页并发产生行为，是最容易被风控的组合。
    answer_queues: Arc<Mutex<HashMap<String, Arc<Mutex<AnswerQueueState>>>>>,
    /// 人才呀作业答题队列（key = homework_queue_key）
    ///
    /// 与刷课/答题同样按 uid 互斥：同一账号同一时间只允许一项在推进。
    homework_queues: Arc<Mutex<HashMap<String, Arc<Mutex<HomeworkQueueState>>>>>,
    /// 学习通「作业/考试」作答队列（key = video_scan_key）
    ///
    /// 一次推进一门课里挑中的所有作业：遍历题目 → 逐题作答 → 逐题暂存、最后一题正式交卷。
    work_queues: Arc<Mutex<HashMap<String, Arc<Mutex<WorkQueueState>>>>>,
    /// 问卷作答队列（key = survey_queue_key）
    survey_queues: Arc<Mutex<HashMap<String, Arc<Mutex<SurveyQueueState>>>>>,
    /// 随堂练习作答队列（key = quiz_queue_key）
    quiz_queues: Arc<Mutex<HashMap<String, Arc<Mutex<QuizQueueState>>>>>,
    /// 账号库（Cookie 持久化）
    pub store: AccountStore,
    /// 代看断点缓存（study_queue.json）
    pub queue_store: QueueStore,
    /// AI（DeepSeek）配置，`:core` 进程里的答题 worker 也要读
    pub ai_store: AiStore,
}

impl AppState {
    pub fn new(store: AccountStore, queue_store: QueueStore, ai_store: AiStore) -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            rencaiya_tokens: Mutex::new(HashMap::new()),
            location_scan: Mutex::new(HashMap::new()),
            notices: Mutex::new(Vec::new()),
            notified: Mutex::new(HashSet::new()),
            credential_issues: Mutex::new(HashMap::new()),
            rencaiya_courses: Mutex::new(HashMap::new()),
            sign_full_scans: Mutex::new(HashMap::new()),
            rencaiya_pending_scans: Mutex::new(HashMap::new()),
            video_scans: Mutex::new(HashMap::new()),
            work_scans: Mutex::new(HashSet::new()),
            study_queues: Arc::new(Mutex::new(HashMap::new())),
            answer_queues: Arc::new(Mutex::new(HashMap::new())),
            homework_queues: Arc::new(Mutex::new(HashMap::new())),
            work_queues: Arc::new(Mutex::new(HashMap::new())),
            survey_queues: Arc::new(Mutex::new(HashMap::new())),
            quiz_queues: Arc::new(Mutex::new(HashMap::new())),
            store,
            queue_store,
            ai_store,
        }
    }

    /// 通知监控用：取 10 分钟内的博思课程列表缓存
    pub fn cached_rencaiya_courses(&self, uid: &str) -> Option<Vec<RenCaiYaCourse>> {
        let guard = self.rencaiya_courses.lock().unwrap();
        let (at, courses) = guard.get(uid)?;
        (at.elapsed() < Duration::from_secs(10 * 60)).then(|| courses.clone())
    }

    pub fn store_rencaiya_courses(&self, uid: &str, courses: Vec<RenCaiYaCourse>) {
        self.rencaiya_courses
            .lock()
            .unwrap()
            .insert(uid.to_string(), (Instant::now(), courses));
    }

    /// 主动扫描未完成作业的冷却剩余秒数；None = 现在可以开始
    pub fn rencaiya_pending_cooldown(&self, uid: &str) -> Option<u64> {
        let guard = self.rencaiya_pending_scans.lock().unwrap();
        let at = guard.get(uid)?;
        let elapsed = at.elapsed();
        (elapsed < RENCAIYA_PENDING_COOLDOWN)
            .then(|| (RENCAIYA_PENDING_COOLDOWN - elapsed).as_secs() + 1)
    }

    /// 记录一次主动扫描的开始时间（冷却从这一刻算起）
    pub fn mark_rencaiya_pending_scan(&self, uid: &str) {
        self.rencaiya_pending_scans
            .lock()
            .unwrap()
            .insert(uid.to_string(), Instant::now());
    }

    /// 尝试开始一次签到全量扫描
    ///
    /// 返回 Err 表示现在不能扫：已有同一账号的一轮在跑，或距离上一轮结束不足 30 秒。
    pub fn begin_sign_full_scan(&self, uid: &str) -> std::result::Result<(), String> {
        let mut guard = self.sign_full_scans.lock().unwrap();
        let now = Instant::now();
        if let Some(state) = guard.get(uid) {
            if state.running {
                return Err("签到全量扫描正在进行中，请等这一轮结束".to_string());
            }
            if let Some(finished) = state.last_finished {
                let elapsed = now.saturating_duration_since(finished);
                if elapsed < SIGN_FULL_SCAN_COOLDOWN {
                    let left = (SIGN_FULL_SCAN_COOLDOWN - elapsed).as_secs() + 1;
                    return Err(format!("签到全量扫描刚执行过，请 {left} 秒后再试"));
                }
            }
        }
        guard.insert(
            uid.to_string(),
            SignFullScanState {
                running: true,
                last_finished: None,
            },
        );
        Ok(())
    }

    /// 一次签到全量扫描结束（成功或失败都要调用），冷却从这里开始算
    pub fn end_sign_full_scan(&self, uid: &str) {
        if let Some(state) = self.sign_full_scans.lock().unwrap().get_mut(uid) {
            state.running = false;
            state.last_finished = Some(Instant::now());
        }
    }

    /// 记录一次凭证失效（前端显示「请重新登录」）
    pub fn set_credential_issue(&self, platform: Platform, uid: &str, reason: String) {
        self.credential_issues.lock().unwrap().insert(
            issue_key(platform, uid),
            AccountIssue {
                platform,
                uid: uid.to_string(),
                reason,
            },
        );
    }

    /// 本轮扫描成功即清除该账号的凭证告警
    pub fn clear_credential_issue(&self, platform: Platform, uid: &str) {
        self.credential_issues
            .lock()
            .unwrap()
            .remove(&issue_key(platform, uid));
    }

    pub fn credential_issues(&self) -> Vec<AccountIssue> {
        let mut list: Vec<AccountIssue> = self
            .credential_issues
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        list.sort_by(|a, b| (a.platform as u8, &a.uid).cmp(&(b.platform as u8, &b.uid)));
        list
    }

    /// 克隆某个账号会话的 Arc（可安全跨 await 使用）
    pub fn session(&self, uid: &str) -> Result<Arc<AccountSession>> {
        self.sessions
            .lock()
            .unwrap()
            .get(uid)
            .cloned()
            .ok_or_else(|| AppError::Session(format!("账号 {uid} 无会话，请先刷新账号列表")))
    }

    /// 全量替换会话表（以最近一次扫描为准）
    pub fn replace_sessions(&self, sessions: HashMap<String, Arc<AccountSession>>) {
        *self.sessions.lock().unwrap() = sessions;
    }

    /// 新增/覆盖单个会话（网页登录、退出登录后用）
    pub fn upsert_session(&self, session: AccountSession) {
        self.sessions
            .lock()
            .unwrap()
            .insert(session.info.uid.clone(), Arc::new(session));
    }

    pub fn remove_session(&self, uid: &str) {
        self.sessions.lock().unwrap().remove(uid);
    }

    /// 把从服务端补取到的姓名写回账号库
    ///
    /// 只改库里那一份：`AccountSession.info` 是启动时拍的快照，就地改它会让
    /// 两个地方对不上；下次刷新账号列表自然会带上新姓名。
    pub fn remember_account_name(&self, uid: &str, name: &str) {
        let Ok(mut data) = self.store.load() else {
            return;
        };
        let mut hit = false;
        for acc in data.accounts.iter_mut() {
            if acc.uid == uid && acc.name.as_deref() != Some(name) {
                acc.name = Some(name.to_string());
                hit = true;
            }
        }
        if hit {
            if let Err(e) = self.store.save(&data) {
                crate::diag::log("profile", &format!("姓名写回账号库失败: {e}"));
            }
        }
    }

    /// 全量替换博思 token 表（账号列表刷新时以库里数据为准）
    pub fn replace_rencaiya_tokens(&self, tokens: HashMap<String, String>) {
        *self.rencaiya_tokens.lock().unwrap() = tokens;
    }

    pub fn upsert_rencaiya_token(&self, uid: &str, token: String) {
        self.rencaiya_tokens
            .lock()
            .unwrap()
            .insert(uid.to_string(), token);
    }

    pub fn rencaiya_token(&self, uid: &str) -> Result<String> {
        self.rencaiya_tokens
            .lock()
            .unwrap()
            .get(uid)
            .cloned()
            .ok_or_else(|| AppError::Session(format!("博思账号 {uid} 无会话，请先刷新账号列表")))
    }

    pub fn remove_rencaiya_token(&self, uid: &str) {
        self.rencaiya_tokens.lock().unwrap().remove(uid);
    }

    /// 全量替换位置签到扫描结果
    pub fn store_location_scan(&self, list: Vec<LocationActivity>) {
        let mut map: HashMap<i64, LocationActivity> = HashMap::new();
        for item in list {
            map.insert(item.active_id, item);
        }
        *self.location_scan.lock().unwrap() = map;
    }

    /// 全量替换「进行中签到」通知列表
    pub fn replace_notices(&self, mut list: Vec<SignNotice>) {
        list.sort_by(|a, b| b.sort_ms.cmp(&a.sort_ms));
        *self.notices.lock().unwrap() = list;
    }

    pub fn notices(&self) -> Vec<SignNotice> {
        self.notices.lock().unwrap().clone()
    }

    /// 首次出现返回 true：用于「同一条签到只提醒一次」
    pub fn mark_notified(&self, key: &str) -> bool {
        self.notified.lock().unwrap().insert(key.to_string())
    }

    /// 只保留仍在进行中的提醒记录，签到结束后自动释放，避免集合无限增长
    pub fn retain_notified(&self, alive: &HashSet<String>) {
        self.notified.lock().unwrap().retain(|k| alive.contains(k));
    }

    /// 取后台扫描状态槽（没有则返回 None，前端据此决定是否新起扫描）
    pub fn video_scan_slot(&self, key: &str) -> Option<Arc<Mutex<VideoScanState>>> {
        self.video_scans.lock().unwrap().get(key).cloned()
    }

    /// 注册扫描状态槽；force 重启时覆盖旧的，旧任务写入的进度自然被丢弃
    pub fn put_video_scan(&self, key: String, slot: Arc<Mutex<VideoScanState>>) {
        self.video_scans.lock().unwrap().insert(key, slot);
    }

    /// 占用某门课的作业扫描名额；返回 false 表示已有一轮在扫
    pub fn try_begin_work_scan(&self, key: &str) -> bool {
        self.work_scans.lock().unwrap().insert(key.to_string())
    }

    /// 释放作业扫描名额（扫描成功或失败都必须调用）
    pub fn end_work_scan(&self, key: &str) {
        self.work_scans.lock().unwrap().remove(key);
    }

    /// 取代看队列状态槽（key 与视频扫描共用同一套键）
    pub fn study_queue_slot(&self, key: &str) -> Option<Arc<Mutex<StudyQueueState>>> {
        self.study_queues.lock().unwrap().get(key).cloned()
    }

    pub fn put_study_queue(&self, key: String, slot: Arc<Mutex<StudyQueueState>>) {
        self.study_queues.lock().unwrap().insert(key, slot);
    }

    /// 同一账号是否已有正在推进的代看队列
    ///
    /// 判重必须按 uid，不能按课程：同一账号同时跑两门课，服务端看到的是
    /// 同一个 userid 在同一时刻上报两个 objectId，属于典型的并发异常特征。
    pub fn running_study_queue_of(&self, uid: &str) -> Option<StudyQueueSnapshot> {
        let slots: Vec<Arc<Mutex<StudyQueueState>>> = self
            .study_queues
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        slots.into_iter().find_map(|slot| {
            let guard = lock_slot(&slot);
            (guard.uid == uid && guard.running).then(|| guard.snapshot())
        })
    }

    /// 队列表句柄：扫描 worker 拿到它就能在发现新任务点时查/追加队列
    pub fn study_queues_handle(&self) -> Arc<Mutex<HashMap<String, Arc<Mutex<StudyQueueState>>>>> {
        self.study_queues.clone()
    }

    /// 全部代看队列的快照（软件内悬浮窗用：不依赖当前打开的页面）
    pub fn study_queue_snapshots(&self) -> Vec<StudyQueueSnapshot> {
        let slots: Vec<Arc<Mutex<StudyQueueState>>> = self
            .study_queues
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        slots
            .into_iter()
            .map(|slot| lock_slot(&slot).snapshot())
            .collect()
    }

    /// 取答题队列状态槽（key 与视频扫描共用同一套键）
    pub fn answer_queue_slot(&self, key: &str) -> Option<Arc<Mutex<AnswerQueueState>>> {
        self.answer_queues.lock().unwrap().get(key).cloned()
    }

    pub fn put_answer_queue(&self, key: String, slot: Arc<Mutex<AnswerQueueState>>) {
        self.answer_queues.lock().unwrap().insert(key, slot);
    }

    /// 同一账号是否已有正在推进的答题队列
    ///
    /// 互斥必须集中在 `:core` 里判定：前端按钮禁用只能挡住正常用户，
    /// 主进程与 core 进程是两条独立命令通道，只有 core 内的判重才是最终闸门。
    pub fn running_answer_queue_of(&self, uid: &str) -> Option<AnswerQueueSnapshot> {
        let slots: Vec<Arc<Mutex<AnswerQueueState>>> = self
            .answer_queues
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        slots.into_iter().find_map(|slot| {
            let guard = lock_slot(&slot);
            (guard.uid == uid && guard.running).then(|| guard.snapshot())
        })
    }

    /// 全部答题队列的快照（`publish_loop` 与前端悬浮窗用）
    pub fn answer_queue_snapshots(&self) -> Vec<AnswerQueueSnapshot> {
        let slots: Vec<Arc<Mutex<AnswerQueueState>>> = self
            .answer_queues
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        slots
            .into_iter()
            .map(|slot| lock_slot(&slot).snapshot())
            .collect()
    }

    /// 答题队列表句柄（`stop_all` 用）
    pub fn answer_queues_handle(
        &self,
    ) -> Arc<Mutex<HashMap<String, Arc<Mutex<AnswerQueueState>>>>> {
        self.answer_queues.clone()
    }

    /// 取作业队列状态槽（key = homework_queue_key）
    pub fn homework_queue_slot(&self, key: &str) -> Option<Arc<Mutex<HomeworkQueueState>>> {
        self.homework_queues.lock().unwrap().get(key).cloned()
    }

    pub fn put_homework_queue(&self, key: String, slot: Arc<Mutex<HomeworkQueueState>>) {
        self.homework_queues.lock().unwrap().insert(key, slot);
    }

    /// 同一账号是否已有正在推进的作业队列
    pub fn running_homework_queue_of(&self, uid: &str) -> Option<RenCaiYaHomeworkQueueSnapshot> {
        let slots: Vec<Arc<Mutex<HomeworkQueueState>>> = self
            .homework_queues
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        slots.into_iter().find_map(|slot| {
            let guard = lock_slot(&slot);
            (guard.uid == uid && guard.running).then(|| guard.snapshot())
        })
    }

    /// 全部作业队列快照（`publish_loop` 用）
    pub fn homework_queue_snapshots(&self) -> Vec<RenCaiYaHomeworkQueueSnapshot> {
        let slots: Vec<Arc<Mutex<HomeworkQueueState>>> = self
            .homework_queues
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        slots
            .into_iter()
            .map(|slot| lock_slot(&slot).snapshot())
            .collect()
    }

    /// 作业队列表句柄（`stop_all` 用）
    pub fn homework_queues_handle(
        &self,
    ) -> Arc<Mutex<HashMap<String, Arc<Mutex<HomeworkQueueState>>>>> {
        self.homework_queues.clone()
    }

    /// 取作业队列状态槽（key = video_scan_key）
    pub fn work_queue_slot(&self, key: &str) -> Option<Arc<Mutex<WorkQueueState>>> {
        self.work_queues.lock().unwrap().get(key).cloned()
    }

    pub fn put_work_queue(&self, key: String, slot: Arc<Mutex<WorkQueueState>>) {
        self.work_queues.lock().unwrap().insert(key, slot);
    }

    /// 同一账号是否已有正在推进的作业队列
    pub fn running_work_queue_of(&self, uid: &str) -> Option<WorkQueueSnapshot> {
        let slots: Vec<Arc<Mutex<WorkQueueState>>> =
            self.work_queues.lock().unwrap().values().cloned().collect();
        slots.into_iter().find_map(|slot| {
            let guard = lock_slot(&slot);
            (guard.uid == uid && guard.running).then(|| guard.snapshot())
        })
    }

    /// 全部学习通作业队列快照（`publish_loop` 与前端轮询用）
    pub fn work_queue_snapshots(&self) -> Vec<WorkQueueSnapshot> {
        let slots: Vec<Arc<Mutex<WorkQueueState>>> =
            self.work_queues.lock().unwrap().values().cloned().collect();
        slots
            .into_iter()
            .map(|slot| lock_slot(&slot).snapshot())
            .collect()
    }

    /// 作业队列表句柄（`stop_all` 用）
    pub fn work_queues_handle(&self) -> Arc<Mutex<HashMap<String, Arc<Mutex<WorkQueueState>>>>> {
        self.work_queues.clone()
    }

    pub fn survey_queue_slot(&self, key: &str) -> Option<Arc<Mutex<SurveyQueueState>>> {
        self.survey_queues.lock().unwrap().get(key).cloned()
    }

    pub fn put_survey_queue(&self, key: String, slot: Arc<Mutex<SurveyQueueState>>) {
        self.survey_queues.lock().unwrap().insert(key, slot);
    }

    /// 同一账号是否已有正在推进的问卷队列
    pub fn running_survey_queue_of(&self, uid: &str) -> Option<SurveyQueueSnapshot> {
        let slots: Vec<Arc<Mutex<SurveyQueueState>>> = self
            .survey_queues
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        slots.into_iter().find_map(|slot| {
            let guard = lock_slot(&slot);
            (guard.uid == uid && guard.running).then(|| guard.snapshot())
        })
    }

    pub fn survey_queue_snapshots(&self) -> Vec<SurveyQueueSnapshot> {
        let slots: Vec<Arc<Mutex<SurveyQueueState>>> = self
            .survey_queues
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        slots
            .into_iter()
            .map(|slot| lock_slot(&slot).snapshot())
            .collect()
    }

    pub fn survey_queues_handle(
        &self,
    ) -> Arc<Mutex<HashMap<String, Arc<Mutex<SurveyQueueState>>>>> {
        self.survey_queues.clone()
    }

    pub fn quiz_queue_slot(&self, key: &str) -> Option<Arc<Mutex<QuizQueueState>>> {
        self.quiz_queues.lock().unwrap().get(key).cloned()
    }

    pub fn put_quiz_queue(&self, key: String, slot: Arc<Mutex<QuizQueueState>>) {
        self.quiz_queues.lock().unwrap().insert(key, slot);
    }

    /// 同一账号是否已有正在推进的随堂练习队列
    pub fn running_quiz_queue_of(&self, uid: &str) -> Option<QuizQueueSnapshot> {
        let slots: Vec<Arc<Mutex<QuizQueueState>>> =
            self.quiz_queues.lock().unwrap().values().cloned().collect();
        slots.into_iter().find_map(|slot| {
            let guard = lock_slot(&slot);
            (guard.uid == uid && guard.running).then(|| guard.snapshot())
        })
    }

    pub fn quiz_queue_snapshots(&self) -> Vec<QuizQueueSnapshot> {
        let slots: Vec<Arc<Mutex<QuizQueueState>>> =
            self.quiz_queues.lock().unwrap().values().cloned().collect();
        slots
            .into_iter()
            .map(|slot| lock_slot(&slot).snapshot())
            .collect()
    }

    pub fn quiz_queues_handle(&self) -> Arc<Mutex<HashMap<String, Arc<Mutex<QuizQueueState>>>>> {
        self.quiz_queues.clone()
    }

    /// 取某个位置签到活动的扫描结果（含教师坐标）
    pub fn location_activity(&self, active_id: i64) -> Result<LocationActivity> {
        self.location_scan
            .lock()
            .unwrap()
            .get(&active_id)
            .cloned()
            .ok_or_else(|| AppError::Session("未找到该活动的扫描结果，请先在代签页扫描".into()))
    }
}

/// 后台视频扫描的唯一定位键：同一账号的不同课程必须互不覆盖
pub fn video_scan_key(uid: &str, class_id: i64, course_id: i64) -> String {
    format!("{uid}:{class_id}:{course_id}")
}

/// 人才呀作业队列的唯一定位键：一份作业一条队列
pub fn homework_queue_key(uid: &str, activity_id: i64) -> String {
    format!("{uid}:homework:{activity_id}")
}

/// 问卷队列的唯一定位键：一份问卷一条队列
pub fn survey_queue_key(uid: &str, url: &str) -> String {
    format!("{uid}:survey:{url}")
}

/// 随堂练习队列的唯一定位键
pub fn quiz_queue_key(uid: &str, course_id: i64, class_id: i64, active_id: i64) -> String {
    format!("{uid}:quiz:{course_id}:{class_id}:{active_id}")
}

/// 凭证问题的唯一键：同一 UID 在两个平台含义不同，必须带平台前缀
fn issue_key(platform: Platform, uid: &str) -> String {
    format!(
        "{}:{uid}",
        if platform == Platform::Chaoxing {
            "chaoxing"
        } else {
            "rencaiya"
        }
    )
}
