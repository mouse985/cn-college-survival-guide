import { Channel, invoke } from "@tauri-apps/api/core";
import type {
  AccountInfo,
  AccountIssue,
  AiConfigView,
  AnswerQueueSnapshot,
  AuthStatus,
  CampusRunPoint,
  CampusRunStatus,
  Course,
  CourseScan,
  DirectSignOutcome,
  DocxReport,
  FaceOutcome,
  MockStatus,
  PngReport,
  QuizPreview,
  QuizQueueSnapshot,
  QuizStatusQuery,
  QuizStatusView,
  RenCaiYaCertCatalogItem,
  RenCaiYaCertificationPage,
  RenCaiYaCourse,
  RenCaiYaCourseDetail,
  RenCaiYaHomework,
  RenCaiYaHomeworkQueueSnapshot,
  RenCaiYaPendingScan,
  RenCaiYaStatusOption,
  RenCaiYaStudyCourse,
  RenCaiYaStudyDetail,
  RenCaiYaStudyQueueSnapshot,
  AnswerPace,
  ReportChannel,
  ScanProgress,
  SignNotice,
  SignScanOutcome,
  StudyQueueSnapshot,
  SurveyQueueSnapshot,
  SurveyStatus,
  SystemLocationReport,
  VideoScanSnapshot,
  VideoTask,
  WorkScanEvent,
  WorkTask,
  WorkCard,
  WorkQueueSnapshot,
  ThinkingScopes,
  OverlayActivity,
  InterviewStatus,
  OverlayContent,
  AudioDeviceInfo,
  AudioDirection,
  AgentKind,
  AnswerFlow,
  ContextEntry,
  IaConfigView,
  IaStartRequest,
  IaStatus,
  IaSummary,
  XiaoyuanBundle,
  XiaoyuanConvertResult,
  XiaoyuanPageRects,
} from "./types";

/**
 * 当前是否跑在 Android 客户端。
 *
 * 定位/校园跑的能力边界由平台决定：Android 能注入系统定位，桌面端只能
 * 覆盖青签内置浏览器。页面文案与入口都按这个判断分流，不猜后端能力。
 */
export function isAndroidClient(): boolean {
  return navigator.userAgent.includes("Android");
}

/** 学习通：手机号 + 密码走官方网页登录 */
export async function webLogin(uname: string, password: string): Promise<AccountInfo> {
  return invoke<AccountInfo>("web_login", { uname, password });
}

/** 删除学习通账号的本地凭证 */
export async function logoutAccount(uid: string): Promise<void> {
  return invoke("logout_account", { uid });
}

export async function listAccounts(): Promise<AccountInfo[]> {
  return invoke<AccountInfo[]>("list_accounts");
}

/** 用系统浏览器打开外部链接（帮助页、政策页等展示型链接） */
export async function openExternalLink(url: string): Promise<void> {
  return invoke("open_external_link", { url });
}

export async function getCourses(uid: string): Promise<Course[]> {
  return invoke<Course[]>("get_courses", { uid });
}

/**
 * 单门课程扫描：签到详情 + 任务条目
 *
 * 一次活动列表（网页版 activelist 优先，失败回落原生通道）+ 每个进行中签到的
 * presign，签到分栏与任务分栏共用这一份结果。
 * 结果在 Rust 侧缓存 30 秒；`force=true` 只给手动「重新扫描」用，绕过缓存。
 */
export function scanCourse(
  uid: string,
  course: Course,
  force = false,
): Promise<CourseScan> {
  return invoke<CourseScan>("scan_course", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
    courseName: course.name,
    force,
  });
}

/**
 * 随堂练习：启动 `:core` 的作答队列
 *
 * 后端逐题作答并自动提交；进度从 `getQuizQueue` 轮询快照。
 * 提交不可撤销，调用方必须先二次确认。
 */
export function startQuizQueue(
  uid: string,
  courseId: number,
  classId: number,
  activeId: number,
  url: string,
  courseName: string,
): Promise<QuizQueueSnapshot> {
  return invoke<QuizQueueSnapshot>("start_quiz_queue", {
    uid,
    courseId,
    classId,
    activeId,
    url,
    courseName,
  });
}

/** 停止随堂练习：worker 在题目之间收尾，本轮不提交 */
export function stopQuizQueue(
  uid: string,
  courseId: number,
  classId: number,
  activeId: number,
): Promise<QuizQueueSnapshot | null> {
  return invoke<QuizQueueSnapshot | null>("stop_quiz_queue", {
    uid,
    courseId,
    classId,
    activeId,
  });
}

/** 读取随堂练习队列快照（没有该队列时 null） */
export function getQuizQueue(
  uid: string,
  courseId: number,
  classId: number,
  activeId: number,
): Promise<QuizQueueSnapshot | null> {
  return invoke<QuizQueueSnapshot | null>("get_quiz_queue", {
    uid,
    courseId,
    classId,
    activeId,
  });
}

/** 手动获取题目：只读页面并解析，不调用模型、不提交 */
export function previewQuiz(
  uid: string,
  classId: number,
  activeId: number,
  url: string,
): Promise<QuizPreview> {
  return invoke<QuizPreview>("preview_quiz", { uid, classId, activeId, url });
}

/**
 * 同步一组随堂练习的「本人是否已提交」
 *
 * 后端逐份读页面，串行 + 350ms 间隔；进入页面时调用一次。
 */
export function quizStatus(
  uid: string,
  classId: number,
  items: QuizStatusQuery[],
): Promise<QuizStatusView[]> {
  return invoke<QuizStatusView[]>("quiz_status", { uid, classId, items });
}

/** 启动后台扫描（同一门课默认复用已有结果，force=true 重新扫描） */
export function startVideoScan(
  uid: string,
  course: Course,
  force = false,
): Promise<VideoScanSnapshot> {
  return invoke<VideoScanSnapshot>("start_video_scan", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
    cpi: course.cpi,
    courseName: course.name,
    force,
  });
}

