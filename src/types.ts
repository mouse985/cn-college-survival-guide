/** 与 src-tauri/src/models.rs 一一对应 */

/** 账号所属平台 */
export type Platform = "chaoxing" | "rencaiya";

export interface AccountInfo {
  uid: string;
  platform: Platform;
  fid: string;
  /** 来源标识：学习通网页登录为 "web"，博思为 "rencaiya" */
  package: string;
  /** 网页登录带出的昵称，部分平台没有则为 null */
  name: string | null;
  /** 学校名（登录时从服务端资料接口取，取不到为 null） */
  school: string | null;
  /** 院系/学院（同上） */
  dept: string | null;
  /** 学号（同上） */
  stu_no: string | null;
  cookie_count: number;
  /** p_auth_token 过期时间，unix 秒；null = 无该凭证 */
  auth_expires_at: number | null;
  /** 有值 = 该账号不可用 */
  error: string | null;
}

export interface Course {
  class_id: number;
  course_id: number;
  /** 该学生在课程里的 personId（章节/卡片接口的 cpi 参数） */
  cpi: number;
  name: string;
  teacher: string;
  image_url: string;
  /** 是否已结课（服务端 content.state=1）：签到/后台扫描会跳过 */
  ended: boolean;
}

export interface Activity {
  id: number;
  active_type: number;
  name_one: string;
  name_two: string;
  status: number;
  group_id: number;
  start_time: number;
  attend_num: number;
  /** 活动入口地址：只有 activeType=19（作业/考试伪活动）下发，签到为空串 */
  url: string;
}

/** 进行中的位置签到活动（含教师位置，src-tauri/src/models.rs 对应） */
export interface LocationActivity {
  course_name: string;
  course_id: number;
  class_id: number;
  active_id: number;
  name_two: string;
  start_time: number;
  address: string;
  lat: number;
  lng: number;
  /** 坐标估算误差半径（米）：30 表示楼栋级，300 表示只能定位到校区 */
  accuracy: number;
  /** 命中的 POI 名称，便于核对是不是那栋楼 */
  label: string;
}

/** 位置签到扫描进度（Channel 事件） */
export interface ScanProgress {
  current: number;
  total: number;
}

/** 作业任务点扫描事件：进度 + 本章新扫到的任务点（扫到即显示） */
export interface WorkScanEvent {
  current: number;
  total: number;
  tasks: WorkTask[];
}

/** 随堂练习单题结果（`:core` 快照） */
export interface QuizQueueAnswer {
  index: number;
  kind: string;
  stem: string;
  answer: string;
}

/** 随堂练习作答队列快照（`:core` → 主进程） */
export interface QuizQueueSnapshot {
  uid: string;
  courseId: number;
  classId: number;
  activeId: number;
  courseName: string;
  running: boolean;
  finished: boolean;
  total: number;
  answered: number;
  submitted: boolean;
  /** 本人之前已经提交过，本轮没有重复提交 */
  already: boolean;
  /** fetching / status / question / answered / submitting / done */
  stage: string;
  message: string;
  currentIndex: number | null;
  aiModel: string;
  answers: QuizQueueAnswer[];
  error: string | null;
  /** 本次跳过的题数：大于 0 时不自动提交，等悬浮窗手动点提交 */
  skipped: number;
}

/** 手动获取题目：只读解析，不调用模型、不提交 */
export interface QuizPreviewQuestion {
  index: number;
  kind: string;
  stem: string;
  /** 选项已按「A. 文本」格式化 */
  options: string[];
  blanks: number;
}

export interface QuizPreview {
  total: number;
  /** 本人已经提交过：此时页面不再下发题目 */
  answered: boolean;
  questions: QuizPreviewQuestion[];
}

/** 状态同步请求里的一道随堂练习 */
export interface QuizStatusQuery {
  activeId: number;
  url: string;
}

/** 状态同步结果：本人是否已提交 */
export interface QuizStatusView {
  activeId: number;
  submitted: boolean;
  total: number;
  /** 单份状态读取失败的原因；不影响其它练习 */
  error: string | null;
}

/** 进行中的手势签到活动（手势编码由 getPPTActiveInfo 下发） */
export interface GestureActivity {
  course_name: string;
  course_id: number;
  class_id: number;
  active_id: number;
  name_two: string;
  start_time: number;
  /** 手势编码，如 "12357"（点位 1-9 依次连线） */
  sign_code: string;
}

/** 进行中的签到码（验证码）签到：码由 getPPTActiveInfo 下发，界面直接显示 */
export interface SignCodeActivity {
  course_name: string;
  course_id: number;
  class_id: number;
  active_id: number;
  name_two: string;
  start_time: number;
  /** 四位签到码；没取到时为空串 */
  sign_code: string;
}

/**
 * 签到扫描结果：一次课程遍历同时产出位置与手势两类活动
 *
 * failures 只收「单门课/单个活动」的业务失败；
 * 限流是账号级状态，会让整个扫描命令直接报错，不会混进这里。
 */
export interface SignScanOutcome {
  locations: LocationActivity[];
  gestures: GestureActivity[];
  /** 进行中的签到码（验证码）签到 */
  codes: SignCodeActivity[];
  failures: string[];
}

