use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 账号所属平台
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    /// 学习通
    #[default]
    Chaoxing,
    /// 人才呀博思 2.0
    RenCaiYa,
}

impl Platform {
    /// 目录名里的平台标识：只允许小写字母，避免大小写不敏感的文件系统互相覆盖
    pub fn slug(&self) -> &'static str {
        match self {
            Platform::Chaoxing => "chaoxing",
            Platform::RenCaiYa => "rencaiya",
        }
    }
}

/// 三大智能体：模型配置按它分目录存放
///
/// 与 `interview_agent::config::AgentKind`（主控/面试者）不是一个概念：
/// 这里区分的是「哪个业务的模型配置」，那一层区分的才是「面试助手内部哪个角色」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentKind {
    /// 做题助手
    Answer,
    /// 面试助手
    Interview,
    /// 科研助手
    Research,
}

impl AgentKind {
    /// 模型配置目录名
    pub fn dir_name(&self) -> &'static str {
        match self {
            AgentKind::Answer => "answer",
            AgentKind::Interview => "interview",
            AgentKind::Research => "research",
        }
    }
}

/// 一个已登录的账号（来自设备上某个学习通包，或网页登录）
#[derive(Serialize, Clone, Debug)]
pub struct AccountInfo {
    /// 会话唯一标识 = uid
    pub uid: String,
    /// 所属平台
    pub platform: Platform,
    /// 学校 ID
    pub fid: String,
    /// 来源标识：学习通网页登录为 "web"，博思为 "rencaiya"
    pub package: String,
    /// 账号昵称（网页登录响应带出，部分平台没有）
    pub name: Option<String>,
    /// 学校名（登录时从资料接口取回，取不到为空）
    pub school: Option<String>,
    /// 院系/学院
    pub dept: Option<String>,
    /// 学号
    pub stu_no: Option<String>,
    /// Cookie 数量
    pub cookie_count: usize,
    /// p_auth_token（JWT）的过期时间，unix 秒
    pub auth_expires_at: Option<i64>,
    /// 收割失败原因（有值 = 该账号不可用，卡片显示错误态）
    pub error: Option<String>,
}

/// 持久化的账号（落在应用私有目录，不含密码）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct StoredAccount {
    /// 所属平台；旧数据没有该字段时按学习通处理
    #[serde(default)]
    pub platform: Platform,
    pub uid: String,
    pub fid: String,
    pub name: Option<String>,
    /// 学校名（登录时取回；老数据没有该字段时为空）
    #[serde(default)]
    pub school: Option<String>,
    /// 院系/学院
    #[serde(default)]
    pub dept: Option<String>,
    /// 学号
    #[serde(default)]
    pub stu_no: Option<String>,
    /// 网页登录拿到的整套 Cookie（UID/_uid/uf/_d/vc3 等）
    pub cookies: BTreeMap<String, String>,
    /// 页面 localStorage 快照：人才呀 ims 端会话靠页面自写的 localStorage，
    /// 登录落到目标页后抓取，建认证窗口时在建窗前回填。老数据没有该字段时为空。
    #[serde(default)]
    pub local_storage: BTreeMap<String, String>,
    /// 登录时间，unix 秒
    pub saved_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Course {
    pub class_id: i64,
    pub course_id: i64,
    /// 该学生在课程里的 personId（学习通章节/卡片接口的 cpi 参数）
    pub cpi: i64,
    pub name: String,
    pub teacher: String,
    pub image_url: String,
    /// 是否已结课
    ///
    /// 来自课程列表的 `content.state`：服务端把「进行中」和「已结课」分成两组
    /// （两组 norder 各自排序、互不连续）。已结课的班级不会再发签到，
    /// 后台扫描必须跳过——否则一个学期十几门旧课白白吃掉一半请求额度。
    pub ended: bool,
}

/// 卡片级视频任务点
///
/// 只由卡片 SSR 的 `attachments[]` 产出：`property.module=insertvideo`
/// 且 `job=true`（任务点）、`isPassed=false`（未完成）。
/// 完成状态的唯一权威来源是 `isPassed`，不能用播放进度推断。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct VideoTask {
    pub course_name: String,
    pub course_id: i64,
    pub class_id: i64,
    /// 章节节点 ID（knowledgeid）
    pub chapter_id: i64,
    /// 章节名（标签 + 名称）
    pub chapter_name: String,
    /// 卡片序号（SSR 接口的 num 参数）
    pub card_index: i32,
    pub card_title: String,
    /// 视频标题（property.name 已做百分号解码）
    pub title: String,
    pub object_id: String,
    pub job_id: String,
    /// attachment.job：是否任务点
    pub is_job: bool,
    /// attachment.isPassed：超星权威完成状态
    pub is_passed: bool,
    /// attachment.attDuration：计划时长（秒），字段在附件顶层
    pub duration: i64,
    /// attachment.playTime：已观看时长（毫秒）
    pub play_time_ms: i64,
    /// 卡片上的学习进度控制提示（有则原样带出，阶段 0 不处理）
    pub progress_tip: Option<String>,
}