/** 读取后台扫描的当前快照（不存在时 null） */
export function getVideoScan(uid: string, course: Course): Promise<VideoScanSnapshot | null> {
  return invoke<VideoScanSnapshot | null>("get_video_scan", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
  });
}

/** 完成后把该任务点从后台快照里移除，避免轮询又把它刷回来 */
export async function markVideoDone(
  uid: string,
  course: Course,
  task: VideoTask,
): Promise<void> {
  return invoke("mark_video_done", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
    chapterId: task.chapter_id,
    cardIndex: task.card_index,
    objectId: task.object_id,
  });
}

/** 打开学习通验证码页手动验证，验证后由后端同步最新 Cookie */
export async function openCaptcha(uid: string, url: string): Promise<void> {
  return invoke("open_captcha", { uid, url });
}

/** 启动（或复用）某门课的代看队列：后端串行按真实心跳上报，前端轮询快照 */
export async function startStudyQueue(
  uid: string,
  course: Course,
  channel: ReportChannel,
  speed: number,
): Promise<StudyQueueSnapshot> {
  return invoke<StudyQueueSnapshot>("start_study_queue", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
    cpi: course.cpi,
    courseName: course.name,
    channel,
    speed,
  });
}

/** 读取代看队列当前快照（该课程还没有队列时返回 null） */
export async function getStudyQueue(
  uid: string,
  course: Course,
): Promise<StudyQueueSnapshot | null> {
  return invoke<StudyQueueSnapshot | null>("get_study_queue", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
  });
}

/** 停止代看：worker 在 1 秒内收尾，已上报的进度保留 */
export async function stopStudyQueue(
  uid: string,
  course: Pick<Course, "course_id" | "class_id">,
): Promise<StudyQueueSnapshot | null> {
  return invoke<StudyQueueSnapshot | null>("stop_study_queue", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
  });
}

/** 全部代看队列快照（软件内悬浮窗轮询，不依赖当前打开的是哪门课） */
export function listStudyQueues(): Promise<StudyQueueSnapshot[]> {
  return invoke<StudyQueueSnapshot[]>("list_study_queues");
}

/**
 * 自动扫描某门课的「作业/考试」列表
 *
 * 后端先打开课程页，从页面里找到「作业」入口（自带 enc/openc），
 * 再逐份取 standardEnc 拼出可作答的直链。切课程不需要重新配置。
 */
export function scanCourseWorks(uid: string, course: Course): Promise<WorkCard[]> {
  return invoke<WorkCard[]>("scan_course_works", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
    cpi: course.cpi,
  });
}

/**
 * 逐份判定问卷的提交状态
 *
 * 活动列表不返回「本人已答」，只能逐份拉问卷页判定：串行 + 每份间隔 400ms。
 * 限流是账号级状态，会让整轮命令报错；单份解析失败记在该条的 `error` 里。
 */
export function surveyStatus(uid: string, urls: string[]): Promise<SurveyStatus[]> {
  return invoke<SurveyStatus[]>("survey_status", { uid, urls });
}

/**
 * 问卷：启动 `:core` 的作答队列（提交不可撤销）
 *
 * 进度从 `getSurveyQueue` 轮询快照；任何一题失败都会中止，不交半份问卷。
 */
export function startSurveyQueue(
  uid: string,
  url: string,
  courseName: string,
): Promise<SurveyQueueSnapshot> {
  return invoke<SurveyQueueSnapshot>("start_survey_queue", {
    uid,
    url,
    courseName,
  });
}

/** 停止问卷作答：worker 在题目之间收尾，本轮不提交 */
export function stopSurveyQueue(
  uid: string,
  url: string,
): Promise<SurveyQueueSnapshot | null> {
  return invoke<SurveyQueueSnapshot | null>("stop_survey_queue", { uid, url });
}

/** 读取问卷队列快照（没有该队列时 null） */
export function getSurveyQueue(
  uid: string,
  url: string,
): Promise<SurveyQueueSnapshot | null> {
  return invoke<SurveyQueueSnapshot | null>("get_survey_queue", { uid, url });
}

/**
 * 启动学习通「作业/考试」作答队列
 *
 * 取题、逐题问模型、逐题提交都在 `:core` 里跑：划掉最近任务也不会中断，
 * 悬浮窗会显示进度。**提交不可撤销**，调用方必须先做二次确认。
 */
export function startWorkQueue(
  uid: string,
  course: Course,
  works: WorkCard[],
): Promise<WorkQueueSnapshot> {
  return invoke<WorkQueueSnapshot>("start_work_queue", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
    courseName: course.name,
    works,
  });
}

/** 读某门课的作业队列快照（没启动过则返回 null） */
export function getWorkQueue(
  uid: string,
  course: Pick<Course, "course_id" | "class_id">,
): Promise<WorkQueueSnapshot | null> {
  return invoke<WorkQueueSnapshot | null>("get_work_queue", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
  });
}

/** 停止作业队列：worker 在题目之间收尾，已暂存的题保留 */
export function stopWorkQueue(
  uid: string,
  course: Pick<Course, "course_id" | "class_id">,
): Promise<WorkQueueSnapshot | null> {
  return invoke<WorkQueueSnapshot | null>("stop_work_queue", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
  });
}

/** 全部作业队列快照（悬浮窗用） */
export function listWorkQueues(): Promise<WorkQueueSnapshot[]> {
  return invoke<WorkQueueSnapshot[]>("list_work_queues");
}

/**
 * 扫描某门课的全部答题任务点（章节测验 / 课后作业）。
 *
 * 只读课程页面，不产生作答行为，所以放在主进程执行；用户确认列表后再启动队列。
 * 每扫完一章就通过 Channel 推一次「进度 + 本章任务点」，界面可以边扫边显示，
 * 不用等整门课扫完。
 */