/**
 * 单门课程的扫描结果（src-tauri/src/models.rs CourseScan 对应）
 *
 * 一次活动列表 + N 个进行中签到的 presign，签到分栏与任务分栏共用这一份结果。
 */
export interface CourseScan {
  locations: LocationActivity[];
  gestures: GestureActivity[];
  /** 进行中的签到码（验证码）签到 */
  codes: SignCodeActivity[];
  /** 本人已签到的 activeId（presign 页的「已签到」提示页判定） */
  signed_ids: number[];
  /** activeType != 2 的活动：作业/考试伪活动、问卷等 */
  tasks: Activity[];
  /** activeType == 2 的全部签到活动（含已签到、已结束） */
  sign_acts: Activity[];
  failures: string[];
}

/**
 * 从课程页带进签到台的上下文。
 *
 * 课程页进课时已经扫过一次，`scan` 就是那份结果；签到台拿到它直接铺开，
 * 不再对同一门课打第二轮接口。`course` 同时决定后续扫描范围（只扫这门课）。
 */
export interface SignCourseContext {
  course: Course;
  scan: CourseScan;
}

/** mock GPS 当前状态 */
export interface MockStatus {
  mocking: boolean;
  lat: number;
  lng: number;
  /** 注入循环最近一次异常；null = 正常 */
  lastError: string | null;
}

/**
 * 系统级定位能力快照。
 *
 * 官方系统级覆盖 API 属于微软 LAF：只有 MSIX/稀疏包声明 runFullTrust、
 * 且拿到解锁 token 才能用。这里如实返回每一步的状态，不把失败当成功。
 */
export interface SystemLocationReport {
  platform: string;
  windowsVersion: string;
  build: number;
  elevated: boolean;
  packaged: boolean;
  packageName: string | null;
  runFullTrust: boolean;
  packageNote: string | null;
  lafSupported: boolean;
  lafUnlocked: boolean;
  lafFeature: string;
  lafError: string | null;
  recommended: string;
  checkedAt: number;
}

/** 禁网工具：提权状态（普通权限下只能看清单，不能改规则） */
export interface NetBlockStatus {
  platform: string;
  elevated: boolean;
}

/** 禁网清单条目：对应 Windows 防火墙里的一对 block 规则（in/out） */
export interface NetBlockEntry {
  id: string;
  name: string;
  path: string;
  /** true = 阻断中；false = 已暂停（规则保留，网络已恢复） */
  enabled: boolean;
  addedAt: number;
  /** 提权态下经 netsh 校验规则仍在防火墙里；普通权限下无法读取，为 false */
  verified: boolean;
}

/** 运行中进程（同路径多实例已合并） */
export interface NetBlockProcess {
  pid: number;
  name: string;
  /** 受保护进程读不到路径 → null（此时不能禁网） */
  path: string | null;
  /** exe 位于系统目录（%SystemRoot%） */
  system: boolean;
  instances: number;
}

/** 已安装程序（注册表 Uninstall 项解析出的主程序） */
export interface NetBlockApp {
  name: string;
  exe: string | null;
  location: string;
  publisher: string | null;
}

/** 手动选点（GCJ02 坐标 + 逆地理地址），优先级高于教师位置 */
export interface ManualPoint {
  lat: number;
  lng: number;
  address: string;
}

/**
 * 位置签到「网络直发」的结果。
 *
 * ok 表示服务端是否接受；attempts 是每种签名算法的尝试记录——签名规则由服务端
 * 下发、不同活动可能不同，把它摆在界面上，排错时不用去翻日志。
 */
export interface DirectSignOutcome {
  ok: boolean;
  message: string;
  /** 服务端最后一次的原始响应 */
  raw: string;
  attempts: string[];
  /** 实际发出的坐标（WGS84） */
  lat: number;
  lng: number;
  address: string;
}

/** 校园跑路线的折点（GCJ02，与地图瓦片一致） */
export interface CampusRunPoint {
  lat: number;
  lng: number;
}

/** 校园跑实时状态（坐标已由 Rust 转回 GCJ02） */
export interface CampusRunStatus {
  running: boolean;
  paused: boolean;
  /** 会话是否仍有效：running=false 且 enabled=true = 后台进程刚被回收、正在等闹钟复活 */
  enabled: boolean;
  lat: number;
  lng: number;
  /** 圈内已跑里程（米） */
  traveled: number;
  /** 折线总长（米） */
  total: number;
  /** 已完成整圈数 */
  lap: number;
  /** 当前瞬时速度（m/s） */
  speed: number;
  /** 注入循环最近一次异常；null = 正常 */
  lastError: string | null;
}

/** 博思「我的课程」 */
export interface RenCaiYaCourse {
  id: string;
  name: string;
  teacher: string;
  semester: string;
  /** 1=教学班 2=活动班 */
  class_type: string;
}

/** 博思签到活动 */
export interface RenCaiYaActivity {
  id: number;
  name: string;
  /** 原始状态：1=进行中 2=已结束 */
  status: string;
  start_time: string;
  end_time: string;
  signed: boolean;
  sign_time: string | null;
}

/** 博思课程认证任务（课程详情「任务」分栏） */
export interface RenCaiYaTask {
  /** 认证 agentId */
  id: number;
  name: string;
  introduction: string;
  /** 是否已通过认证 */
  passed: boolean;
  /** 是否参加过（未通过也是 true） */
  joined: boolean;
  /** 平台标注的最高分 */
  max_score: number | null;
}