/// 被人脸识别挡住的卡片
///
/// 卡片 SSR 命中人脸采集页时，页面里没有 AttachmentSetting，读不出任务点；
/// 只能把卡片位置带回前端，让用户先在应用内完成官方人脸，再重新扫描。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FaceLock {
    pub chapter_id: i64,
    pub chapter_name: String,
    pub card_index: i32,
    pub card_title: String,
}

/// 视频任务点扫描结果
///
/// 命中验证码时扫描立刻停下：已扫到的任务照常返回，同时带回触发验证码的地址，
/// 由前端拉起原生 WebView 让用户手动验证。不做自动重试，也不静默跳过。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ScanVideoOutcome {
    pub items: Vec<VideoTask>,
    /// 触发学习通验证码的页面地址（未触发则为 None）
    pub captcha_url: Option<String>,
    /// 被人脸识别挡住的卡片（未触发则为空）
    pub face_locked: Vec<FaceLock>,
}

/// 一次后台扫描的实时快照
///
/// 扫描在后台跑，前端轮询这个快照实现「扫到即显示」；
/// 用户切走页面扫描也不会中断，回来再点同一门课即可接着看。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct VideoScanSnapshot {
    pub running: bool,
    pub finished: bool,
    /// 已扫描的章节数
    pub current: usize,
    /// 章节总数
    pub total: usize,
    /// 已扫到的任务点（增量追加）
    pub items: Vec<VideoTask>,
    /// 命中验证码的页面地址
    pub captcha_url: Option<String>,
    /// 被人脸识别挡住的卡片
    pub face_locked: Vec<FaceLock>,
    /// 扫描失败原因
    pub error: Option<String>,
}

/// 平台下发的学习上限
///
/// 上报回执里两个布尔位的语义不同，不能合成一个「到上限了」：
/// - `hasJobLimit`：今天这个账号已不能再做任务点，整门课都得停；
/// - `videoTimeLimit`：只是这个视频的当日可计入时长用完了，换视频仍有意义。
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum StudyLimit {
    /// 回执 hasJobLimit=true：今日任务点已达上限
    JobLimit,
    /// 回执 videoTimeLimit=true：当前视频今日可计入时长已达上限
    VideoTimeLimit,
}

/// 单个视频任务点的完成结果（阶段 1 单视频实验）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CompleteVideoOutcome {
    pub object_id: String,
    /// 实际发出的学时上报次数
    pub ticks: usize,
    /// 视频时长（秒，取自 /ananas/status）
    pub duration: i64,
    /// 上报结束后重新拉卡片 SSR 得到的 isPassed
    pub is_passed: bool,
    /// 上报过程中命中验证码的页面地址
    pub captcha_url: Option<String>,
    /// 需要先完成学习通官方人脸识别（卡片人脸页 / 上报被 403 拦截）
    pub face_required: bool,
    /// 触发人脸的原因，供界面提示
    pub face_reason: Option<String>,
    /// 平台下发的学习上限（没有触顶则为 None）
    pub limit: Option<StudyLimit>,
    /// 被平台强制休息的秒数（403 + code=20 + `[restTime:N]`）
    pub rest_seconds: Option<i64>,
    /// 系统软风控：卡片 playTime 已经堆到片尾，但 isPassed 仍为 false，
    /// 且没有限流、休息、人脸、验证码等任何可解释的原因。
    /// 这种状态下继续上报只会重复「堆时长」，唯一有效动作是从头重看一遍。
    pub soft_blocked: bool,
    /// 未通过时最后一次上报的服务端返回（截断，仅用于诊断）
    pub last_response: Option<String>,
}

/// 播放上报通道
///
/// 两个值对应两种身份口径，**不自动回退**：选错就要人工切回来，
/// 否则排查时无法区分是哪条链路触发的风控。
/// - `Web`：桌面 UA + 播放页 Referer，与官方网页播放器 HAR 一致；
/// - `App`：APP UA、不带 Referer，即接入网页口径之前的行为。
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum ReportChannel {
    Web,
    App,
}

/// 队列里一个任务点的状态
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum QueueStatus {
    /// 排队中
    Pending,
    /// 正在按真实节奏上报
    Running,
    /// 被平台要求强制休息，到点后同一个任务点自动继续
    Resting,
    /// 卡片 isPassed=true
    Done,
    /// 需要先完成学习通官方人脸识别，暂停等待用户处理
    FaceRequired,
    /// 上报失败（原因见 `error`）
    Failed,
}

/// 队列里的一个视频任务点
///
/// `progress` 是本地缓存的已上报秒数，用于关掉软件后断点续传；
/// 真正的完成判定仍然是卡片的 `isPassed`。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct StudyQueueItem {
    pub object_id: String,
    pub title: String,
    pub chapter_id: i64,
    pub chapter_name: String,
    pub card_index: i32,
    /// 视频时长（秒），来自扫描结果
    pub duration: i64,
    /// 已上报的秒数
    pub progress: i64,
    pub status: QueueStatus,
    pub error: Option<String>,
    /// 最近一次状态变化，unix 秒（进入条目、换状态时都会刷新）
    pub updated_at: i64,
    /// 最近一次「心跳被服务端接受」的墙钟时间，unix 秒；0 表示从未成功
    ///
    /// 与 `updated_at` 的区别：进入任务点时 `updated_at` 会被刷新，但那只是
    /// 「我准备开始」，不代表上报真的在发生。悬浮窗靠这个字段判断上报活性。
    #[serde(default)]
    pub last_beat_at: i64,
    /// 该任务点的心跳间隔（卡片 `defaults.reportTimeInterval`），秒
    ///
    /// 每门课/每个节点可能不同（60 或 120），启动时由 `complete_one` 解出并回传。
    /// 悬浮窗的「信任窗口」按它算：2 个间隔 + 10 秒。
    #[serde(default = "default_report_interval")]
    pub report_interval: i64,
}