export function scanWorkTasks(
  uid: string,
  course: Course,
  onProgress: (event: WorkScanEvent) => void,
): Promise<WorkTask[]> {
  const ch = new Channel<WorkScanEvent>();
  ch.onmessage = onProgress;
  return invoke<WorkTask[]>("scan_work_tasks", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
    cpi: course.cpi,
    courseName: course.name,
    onProgress: ch,
  });
}

/** 启动（或复用）某门课的答题队列；同一账号与刷课互斥，冲突时后端直接报错 */
export function startAnswerQueue(
  uid: string,
  course: Course,
  pace: AnswerPace,
  tasks: WorkTask[],
): Promise<AnswerQueueSnapshot> {
  return invoke<AnswerQueueSnapshot>("start_answer_queue", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
    cpi: course.cpi,
    courseName: course.name,
    pace,
    tasks,
  });
}

/** 读答题队列当前快照（该课程还没有队列时返回 null） */
export function getAnswerQueue(
  uid: string,
  course: Pick<Course, "course_id" | "class_id">,
): Promise<AnswerQueueSnapshot | null> {
  return invoke<AnswerQueueSnapshot | null>("get_answer_queue", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
  });
}

/** 停止答题：worker 在当前题结束后收尾，已交卷的任务点保留 */
export function stopAnswerQueue(
  uid: string,
  course: Pick<Course, "course_id" | "class_id">,
): Promise<AnswerQueueSnapshot | null> {
  return invoke<AnswerQueueSnapshot | null>("stop_answer_queue", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
  });
}

/** 全部答题队列快照 */
export function listAnswerQueues(): Promise<AnswerQueueSnapshot[]> {
  return invoke<AnswerQueueSnapshot[]>("list_answer_queues");
}

/** 读取 AI 配置（API Key 只返回脱敏串） */
export function getAiConfig(): Promise<AiConfigView> {
  return invoke<AiConfigView>("get_ai_config");
}

/** 保存 AI 配置；空 Key 直接报错，不做静默降级 */
export function saveAiConfig(
  apiKey: string,
  baseUrl: string,
  model: string,
): Promise<AiConfigView> {
  return invoke<AiConfigView>("save_ai_config", { apiKey, baseUrl, model });
}

/**
 * 保存六个作用域的深度思考档位：单独入口，改档位不需要重填 Key
 *
 * 链路：本命令 → `ai_store` 落盘 → 智能体按配置指纹重建，下一题生效。
 * 各作用域互不影响：批量客观题开高会显著变慢、变贵；审题默认关闭，
 * 因为它只有 48~64 token 输出预算，开思考会让正文为空。
 *
 * 「档位是否被网关降级」**已定：后端不提供字段**。降级只在 diag 里落
 * `ai.thinking.fallback` 事件（`base_url` + `model`），没有任何回传通道，
 * 前端永远拿不到「本次实际是否思考」，界面也不做降级提示。
 */
export function saveAiThinkingScopes(
  scopes: ThinkingScopes,
): Promise<AiConfigView> {
  return invoke<AiConfigView>("save_ai_thinking_scopes", { scopes });
}

/** 查询 DeepSeek 余额（用来验证 Key 是否有效） */
export function checkAiBalance(): Promise<string> {
  return invoke<string>("check_ai_balance");
}

/** 桌面端软件内悬浮窗：读取智能体动作与流式正文 */
export function getOverlayActivity(): Promise<OverlayActivity> {
  return invoke<OverlayActivity>("get_overlay_activity");
}

/**
 * 手动把主窗口收进系统托盘（桌面端）
 *
 * 任务继续在后台跑，托盘菜单里可以再唤回窗口。安卓为空实现。
 */
export function hideToTray(): Promise<void> {
  return invoke<void>("hide_to_tray");
}

/** PC 答题悬浮窗：任务是否还在跑（与 Rust 对账同源，收口前自查） */
export function watchTasksRunning(): Promise<boolean> {
  return invoke<boolean>("watch_tasks_running");
}

/** PC 答题悬浮窗：任务全部结束后由悬浮窗自己关掉窗口（任务在跑时 Rust 会拒绝） */
export function watchOverlayClose(): Promise<void> {
  return invoke<void>("watch_overlay_close");
}

/** 保存学生基本信息：作为全局作答规则，改它不需要重填 Key */
export function saveStudentProfile(
  name: string,
  studentId: string,
  className: string,
): Promise<AiConfigView> {
  return invoke<AiConfigView>("save_student_profile", {
    name,
    studentId,
    className,
  });
}

/** 是否已授予系统悬浮窗权限（Android「显示在其他应用上层」） */
export function studyOverlayStatus(): Promise<boolean> {
  return invoke<boolean>("study_overlay_status");
}

/** 跳系统设置页申请悬浮窗权限；回到应用后需重新查一次状态 */
export async function openStudyOverlaySettings(): Promise<void> {
  return invoke("open_study_overlay_settings");
}

/** 停止全部代看队列（悬浮窗上的「停止」最终也走这条链路收尾） */
export async function stopStudyOverlay(): Promise<void> {
  return invoke("stop_study_overlay");
}

/** 启动自检的权限项 */
export type PermissionKind =
  | "overlay"
  | "battery"
  | "notification"
  | "autostart"
  | "backgroundPopup";

/**
 * 权限状态三态。
 *
 * `unknown` 不是「未授权」，而是**系统没有查询接口**：MIUI 的自启动、后台弹出界面
 * 都属于这一类，只能引导用户去设置页手动改，应用无法验证。
 */
export type PermissionState = "granted" | "denied" | "unknown";

export type PermissionSnapshot = Record<PermissionKind, PermissionState>;

/** 一次性读取所有保活相关权限的当前状态 */
export function permissionSnapshot(): Promise<PermissionSnapshot> {
  return invoke<PermissionSnapshot>("permission_snapshot");
}