/** 博思课程详情：签到活动 + 任务 */
export interface RenCaiYaCourseDetail {
  activities: RenCaiYaActivity[];
  tasks: RenCaiYaTask[];
}

/** 人才呀刷课：需要刷课的课程卡片 */
export interface RenCaiYaStudyCourse {
  ims_course_id: string;
  ims_course_name: string;
  sop_course_id: number;
  sop_course_name: string;
  progress: number;
  pending_count: number;
}

/** 人才呀刷课：视频章节 */
export interface RenCaiYaStudyChapter {
  chapter_id: number;
  chapter_name: string;
  parent_name: string;
  progress: number;
  duration_secs: number;
}

/** 人才呀刷课：课程章节清单 */
export interface RenCaiYaStudyDetail {
  course_id: number;
  course_name: string;
  chapters: RenCaiYaStudyChapter[];
}

/** 人才呀刷课：队列单项状态 */
export interface RenCaiYaStudyItem {
  chapter_id: number;
  chapter_name: string;
  parent_name: string;
  duration_secs: number;
  progress: number;
  /** 最近一次被服务端接受的已学秒数（悬浮窗预测用） */
  learned_secs: number;
  /** 最近一次上报被服务端接受的 unix 秒；0 表示从未成功 */
  last_beat_at: number;
  status: "pending" | "running" | "done" | "failed";
  error: string | null;
}

/** 人才呀刷课：队列快照 */
export interface RenCaiYaStudyQueueSnapshot {
  uid: string;
  course_id: number;
  course_name: string;
  /** 本条队列的播放倍速（1 / 1.5 / 2），启动时定死 */
  speed: number;
  running: boolean;
  status: "running" | "done" | "stopped" | "failed";
  total: number;
  done: number;
  current: string | null;
  error: string | null;
  items: RenCaiYaStudyItem[];
}

/** 博思课程认证（学生视角，跨课程） */
export interface RenCaiYaCertification {
  task_id: number;
  task_name: string;
  course_name: string;
  /** 认证模板名称 */
  template_name: string;
  /** 认证完成时间；未完成时为 null */
  user_end_time: string | null;
  /** 发起人 */
  create_by: string;
  /** 状态码，文案查 user_task_status 字典 */
  user_task_status: string;
  /** entry.taskStatus：0=未开始 1=进行中 2=已结束 */
  task_status: string;
  score: number | null;
}

/** 认证列表的一页 */
export interface RenCaiYaCertificationPage {
  total: number;
  rows: RenCaiYaCertification[];
}

/** 字典项 */
export interface RenCaiYaStatusOption {
  value: string;
  label: string;
}

/** 课程认证目录项（平台上登记的全部认证，不是「发给我的任务」） */
export interface RenCaiYaCertCatalogItem {
  agent_id: number;
  name: string;
  introduction: string;
  icon: string;
}

/** 博思课程作业（学生视角） */
export interface RenCaiYaHomework {
  /** 学习活动 ID：作业详情用的 activityId */
  activity_id: number;
  name: string;
  /** 活动类型：1=作业 4=实验报告 5=项目报告 */
  activity_type: string;
  /** 1=进行中 2=已结束 */
  state: string;
  /** 1=待完成 2=已完成 3=未完成 4=打回 */
  work_status: string;
  /** 1=主观作业（交文件） 2=客观作业（逐题作答） */
  homework_style: string;
  start_time: string;
  end_time: string;
  score: string | null;
}

/** 主动扫描结果：一门课的待完成作业 */
export interface RenCaiYaPendingCourse {
  course_id: string;
  course_name: string;
  /** 只含未完成且可作答的客观作业 */
  items: RenCaiYaHomework[];
}

/** 主动扫描未完成作业的结果（后端逐门课串行拉取） */
export interface RenCaiYaPendingScan {
  courses: RenCaiYaPendingCourse[];
  /** 拉取失败但未中断整轮的课程，格式为「课程名: 原因」 */
  failures: string[];
  /** 扫描完成时间（unix 秒） */
  scanned_at: number;
}

/** 作业选项：order_num 是提交值，数组位置才是界面字母 A/B/C… */
export interface RenCaiYaHomeworkOption {
  order_num: number;
  content: string;
}

/** 作业里的一道客观题 */
export interface RenCaiYaHomeworkQuestion {
  question_id: number;
  /** 2=单选 3=多选 4=判断 */
  style: number;
  content: string;
  options: RenCaiYaHomeworkOption[];
}

/** 一道题的 AI 解答结果 */
export interface RenCaiYaHomeworkAnswer {
  question_id: number;
  style: number;
  content: string;
  options: RenCaiYaHomeworkOption[];
  /** AI 输出的选项字母，如 B / ACD */
  letters: string;
  /** 提交值：单选/判断为选项 order_num，多选为拼接串 */
  value: string;
  /** 选中项文本 */
  picked: string[];
}

/** 作业 AI 答题队列里一份作业的状态 */
export type HomeworkStatus = "pending" | "running" | "done" | "failed" | "stopped";

/**
 * 作业 AI 答题队列快照（`:core` 每秒发布）
 *
 * 与刷课/刷题快照并列；作业是一次性任务，`answers` 就是本轮的完整产出。
 */