/// 卡片没有下发间隔时的默认值，与 `api::video` 保持一致
fn default_report_interval() -> i64 {
    60
}

/// 一次代看队列的实时快照（前端轮询用）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct StudyQueueSnapshot {
    /// 队列所属账号（悬浮窗用它的 uid 调停止命令）
    pub uid: String,
    pub course_id: i64,
    pub class_id: i64,
    pub course_name: String,
    /// 本条队列使用的上报通道（前端据此提示「与当前选择不一致」）
    pub channel: ReportChannel,
    /// 本条队列的播放倍速（1.0 / 1.5 / 2.0），启动时定死
    pub speed: f64,
    /// worker 是否仍在推进
    pub running: bool,
    /// 全部任务点都已处理完（含失败/人脸）
    pub finished: bool,
    pub items: Vec<StudyQueueItem>,
    /// 当前正在上报的下标
    pub current_index: Option<usize>,
    /// 命中验证码的页面地址
    pub captcha_url: Option<String>,
    /// 强制休息截止时间（unix 秒），前端据此倒计时
    pub rest_until: Option<i64>,
    /// 队列级阻塞原因（如今日任务点已达上限，当天停机）
    pub blocked_reason: Option<String>,
    /// 队列级错误
    pub error: Option<String>,
}

/// 一次「应用内拍照 + 学习通官方人脸校验」的结果
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FaceOutcome {
    /// 官方校验是否通过
    pub passed: bool,
    /// 失败原因 / 成功提示
    pub message: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Activity {
    /// 活动 ID（签到时提交用）
    pub id: i64,
    /// 活动类型：2=签到类（普通/位置/手势/二维码/拍照都在这一类），19=作业/考试伪活动
    pub active_type: i32,
    /// 活动标题。注意：这是**老师自定义的签到标题**（如「第六章2」），
    /// 不是签到类型；类型必须拉 presign 页判定
    pub name_one: String,
    /// 副标题（结束时间等）
    pub name_two: String,
    /// 1=进行中 2=已结束
    pub status: i32,
    /// 1=进行中 2=已结束
    pub group_id: i32,
    /// 开始时间戳(ms)
    pub start_time: i64,
    /// 已签到人数
    pub attend_num: i32,
    /// 活动的入口地址。只有 activeType=19（作业/考试伪活动）才下发，
    /// 指向 `task/getStuWorkAndExamSkipUrl` → `mooc-ans/work/getAllWork`；
    /// 签到活动没有这个字段，缺省为空串。
    #[serde(default)]
    pub url: String,
}

/// 签到扫描结果：一次课程遍历同时产出位置与手势两类活动
///
/// 两类签到来自同一个数据源（课程活动列表 + presign）。分成两次遍历会让
/// 同一账号的请求量凭空翻倍，正是「请勿频繁操作」的诱因，所以合并在一次扫描里。
///
/// 单门课、单个活动失败不中断整次扫描：老师可能在扫描途中改截止时间，
/// presign 页会立刻变成「已过截止时间」提示页。失败原因逐条上报给界面，
/// 既不静默吞掉错误，也不会让一个坏活动把已经扫到的签到一起带走。
/// 但限流是账号级的，必须在扫描层整轮停下，不能混进这里的逐条失败。
#[derive(Serialize, Clone, Debug)]
pub struct SignScanOutcome {
    pub locations: Vec<LocationActivity>,
    pub gestures: Vec<GestureActivity>,
    /// 进行中的签到码（验证码）签到
    pub codes: Vec<SignCodeActivity>,
    pub failures: Vec<String>,
}

/// 单门课程的扫描结果：签到详情 + 任务条目
///
/// 任务分栏（作业/考试、问卷）复用同一次活动列表响应，不再为它
/// 单独打一次活动列表：两次请求之间老师可能改活动状态，两个分栏会看到不一致的数据。
#[derive(Serialize, Clone, Debug)]
pub struct CourseScan {
    pub locations: Vec<LocationActivity>,
    pub gestures: Vec<GestureActivity>,
    /// 进行中的签到码（验证码）签到
    pub codes: Vec<SignCodeActivity>,
    /// 本人已签到的 activeId（由 presign 页的「已签到」提示页判定）
    pub signed_ids: Vec<i64>,
    /// activeType != 2 的活动：作业/考试伪活动、问卷等
    pub tasks: Vec<Activity>,
    /// activeType == 2 的全部签到活动（含已签到、已结束）
    ///
    /// 只有「进行中且未签到」才会同时出现在 locations/gestures 里；
    /// 界面要把已处理的活动也列出来，就必须保留这份原始列表。
    pub sign_acts: Vec<Activity>,
    pub failures: Vec<String>,
}

/// 进行中的位置签到活动（含教师位置，供「代签」使用）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LocationActivity {
    pub course_name: String,
    pub course_id: i64,
    pub class_id: i64,
    /// 签到活动 ID
    pub active_id: i64,
    /// 副标题（结束时间等）
    pub name_two: String,
    /// 开始时间戳(ms)
    pub start_time: i64,
    /// 教师设置的位置地址（presign 页 locationText）
    pub address: String,
    /// 教师位置纬度（WGS84，直接注入 mock GPS）
    pub lat: f64,
    /// 教师位置经度（WGS84）
    pub lng: f64,
    /// 坐标估算误差半径（米），前端据此提示该点的可信程度
    pub accuracy: f64,
    /// 命中的 POI 名称，便于用户核对是不是那栋楼
    pub label: String,
}