/** 打开某一项权限对应的系统设置页 */
export function permissionRequest(kind: PermissionKind): Promise<void> {
  return invoke("permission_request", { kind });
}

/** 应用内拍照后提交学习通官方人脸校验（成功后该章节人脸锁解除） */
export async function collectFace(
  uid: string,
  course: Course,
  chapterId: number,
  imageBase64: string,
): Promise<FaceOutcome> {
  return invoke<FaceOutcome>("collect_face", {
    uid,
    courseId: course.course_id,
    classId: course.class_id,
    cpi: course.cpi,
    chapterId,
    imageBase64,
  });
}

/**
 * 扫描某账号全部课程，一次遍历同时找位置签到与手势签到（进度经 Channel 实时推送）
 *
 * 两类签到共用同一个数据源，合并成一次遍历后请求量减半；
 * 命中服务端限流时整个调用会报错（「请求被限流」），不会静默返回空列表。
 */
export function scanSignActivities(
  uid: string,
  onProgress: (p: ScanProgress) => void,
): Promise<SignScanOutcome> {
  const ch = new Channel<ScanProgress>();
  ch.onmessage = onProgress;
  return invoke<SignScanOutcome>("scan_sign_activities", {
    uid,
    onProgress: ch,
  });
}

/**
 * 在内置浏览器中打开外部网页（原生独立页面，带返回/刷新/关闭）
 *
 * 不能直接用 `<a href>`：安卓端只有一个主 WebView，外部站点会把它顶掉，
 * 返回键监听器随页面一起失效，用户会被困在网页里回不到青签。
 */
export function openWebPage(url: string): Promise<void> {
  return invoke("open_web_page", { url });
}

/**
 * 打开青签内置浏览器（默认必应）
 *
 * 与 `openWebPage` 不是一个入口：这个窗口一定挂启动脚本与广告拦截，
 * 页面里常驻「AI 答题」按钮，地址栏输入域名或搜索词都能直达。
 */
export function openBrowser(url = ""): Promise<void> {
  return invoke("open_browser", { url });
}

/**
 * 位置签到「网络直发」：坐标直接写进签到报文，不经过系统定位
 *
 * 与 `startLocationSync`（写系统定位、由学习通 App 提交）是两条独立路径：
 * 那条会被系统打上 `isMock` 并被平台识别为虚拟定位，这条只发一次 HTTP，
 * 报文里没有定位来源标记。两条互不影响，可以同时开着。
 */
export function signLocationDirect(
  uid: string,
  activeId: number,
  courseId: number,
  classId: number,
  lat: number,
  lng: number,
  address: string,
  fromGcj02: boolean,
  /** >0 = 等待认证模式：人先去学习通做人机验证/人脸，青签每秒敲一次，先到先算 */
  waitSecs?: number,
): Promise<DirectSignOutcome> {
  return invoke<DirectSignOutcome>("sign_location_direct", {
    uid,
    activeId,
    courseId,
    classId,
    lat,
    lng,
    address,
    fromGcj02,
    waitSecs: waitSecs ?? null,
  });
}

/** 开启教师位置同步（mock GPS 注入） */
export function startLocationSync(activeId: number): Promise<void> {
  return invoke("start_location_sync", { activeId });
}

/** 开启手动位置同步（GCJ02 输入，Rust 端转 WGS84 后注入） */
export function startManualLocationSync(lat: number, lng: number): Promise<void> {
  return invoke("start_manual_location_sync", { lat, lng });
}

/** 逆地理编码：GCJ02 坐标 → 地址文本 */
export function reverseGeocode(lat: number, lng: number): Promise<string> {
  return invoke("reverse_geocode", { lat, lng });
}

/** 取一次自身真实定位（返回 GCJ02；注入进行中会报错） */
export function locateSelf(): Promise<{ lat: number; lng: number }> {
  return invoke("locate_self");
}

/** WGS84 → GCJ02（教师位置等存储坐标上地图显示用） */
export function toGCJ02(lat: number, lng: number): Promise<{ lat: number; lng: number }> {
  return invoke("to_gcj02", { lat, lng });
}

/** 关闭教师位置同步（GPS 恢复真实） */
export function stopLocationSync(): Promise<void> {
  return invoke("stop_location_sync");
}

/** mock GPS 当前状态 */
export function mockLocationStatus(): Promise<MockStatus> {
  return invoke<MockStatus>("mock_location_status");
}

/** 系统级定位能力探测：MSIX 身份 / runFullTrust / LAF 是否解锁 */
export function systemLocationProbe(): Promise<SystemLocationReport> {
  return invoke<SystemLocationReport>("system_location_probe");
}

/** 以管理员身份重新探测（UAC 提权通道） */
export function systemLocationElevateProbe(): Promise<SystemLocationReport> {
  return invoke<SystemLocationReport>("system_location_elevate_probe");
}

/** 开启校园跑：GCJ02 折线 + 速度定义域（m/s），Rust 端转 WGS84 后注入 */
export function startCampusRun(
  path: CampusRunPoint[],
  minSpeed: number,
  maxSpeed: number,
): Promise<void> {
  return invoke("start_campus_run", { path, minSpeed, maxSpeed });
}

/** 暂停校园跑（坐标停在原地，注入不中断） */
export function pauseCampusRun(): Promise<void> {
  return invoke("pause_campus_run");
}

/** 继续校园跑 */
export function resumeCampusRun(): Promise<void> {
  return invoke("resume_campus_run");
}

/** 校园跑实时状态（坐标 GCJ02） */
export function campusRunStatus(): Promise<CampusRunStatus> {
  return invoke<CampusRunStatus>("campus_run_status");
}

/** 博思账号列表 */
export function listRenCaiYaAccounts(): Promise<AccountInfo[]> {
  return invoke<AccountInfo[]>("list_rencaiya_accounts");
}