export interface RenCaiYaHomeworkQueueSnapshot {
  uid: string;
  course_id: string;
  course_name: string;
  activity_id: number;
  homework_name: string;
  running: boolean;
  finished: boolean;
  status: HomeworkStatus;
  total: number;
  answered: number;
  submitted: boolean;
  ai_model: string;
  answers: RenCaiYaHomeworkAnswer[];
  /** 主观作业的当前阶段：读取附件 / AI 生成… / 上传附件 / 已提交 */
  stage: string;
  /** 已经上传成功的附件文件名（报告 docx、代码 zip） */
  files: string[];
  error: string | null;
  updated_at: number;
}

/** 监控发现的凭证问题（Cookie 过期 / token 失效） */
export interface AccountIssue {
  platform: Platform;
  uid: string;
  reason: string;
}

/** 进行中的签到通知（两平台统一结构，src-tauri/src/models.rs 对应） */
export interface SignNotice {
  /** 去重键：platform:uid:activity_id */
  key: string;
  platform: Platform;
  uid: string;
  account_name: string | null;
  course_id: string;
  activity_id: string;
  course_name: string;
  title: string;
  /** 开始时间戳(ms)，博思无时间戳时为 0 */
  sort_ms: number;
  signed: boolean;
  /** 学习通 preSign 链接 */
  url: string | null;
}

/** 卡片级视频任务点（只读扫描结果，src-tauri/src/models.rs 对应） */
export interface VideoTask {
  course_name: string;
  course_id: number;
  class_id: number;
  /** 章节节点 ID（knowledgeid） */
  chapter_id: number;
  chapter_name: string;
  /** 卡片序号（SSR 的 num 参数） */
  card_index: number;
  card_title: string;
  title: string;
  object_id: string;
  job_id: string;
  /** attachment.job：是否任务点 */
  is_job: boolean;
  /** attachment.isPassed：超星权威完成状态 */
  is_passed: boolean;
  /** 计划时长（秒） */
  duration: number;
  /** 已观看时长（毫秒） */
  play_time_ms: number;
  /** 卡片上的学习进度控制提示 */
  progress_tip: string | null;
}

/** 被人脸识别挡住的卡片 */
export interface FaceLock {
  chapter_id: number;
  chapter_name: string;
  card_index: number;
  card_title: string;
}

/** 视频任务点扫描结果：命中验证码时扫描停下，带回触发地址供在应用内手动验证 */
export interface ScanVideoOutcome {
  items: VideoTask[];
  /** 触发学习通验证码的页面地址；未触发为 null */
  captcha_url: string | null;
  /** 被人脸识别挡住的卡片 */
  face_locked: FaceLock[];
}

/** 后台扫描的实时快照：扫到一张显示一张 */
export interface VideoScanSnapshot {
  running: boolean;
  finished: boolean;
  /** 已扫描章节数 */
  current: number;
  /** 章节总数 */
  total: number;
  items: VideoTask[];
  captcha_url: string | null;
  face_locked: FaceLock[];
  error: string | null;
}

/** 应用内拍照 + 学习通官方人脸校验结果 */
export interface FaceOutcome {
  passed: boolean;
  message: string;
}

/** 代看队列里一个任务点的状态 */
export type QueueStatus =
  | "pending"
  | "running"
  | "resting"
  | "done"
  | "face_required"
  | "failed";

/** 代看队列的一张任务卡片 */
export interface StudyQueueItem {
  object_id: string;
  title: string;
  chapter_id: number;
  chapter_name: string;
  card_index: number;
  /** 视频时长（秒） */
  duration: number;
  /** 已上报到第几秒（断点续跑的起点） */
  progress: number;
  status: QueueStatus;
  error: string | null;
  /** 最近一次更新，unix 秒（进入条目、换状态都会刷新） */
  updated_at: number;
  /** 最近一次心跳被服务端接受的时间，unix 秒（0 = 从未成功） */
  last_beat_at: number;
  /** 该卡片的心跳间隔（秒），悬浮窗按它算「信任窗口」 */
  report_interval: number;
}

/**
 * 播放上报通道
 *
 * `web` = 桌面 UA + 播放页 Referer（对齐官方网页播放器）；
 * `app` = APP UA、不带 Referer（接入网页口径之前的行为）。
 * 两者互不兜底：选错就人工切回来，避免排查时分不清是哪条链路出的问题。
 */
export type ReportChannel = "web" | "app";

/** 一门课的代看队列实时快照 */
export interface StudyQueueSnapshot {
  /** 队列所属账号（悬浮窗用它停队列） */
  uid: string;
  course_id: number;
  class_id: number;
  course_name: string;
  /** 本条队列启动时选定的上报通道（运行中不可切换） */
  channel: ReportChannel;
  /** 本条队列的播放倍速（1.0 / 1.5 / 2.0），启动时定死 */
  speed: number;
  running: boolean;
  /** 全部任务点都已完成才为 true；用户中途停止不算 */
  finished: boolean;
  items: StudyQueueItem[];
  /** 正在上报的卡片下标（null = 空闲） */
  current_index: number | null;
  captcha_url: string | null;
  /** 强制休息截止时间（unix 秒），休息中才有值 */
  rest_until: number | null;
  /** 队列级阻塞原因（如今日任务点已达上限） */
  blocked_reason: string | null;
  error: string | null;
}