/// 进行中的手势签到活动
///
/// 学生端 presign 页只写「手势签到」，页面里的 signCode 是空串；
/// 老师设置的手势编码实际由 active 详情接口 getPPTActiveInfo 的
/// data.signCode 下发，扫描时一并取回，前端直接按编码画线。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct GestureActivity {
    pub course_name: String,
    pub course_id: i64,
    pub class_id: i64,
    /// 签到活动 ID
    pub active_id: i64,
    /// 副标题（结束时间等）
    pub name_two: String,
    /// 开始时间戳(ms)
    pub start_time: i64,
    /// 手势编码，如 "12357"（点位 1-9 依次连线）
    pub sign_code: String,
}

/// 进行中的签到码（验证码）签到活动
///
/// 签到码由教师的 active 详情接口下发（与手势编码同一个 signCode 字段），
/// 扫描时一并取回，界面上直接显示，学生照着码回学习通签到。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SignCodeActivity {
    pub course_name: String,
    pub course_id: i64,
    pub class_id: i64,
    /// 签到活动 ID
    pub active_id: i64,
    /// 副标题（结束时间等）
    pub name_two: String,
    /// 开始时间戳(ms)
    pub start_time: i64,
    /// 四位签到码；接口没下发时为空串，界面提示去学习通查看
    pub sign_code: String,
}

/// 博思「我的课程」（学生视角）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaCourse {
    /// 课程 ID（imsCourseId），拉活动/任务用
    pub id: String,
    pub name: String,
    pub teacher: String,
    pub semester: String,
    /// 1=教学班 2=活动班
    pub class_type: String,
}

/// 博思课堂活动（仅签到类，activityType=2）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaActivity {
    pub id: i64,
    pub name: String,
    /// 原始状态：1=进行中 2=已结束
    pub status: String,
    pub start_time: String,
    pub end_time: String,
    /// 本人是否已签到
    pub signed: bool,
    pub sign_time: Option<String>,
    /// 四位签到码。平台只在活动列表行的 `imsHomework.remark` 里下发，
    /// 旧的 `getCourseActivityDetail` 已改成教师视角，学生 token 打过去只会拿到
    /// 「获取用户信息失败」
    pub code: Option<String>,
    /// 服务端当前时间（行内 `params.systemTime`，已归一化成 `YYYY-MM-DD HH:MM:SS`）。
    /// 判签到窗口用它，不信任设备时钟
    pub server_time: String,
}

/// 博思课程认证任务（课程详情「任务」分栏，学生视角）
///
/// 平台已下线旧的 `imsCourseTask/getCourseTasksfromstudent`（带不带课程 ID 都回
/// HTTP 200 + 业务码 500「远程调用查询失败」），课程详情改用
/// `imsKcrz/selectCurrentStudentKcrzList`：只带 `imsCourseId`，返回该课程下的
/// 认证卡片（名称、介绍、最高分、通过/参加状态），没有起止时间和提交得分。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaTask {
    /// 认证 agentId
    pub id: i64,
    pub name: String,
    pub introduction: String,
    /// 是否已通过认证
    pub passed: bool,
    /// 是否参加过（未通过也是 true）
    pub joined: bool,
    /// 平台给该认证标的最高分
    pub max_score: Option<f64>,
}

/// 课程详情：签到活动 + 任务两个分栏的数据
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaCourseDetail {
    pub activities: Vec<RenCaiYaActivity>,
    pub tasks: Vec<RenCaiYaTask>,
}

/// 人才呀刷课：一门需要刷的视频课（卡片）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaStudyCourse {
    /// 所属 imsCourseId（卡片归属用）
    pub ims_course_id: String,
    pub ims_course_name: String,
    /// 旧版学院课程 ID（eduGetDetails / updateMyCourse 用）
    pub sop_course_id: i64,
    pub sop_course_name: String,
    /// 平台给出的课程整体进度 0~100
    pub progress: i64,
    /// 未完成的视频章节数
    pub pending_count: usize,
}

/// 人才呀刷课：一个视频章节
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaStudyChapter {
    pub chapter_id: i64,
    pub chapter_name: String,
    pub parent_name: String,
    pub progress: i64,
    /// 视频时长（秒）
    pub duration_secs: i64,
}