/** 打开博思原始网页登录，成功后自动抓 Cookie 并关闭网页 */
export function addRenCaiYaAccount(): Promise<AccountInfo> {
  return invoke<AccountInfo>("add_rencaiya_account");
}

/** 删除博思账号的本地凭证 */
export function logoutRenCaiYaAccount(uid: string): Promise<void> {
  return invoke("logout_rencaiya_account", { uid });
}

/** 博思账号的课程列表 */
export function getRenCaiYaCourses(uid: string): Promise<RenCaiYaCourse[]> {
  return invoke<RenCaiYaCourse[]>("get_rencaiya_courses", { uid });
}

/** 人才呀刷课：扫描该用户需要刷的视频课 */
export function scanRenCaiYaStudyCourses(
  uid: string,
): Promise<RenCaiYaStudyCourse[]> {
  return invoke<RenCaiYaStudyCourse[]>("scan_rencaiya_study_courses", { uid });
}

/** 人才呀刷课：课程章节清单 */
export function getRenCaiYaStudyDetail(
  uid: string,
  sopCourseId: number,
): Promise<RenCaiYaStudyDetail> {
  return invoke<RenCaiYaStudyDetail>("get_rencaiya_study_detail", {
    uid,
    sopCourseId,
  });
}

/** 人才呀刷课：开始队列 */
export function startRenCaiYaStudyQueue(
  uid: string,
  sopCourseId: number,
  courseName: string,
  speed: number,
): Promise<RenCaiYaStudyQueueSnapshot> {
  return invoke<RenCaiYaStudyQueueSnapshot>("start_rencaiya_study_queue", {
    uid,
    sopCourseId,
    courseName,
    speed,
  });
}

/** 人才呀刷课：取单个队列快照 */
export function getRenCaiYaStudyQueue(
  uid: string,
  sopCourseId: number,
): Promise<RenCaiYaStudyQueueSnapshot | null> {
  return invoke<RenCaiYaStudyQueueSnapshot | null>("get_rencaiya_study_queue", {
    uid,
    sopCourseId,
  });
}

/** 人才呀刷课：停止队列 */
export function stopRenCaiYaStudyQueue(
  uid: string,
  sopCourseId: number,
): Promise<RenCaiYaStudyQueueSnapshot | null> {
  return invoke<RenCaiYaStudyQueueSnapshot | null>("stop_rencaiya_study_queue", {
    uid,
    sopCourseId,
  });
}

/** 博思课程详情：签到活动 + 任务 */
export function getRenCaiYaCourseDetail(
  uid: string,
  courseId: string,
): Promise<RenCaiYaCourseDetail> {
  return invoke<RenCaiYaCourseDetail>("get_rencaiya_course_detail", {
    uid,
    courseId,
  });
}

/** 博思课程认证列表（跨课程，支持关键词/状态筛选与分页） */
export function getRenCaiYaCertifications(
  uid: string,
  params: { keyword?: string; status?: string; page?: number; size?: number } = {},
): Promise<RenCaiYaCertificationPage> {
  return invoke<RenCaiYaCertificationPage>("get_rencaiya_certifications", {
    uid,
    keyword: params.keyword ?? "",
    status: params.status ?? "",
    page: params.page ?? 1,
    size: params.size ?? 20,
  });
}

/** 认证状态字典：筛选项与状态文案都由服务端给出 */
export function getRenCaiYaCertStatusOptions(
  uid: string,
): Promise<RenCaiYaStatusOption[]> {
  return invoke<RenCaiYaStatusOption[]>("get_rencaiya_cert_status_options", {
    uid,
  });
}

/** 认证难度等级字典 */
export function getRenCaiYaCertLevelOptions(
  uid: string,
): Promise<RenCaiYaStatusOption[]> {
  return invoke<RenCaiYaStatusOption[]>("get_rencaiya_cert_level_options", {
    uid,
  });
}

/** 课程认证目录：平台登记的全部认证（`imsKcrz/listNoPage`，不分页） */
export function getRenCaiYaCertCatalog(
  uid: string,
  params: { name?: string; level?: string } = {},
): Promise<RenCaiYaCertCatalogItem[]> {
  return invoke<RenCaiYaCertCatalogItem[]>("get_rencaiya_cert_catalog", {
    uid,
    name: params.name ?? "",
    level: params.level ?? "",
  });
}

/** 打开认证详情页：登录态由 Rust 注入，人脸核验由平台页面自己完成 */
export function openRenCaiYaCertPage(
  uid: string,
  agentId: number,
): Promise<void> {
  return invoke<void>("open_rencaiya_cert_page", { uid, agentId });
}

/**
 * 认证页 AI 填答结果
 *
 * `total` 来自实际走到的题数，不是页面声明的题数：中途切不动就停，
 * 报出来的数字必须和真实走过的题一致。
 */
export interface CertFillReport {
  filled: number;
  total: number;
  log: string[];
  /**
   * 回读对不上的题（少选、多选、回读找不到）
   *
   * 非空就说明页面上的答案和 AI 给的答案不一致，交卷前必须人工核对。
   */
  problems: string[];
}

/**
 * 给已打开的认证页逐题填答（只点选项，不点提交）
 *
 * 桌面端专用：靠 WebView2 的脚本桥读写页面 DOM。
 */
export function fillCertPage(): Promise<CertFillReport> {
  return invoke<CertFillReport>("fill_cert_page");
}

/** 博思签到活动的四位签到码 */
export function getRenCaiYaSignCode(
  uid: string,
  courseId: string,
  activityId: number,
): Promise<string> {
  return invoke<string>("get_rencaiya_sign_code", { uid, courseId, activityId });
}

/**
 * 博思一键代签：取到四位签到码后立即上报，完成这次签到
 *
 * 对应平台学生端「签到码签到」弹窗的提交动作，返回上报的签到码。
 */