/** 答题任务点（章节测验 / 课后作业，src-tauri/src/models.rs 对应） */
export interface WorkTask {
  course_name: string;
  course_id: number;
  class_id: number;
  chapter_id: number;
  chapter_name: string;
  card_index: number;
  card_title: string;
  work_id: string;
  job_id: string;
  work_type: string;
}

/** 「作业/考试」列表里的一份作业（src-tauri/src/api/work.rs WorkCard 对应） */
export interface WorkCard {
  /** taskrefId：列表卡片的 data1 */
  work_id: string;
  title: string;
  /** 服务端状态：未交 / 待重做 / 待批阅 / 已交 / 已完成 */
  status: string;
  /** 服务端算好的剩余时间文案（如「剩余17小时9分钟」） */
  deadline: string;
  /** 点开作业的完整直链（mtaskmsgspecial + enc_task） */
  url: string;
}

/** 学习通作业队列里一份作业的状态 */
export type WorkStatus = "pending" | "running" | "done" | "failed" | "stopped";

/** 学习通作业队列里的一份作业 */
export interface WorkQueueItem {
  /** 列表卡片的 taskrefId */
  work_id: string;
  title: string;
  url: string;
  status: WorkStatus;
  /** 本题数（遍历后才有值） */
  questions: number;
  /** 已作答/已暂存的题数 */
  answered: number;
  /** 是否已正式提交 */
  submitted: boolean;
  error: string | null;
}

/** 学习通作业队列快照（src-tauri/src/models.rs WorkQueueSnapshot 对应） */
export interface WorkQueueSnapshot {
  uid: string;
  course_id: number;
  class_id: number;
  course_name: string;
  running: boolean;
  finished: boolean;
  items: WorkQueueItem[];
  current_index: number | null;
  ai_model: string;
  error: string | null;
  /** 本次跳过的题数：大于 0 时不自动交卷，等悬浮窗手动点提交 */
  skipped: number;
  /** 停止已发出，worker 正在当前题收尾；期间「停」按钮显示停… */
  stopping: boolean;
}

/**
 * 答题队列里一个任务点的状态
 *
 * `need_review`：**预留变体，后端当前不产出。**
 * 解析层判定「模型给了答案，但无法确定对应哪个选项」时，后端仍然把队列项置为
 * `skipped`（歧义同样没写回答案，必须走「不自动交卷」闸门，所以后端口径里它
 * 也会 `skipped_questions += 1`），再把「歧义」二字写进该项的 `error`/note。
 * 因此前端判定「待人工」的**唯一有效判据**是
 * `AnswerPad.tsx::needsReview()` 的 `skipped + error 含歧义文案` 分支；
 * 本变体只保留给类型层与着色/文案的备用通道，`src-tauri/src/models.rs` 的
 * `AnswerStatus` 只有 5 个变体（`Pending/Running/Done/Failed/Skipped`），
 * 后端已明确不新增 `NeedReview`。后来人请勿把它当成活状态去等后端推送。
 */
export type AnswerStatus =
  | "pending"
  | "running"
  | "done"
  | "failed"
  | "skipped"
  | "need_review";

/** 答题队列的一张作业卡片 */
export interface AnswerQueueItem {
  work_id: string;
  job_id: string;
  title: string;
  chapter_id: number;
  chapter_name: string;
  card_index: number;
  work_type: string;
  status: AnswerStatus;
  /** 本次扫描到的题目总数（拉到题面后才有值） */
  total: number;
  /** 已提交的题目数 */
  answered: number;
  /** 服务端回执里的分数/提示 */
  score: string | null;
  error: string | null;
  /** 进行中的临时说明（如「等待交卷」），不是错误 */
  note: string | null;
  updated_at: number;
}

/** 答题节奏：fast = 每题固定 2 秒；human = 按题量动态分配且整卷至少 1 分钟 */
export type AnswerPace = "fast" | "human";

/** 一门课的答题队列实时快照 */
export interface AnswerQueueSnapshot {
  uid: string;
  course_id: number;
  class_id: number;
  course_name: string;
  running: boolean;
  finished: boolean;
  items: AnswerQueueItem[];
  current_index: number | null;
  /** 本次队列使用的答题节奏 */
  pace: AnswerPace;
  ai_model: string;
  captcha_url: string | null;
  error: string | null;
  /**
   * 本次跳过/没写回的**题数**（是题，不是卡片）：大于 0 时不自动交卷，等悬浮窗手动点提交。
   * 口径含「歧义」——模型给了答案但无法确定选项的题同样没写回，后端也会把它加进来，
   * 所以这个数字 ≥ 界面上「待人工」的卡片数，两者单位不同，别直接对账。
   */
  skipped: number;
}

/** 问卷作答队列快照（`:core` → 主进程） */
export interface SurveyQueueSnapshot {
  uid: string;
  url: string;
  courseName: string;
  running: boolean;
  finished: boolean;
  total: number;
  answered: number;
  submitted: boolean;
  /** 本人之前已经提交过（页面给「已提交」终态），不是本次提交 */
  already: boolean;
  /** 用户中途停止：未提交 */
  stopped: boolean;
  currentIndex: number | null;
  aiModel: string;
  error: string | null;
  /** 本次跳过的题数：大于 0 时不自动提交 */
  skipped: number;
}