/// 人才呀刷课：课程详情里的完整章节清单
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaStudyDetail {
    pub course_id: i64,
    pub course_name: String,
    pub chapters: Vec<RenCaiYaStudyChapter>,
}

/// 人才呀刷课：队列里的单个章节状态
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaStudyItem {
    pub chapter_id: i64,
    pub chapter_name: String,
    pub parent_name: String,
    pub duration_secs: i64,
    /// 平台进度 0~100；刷课时随每条心跳推进
    pub progress: i64,
    /// 最近一次被服务端接受的已学秒数（悬浮窗据此做秒级预测）
    #[serde(default)]
    pub learned_secs: i64,
    /// 最近一次上报被服务端接受的墙钟时间，unix 秒；0 表示从未成功
    #[serde(default)]
    pub last_beat_at: i64,
    /// pending / running / done / failed
    pub status: String,
    pub error: Option<String>,
}

/// 人才呀刷课：队列快照
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaStudyQueueSnapshot {
    pub uid: String,
    pub course_id: i64,
    pub course_name: String,
    /// 本条队列的播放倍速（1.0 / 1.5 / 2.0），启动时定死
    #[serde(default = "default_queue_speed")]
    pub speed: f64,
    pub running: bool,
    /// running / done / stopped / failed
    pub status: String,
    pub total: usize,
    pub done: usize,
    pub current: Option<String>,
    pub error: Option<String>,
    pub items: Vec<RenCaiYaStudyItem>,
}

/// 旧版本 core 写的状态文件没有 `speed`，按 1 倍速读取
fn default_queue_speed() -> f64 {
    1.0
}

/// 博思课程认证（学生视角，跨课程）
///
/// 「我的认证」页仍走旧接口 `imsCourseTask/getCourseTasksfromstudent`（不带课程 ID）；
/// 行数据一半在 `entry` 里（taskId/taskName/endTime/taskStatus），一半在行本身
/// （courseName/AuthTemplateName/createBy/Score 等）。课程详情已改用
/// `imsKcrz/selectCurrentStudentKcrzList`，见 [`RenCaiYaTask`]。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaCertification {
    pub task_id: i64,
    pub task_name: String,
    pub course_name: String,
    pub template_name: String,
    /// 认证完成时间；未完成时服务端可能没有这个字段
    pub user_end_time: Option<String>,
    pub create_by: String,
    /// 状态码，文案由 `user_task_status` 字典给出（前端负责映射）
    pub user_task_status: String,
    /// entry.taskStatus：0=未开始 1=进行中 2=已结束
    pub task_status: String,
    pub score: Option<f64>,
}

/// 认证列表的一页
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaCertificationPage {
    pub total: i64,
    pub rows: Vec<RenCaiYaCertification>,
}

/// 字典项（认证状态筛选用）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaStatusOption {
    pub value: String,
    pub label: String,
}

/// 课程认证目录项（平台登记的全部认证）
///
/// 与 [`RenCaiYaCertification`] 不是一回事：后者是「发给我的认证任务」，
/// 只包含已下发或已完成的；这里来自 `imsKcrz/listNoPage`，
/// 是「平台上总共有哪些认证可以参加」，AI 广场右侧那张列表用的就是它。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaCertCatalogItem {
    pub agent_id: i64,
    pub name: String,
    pub introduction: String,
    pub icon: String,
}

/// 博思课程作业（学生视角，来自 `imsExam/getStudentActivity`）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaHomework {
    /// 学习活动 ID：作业详情接口的 activityId
    pub activity_id: i64,
    pub name: String,
    /// 活动类型：1=作业 4=实验报告 5=项目报告（3 是测试，不进本场景）
    pub activity_type: String,
    /// 活动状态：1=进行中 2=已结束
    pub state: String,
    /// 完成状态：1=待完成 2=已完成 3=未完成 4=打回
    pub work_status: String,
    /// 1=主观作业（提交文件） 2=客观作业（逐题作答）
    pub homework_style: String,
    pub start_time: String,
    pub end_time: String,
    pub score: Option<String>,
}

/// 一门课的待完成作业（主动扫描结果）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaPendingCourse {
    pub course_id: String,
    pub course_name: String,
    /// 只含「可作答」的作业：待完成/打回，以及截止前可重交的已完成主观作业
    pub items: Vec<RenCaiYaHomework>,
}

/// 主动扫描未完成作业的结果
///
/// 博思没有「按账号拉全部作业」的接口，只能逐课程调用作业列表，
/// 因此这里返回按课程分组的结果：空数组的课程也要保留，
/// 前端用它覆盖旧缓存，避免已完成的作业一直挂在汇总页。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaPendingScan {
    pub courses: Vec<RenCaiYaPendingCourse>,
    /// 拉取失败但未中断整轮的课程（如单门课接口抖动）
    pub failures: Vec<String>,
    /// 本轮扫描完成的时间（unix 秒），界面用来提示数据新鲜度
    pub scanned_at: i64,
}

/// 一份作业附件
///
/// 老师发的附件带着 `annex_id`；学生刚上传的还没有（上传回执只有
/// 文件名/大小/地址），记录要到提交时才由服务端创建，此时 `annex_id` 为空。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaHomeworkAnnex {
    pub annex_id: String,
    pub file_name: String,
    pub file_size: String,
    /// 平台内的相对路径，下载时要原样回传
    pub annex_url: String,
}