export function signRenCaiYaRollCall(
  uid: string,
  courseId: string,
  activityId: number,
): Promise<string> {
  return invoke<string>("sign_rencaiya_roll_call", { uid, courseId, activityId });
}

/** 博思课程的作业列表 */
export function getRenCaiYaHomeworks(
  uid: string,
  courseId: string,
): Promise<RenCaiYaHomework[]> {
  return invoke<RenCaiYaHomework[]>("get_rencaiya_homeworks", { uid, courseId });
}

/**
 * 主动扫描全部课程的「未完成且可作答」作业
 *
 * 后端逐门课串行拉取（两次请求之间有 0.9~1.5 秒抖动），并用单飞 + 60 秒冷却
 * 限制频率，避免触发人机验证。返回结果按课程分组，可直接写入本地缓存。
 */
export function scanRenCaiYaPendingHomeworks(
  uid: string,
): Promise<RenCaiYaPendingScan> {
  return invoke<RenCaiYaPendingScan>("scan_rencaiya_pending_homeworks", { uid });
}

/**
 * 启动作业 AI 答题队列（跑在 `:core`，主进程被划掉也会继续）
 *
 * 队列会取卷、逐题解答，并在全部题目完成后提交一次。
 */
export function startRenCaiYaHomeworkQueue(
  uid: string,
  courseId: string,
  courseName: string,
  activityId: number,
): Promise<RenCaiYaHomeworkQueueSnapshot> {
  return invoke<RenCaiYaHomeworkQueueSnapshot>("start_rencaiya_homework_queue", {
    uid,
    courseId,
    courseName,
    activityId,
  });
}

/** 某份作业的队列快照（没有启动过则为 null） */
export function getRenCaiYaHomeworkQueue(
  uid: string,
  activityId: number,
): Promise<RenCaiYaHomeworkQueueSnapshot | null> {
  return invoke<RenCaiYaHomeworkQueueSnapshot | null>("get_rencaiya_homework_queue", {
    uid,
    activityId,
  });
}

/** 全部作业队列快照 */
export function listRenCaiYaHomeworkQueues(): Promise<RenCaiYaHomeworkQueueSnapshot[]> {
  return invoke<RenCaiYaHomeworkQueueSnapshot[]>("list_rencaiya_homework_queues");
}

/** 停止作业答题：worker 在题目之间收尾，不会提交半份卷子 */
export function stopRenCaiYaHomeworkQueue(
  uid: string,
  activityId: number,
): Promise<RenCaiYaHomeworkQueueSnapshot | null> {
  return invoke<RenCaiYaHomeworkQueueSnapshot | null>("stop_rencaiya_homework_queue", {
    uid,
    activityId,
  });
}

/** 当前所有进行中的签到通知（后台监控定时刷新） */
export function listSignNotices(): Promise<SignNotice[]> {
  return invoke<SignNotice[]>("list_sign_notices");
}

/** 监控发现的凭证问题（凭证过期时提示用户重新登录） */
export async function listAccountIssues(): Promise<AccountIssue[]> {
  return invoke<AccountIssue[]>("list_account_issues");
}

/** 取走「点击系统通知」留下的签到 key（没有则返回 null） */
export function takePendingSignNotice(): Promise<string | null> {
  return invoke<string | null>("take_pending_sign_notice");
}

/** 取走安卓内置浏览器地址栏 qq学习通 / qq博思 留下的平台（没有则返回 null） */
export function takePendingBrowserPlatform(): Promise<string | null> {
  return invoke<string | null>("take_pending_browser_platform");
}

/* ---------- 青签用户账号（Moonlight 登录服务器） ---------- */

/** 读取本地登录态；令牌快到期时后端会静默续期 */
export function userStatus(): Promise<AuthStatus> {
  return invoke<AuthStatus>("user_status");
}

/** 邮箱 + 密码登录 */
export function userLogin(email: string, password: string): Promise<AuthStatus> {
  return invoke<AuthStatus>("user_login", { email, password });
}

/** 注册并自动登录（注册成功后后端会再走一次登录） */
export function userRegister(
  username: string,
  email: string,
  password: string,
  code: string,
): Promise<AuthStatus> {
  return invoke<AuthStatus>("user_register", { username, email, password, code });
}

/** 发送注册用的邮箱验证码 */
export function userSendCode(email: string): Promise<void> {
  return invoke("user_send_code", { email });
}

/** 发送重置密码用的邮箱验证码（服务端按用途隔离验证码） */
export function userSendResetCode(email: string): Promise<void> {
  return invoke("user_send_reset_code", { email });
}

/** 用邮箱验证码重置青签密码，无需登录态 */
export function userResetPassword(
  email: string,
  newPassword: string,
  code: string,
): Promise<void> {
  return invoke("user_reset_password", { email, newPassword, code });
}

/** 退出登录：只清本地会话 */
export function userLogout(): Promise<void> {
  return invoke("user_logout");
}

/* ---------- 客户端版本更新 ---------- */

/** 启动版本校验结果（服务端 latest 接口的裁剪版） */
export interface UpdateInfo {
  /** 服务端最新版本 */
  latestVersion: string;
  /** 本机版本，取自安装包自身 */
  currentVersion: string;
  hasUpdate: boolean;
  isForceUpdate: boolean;
  downloadUrl: string;
  changelog: string;
  publishTime: string;
}

/** 读取本机版本并询问服务端是否有新版本 */
export function checkUpdate(): Promise<UpdateInfo> {
  return invoke<UpdateInfo>("check_update");
}

/**
 * 启动期共享的版本查询。
 *
 * 版本门禁（UpdateGate）和平台页的更新日志弹窗需要同一份数据，
 * 共用同一个在途请求，避免每次启动打两次接口。
 * 失败时清掉缓存，允许下一次挂载重试（离线启动不该永久禁用校验）。
 */
let updateCheckInFlight: Promise<UpdateInfo> | null = null;