/** 单份问卷的云端状态（src-tauri/src/cmd_survey.rs SurveyStatus 对应） */
export interface SurveyStatus {
  url: string;
  /** 页面直接给「已提交」终态 */
  answered: boolean;
  ended: boolean;
  /** 单份判定失败的原因；限流会整轮报错，不会走到这里 */
  error: string | null;
}

/** 学生基本信息：作为全局规则注入每次主观题作答 */
export interface StudentProfile {
  name: string;
  student_id: string;
  class_name: string;
}

/** 深度思考档位（与 src-tauri/src/ai_store.rs 的 ThinkingLevel 对应） */
export type ThinkingLevel = "off" | "low" | "medium" | "high";

/** 六个作答作用域各自的档位（与 ai_store.rs 的 ThinkingScopes 对应） */
export interface ThinkingScopes {
  /** 客观题批量作答 */
  batch: ThinkingLevel;
  /** 单题客观题（题干图片/附件） */
  objective: ThinkingLevel;
  /** 主观题多轮工具循环 */
  subjective: ThinkingLevel;
  /** 审题：判断交付形态 */
  classify: ThinkingLevel;
  /** 客观题复核 */
  recheck: ThinkingLevel;
  /** 主观题自检 */
  review: ThinkingLevel;
}

export type ModelKind = "llm" | "embedding" | "rerank";

export interface ModelCaps {
  text: boolean;
  image: boolean;
  audio: boolean;
  video: boolean;
}

export type Role =
  | "solver-control"
  | "solver-worker"
  | "research"
  | "research-embedding"
  | "research-rerank"
  | "interview-coordinator"
  | "interview-answerer";

export interface SharedLlm {
  enabled: boolean;
  source: Role;
}

export interface SharedLlmSet {
  solver: SharedLlm;
  interview: SharedLlm;
}

export interface AiModelView {
  id: string;
  kind: ModelKind;
  builtin: boolean;
  provider: string;
  provider_name: string;
  base_url: string;
  key_url: string;
  model_id: string;
  display_name: string;
  key_masked: string;
  has_key: boolean;
  caps: ModelCaps;
  context_window: number;
  tested_at: string;
  created_at: string;
  used_by: Role[];
}

export interface RoleStatusView {
  assigned: string | null;
  effective: string | null;
  ready: boolean;
  missing_caps: string[];
  reason: string;
}

export interface ToolToggles {
  solver?: string[] | null;
  research?: string[] | null;
  interview?: string[] | null;
}

export interface PresetModel {
  label: string;
  id: string;
  kind: ModelKind;
  image: boolean;
  audio: boolean;
  video: boolean;
  context_window: number;
  hint: string;
}

export interface PresetProvider {
  id: string;
  name: string;
  short: string;
  note: string;
  base_url: string;
  key_url: string;
  models: PresetModel[];
}

export interface ProbeCheck {
  cap: string;
  label: string;
  ok: boolean;
  ms: number;
  message: string;
}

export interface ProbeOutcome {
  probe_id: string;
  caps: ModelCaps;
  checks: ProbeCheck[];
  duration_ms: number;
  ok: boolean;
  summary: string;
}

export interface AddAiModelResult {
  view: AiConfigView;
  id: string;
}

export interface RecheckResult {
  view: AiConfigView;
  result: ProbeOutcome;
}

export interface ToolkitCatalogItem {
  name: string;
  group: string;
  description: string;
  default_on: { solver: boolean; research: boolean; interview: boolean };
}

/** AI 配置展示视图（API Key 永远不完整回传） */
export interface AiConfigView {
  configured: boolean;
  api_key_masked: string;
  base_url: string;
  model: string;
  thinking_scopes: ThinkingScopes;
  student: StudentProfile;
  tool_toggles: ToolToggles;
  models: AiModelView[];
  role_models: Record<Role, string | null>;
  shared_llm: SharedLlmSet;
  role_status: Record<Role, RoleStatusView>;
}

/* ---------- 青签用户账号（与 src-tauri/src/user_auth.rs 对应） ---------- */

/** Moonlight 用户库里的用户信息 */
export interface AuthUser {
  id: number;
  username: string;
  email: string;
  avatar: string;
}

/** 登录态：local 快照存在且令牌可用时才 loggedIn */
export interface AuthStatus {
  loggedIn: boolean;
  user: AuthUser | null;
}

/* ---------- 智能体工具产物（src-tauri/src/tools/ 对应） ---------- */

/** Markdown → Word 的产物信息 */
export interface DocxReport {
  /** 产物绝对路径，提交环节按路径上传 */
  path: string;
  bytes: number;
  paragraphs: number;
  images: number;
  chars: number;
}

/** HTML 渲染成 PNG 后的产物信息 */
export interface PngReport {
  path: string;
  bytes: number;
  width: number;
  height: number;
}

/* ---------- 远程面试助手（src-tauri/src/interview.rs 对应） ---------- */