/// 作业详情里取到的关键信息
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaHomeworkMeta {
    /// 作业 ID（取卷接口的 imsHomeworkId）
    pub homework_id: String,
    /// 学生作业 ID（客观题提交接口里的 0 号字段）
    pub stu_homework_id: String,
    pub name: String,
    pub submit_time: Option<String>,
    /// 1=主观作业 2=客观作业
    pub homework_style: String,
    /// 1=主观作业 4=实验报告 其它=项目报告
    pub homework_type: String,
    /// 老师挂的附件：主观作业的要求读这里
    pub annexes: Vec<RenCaiYaHomeworkAnnex>,
}

/// 作业选项
///
/// `order_num` 是平台侧的提交值；选项在数组里的位置才是界面字母 A/B/C…
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaHomeworkOption {
    pub order_num: i32,
    pub content: String,
}

/// 作业里的一道客观题
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaHomeworkQuestion {
    pub question_id: i64,
    /// 2=单选 3=多选 4=判断
    pub style: i32,
    pub content: String,
    pub options: Vec<RenCaiYaHomeworkOption>,
}

/// 一道题的 AI 解答结果
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaHomeworkAnswer {
    pub question_id: i64,
    pub style: i32,
    pub content: String,
    pub options: Vec<RenCaiYaHomeworkOption>,
    /// AI 输出的选项字母，如 `B` / `ACD`
    pub letters: String,
    /// 提交值：单选/判断为选项 orderNum，多选为各 orderNum 拼接
    pub value: String,
    /// 选中项文本，界面直接展示
    pub picked: Vec<String>,
}

/// 作业 AI 答题队列里一份作业的状态
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum HomeworkStatus {
    Pending,
    Running,
    /// 已提交成功
    Done,
    Failed,
    /// 用户中途停止：不会提交半份卷子
    Stopped,
}

/// 一份作业的 AI 答题队列快照（`:core` → 主进程 / 悬浮窗）
///
/// 与刷课、刷题快照并列发布在 `study_core_state.json` 里；
/// 作业是「一次性」任务，`answers` 就是这段时间的完整产出，界面据此回显答案。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenCaiYaHomeworkQueueSnapshot {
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
    /// 主观作业（交文件）的当前阶段：下载附件 / AI 生成 / 上传附件 / 提交
    pub stage: String,
    /// 已经上传成功的附件文件名，界面直接展示
    pub files: Vec<String>,
    pub error: Option<String>,
    /// 最近一次状态变化，unix 秒
    pub updated_at: i64,
}

/// 学习通「作业/考试」队列里一份作业的状态
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum WorkStatus {
    Pending,
    Running,
    /// 整卷已提交
    Done,
    Failed,
    /// 用户中途停止：只暂存已答的题，不会把半份卷子提交
    Stopped,
}

/// 作业队列里的一份作业
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct WorkQueueItem {
    /// 列表卡片的 taskrefId
    pub work_id: String,
    pub title: String,
    /// 卡片直链（mtaskmsgspecial + enc_task），作答入口
    pub url: String,
    pub status: WorkStatus,
    /// 本题数（遍历后才知道）
    pub questions: usize,
    /// 已作答/已暂存的题数
    pub answered: usize,
    /// 是否已正式提交
    pub submitted: bool,
    pub error: Option<String>,
}

/// 学习通作业队列快照（`:core` → 主进程 / 悬浮窗）
///
/// 与刷课/刷题快照同一条发布通道：作业跨好几分钟、还可能被系统回收，
/// 必须活在 `:core` 里才能「划掉最近任务也不中断」。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct WorkQueueSnapshot {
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
    /// 本次跳过（手机端无法完成）的题数；大于 0 时不自动交卷
    #[serde(default)]
    pub skipped: usize,
    /// 停止已发出、worker 正在收尾（serde(default)：旧状态文件里没有这个字段）
    #[serde(default)]
    pub stopping: bool,
}

/// 问卷作答队列快照（`:core` → 主进程 / 悬浮窗）
///
/// 问卷提交同样不可撤销，必须活在 `:core` 里：用户划掉主进程后仍要跑完并提交，
/// 不能停在「答了一半」。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SurveyQueueSnapshot {
    pub uid: String,
    pub url: String,
    pub course_name: String,
    pub running: bool,
    pub finished: bool,
    pub total: usize,
    pub answered: usize,
    pub submitted: bool,
    /// 本人之前已经提交过，本轮没有重复提交
    pub already: bool,
    /// 用户中途停止：未提交
    pub stopped: bool,
    pub current_index: Option<usize>,
    pub ai_model: String,
    pub error: Option<String>,
    /// 本次跳过的题数；大于 0 时不自动提交，等用户点悬浮窗的提交按钮
    #[serde(default)]
    pub skipped: usize,
}