export function checkUpdateShared(): Promise<UpdateInfo> {
  if (updateCheckInFlight === null) {
    updateCheckInFlight = checkUpdate().catch((e) => {
      updateCheckInFlight = null;
      throw e;
    });
  }
  return updateCheckInFlight;
}

/**
 * 下载并调起系统安装器（Android）／交给系统浏览器（桌面端）。
 *
 * 返回安装通道：`download` = 应用内下载，可用 updateProgress 轮询进度；
 * `browser` = 已打开系统浏览器，应用内没有进度可查。
 */
export interface InstallOutcome {
  mode: "download" | "browser";
}

export function installUpdate(url: string, version: string): Promise<InstallOutcome> {
  return invoke<InstallOutcome>("install_update", { url, version });
}

/** 更新包下载进度（系统 DownloadManager 的真实字节数） */
export interface UpdateProgress {
  /**
   * idle / pending / downloading / paused / installing / ready / failed / unknown。
   * installing：下载完成，正在复制校验；ready：系统安装器已调起。
   */
  status: string;
  downloaded: number;
  total: number;
  percent: number;
  error: string;
}

/** 读取当前更新包下载进度（仅 Android） */
export function updateProgress(): Promise<UpdateProgress> {
  return invoke<UpdateProgress>("update_progress");
}

/* ---------- 智能体工具（src-tauri/src/tools/） ---------- */

/** Markdown → Word；排版（宋体/小四/纯黑）由后端强制，调用方无法覆盖 */
export function toolMarkdownToDocx(req: {
  markdown: string;
  /** Markdown 里相对图片路径的基准目录 */
  baseDir?: string;
  /** 不含目录的文件名，不传按时间戳生成 */
  fileName?: string;
}): Promise<DocxReport> {
  return invoke<DocxReport>("tool_markdown_to_docx", { req });
}

/** 保存前端渲染好的 PNG：data URL，允许省略 `data:image/png;base64,` 前缀 */
export function toolSavePng(req: {
  data: string;
  fileName?: string;
}): Promise<PngReport> {
  return invoke<PngReport>("tool_save_png", { req });
}

/** 题目工程占用：dirs = 题目目录数（一个目录 = 一道题的工程根） */
export interface TaskCacheUsage {
  dirs: number;
  bytes: number;
}

export function taskCacheUsage(): Promise<TaskCacheUsage> {
  return invoke<TaskCacheUsage>("task_cache_usage");
}

/** 清空全部题目工程，返回一句清理报告；作答期间不要调用 */
export function clearTaskCache(): Promise<string> {
  return invoke<string>("clear_task_cache");
}

/** 共享依赖目录里的一个包（来自 wheel 的 dist-info 元数据） */
export interface PyPackage {
  name: string;
  version: string;
}

/** 共享依赖目录快照；安卓没有这个目录，命令返回 null */
export interface PyEnvView {
  path: string;
  total_bytes: number;
  packages: PyPackage[];
}

/** 与智能体共用同一份依赖目录：装一次，之后所有题目都能 import */
export function pythonEnv(): Promise<PyEnvView | null> {
  return invoke<PyEnvView | null>("python_env");
}

/** 安装依赖：已装过的包直接复用，不会重复下载 */
export function installPythonPackages(packages: string[]): Promise<string> {
  return invoke<string>("install_python_packages", { packages });
}

/** 卸载依赖：按 wheel 的 RECORD 删文件，不按模块目录名猜 */
export function uninstallPythonPackage(name: string): Promise<void> {
  return invoke<void>("uninstall_python_package", { name });
}

/** 一次终端命令的结果 */
export interface ShellOutput {
  stdout: string;
  stderr: string;
  code: number;
}

/** 在共享依赖环境里执行一条命令（等价于激活虚拟环境后的终端） */
export function runPythonEnvCommand(command: string): Promise<ShellOutput> {
  return invoke<ShellOutput>("run_python_env_command", { command });
}

/** 入口 7：一门课里的一场考试（学生口 task-list） */
export interface ExamTaskItem {
  url: string;
  taskrefId: string;
  encTask: string;
  title: string;
  status: string;
  remain: string;
  open: boolean;
}

export interface ExamTasks {
  url: string;
  chars: number;
  items: ExamTaskItem[];
  rawPath: string;
  sample: string;
}

/** 入口 7：直达答题页的结果 */
export interface ExamEnter {
  label: string;
  pageUrl: string;
  entered: boolean;
  need: string;
  note: string;
  questions: number;
  /** 题目所在的内层框架地址（学习通考试页是两层壳，可能为空） */
  inner: string;
}

/** 列出这门课的考试（只读 task-list，不占考试机会） */
export function listExamTasks(uid: string, course: Course): Promise<ExamTasks> {
  // 后端这几个参数是字符串（学习通自己的 id 也是字符串拼进 URL 的），别传 number
  return invoke<ExamTasks>("exam_tasks", {
    uid,
    courseId: String(course.course_id),
    classId: String(course.class_id),
    cpi: String(course.cpi),
  });
}

/**
 * 考试直达：打开任务页 → 点「继续考试」→ 停在答题页，之后答题走通用识别
 *
 * 需要考试码或人脸的考试后端不点，只回 need 让人自己处理。
 */
export function enterExam(uid: string, url: string): Promise<ExamEnter> {
  return invoke<ExamEnter>("exam_enter", { uid, url });
}

/* ---------- 远程面试助手 ---------- */

/** 助手当前状态：是否运行、主窗口是否可见 */
export function interviewStatus(): Promise<InterviewStatus> {
  return invoke<InterviewStatus>("interview_status");
}

/** 开启助手：收起主窗口并挂出全穿透悬浮窗 */
export function interviewStart(): Promise<void> {
  return invoke("interview_start");
}

/** Esc 唤回主窗口后，重新收起 */
export function interviewHide(): Promise<void> {
  return invoke("interview_hide");
}