export interface InterviewStatus {
  /** 助手是否运行中（悬浮窗存在） */
  active: boolean;
  /** 主窗口当前是否可见 */
  consoleVisible: boolean;
  /** 防录屏实际生效的模式：exclude / black / off */
  captureGuard: string;
  /** 开关偏好：悬浮窗没开时实际模式是 off，但仍要记住用户想开还是想关 */
  captureGuardPref: boolean;
}

/* ---------- 悬浮窗内容（结构化块，供后续面试助手智能体下发） ---------- */

export type OverlayBlock =
  | { kind: "heading"; text: string }
  | { kind: "text"; text: string }
  | { kind: "bullets"; items: string[] }
  | { kind: "code"; lang?: string | null; text: string }
  | { kind: "divider" };

export interface OverlayContent {
  title?: string | null;
  /** jade | amber | cinnabar */
  accent?: string | null;
  blocks: OverlayBlock[];
}

/* ---------- 面试助手 · 双智能体（src-tauri/src/interview_agent/ 对应） ---------- */

/** output = 扬声器（环回源，考官）；input = 麦克风（考生） */
export type AudioDirection = "output" | "input";
/** loopback = 电脑播放的声音；microphone = 本机麦克风 */
export type AudioSource = "loopback" | "microphone";

export interface AudioDeviceInfo {
  name: string;
  isDefault: boolean;
}

/** 一路采集通道的运行时状态 */
export interface IaStreamStatus {
  source: AudioSource;
  /** interviewer（环回 = 考官）/ candidate（麦克风 = 考生） */
  role: string;
  /** 实际打开的设备名 */
  device: string;
  /** 0–1000 电平，全 0 = 数字静音 */
  level: number;
  packets: number;
}

export interface IaStatus {
  running: boolean;
  /** 本次会话是否启用了回声消除 */
  aec: boolean;
  /** 会话累计秒数 */
  seconds: number;
  /** 主控：listening 听语音 / analyzing 意图分析 / idle 空闲 */
  coordinatorState: "listening" | "analyzing" | "idle";
  /** 面试者：answering 作答中 / idle 空闲 */
  answererState: "idle" | "answering";
  streams: IaStreamStatus[];
  /** 会话级失败原因，成功后清空 */
  error: string | null;
}

/** ia_stop 返回的会话小结 */
export interface IaSummary {
  seconds: number;
}

export interface IaStartRequest {
  outputDevice?: string | null;
  inputDevice?: string | null;
  /** 回声消除，默认开启 */
  aec?: boolean;
}

/** 哪个智能体：主控（听语音、判意图）/ 面试者（作答） */
export type AgentKind = "coordinator" | "answerer";

/** 单个智能体的模型配置视图（API Key 永不回传） */
export interface AgentConfigView {
  baseUrl: string;
  model: string;
  configured: boolean;
}

export interface IaConfigView {
  coordinator: AgentConfigView;
  answerer: AgentConfigView;
}

/** 主上下文里的一条记录 */
export interface ContextEntry {
  id: number;
  role: "interviewer" | "candidate" | "note";
  /** partial / chat / question / answer / note */
  kind: string;
  /** 本地时间 HH:MM:SS */
  at: string;
  text: string;
}

/** 悬浮窗上的一轮问答 */
export interface AnswerFlow {
  /** 本地时间 HH:MM:SS */
  at: string;
  /** 主控判定的题目摘要 */
  question: string;
  /** 面试者的回答 */
  answer: string;
}

/** 作答草稿：面试者模型还在流式生成时的增量内容 */
export interface AnswerPartial {
  /** 主控判定的问题摘要 */
  question: string;
  /** 已生成的部分回答（空串 = 刚开跑） */
  text: string;
}

/* ---------- 校园手写稿（与 src-tauri/src/cmd_xiaoyuan.rs 对应） ---------- */

/** 解析产物中的一页：尺寸（pt）与文本行数 */
export interface XiaoyuanPageInfo {
  page: number;
  width_pt: number;
  height_pt: number;
  lines: number;
}

/** 解析产物：bundle 目录 + 源 PDF + 每页信息 */
export interface XiaoyuanBundle {
  bundle_dir: string;
  pdf_path: string;
  source: string;
  pages: XiaoyuanPageInfo[];
}

/** 一页的框选表；rects 为 PDF 点坐标 [x0, y0, x1, y1] */
export interface XiaoyuanPageRects {
  page: number;
  rects: [number, number, number, number][];
}

/** 转换结果 */
export interface XiaoyuanConvertResult {
  output_pdf: string;
  pages: number;
  handwritten_lines: number;
  kept_lines: number;
  full_document: boolean;
  /** 无骨架/无匹配笔画而留白的字数（去重） */
  missing_chars: number;
  /** 实际叠加的涂改次数 */
  noise_marks: number;
}

/** 悬浮窗动作流的一行（来自主控或做题智能体） */
export interface OverlayActivityLine {
  kind: string;
  text: string;
  at: number;
  stream?: boolean;
}

/** 对话流的一块：正文段落 / 思考 / 工具签 / 参数 / 回执 / 轮次 / 过程提示 */
export interface OverlayActivityBlock {
  kind: "text" | "think" | "note" | "args" | "result";
  text: string;
  /** 抬头信息：args/result 块的工具名 */
  meta?: string;
  /** 正文/思考块是否仍在流式生长 */
  stream?: boolean;
  /** 说话的是谁：agent=做题智能体（默认，无印），ctrl=主控判断点（带「控」印） */
  src?: "agent" | "ctrl";
}