/// 随堂练习队列快照（`:core` → 主进程 / 悬浮窗）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct QuizQueueSnapshot {
    pub uid: String,
    pub course_id: i64,
    pub class_id: i64,
    pub active_id: i64,
    pub course_name: String,
    pub running: bool,
    pub finished: bool,
    pub total: usize,
    pub answered: usize,
    pub submitted: bool,
    /// 本人之前已经提交过，本轮没有重复提交
    pub already: bool,
    /// fetching / status / question / answered / submitting / done
    pub stage: String,
    pub message: String,
    pub current_index: Option<usize>,
    pub ai_model: String,
    pub answers: Vec<QuizQueueAnswer>,
    pub error: Option<String>,
    /// 本次跳过的题数；大于 0 时不自动提交，等用户点悬浮窗的提交按钮
    #[serde(default)]
    pub skipped: usize,
}

/// 随堂练习里的一道已作答题目
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct QuizQueueAnswer {
    pub index: usize,
    pub kind: String,
    pub stem: String,
    pub answer: String,
}

/// 卡片 description 里解析出的作业任务点
///
/// 学习通把课后习题/章节测试挂在章节卡片的 `description` 里，
/// 不是卡片 SSR 的 attachments，所以只能走 gas/knowledge 的卡片字段。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct WorkTask {
    pub course_name: String,
    pub course_id: i64,
    pub class_id: i64,
    pub chapter_id: i64,
    pub chapter_name: String,
    /// 卡片序号（SSR 接口的 num 参数）
    pub card_index: i32,
    pub card_title: String,
    /// 作业 ID（mworkspecial 的 workId，原始 hex 字符串）
    pub work_id: String,
    /// 任务点 ID（卡片 iframe 里的 jobid）
    pub job_id: String,
    /// 作业类型（work / exam 等，原样保存）
    pub work_type: String,
}

/// 作业题目的一个选项
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct WorkOption {
    /// 选项字母（A/B/C/D…）
    pub label: String,
    /// 选项纯文本（已去除 HTML 标签）
    pub text: String,
    /// 提交时使用的值（通常是选项字母）
    pub value: String,
    /// 选项内嵌图片地址（老师用图片做选项）
    pub images: Vec<String>,
}

/// 题干里以文件形式下发的附件
///
/// 老师把题目做进 Word/PDF 时，题面只剩一行文件名，真正的题目在文件里。
/// 页面用 `.attach a`、`/ueditorupload/read` 链接或 insertCloud iframe 渲染，
/// 三者都带 objectId；不把文件内容读出来，智能体看到的就是一个空题干。
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct WorkAttachment {
    /// 原始文件名（页面 `name` / `filename` 属性，或链接里的 `fileOriName`）
    pub name: String,
    /// 云盘 objectId：下载接口的唯一标识
    pub object_id: String,
    /// 小写后缀（docx/pdf/...）
    pub suffix: String,
    /// 页面原始链接：`/ueditorupload/read?...` 本身就是文件接口
    pub href: Option<String>,
}

/// 作业里的一道题
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct WorkQuestion {
    /// 题目 ID（qid）
    pub qid: String,
    /// 题目在页面里的顺序（0 起）
    pub index: usize,
    /// 归一化题型：single/multiple/judge/blank/short/essay/matching/other
    pub kind: String,
    /// 页面原始的题型编码（1 单选 2 多选 3 判断 4 填空 5 简答…）
    pub type_code: i32,
    /// 题号标签，如「1.」「2.」
    pub label: String,
    /// 题干纯文本
    pub stem: String,
    pub options: Vec<WorkOption>,
    /// 填空题空位数
    pub blanks: usize,
    /// 题干内嵌图片地址
    pub images: Vec<String>,
    /// 题干附件（文件形式下发的题目）
    #[serde(default)]
    pub attachments: Vec<WorkAttachment>,
    /// 场景事实（课程名/章节/页面标题）：入口采集后填入，None = 来源没给。
    /// 只作中性事实注入审题/质检/做题题面，不作任何推断依据。
    #[serde(default)]
    pub course: Option<String>,
}

/// 一份问卷（服务端渲染页解析结果）
///
/// 提交动作是 `$("#formId").serialize()`，字段由服务端下发、随版本变化，
/// 所以这里把表单里除题目之外的全部隐藏字段**原样**存下来，不做白名单——
/// 硬编码白名单一定会漏（实测漏了 `courseId` / `activeId`，服务端直接拒收）。
/// 题目复用 `WorkQuestion`，因为问卷的题型编码与作业页是同一套（4=简答）。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SurveyPaper {
    /// 表单隐藏字段（name, value），按 DOM 顺序保存
    pub fields: Vec<(String, String)>,
    /// 页面是否显示「已结束」：已结束的页面不下发提交入口
    pub ended: bool,
    /// 本人是否已经提交过：页面直接给「已提交」终态，连题目都不下发
    pub answered: bool,
    pub questions: Vec<WorkQuestion>,
}