/** 关闭助手：销毁悬浮窗、恢复主窗口与任务栏图标 */
export function interviewStop(): Promise<void> {
  return invoke("interview_stop");
}

/** 推送结构化内容到悬浮窗（后续面试助手智能体的出口） */
export function interviewOverlayPush(content: OverlayContent): Promise<void> {
  return invoke("interview_overlay_push", { content });
}

/** 清空悬浮窗内容，回到占位文案 */
export function interviewOverlayClear(): Promise<void> {
  return invoke("interview_overlay_clear");
}

/** 悬浮窗挂载时补拉当前内容 */
export function interviewOverlayContent(): Promise<OverlayContent> {
  return invoke<OverlayContent>("interview_overlay_content");
}

/** 开关防录屏截屏，返回最新状态（含实际生效模式） */
export function interviewSetCaptureGuard(on: boolean): Promise<InterviewStatus> {
  return invoke<InterviewStatus>("interview_set_capture_guard", { on });
}

/* ---------- 面试助手 · 双智能体（src-tauri/src/interview_agent/） ---------- */

/** 枚举音频设备；direction = output（考官扬声器环回）/ input（考生麦克风） */
export function iaDevices(direction: AudioDirection): Promise<AudioDeviceInfo[]> {
  return invoke<AudioDeviceInfo[]>("ia_devices", { direction });
}

/** 启动双智能体会话：主控听语音判意图，面试者作答。两个模型的配置必须先齐 */
export function iaStart(request: IaStartRequest): Promise<void> {
  return invoke("ia_start", { request });
}

/** 停止会话，返回本次会话时长 */
export function iaStop(): Promise<IaSummary> {
  return invoke<IaSummary>("ia_stop");
}

/** 会话实时状态：运行中、两个智能体阶段、双通道电平与包计数 */
export function iaStatus(): Promise<IaStatus> {
  return invoke<IaStatus>("ia_status");
}

/** 最近 12 轮问答（悬浮窗事件 interview://answer 推的就是同一份数据） */
export function iaAnswers(): Promise<AnswerFlow[]> {
  return invoke<AnswerFlow[]>("ia_answers");
}

/** 读取两个智能体的模型配置（API Key 永不回传） */
export function iaConfigView(): Promise<IaConfigView> {
  return invoke<IaConfigView>("ia_config_view");
}

/**
 * 保存某个智能体的模型配置；apiKey 传空串 = 保留旧值
 */
export function iaConfigSave(
  kind: AgentKind,
  baseUrl: string,
  model: string,
  apiKey: string,
): Promise<IaConfigView> {
  return invoke<IaConfigView>("ia_config_save", { kind, baseUrl, model, apiKey });
}

/** 连通测试：发一条极短消息，返回人类可读的耗时与模型回复 */
export function iaTestModel(kind: AgentKind): Promise<string> {
  return invoke<string>("ia_test_model", { kind });
}

/** 主上下文全量条目（智能体自动写入 + 用户备注） */
export function iaContextView(): Promise<ContextEntry[]> {
  return invoke<ContextEntry[]>("ia_context_view");
}

/** 清空主上下文 */
export function iaContextClear(): Promise<void> {
  return invoke("ia_context_clear");
}

/** 删除主上下文里的单条记录 */
export function iaContextRemove(id: number): Promise<void> {
  return invoke("ia_context_remove", { id });
}

/** 追加一条用户备注进主上下文 */
export function iaContextNote(text: string): Promise<void> {
  return invoke("ia_context_note", { text });
}


/* ---------- 校园手写稿：解析 → 框选 → 转换 ---------- */

/** 导入文档并解析成转换器输入形态（docx 走 Word，pdf 直接解析） */
export function xiaoyuanParse(docPath: string): Promise<XiaoyuanBundle> {
  return invoke<XiaoyuanBundle>("xiaoyuan_parse", { docPath });
}

/** 取解析产物某一页的 PNG（data URL），左栏显示与框选用 */
export function xiaoyuanPageImage(bundleDir: string, page: number): Promise<string> {
  return invoke<string>("xiaoyuan_page_image", { bundleDir, page });
}

/** 提交正/反选表并转换；两表都为空时按「正选全文」处理。
 *  `exclude` 是错别字禁区，可与正/反选同时存在。 */
export function xiaoyuanConvert(
  bundleDir: string,
  positive: XiaoyuanPageRects[],
  negative: XiaoyuanPageRects[],
  exclude: XiaoyuanPageRects[],
  noiseFrequency: number,
  neatness: number,
  contrast: number,
  bleed: number,
  library: number,
): Promise<XiaoyuanConvertResult> {
  return invoke<XiaoyuanConvertResult>("xiaoyuan_convert", {
    bundleDir,
    positive,
    negative,
    exclude,
    noiseFrequency,
    neatness,
    contrast,
    bleed,
    library,
  });
}

/** 弹原生保存框，把生成的手写稿 PDF 保存到所选位置；取消返回 null */
export function xiaoyuanSavePdf(bundleDir: string): Promise<string | null> {
  return invoke<string | null>("xiaoyuan_save_pdf", { bundleDir });
}

/** 原生文件选择框：返回 docx / pdf 的绝对路径，取消时返回 null */
export function xiaoyuanPickDocument(): Promise<string | null> {
  return invoke<string | null>("xiaoyuan_pick_document");
}

/** 取转换后某页的预览图（PNG data URL） */
export function xiaoyuanPreviewImage(bundleDir: string, page: number): Promise<string> {
  return invoke<string>("xiaoyuan_preview_image", { bundleDir, page });
}

/** 校园撰写页窗口方向：安卓锁横屏 / 交还系统自动旋转，桌面端空操作 */
export function xiaoyuanSetOrientation(orientation: "landscape" | "portrait"): Promise<void> {
  return invoke("xiaoyuan_set_orientation", { orientation });
}