/** 悬浮窗当前动作与对话流 */
export interface OverlayActivity {
  lines: OverlayActivityLine[];
  blocks: OverlayActivityBlock[];
}

/** 网页答题任务的在跑状态（PC 悬浮窗的「网页答题」卡；非队列，单独一路） */
export interface WebAnswerTask {
  /** 卡片标题：页面识别完成后是「网页答题 · <页面标题>」 */
  title: string;
  running: boolean;
}

/* ---------- 科研助手（与 src-tauri/src/research/ 对应） ---------- */

/** 科研助手配置视图：模型统一走模型库，这里只有学术平台开关 */
export interface ResearchConfigView {
  sources: string[];
}

/** 智能体推到前端的事件（research_chat 的 Channel 载荷） */
export type ResearchEvent =
  | { type: "Round"; round: number }
  | {
      type: "Context";
      round: number;
      /** 当前科研阶段：规划/检索/扩展与筛选/综合与验证 */
      stage: string;
      tool_calls: number;
      tokens_est: number;
      budget_tokens: number;
      model_context_window: number;
      compressed: number;
      dropped: number;
    }
  | { type: "Token"; text: string }
  /** 重新附着运行中的会话：当前轮次与未落盘的流式正文 */
  | { type: "Attached"; round: number; streaming: string }
  | { type: "ToolCall"; name: string; brief: string }
  | { type: "ToolResult"; name: string; brief: string; ok: boolean }
  /** 模型在调工具间隙写给用户的叙述（行动说明 / 阶段小结 / 反思） */
  | { type: "Note"; round: number; text: string }
  /** 项目沙箱：一个工具调用等待用户放行（审批卡） */
  | { type: "Approval"; id: string; name: string; brief: string }
  | { type: "Citations"; references: unknown[] }
  | { type: "Key"; note: string; title: string }
  | { type: "Done"; summary: ResearchSummary }
  | { type: "Error"; message: string };

/** 收工摘要（Done 事件 / 会话落盘的 summary） */
export interface ResearchSummary {
  need: string;
  rounds: number;
  /** 会话因连续停滞而停止时的说明；正常收工为 null */
  stopped_reason: string | null;
  stats: {
    total: number;
    by_source: Record<string, number>;
    year_range: [number | undefined, number | undefined];
    chinese_titles: number;
    chinese_query_done: boolean;
    queries: number;
    rounds: number;
  };
  queries: string[];
  wall_secs: number;
  error?: string | null;
}

/** 文献条目（会话文献池 / 检索结果） */
export interface ResearchPaper {
  title: string;
  authors?: string[];
  year?: string;
  abstract_text?: string;
  doi?: string;
  pub_ref?: string;
  source?: string;
  pdf_url?: string;
  journal?: string;
  citations?: number;
  sig?: string;
}

/** 会话侧栏条目 */
export interface ResearchSessionMeta {
  id: string;
  title: string;
  pinned: boolean;
  updated_at: number;
}

/** 会话回放事件（research_get_session 返回的 jsonl 行） */
export interface ResearchSessionEvent {
  t: "meta" | "answer" | "tool" | "notice" | "done" | "note";
  need?: string;
  text?: string;
  name?: string;
  args?: string;
  result?: unknown;
  summary?: ResearchSummary;
}

/** 工程文件夹条目（文件树懒加载节点） */
export interface ResearchFsEntry {
  name: string;
  is_dir: boolean;
  bytes: number;
  modified: number;
}

/** 热安装模块状态（mod_status 返回的每张卡片） */
export interface ResearchModStatus {
  name: string;
  title: string;
  latest_version: string;
  installed: boolean;
  installed_version: string | null;
  size_hint_mb: number;
}

/** 模块安装过程事件（research_mod_install 的 Channel 载荷） */
export type ResearchModEvent =
  | { type: "Stage"; stage: string }
  | { type: "Progress"; received: number; total: number | null }
  | { type: "Log"; line: string; ts_ms: number }
  | { type: "Done"; version: string }
  | { type: "Error"; message: string };

/* ---------- 防广告守卫（安卓端） ---------- */

/** 单个 App 的命中统计（只记次数，不记屏幕内容） */
export interface AdGuardPackageStats {
  clicked: number;
  failed: number;
}

/** 本机累计统计 */
export interface AdGuardStats {
  clicked: number;
  failed: number;
  /** 节点树为空（Flutter / 游戏引擎）的次数 */
  emptyTree: number;
  /** 摇一摇跳转后回退的次数（P3 才启用） */
  jumpBack: number;
  /** 最近一次动作时间（unix 毫秒），0 表示还没有动作 */
  lastAt: number;
  byPackage: Record<string, AdGuardPackageStats>;
}

/** 防广告守卫快照：用户开关 + 系统绑定状态 + 统计 */
export interface AdGuardSnapshot {
  /** 用户是否开启（系统未授权时也会是 true，用来显示「等待系统授权」） */
  enabled: boolean;
  /** 系统是否真的绑定了无障碍服务 */
  serviceEnabled: boolean;
  shakeGuard: boolean;
  /** 内置规则版本，便于排查规则是否随包更新 */
  rulesVersion: string;
  stats: AdGuardStats;
}