impl SurveyPaper {
    /// 按名字取表单字段的原值
    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// 答题队列里一个作业任务点的状态
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum AnswerStatus {
    Pending,
    Running,
    Done,
    Failed,
    /// 官方判定已批阅/已提交，无需再答
    Skipped,
}

/// 答题队列里的一个作业任务点
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AnswerQueueItem {
    pub work_id: String,
    pub job_id: String,
    pub title: String,
    pub chapter_id: i64,
    pub chapter_name: String,
    pub card_index: i32,
    pub work_type: String,
    pub status: AnswerStatus,
    /// 本次扫描到的题目总数（拉到题面后才有值）
    pub total: usize,
    /// 已提交的题目数
    pub answered: usize,
    /// 服务端回执里的分数/提示（有则带出）
    pub score: Option<String>,
    pub error: Option<String>,
    /// 进行中的临时说明（如「等待交卷」），为空表示没有额外提示
    ///
    /// 与 `error` 分开：这里描述的是「在等，没死」，颜色和语气都不该按失败处理。
    /// 拟人节奏下答完最后一题还要压住一分钟再交卷，没有这行提示时界面看起来就是卡死。
    #[serde(default)]
    pub note: Option<String>,
    /// 最近一次状态变化，unix 秒
    pub updated_at: i64,
}

/// 答题节奏
///
/// 两种模式的区别在于「时间怎么分配」，而不是「能不能答对」：
/// - `Fast`：每题之间固定等 2 秒，改造前的行为；
/// - `Human`：先按题型给整卷排一条时间线，单个任务点至少 1 分钟。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AnswerPace {
    Fast,
    Human,
}

impl AnswerPace {
    /// 前端传入的字符串 → 枚举；未知值由调用方报错，不做默认回退
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "fast" => Some(Self::Fast),
            "human" => Some(Self::Human),
            _ => None,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Human => "human",
        }
    }
}

/// 一次答题队列的实时快照（前端轮询 + 悬浮窗用）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AnswerQueueSnapshot {
    pub uid: String,
    pub course_id: i64,
    pub class_id: i64,
    pub course_name: String,
    pub running: bool,
    pub finished: bool,
    pub items: Vec<AnswerQueueItem>,
    pub current_index: Option<usize>,
    /// 本次队列使用的答题节奏
    pub pace: AnswerPace,
    /// 当前使用的模型名
    pub ai_model: String,
    pub captcha_url: Option<String>,
    pub error: Option<String>,
    /// 本次跳过的题数；大于 0 时不自动交卷，等用户点悬浮窗的提交按钮
    #[serde(default)]
    pub skipped: usize,
}

/// 学生基本信息
///
/// 作为「全局规则」注入每一次主观题作答的系统提示：模型不知道用户是谁，
/// 遇到「文件名写学号_姓名」这类要求只能编（实测编出 `2023001_张三`）。
/// 这些字段全部可选，没填就不注入，提示词里继续保留「不许编」的约束。
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct StudentProfile {
    /// 姓名
    pub name: String,
    /// 学号
    pub student_id: String,
    /// 班级（可空）
    pub class_name: String,
}

impl StudentProfile {
    /// 一个字段都没填就没有注入意义
    pub fn is_empty(&self) -> bool {
        self.name.trim().is_empty()
            && self.student_id.trim().is_empty()
            && self.class_name.trim().is_empty()
    }
}

/// AI 配置的展示视图（API Key 永远不完整回传前端）
#[derive(Serialize, Clone, Debug)]
pub struct AiConfigView {
    pub configured: bool,
    /// 已脱敏的 Key，如 `sk-44c6****ee4`
    pub api_key_masked: String,
    pub base_url: String,
    pub model: String,
    /// 六个作答作用域各自的深度思考档位
    pub thinking_scopes: crate::ai_store::ThinkingScopes,
    /// 学生基本信息：全局作答规则
    pub student: StudentProfile,
    /// 三个助手的工具开关
    pub tool_toggles: crate::ai_store::ToolToggles,
    /// 统一模型库（Key 已脱敏）
    pub models: Vec<crate::ai_store::AiModelView>,
    /// 各角色显式绑定的模型 id
    pub role_models: std::collections::BTreeMap<crate::ai_store::Role, Option<String>>,
    /// 多智能体共用 LLM 设置
    pub shared_llm: crate::ai_store::SharedLlmSet,
    /// 各角色就绪状态（类型 + 能力 + Key 的最终结果）
    pub role_status: std::collections::BTreeMap<
        crate::ai_store::Role,
        crate::ai_store::RoleStatusView,
    >,
}

/// 一条「正在进行的签到」通知（两平台统一结构）
#[derive(Serialize, Clone, Debug)]
pub struct SignNotice {
    /// 去重键：`platform:uid:activity_id`
    pub key: String,
    pub platform: Platform,
    pub uid: String,
    pub account_name: Option<String>,
    /// 平台内课程 ID（学习通 courseId，博思 imsCourseId）
    pub course_id: String,
    pub activity_id: String,
    pub course_name: String,
    /// 活动标题（老师自定义）
    pub title: String,
    /// 开始时间戳(ms)，用于列表排序；博思不给时间戳时填 0
    pub sort_ms: i64,
    /// 本人是否已签到
    pub signed: bool,
    /// 学习通 preSign 链接（点通知进签到页用）
    pub url: Option<String>,
}

/// 账号凭证问题：监控扫描时发现凭证失效（Cookie 过期 / token 被吊销），
/// 前端据此提示用户手动重新登录
#[derive(Serialize, Clone, Debug)]
pub struct AccountIssue {
    pub platform: Platform,
    pub uid: String,
    pub reason: String,
}
