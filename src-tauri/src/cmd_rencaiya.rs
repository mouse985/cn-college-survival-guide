use crate::api;
use crate::core;
use crate::diag;
use crate::entitlement;
use crate::error::{AppError, Result};
use crate::models::{
    RenCaiYaCertCatalogItem, RenCaiYaCertificationPage, RenCaiYaCourse, RenCaiYaCourseDetail,
    RenCaiYaHomework, RenCaiYaHomeworkQueueSnapshot, RenCaiYaPendingCourse, RenCaiYaPendingScan,
    RenCaiYaStatusOption,
};
use crate::state::AppState;
use crate::store;
use crate::study_overlay;
use crate::user_auth;

/// 认证页单题作答超时（秒）：按思考档位联动
///
/// 原来固定 120s，等于把「关闭思考」和「深度思考」当同一档用：
/// - Off 档一次请求通常 10~30s 就回完，90s 已经很宽松；
/// - Medium/High 档要展开推理链，长题干 + 多选项时 120s 会把「还在正常
///   吐字」的请求判成超时，整题答案直接丢掉，比答错更亏；
/// - 底层 HTTP 客户端自己有 90s 超时（`deepseek` 的 client），这里的值只
///   兜「连上了但一直不吐完」的慢流，所以必须比它还大。
#[cfg(target_os = "windows")]
const CERT_TIMEOUT_OFF_SECS: u64 = 90;
#[cfg(target_os = "windows")]
const CERT_TIMEOUT_LOW_SECS: u64 = 150;
#[cfg(target_os = "windows")]
const CERT_TIMEOUT_DEEP_SECS: u64 = 240;

/// 按思考档位取单题作答超时
#[cfg(target_os = "windows")]
fn cert_answer_timeout(thinking: crate::ai_store::ThinkingLevel) -> std::time::Duration {
    use crate::ai_store::ThinkingLevel;
    let secs = match thinking {
        ThinkingLevel::Off => CERT_TIMEOUT_OFF_SECS,
        ThinkingLevel::Low => CERT_TIMEOUT_LOW_SECS,
        ThinkingLevel::Medium | ThinkingLevel::High => CERT_TIMEOUT_DEEP_SECS,
    };
    std::time::Duration::from_secs(secs)
}

/// 复核（recheck）的单次上限
///
/// 复核是**另一笔请求**（还要先检索一轮），不跟主答挤同一份预算：
/// 主答预算按思考档位给到 240s，把复核塞进去会让「主答变慢」和
/// 「复核在查资料」混成一件事。检索那层自己已有 25s 预算，90s 足够覆盖
/// 五个源 + 一次模型请求。
#[cfg(target_os = "windows")]
const CERT_RECHECK_TIMEOUT_SECS: u64 = 90;

/// 博思账号的课程列表
#[tauri::command]
pub(crate) async fn get_rencaiya_courses(
    state: tauri::State<'_, AppState>,
    uid: String,
) -> Result<Vec<RenCaiYaCourse>> {
    let client = rencaiya_client(&state, &uid)?;
    client.courses().await
}

/// 博思课程详情：签到活动 + 任务
#[tauri::command]
pub(crate) async fn get_rencaiya_course_detail(
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: String,
) -> Result<RenCaiYaCourseDetail> {
    let client = rencaiya_client(&state, &uid)?;
    client.course_detail(&course_id).await
}

/// 博思课程认证列表（跨课程，支持关键词与状态筛选）
#[tauri::command]
pub(crate) async fn get_rencaiya_certifications(
    state: tauri::State<'_, AppState>,
    uid: String,
    keyword: Option<String>,
    status: Option<String>,
    page: Option<u32>,
    size: Option<u32>,
) -> Result<RenCaiYaCertificationPage> {
    let client = rencaiya_client(&state, &uid)?;
    let keyword = keyword.unwrap_or_default();
    let status = status.unwrap_or_default();
    client
        .certifications(
            keyword.trim(),
            status.trim(),
            page.unwrap_or(1).max(1),
            size.unwrap_or(20).clamp(1, 100),
        )
        .await
}

/// 认证状态字典：筛选项与状态文案都由它决定
#[tauri::command]
pub(crate) async fn get_rencaiya_cert_status_options(
    state: tauri::State<'_, AppState>,
    uid: String,
) -> Result<Vec<RenCaiYaStatusOption>> {
    let client = rencaiya_client(&state, &uid)?;
    client.cert_status_options().await
}

/// 认证难度等级字典
#[tauri::command]
pub(crate) async fn get_rencaiya_cert_level_options(
    state: tauri::State<'_, AppState>,
    uid: String,
) -> Result<Vec<RenCaiYaStatusOption>> {
    let client = rencaiya_client(&state, &uid)?;
    client.cert_level_options().await
}

/// 课程认证目录：平台上登记的全部认证（不是「发给我的任务」）
#[tauri::command]
pub(crate) async fn get_rencaiya_cert_catalog(
    state: tauri::State<'_, AppState>,
    uid: String,
    name: Option<String>,
    level: Option<String>,
) -> Result<Vec<RenCaiYaCertCatalogItem>> {
    let client = rencaiya_client(&state, &uid)?;
    let name = name.unwrap_or_default();
    let level = level.unwrap_or_default();
    client.cert_catalog(name.trim(), level.trim()).await
}

/// 打开博思认证详情页（人脸核验由平台页面自己完成）
///
/// 青签只做两件事：把该账号的登录态注入 WebView、放行摄像头权限。
/// 采集、比对、通过与否都由 `ims.rencaiya.vip` 的页面自己决定，
/// 我们不拍照、不上传、不回调它的人脸接口。
#[tauri::command]
pub(crate) async fn open_rencaiya_cert_page(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    uid: String,
    agent_id: i64,
) -> Result<()> {
    let token = state.rencaiya_token(&uid)?;
    // 详情页优先读 `route.query.data`（AES 密文），没有时回退 `route.query.id`，
    // 直接给明文 id 即可命中回退分支。
    let url = format!("https://ims.rencaiya.vip/workbench/aicertificationdetail?id={agent_id}");
    // 站点的登录态同时存在 Cookie 与 localStorage 里，两者都带上，
    // 避免 SPA 首屏在 token 就绪前把自己重定向回 SSO。
    let cookies = format!("token={token}");
    crate::platform::open_cert_web(&app, &url, &cookies, &token, &uid).await
}

/// 博思签到活动的四位签到码
#[tauri::command]
pub(crate) async fn get_rencaiya_sign_code(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: String,
    activity_id: i64,
) -> Result<String> {
    // 取码是付费动作，每取一次都要服务端确认登录态仍然有效
    user_auth::ensure_feature_access(&app, entitlement::Feature::RencaiyaSignCode).await?;
    let client = rencaiya_client(&state, &uid)?;
    client.sign_code(&course_id, activity_id).await
}

/// 人才呀一键代签：取到四位签到码后立即上报，省掉手动输入
///
/// 平台学生端「签到码签到」弹窗提交的是 `joinRollCall`（课程 + 四位码），
/// 不要求 activityId；码从课堂活动列表行的 `imsHomework.remark` 取，
/// 再原样上报。返回上报的签到码，界面用它提示「已上报 XXXX」。
#[tauri::command]
pub(crate) async fn sign_rencaiya_roll_call(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: String,
    activity_id: i64,
) -> Result<String> {
    // 代签与取码是同一个付费功能点，沿用同一道权益校验
    user_auth::ensure_feature_access(&app, entitlement::Feature::RencaiyaSignCode).await?;
    let client = rencaiya_client(&state, &uid)?;
    let code = client.sign_code(&course_id, activity_id).await?;
    client.join_roll_call(&course_id, &code).await?;
    Ok(code)
}

fn rencaiya_client(state: &AppState, uid: &str) -> Result<api::rencaiya::RenCaiYaClient> {
    api::rencaiya::RenCaiYaClient::new(state.rencaiya_token(uid)?)
}

/// 博思课程的作业列表
#[tauri::command]
pub(crate) async fn get_rencaiya_homeworks(
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: String,
) -> Result<Vec<RenCaiYaHomework>> {
    let client = rencaiya_client(&state, &uid)?;
    client.homeworks(&course_id).await
}

/// 主动扫描：逐门课拉作业列表，汇总「未完成且可作答」的客观作业
///
/// 「未完成作业」页在此之前只读本地缓存（打开课程页时写入）。这个命令补齐主动获取。
///
/// 三道闸避免触发人机验证：
/// 1. 单飞：同一账号同时只允许一轮扫描，连点按钮不会发出第二份请求序列；
/// 2. 冷却：同一账号 60 秒内只允许主动扫一次；
/// 3. 串行 + 抖动：课程逐门拉取，两次请求之间等 0.9~1.5 秒，全程无并发。
#[tauri::command]
pub(crate) async fn scan_rencaiya_pending_homeworks(
    state: tauri::State<'_, AppState>,
    uid: String,
) -> Result<RenCaiYaPendingScan> {
    let key = format!("rencaiya-pending:{uid}");
    if !state.try_begin_work_scan(&key) {
        return Err(AppError::Api(
            "该账号正在扫描作业列表，请等这一轮结束".into(),
        ));
    }
    let result = async {
        if let Some(remain) = state.rencaiya_pending_cooldown(&uid) {
            return Err(AppError::Api(format!(
                "刚扫描过作业列表，请 {remain} 秒后再试（频繁请求会触发人机验证）"
            )));
        }
        let client = rencaiya_client(&state, &uid)?;
        let courses = client.courses().await?;
        // 顺手刷新签到监控用的课程缓存：清单来自同一接口，不额外多打一次请求
        state.store_rencaiya_courses(&uid, courses.clone());
        // 冷却从「开始扫描」算起：即使中途整轮失败，也不允许立刻重扫，
        // 否则用户在报错后连点重试，正好是风控最容易命中的模式
        state.mark_rencaiya_pending_scan(&uid);
        let (groups, failures) = client.scan_pending_homeworks(&courses).await?;
        Ok(RenCaiYaPendingScan {
            courses: groups
                .into_iter()
                .map(|(course, items)| RenCaiYaPendingCourse {
                    course_id: course.id,
                    course_name: course.name,
                    items,
                })
                .collect(),
            failures,
            scanned_at: store::now_unix(),
        })
    }
    .await;
    state.end_work_scan(&key);
    result
}

/// 启动（或复用）一份人才呀作业的 AI 答题队列
///
/// 队列活在 `:core`：取卷、逐题解答、提交都由那边的 worker 完成；
/// 主进程被划掉后仍会继续，并复用同一个前台服务与系统悬浮窗。
#[tauri::command]
pub(crate) async fn start_rencaiya_homework_queue(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: String,
    course_name: String,
    activity_id: i64,
) -> Result<RenCaiYaHomeworkQueueSnapshot> {
    let ai = state.ai_store.load()?;
    if ai.api_key.trim().is_empty() {
        return Err(AppError::Api(
            "尚未接入 AI 模型：请先填写 DeepSeek API Key".into(),
        ));
    }

    let core_state = core::read_state(&app)?;
    if let Some(same) = core_state
        .homeworks
        .iter()
        .find(|q| q.uid == uid && q.activity_id == activity_id && q.running)
    {
        return Ok(same.clone());
    }
    if let Some(other) = core_state
        .homeworks
        .iter()
        .find(|q| q.uid == uid && q.running)
    {
        return Err(AppError::Api(format!(
            "该账号正在做作业「{}」，同一账号同一时间只能跑一项任务，请等它结束后再开始",
            other.homework_name
        )));
    }
    if let Some(other) = core_state
        .answers
        .iter()
        .find(|q| q.uid == uid && q.running)
    {
        return Err(AppError::Api(format!(
            "该账号正在答题「{}」，同一账号同一时间只能跑一项任务，请等答题结束后再开始作业",
            other.course_name
        )));
    }
    if let Some(other) = core_state.queues.iter().find(|q| q.uid == uid && q.running) {
        return Err(AppError::Api(format!(
            "该账号正在代看「{}」，同一账号同一时间只能跑一项任务，请等代看结束后再开始作业",
            other.course_name
        )));
    }

    // 启动闸门：放在判重与互斥之后——队列已在跑时直接回快照，不算一次新的启动
    user_auth::ensure_feature_access(&app, entitlement::Feature::RencaiyaHomework).await?;

    // 悬浮窗兼作 `:core` 的保活外壳：与刷课/刷题共用同一个前台 Service
    study_overlay::start(&app)?;
    if let Err(e) = study_overlay::lock_task(&app, true) {
        study_overlay::stop(&app);
        return Err(e);
    }

    let payload = serde_json::json!({
        "uid": uid,
        "course_id": course_id,
        "course_name": course_name,
        "activity_id": activity_id,
    });
    let value = match core::send_and_wait_homework(
        &app,
        "start_homework",
        payload,
        std::time::Duration::from_secs(10),
    )
    .await
    {
        Ok(value) => value,
        Err(e) => {
            study_overlay::stop(&app);
            return Err(e);
        }
    };

    diag::log("homework", &format!("作业队列启动：活动={activity_id}"));
    serde_json::from_value(value)
        .map_err(|e| AppError::Api(format!("核心进程回执缺少作业快照: {e}")))
}

/// 读取某份作业的队列快照（没有该队列时返回 null）
#[tauri::command]
pub(crate) fn get_rencaiya_homework_queue(
    app: tauri::AppHandle,
    uid: String,
    activity_id: i64,
) -> Result<Option<RenCaiYaHomeworkQueueSnapshot>> {
    Ok(core::read_state(&app)?
        .homeworks
        .into_iter()
        .find(|q| q.uid == uid && q.activity_id == activity_id))
}

/// 全部作业队列快照（列表页与悬浮窗用）
#[tauri::command]
pub(crate) fn list_rencaiya_homework_queues(
    app: tauri::AppHandle,
) -> Result<Vec<RenCaiYaHomeworkQueueSnapshot>> {
    Ok(core::read_state(&app)?.homeworks)
}

/// 停止作业答题：给 `:core` 发停止位，worker 在题目之间收尾（不会提交半份卷子）
#[tauri::command]
pub(crate) fn stop_rencaiya_homework_queue(
    app: tauri::AppHandle,
    uid: String,
    activity_id: i64,
) -> Result<Option<RenCaiYaHomeworkQueueSnapshot>> {
    core::send(
        &app,
        "stop_homework",
        serde_json::json!({ "uid": uid, "activity_id": activity_id }),
    )?;
    get_rencaiya_homework_queue(app, uid, activity_id)
}

/// 认证页填答结果
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CertFillReport {
    /// 成功填入的题数
    pub filled: usize,
    /// 侧栏里一共多少题
    pub total: usize,
    /// 逐题记录：填了哪几项、哪一题没对上、在哪一步停下
    pub log: Vec<String>,
    /// 回读对不上的题：非空就意味着页面上少了选项，交卷前必须人工核对
    pub problems: Vec<String>,
}

/// 认证页 AI 填答（只填，不交卷）
///
/// 这是一条**绕过接口**的作答链路：题目不在任何已封装的 API 里，只存在于
/// 认证窗口的 DOM 中。所以它必须走 WebView 脚本桥取题，而不是复用
/// `answer_queue` 的 ChaoxingClient。
///
/// 仍然遵守哑铃约束：题目只负责变成 `Ask`，作答交给唯一实例
/// `agent::shared`，本题型没有产物，`task_dir` 只作为工具沙箱目录存在。
#[tauri::command]
pub(crate) async fn fill_cert_page(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<CertFillReport> {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (&app, &state);
        return Err(AppError::Platform(
            "认证页填答依赖 WebView2 脚本桥，目前只在桌面端可用".into(),
        ));
    }

    #[cfg(target_os = "windows")]
    {
        let ai = state.ai_store.load()?;
        run_cert_fill(&app, &ai, crate::platform::CERT_WINDOW).await
    }
}

/// 页内「AI 答题」按钮触发的那一路
///
/// 与命令版共用同一套 `run_cert_fill`，区别只在结果去处：
/// 页面在独立窗口里，写回主窗口用户看不见，所以直接画在页面上。
///
/// `label` 是触发按钮的那个网页窗口：认证页与内置浏览器各是一个窗口，
/// 谁被点了就答谁、结果就画回谁。
#[cfg(target_os = "windows")]
/// 懒加载整卷页的「先滚到底」展开
///
/// 返回（展开前题块数, 展开后题块数）。只做 `scrollTo`，不点控件、不改答案。
/// 逐屏滚动 + 每屏停一下，是因为虚拟列表/IntersectionObserver 要在下一帧才插节点；
/// 一口气 `scrollTo(0, scrollHeight)` 只会渲染最后那屏。
fn expand_lazy(app: &tauri::AppHandle, label: &str) -> (usize, usize) {
    let meta = match crate::platform::page_eval(app, label, LAZY_META_JS) {
        Ok(raw) => raw,
        Err(_) => return (0, 0),
    };
    let info: serde_json::Value = match serde_json::from_str(&meta) {
        Ok(v) => v,
        Err(_) => return (0, 0),
    };
    let before = info.get("blocks").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let height = info.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as f64;
    let view = info
        .get("view")
        .and_then(|v| v.as_u64())
        .unwrap_or(800)
        .max(240) as f64;
    // 每屏走 0.85 屏，最后一屏也要走到（height 可能是 0，那就只看首屏）
    let step = (view * 0.85).max(200.0);
    let rounds = ((height / step).ceil() as usize + 1).min(48);
    for i in 0..rounds {
        let y = step * i as f64;
        let js = format!("(function(){{window.scrollTo(0,{y});return '1';}})()");
        if crate::platform::page_eval(app, label, &js).is_err() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
    }
    let _ = crate::platform::page_eval(app, label, "(function(){window.scrollTo(0,0);return '1';})()");
    std::thread::sleep(std::time::Duration::from_millis(200));
    let after = match crate::platform::page_eval(app, label, LAZY_META_JS) {
        Ok(raw) => serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|v| v.get("blocks").and_then(|b| b.as_u64()))
            .unwrap_or(before as u64) as usize,
        Err(_) => before,
    };
    (before, after)
}

/// 读一次「题块数 / 文档高度 / 视口高度」，用来决定要滚几屏
const LAZY_META_JS: &str = r#"(function () {
  var d = document;
  var blocks = d.querySelectorAll(".questionLi").length;
  if (blocks === 0) blocks = d.querySelectorAll("div[id^=sigleQuestionDiv_]").length;
  var de = d.documentElement, body = d.body;
  var height = Math.max(de ? de.scrollHeight : 0, body ? body.scrollHeight : 0);
  var view = window.innerHeight || 800;
  return JSON.stringify({ blocks: blocks, height: height, view: view });
})()"#;

const FRAME_HINT_JS: &str = r#"(function () {
  var best = "", count = 0;
  var frames = document.querySelectorAll("iframe");
  for (var i = 0; i < frames.length; i++) {
    count++;
    var src = frames[i].src || frames[i].getAttribute("src") || "";
    if (!src) continue;
    if (src.indexOf("javascript:") === 0 || src === "about:blank") continue;
    if (!/chaoxing\.com/i.test(src)) continue;
    if (!/exam|preview|test|sign|homework/i.test(src)) continue;
    best = src;
    break;
  }
  return JSON.stringify({ src: best, count: count });
})()"#;

/// 外壳页 → 内层真正的题目页
///
/// 学习通的考试地址分两层：外层 `exam/phone/preview`、`exam/test/reVersionTestStartNew`
/// 只是壳，真题在内层框架里。返回值是内层框架的绝对地址，调用方据此导航。
#[cfg(target_os = "windows")]
fn inner_frame_hint(app: &tauri::AppHandle, label: &str) -> Option<String> {
    let raw = crate::platform::page_eval(app, label, FRAME_HINT_JS).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let count = v.get("count").and_then(|x| x.as_u64()).unwrap_or(0);
    let src = v.get("src").and_then(|x| x.as_str()).unwrap_or("").to_string();
    crate::diag::log(
        "cert",
        &format!("外壳页框架探测：{count} 个 iframe，候选={}", if src.is_empty() { "无" } else { &src }),
    );
    if src.is_empty() {
        None
    } else {
        Some(src)
    }
}

#[cfg(target_os = "windows")]
pub(crate) async fn fill_from_page(app: &tauri::AppHandle, label: &str) -> Result<()> {
    use tauri::Manager;

    crate::diag::log("cert", &format!("[{label}] 开始答题（页内按钮触发）"));

    let outcome = {
        let state = app.state::<AppState>();
        state.ai_store.load()
    };

    let report = match outcome {
        Ok(ai) => run_cert_fill(app, &ai, label).await,
        Err(e) => Err(e),
    };

    let lines = match report {
        Ok(report) => {
            // 页内浮层只有一个 9px 的点，结果只能用弹幕说。
            // 过程信息已经边填边飘过了（见 run_cert_fill 里的 say），
            // 这里只补一句总结 + 没填上的那几行，避免收尾时刷屏。
            let _ = crate::platform::page_say(
                app,
                label,
                &format!("已填 {}/{} 题（只填不交）", report.filled, report.total),
                "done",
            );
            for line in report
                .log
                .iter()
                .filter(|line| {
                    line.contains("失败") || line.contains("跳过") || line.contains("配不上")
                })
                .take(4)
            {
                let _ = crate::platform::page_say(app, label, line, "warn");
            }
            let mut lines = vec![format!(
                "已填 {}/{} 题（只填不交）",
                report.filled, report.total
            )];
            lines.extend(report.log);
            lines
        }
        Err(e) => {
            crate::diag::log("cert", &format!("[{label}] 答题失败：{e}"));
            let _ = crate::platform::page_say(app, label, &format!("答题失败：{e}"), "warn");
            vec![format!("答题失败：{e}")]
        }
    };
    // 弹幕已经说过了，这里只留痕，不再往页面上画面板
    crate::diag::log("cert", &format!("[{label}] {}", lines.join(" | ")));
    Ok(())
}

/// 往页面上飘一条弹幕
///
/// 页内浮层被压成 9px 的点之后，这是唯一的过程反馈通道：飘字、五秒消失、
/// 不占版面。窗口已经关掉时 `page_say` 会失败，忽略即可。
#[cfg(target_os = "windows")]
fn say(app: &tauri::AppHandle, label: &str, text: impl AsRef<str>, tone: &str) {
    let _ = crate::platform::page_say(app, label, text.as_ref(), tone);
}

/// 逐题「收集 → 作答 → 填 → 切下一题」
#[cfg(target_os = "windows")]
async fn run_cert_fill(
    app: &tauri::AppHandle,
    ai: &crate::ai_store::AiConfig,
    label: &str,
) -> Result<CertFillReport> {
    use crate::agent::{shared, Ask};
    use std::time::Duration;

    if ai.api_key.trim().is_empty() {
        return Err(AppError::Api(
            "尚未接入 AI 模型：请先填写 DeepSeek API Key".into(),
        ));
    }
    // 技能卡来自服务端参数包：没有它智能体拼不出主观题提示词，整题只会回
    // 「参数包未就绪」。作业1 在启动闸门里做同一件事，浏览器这条路没有闸门。
    crate::user_auth::ensure_params(app).await?;
    let agent = shared(ai).map_err(|e| AppError::Api(e.to_string()))?;

    let task_dir = std::env::temp_dir().join("qingqian").join("cert");
    std::fs::create_dir_all(&task_dir)
        .map_err(|e| AppError::Io(format!("创建认证作答目录失败: {e}")))?;

    // 歧义题单独留痕：这些题**没有写回页面**，用户得知道是哪几道、为什么。
    // 与逐题目录（prefetch_attachments 的附件）同一层，不塞进 q-<qid>，
    // 否则每轮都会散成一堆单题文件。
    // 每轮开跑先删旧的：留着上一轮的题号只会误导。
    let ambiguous_path = task_dir.join("cert-ambiguous.txt");
    let _ = std::fs::remove_file(&ambiguous_path);

    // 整卷页常常是「滚到哪儿渲染到哪儿」：停在顶部探一遍，只能看到已经进 DOM 的那部分
    // （真机事故：85 题的卷子只识出 60 题，后 25 道判断题压根没渲染）。先把页面从头滚到
    // 底，逼出全部题块，再滚回顶部，然后才识别——这只滚动，不点任何控件。
    let (before, after) = expand_lazy(app, label);
    if after > before {
        crate::diag::log(
            "cert",
            &format!("整卷懒加载展开：题块 {before} → {after}（先滚到底再回顶，不点任何控件）"),
        );
    }

    // 识别整页。这里**没有任何站点规则**：题块位置由 DOM 结构反推
    // （从作答控件往上爬到「只含一处作答控件 + 一段文字」的容器），
    // 写回靠识别时打下的 data-qq-ref。两者都不依赖 class 名，
    // 所以换一个没见过的站点也不需要改代码。
    let mut page = crate::platform::page_detect(app, label)?;
    // 学习通的考试页有两层壳：`exam/phone/preview`、`exam/test/reVersionTestStartNew`
    // 这类地址只是外壳，真题在一个内层框架里（URL 末尾还带 #INNER）。在外壳上识别
    // 一定是 0 题——这不是「题目是图片」，是根本没进到题目所在的那一页。
    // 这里只用一条通用规则兜底：认不到题就找「域名同源、地址像考试内容」的 iframe，
    // 直接把窗口导航过去再识别一次（导航不改注入，浮层和小圆点都还在）。
    if page.questions.is_empty() {
        if let Some(inner) = inner_frame_hint(app, label) {
            crate::diag::log(
                "cert",
                &format!("这页是外壳（认到 0 题），题目在内层框架里：直接跳到 {inner}"),
            );
            let js = format!(
                "location.href = {};",
                serde_json::to_string(&inner).unwrap_or_else(|_| "\"\"".into())
            );
            let _ = crate::platform::page_eval(app, label, &js);
            std::thread::sleep(std::time::Duration::from_millis(3500));
            page = crate::platform::page_detect(app, label)?;
            crate::diag::log(
                "cert",
                &format!("跳进内层后识别：{} fingerprint={}", page.summary(), page.fingerprint),
            );
        }
    }
    crate::diag::log(
        "cert",
        &format!(
            "页面识别 [{}] {} fingerprint={}",
            brief(&page.title, 40),
            page.summary(),
            page.fingerprint
        ),
    );
    for warning in &page.warnings {
        crate::diag::log("cert", &format!("识别告警：{warning}"));
    }
    if page.questions.is_empty() {
        return Err(AppError::Api(format!(
            "这一页没认出题目（{}）：题干可能是图片或 canvas 画出来的，作答控件也可能在跨域 iframe 里。确认题目已经显示出来再试；结构识别对它无能为力，只能人工做。",
            brief(&page.title, 40)
        )));
    }

    // 课程名/页面标题要进上下文：算法题常只写「编写程序」，课程和标题是仅有的场景线索。
    // 只作事实提供，不据此推断语言；只对编程题注入，其它题型不付这份 token。
    let context = page_context(&page);
    // 整页只有一个编程题时，读一次页面结果面板：重做时把上次失败原因带上。
    // 多个编程题时结果面板归属不明，宁可不用，也不要把别的题的报错安到这道上。
    let code_failure = if page.questions.iter().filter(|q| q.kind == "code").count() == 1 {
        code_failure_hint(app, label)
    } else {
        None
    };
    if !context.is_empty() {
        crate::diag::log(
            "cert",
            &format!(
                "页面上下文：课程={} 标题={}",
                brief(page.course.trim(), 40),
                brief(page.title.trim(), 40)
            ),
        );
    }

    // 继续考试时页面上往往已经有一半题填过了。按题序从头点一遍会在「已有作答」的
    // 题上白花时间（每题还要等回读），所以这里先排队：**未作答的优先**，
    // 已有作答的排到队尾并且直接跳过（不覆盖别人的答案）。
    // 「补齐队列」不需要额外代码：跳过的题在页面上仍是未作答状态，再点一次小圆点
    // 时它们自动排到队首，就是自然的重试循环。
    let mut order: Vec<usize> = (0..page.questions.len())
        .filter(|i| page.questions[*i].answered.is_empty())
        .collect();
    let pending = order.len();
    // 单题页（点了就答，没有「后面还有」这回事）和「整页都填完了」这两种情况，
    // 一律从头重来：单题页跳过等于什么都不做，全填完跳过等于永远不再作答。
    let redo_all = page.questions.len() == 1 || order.is_empty();
    if redo_all {
        order = (0..page.questions.len()).collect();
        crate::diag::log(
            "cert",
            &format!(
                "作答队列：整卷 {} 题，{}——从头重做",
                page.questions.len(),
                if page.questions.len() == 1 {
                    "只有一道题"
                } else {
                    "全部已有作答"
                }
            ),
        );
    } else {
        order.extend(
            (0..page.questions.len()).filter(|i| !page.questions[*i].answered.is_empty()),
        );
    }
    let already = if redo_all { 0 } else { page.questions.len() - pending };
    crate::diag::log(
        "cert",
        &format!("作答队列：整卷 {} 题，未作答 {pending} 题先做，已有作答 {already} 题跳过（不覆盖）", page.questions.len()),
    );
    if already > 0 {
        say(
            app,
            label,
            format!("{pending} 题待做，{already} 题已有作答跳过"),
            "ok",
        );
    }

    let mut log: Vec<String> = Vec::new();
    let mut filled = 0usize;
    // 在未展开分页里的题：DOM 能读到，但点击不会生效，单独计数
    let mut hidden = 0usize;
    // 只统计「选择类」写回：回读靠页面上的选中状态，填空/富文本没有可比对的读回值，
    // 混在一起数会让回读结论变成假告警。
    let mut filled_choice = 0usize;
    // 解析判不出来、因而没写回的题（写进 cert-ambiguous.txt 待人工确认）
    let mut cert_ambiguous: Vec<String> = Vec::new();
    // 每道写回成功的题期望在页面上看到的选中集合（序号, 题干, 下标）。
    // 收尾回读按**集合逐个比对**，只数「有没有痕迹」会把「BD 只落 B」当成成功。
    let mut expected: Vec<(String, String, Vec<usize>)> = Vec::new();
    // 回读对不上的题：一律计入报告，前端据此拦住交卷
    let mut problems: Vec<String> = Vec::new();

    // 网页里的登录态只存在于 WebView2 的 CookieManager 里。取出来组装
    // HTTP 客户端，题干附件下载才能复用页面自己的登录态，不用另开通道。
    let cookies = crate::platform::window_cookies(app, label)?;
    let client = crate::api::client::ChaoxingClient::new(cookies)?;

    // 一屏多题：整页一次识别，逐题写回，没有「切题」这个动作
    if page.mode == crate::site_detect::PageMode::Multi {
        crate::diag::log(
            "cert",
            &format!("整页识别到 {} 题", page.questions.len()),
        );
        for (_pos, i) in order.iter().copied().enumerate() {
            let no = i + 1;
            let item = &page.questions[i];
            // 已有作答：不覆盖、也不问 AI（省掉每题一轮的等待），只在报告里留痕。
            // 例外是 redo_all（单题页 / 整页都填完）——那时候就是要重做。
            if !redo_all && !item.answered.is_empty() {
                let picked: Vec<String> = item.answered.iter().map(|x| x.to_string()).collect();
                crate::diag::log(
                    "cert",
                    &format!(
                        "第 {no} 题 已有作答 [{}]，跳过（不覆盖；要重填请先在页面上取消选中）",
                        picked.join(",")
                    ),
                );
                continue;
            }
            crate::diag::log(
                "cert",
                &format!(
                    "第 {} 题 收集 index={} kind={} 选项={} 附件={} 把握={} 题干={}",
                    no,
                    item.index,
                    item.kind,
                    item.options.len(),
                    item.attachments.len(),
                    item.confidence,
                    brief(&item.stem, 60)
                ),
            );
            // 未展开分页里的题：能读到题面，但整块 display:none，点击不会生效。
            // 跳过而不是硬点三轮，避免把「这页还没翻到」报成写回失败。
            if !item.visible {
                crate::diag::log(
                    "cert",
                    &format!("第 {no} 题 在未展开的分页里（不可见），跳过"),
                );
                hidden += 1;
                continue;
            }
            if item.kind == "unknown" {
                log.push(format!("第 {} 题：既没有选项也没有输入框，跳过", no));
                continue;
            }
            // 题干只剩编辑器界面文字＝题面没认出来，硬答只会把一段讲解写进代码框
            if (item.kind == "editor" || item.kind == "code") && stem_is_ui_noise(&item.stem) {
                let shown = brief(&item.stem, 40);
                crate::diag::log(
                    "cert",
                    &format!("第 {no} 题 题干只有编辑器界面文字（{shown}），没认出题目正文，未写回"),
                );
                log.push(format!(
                    "第 {no} 题：没认出题目正文（只看到「{shown}」），未作答，请手动处理"
                ));
                problems.push(format!("第 {no} 题：题面没认出来，未作答"));
                continue;
            }
            // 没有题块 ref 的题不写回：点谁、写哪儿都不知道，动手只会误伤邻题。
            // 注意这里**不再**看 confidence——把握等级只是标签，写回后有回读闭环纠错。
            if !item.writable() {
                crate::diag::log(
                    "cert",
                    &format!("第 {} 题 没有题块引用（{}），未写回", no, item.confidence),
                );
                say(app, label, format!("第 {no} 题 没有定位到题块，跳过"), "warn");
                log.push(format!(
                    "第 {} 题：没定位到题块 ref，未写回，请手动填",
                    no
                ));
                continue;
            }

            // 页面题块 → 统一题目视图，然后交给唯一的作答链路。
            // 审题、交付形态、产物全部在 `answer_queue::ask` 里，
            // 这里只是另一个输入口，不复制智能体逻辑。
            let mut question = web_question(item, i);
            // 题型以 `cert_kind` 为准（页面徽标 + 题干问法两道保险）：
            // 自审、判定、写回必须看到同一个题型，否则自审按单选问、写回按多选判。
            if matches!(item.kind.as_str(), "choice" | "judge" | "multiple") {
                question.kind = cert_kind(item).to_string();
                if question.kind == "multiple" {
                    question.type_code = 1;
                }
            }
            // 编程题：课程名/标题只作中性上下文；语言线索来自这道题自己的起始代码。
            // 不按课程名硬推语言——非编程课程同样会出现代码题，硬推会直接写错。
            if item.kind == "code" {
                prepend_context(&mut question.stem, &context);
                append_starter_code(&mut question.stem, &item.code, i);
                if let Some((status, text)) = &code_failure {
                    append_code_failure(&mut question.stem, status, text);
                }
            }

            // 题干做成附件下发的题目：先在页面里解析出下载地址、把附件落到
            // 本地，再把正文补给题干。智能体读的是本地文件，不用二次下载。
            if !item.attachments.is_empty() {
                match prefetch_attachments(app, label, &client, item, &task_dir, i).await {
                    Ok((notes, images)) => {
                        question.stem = format!("{}{}", question.stem, notes);
                        // 附件里的图（docx 内嵌、直接下发的图片）也交给多模态
                        question.images.extend(images);
                        question.attachments.clear();
                    }
                    Err(e) => {
                        crate::diag::log("cert", &format!("第 {} 题 题干附件下载失败：{e}", no));
                        log.push(format!("第 {} 题：题干附件下载失败（{e}）", no));
                        continue;
                    }
                }
            }

            let outcome = match crate::answer_queue::ask(&agent, &client, &question, &task_dir).await
            {
                Ok(outcome) => outcome,
                Err(e) => {
                    crate::diag::log("cert", &format!("第 {} 题 作答失败：{e}", no));
                    log.push(format!("第 {} 题：作答失败（{e}）", no));
                    continue;
                }
            };
            let answer = match outcome {
                crate::answer_queue::AskOutcome::Answered(answer) => answer,
                crate::answer_queue::AskOutcome::Skipped { reason } => {
                    crate::diag::log("cert", &format!("第 {} 题 跳过：{reason}", no));
                    log.push(format!("第 {} 题：跳过（{reason}）", no));
                    continue;
                }
            };
            crate::diag::log(
                "cert",
                &format!(
                    "第 {} 题 交付={} 产物={} 正文={}",
                    no,
                    answer.deliverable.label(),
                    answer.artifacts.len(),
                    brief(&answer.text, 60)
                ),
            );

            let is_choice = !matches!(
                question.kind.as_str(),
                "short" | "term" | "essay" | "blank" | "code"
            );
            let written: Result<WriteReport> = match question.kind.as_str() {
                // 简答类：正文写进页面富文本，产物传进页面自己的上传口。
                // 「附件即答案」的题正文本来是空的（摘要不交），所以这类题的
                // 成功只能靠附件真落地——落地不了就报错，绝不空着算成功。
                "short" | "term" | "essay" => (|| -> Result<WriteReport> {
                    let (html, files) = editor_payload(&answer)?;
                    crate::diag::log(
                        "cert",
                        &format!(
                            "第 {} 题 富文本 {} 字，待传附件 {} 个",
                            no,
                            html.chars().count(),
                            files.len()
                        ),
                    );
                    let mut report = WriteReport::default();
                    if !html.trim().is_empty() {
                        crate::platform::page_set_prose(app, label, &item.block_ref, &html)?;
                        report.prose = html.chars().count();
                    } else {
                        crate::diag::log(
                            "cert",
                            &format!("第 {} 题 正文为空（附件即答案），跳过正文写入", no),
                        );
                    }
                    if !files.is_empty() {
                        let names = files
                            .iter()
                            .map(|f| f.name.as_str())
                            .collect::<Vec<_>>()
                            .join(" / ");
                        if !item.writable() || item.upload_ref.is_empty() {
                            crate::diag::log(
                                "cert",
                                &format!(
                                    "第 {} 题 要交 {} 个附件，但题块里没找到上传口（writable={}）",
                                    no,
                                    files.len(),
                                    item.writable()
                                ),
                            );
                            return Err(AppError::Page(format!(
                                "这一题要交 {} 个附件（{names}），但页面上找不到上传口，附件没有提交",
                                files.len()
                            )));
                        }
                        match crate::platform::page_upload_files(
                            app,
                            label,
                            &item.block_ref,
                            &item.upload_ref,
                            &files,
                        )? {
                            Some(out) => {
                                crate::diag::log(
                                    "cert",
                                    &format!(
                                        "第 {} 题 附件落地 {} 个，点亮 {} 个文件框，页面按钮：{}",
                                        no,
                                        out.uploaded,
                                        out.inputs,
                                        if out.driver.is_empty() {
                                            "无".to_string()
                                        } else {
                                            out.driver.join(" → ")
                                        }
                                    ),
                                );
                                report.uploads = out.uploaded;
                                report.uploaded = out.names;
                            }
                            None => {
                                return Err(AppError::Page(format!(
                                    "这一题要交附件（{names}），但页面没有可用的上传通道"
                                )))
                            }
                        }
                    }
                    if !report.landed() {
                        return Err(AppError::Page(
                            "这一题的正文和附件都没落到页面上".into(),
                        ));
                    }
                    Ok(report)
                })(),
                // 填空题：答案原文按空位切分写进输入框
                "blank" => {
                    let (payload, _hit) = clean_payload(&answer.text);
                    crate::platform::page_set_fields(app, label, &item.block_ref, &payload)
                        .map(|count| WriteReport {
                            prose: count,
                            ..Default::default()
                        })
                }
                // 在线编程题：源码原样写进编辑器，不跑、不截图、不点提交
                "code" => {
                    let (code, hits) =
                        unescape_code_entities(&crate::agent::sanitize_model_text(&answer.text));
                    if hits > 0 {
                        crate::diag::log(
                            "cert",
                            &format!("第 {no} 题 模型输出里的 HTML 实体已还原 {hits} 处再写入编辑器"),
                        );
                        say(
                            app,
                            label,
                            format!("第 {no} 题：代码里的 HTML 转义符号（&lt; &gt; &amp;）已还原为源码写法"),
                            "warn",
                        );
                    }
                    // Unicode 转义屏蔽只对人才呀生效：它的判题服务会把源码当 HTML
                    // 再过一遍；力扣的 monaco、牛客、学习通都是纯文本写入，转义字面
                    // 会留在编辑器里导致编译失败（实测已复现）。
                    let (code, shielded) = if is_rencaiya_page(app, label) {
                        shield_platform_escapes(&code, &item.code_lang)
                    } else {
                        (code, 0)
                    };
                    if shielded > 0 {
                        crate::diag::log(
                            "cert",
                            &format!(
                                "第 {no} 题 已把 {shielded} 处运算符写成 Unicode 转义（绕过页面判题服务的 HTML 转义）"
                            ),
                        );
                        say(
                            app,
                            label,
                            format!("第 {no} 题：平台会把 < > & 转义坏，已改用等价的 Unicode 转义写法"),
                            "warn",
                        );
                    }
                    let chars = code.chars().count();
                    crate::platform::page_set_code(app, label, &item.block_ref, &code)
                        .map(|_| WriteReport {
                            prose: chars,
                            ..Default::default()
                        })
                }
                // 选择 / 判断：把规范化后的提交值映射回选项下标
                _ => {
                    // 判定只有 `pick_options` 一份实现（字母整串 + 正文匹配两级都在
                    // 里面），整页模式必须走同一个入口 `resolve_options`。曾经这里
                    // 用 `picks_from` 自己拼了一套「只认字母」的判法，模型回「栈」
                    // 时单页能命中、整页却变成假歧义（解析有歧义 → 待人工）。
                    // 信封缺失由 agent\mod.rs 统一记 answer.envelope.miss（必须在
                    // strip 之前判），此处不要再重复判。
                    // 自审：写回前把这道题逐项核对一遍。否定问法答反、多选漏项
                    // 这两类错误靠第一遍直觉判断躲不掉，必须让模型把每个选项过一遍。
                    let audited =
                        self_audit(&agent, item, &answer.text, no, ai.thinking_scopes.recheck, &task_dir).await;
                    // 两遍不一致就仲裁（和单页模式同一条规则：不默认「后一遍对」）
                    let final_text = match audited {
                        Some(text) if normalize_answer(&text) != normalize_answer(&answer.text) => {
                            match tiebreak(
                                &agent,
                                item,
                                &answer.text,
                                &text,
                                no,
                                ai.thinking_scopes.recheck,
                                &task_dir,
                            )
                            .await
                            {
                                Some(third) => third,
                                None => text,
                            }
                        }
                        Some(text) => text,
                        None => answer.text.clone(),
                    };
                    let (payload, _hit) = clean_payload(&final_text);
                    let where_ = format!("第 {no} 题 qid={}", question.qid);
                    let bodies = option_bodies(&question);
                    // 第一次判定；判不出来才复核（先答后查）。
                    let first_try =
                        resolve_options(&question.kind, &final_text, &bodies, &where_);
                    let decided = match first_try {
                        Ok(picks) => Ok(picks),
                        Err(first) => {
                            let recheck_content = crate::answer_queue::question_content(
                                &agent, &client, &question, &task_dir,
                            )
                            .await
                            .ok();
                            let rechecked = match recheck_content {
                                Some(content) => tokio::time::timeout(
                                    Duration::from_secs(CERT_RECHECK_TIMEOUT_SECS),
                                    crate::answer_queue::recheck(
                                        &agent,
                                        content,
                                        &question,
                                        &final_text,
                                        &task_dir,
                                    ),
                                )
                                .await
                                .ok()
                                .flatten(),
                                None => None,
                            };
                            match rechecked {
                                Some((text, hint)) => {
                                    match resolve_options(&question.kind, &text, &bodies, &where_)
                                    {
                                        Ok(picks) => {
                                            crate::diag::log(
                                                "cert",
                                                &format!(
                                                    "第 {no} 题 复核改判：{first} → {}（候选 {hint}）",
                                                    letters_of(&picks)
                                                ),
                                            );
                                            Ok(picks)
                                        }
                                        Err(again) => {
                                            Err(crate::answer_queue::recheck_reason(&again))
                                        }
                                    }
                                }
                                None => Err(first),
                            }
                        }
                    };
                    let picks = match decided {
                        Ok(picks) => picks,
                        Err(reason) => {
                            // 个数不对 / 配不上选项 = 解析层没判出唯一的那个：
                            // 留痕让人来看，但不能拿「第一个」凑。整页模式没有
                            // 「切题」动作，这里的 continue 只跳过这一题。
                            crate::diag::log(
                                "cert",
                                &format!("第 {} 题 跳过：解析有歧义（{reason}）", no),
                            );
                            cert_ambiguous.push(format!(
                                "[{}] 第 {} 题（{}）解析歧义：{}\n  原始输出: {}",
                                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                                no,
                                kind_label(&question.kind),
                                reason,
                                brief(&payload, 80)
                            ));
                            say(app, label, format!("第 {no} 题 跳过（解析有歧义）"), "warn");
                            log.push(format!(
                                "第 {} 题：跳过（解析有歧义，待人工确认：{reason}）",
                                no
                            ));
                            continue;
                        }
                    };
                    crate::diag::log("cert", &format!("第 {} 题 命中下标={:?}", no, picks));
                    // 写回前对一次页面：选项顺序若在作答期间变了，按正文重映射，
                    // 绝不拿旧下标硬点（点中的会是相邻的另一项，日志还全对）
                    match align_options(app, label, item, &picks, no) {
                        Ok((target, mapped)) => write_choices(app, label, &target, &mapped)
                            .map(WriteReport::choices),
                        Err(reason) => Err(AppError::Api(reason)),
                    }
                }
            };

            match written {
                Ok(report) if report.landed() => {
                    filled += 1;
                    if is_choice {
                        filled_choice += 1;
                        expected.push((
                            item.index.clone(),
                            item.stem.clone(),
                            report.picks.clone(),
                        ));
                    }
                    // 成功文案必须说得清「落地的是什么」：附件题报附件数与文件名，
                    // 文字题报真实字数。旧实现报的是模型正文的前 24 个字，
                    // 于是「0 字 + 没附件」的题也显示成功。
                    let done_note = if report.uploads > 0 {
                        format!("附件 {} 个：{}", report.uploads, report.uploaded.join(" / "))
                    } else if report.prose > 0 {
                        format!("{} 字", report.prose)
                    } else {
                        format!("选中 {} 项", report.picks.len())
                    };
                    say(
                        app,
                        label,
                        format!("第 {no} 题 → {}", done_note),
                        "ok",
                    );
                    log.push(format!(
                        "第 {} 题：{} 已写入（{done_note}）",
                        no,
                        kind_label(&question.kind)
                    ));
                }
                Ok(_report) => {
                    // 写回接口没报错，但页面上一处内容都没落地——不能算成功
                    crate::diag::log("cert", &format!("第 {} 题 写回后没有落地内容", no));
                    say(app, label, format!("第 {no} 题 未落地"), "warn");
                    log.push(format!(
                        "第 {} 题：写回页面后没有落地内容（正文 0 字、没选项命中、没附件），未计入成功",
                        no
                    ));
                    problems.push(format!("第 {} 题：写回后没有落地内容", no));
                }
                Err(e) => {
                    crate::diag::log("cert", &format!("第 {} 题 写回失败：{e}", no));
                    say(app, label, format!("第 {no} 题 写回失败"), "warn");
                    log.push(format!("第 {} 题：写回页面失败（{e}）", no));
                    problems.push(format!("第 {} 题：{e}", no));
                    cert_ambiguous.push(format!(
                        "[{}] 第 {} 题（{}）没能按答案点选：{}\n  原始输出: {}",
                        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                        no,
                        kind_label(&question.kind),
                        e,
                        brief(&answer.text.trim(), 80)
                    ));
                }
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }

        // 写后回读（整页）：只数「有没有选中痕迹」会把「BD 只落 B」当成成功
        // （2026-11-17 nowcoder 事故）。这里按集合逐个比对：写回时记下每题的
        // 目标下标，回读拿页面实际选中集合比，少选、多选、找不到题都算不符。
        if !expected.is_empty() {
            match crate::platform::page_detect(app, label) {
                Ok(after) => {
                    // 整页一题都读不出选中态时，「读不到」不等于「没选上」：
                    // 这种站点的选中标记没有暴露成结构（纯图标之类），
                    // 逐个判不符只会把每题都报成异常。
                    let page_blind = after.questions.iter().all(|q| q.answered.is_empty());
                    let mut bad = 0usize;
                    for (index, stem, want) in &expected {
                        let found = after
                            .questions
                            .iter()
                            .find(|q| &q.index == index)
                            .or_else(|| {
                                let needle = stem.trim();
                                if needle.is_empty() {
                                    None
                                } else {
                                    after.questions.iter().find(|q| q.stem.trim() == needle)
                                }
                            });
                        let Some(q) = found else {
                            bad += 1;
                            crate::diag::log(
                                "cert.readback.mismatch",
                                &format!("整页回读：第 {} 题没再识别到，无法核对", index),
                            );
                            problems.push(format!(
                                "第 {index} 题回读时找不到（页面可能已切走），请人工核对"
                            ));
                            continue;
                        };
                        let mut got = q.answered.clone();
                        got.sort_unstable();
                        got.dedup();
                        if got.is_empty() && page_blind {
                            continue;
                        }
                        let mut want_sorted = want.clone();
                        want_sorted.sort_unstable();
                        want_sorted.dedup();
                        if got == want_sorted {
                            continue;
                        }
                        bad += 1;
                        crate::diag::log(
                            "cert.readback.mismatch",
                            &format!(
                                "整页回读不符：第 {} 题 目标 {:?}，页面 {:?}",
                                index, want_sorted, got
                            ),
                        );
                        problems.push(format!(
                            "第 {index} 题：应为 {want_sorted:?}，页面上只有 {got:?}"
                        ));
                        cert_ambiguous.push(format!(
                            "[{}] 第 {} 题 回读不符：目标 {:?}，页面 {:?}",
                            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                            index,
                            want_sorted,
                            got
                        ));
                    }
                    crate::diag::log(
                        "cert",
                        &format!(
                            "整页回读：{} 题逐个比对，{} 题对不上",
                            expected.len(),
                            bad
                        ),
                    );
                    if page_blind {
                        crate::diag::log(
                            "cert.readback.blind",
                            "整页读不出任何选中态，回读比对跳过（点击结果按接受处理）",
                        );
                        log.push(
                            "这一页读不出选中态，无法自动核对，交卷前请人工看一遍".to_string(),
                        );
                    } else if bad > 0 {
                        log.push(format!(
                            "回读发现 {bad} 题没按答案选全（已记入 cert-ambiguous.txt），交卷前请人工核对"
                        ));
                    }
                }
                Err(e) => crate::diag::log("cert", &format!("整页回读失败（不影响写回）：{e}")),
            }
        }

        crate::diag::log(
            "cert",
            &format!(
                "填答结束：成功 {} 题（其中选择类 {} 题），共 {} 题；回读存疑 {} 题；未展开分页 {} 题",
                filled,
                filled_choice,
                page.questions.len(),
                problems.len(),
                hidden
            ),
        );
        if hidden > 0 {
            log.push(format!(
                "另有 {hidden} 题在未展开的分页里，没有动它们；翻到那一页后再点一次小圆点即可补答"
            ));
        }
        write_cert_ambiguous(&ambiguous_path, &cert_ambiguous);
        return Ok(CertFillReport {
            filled,
            total: page.questions.len(),
            log,
            problems,
        });
    }

    // 一屏一题：只答当前这一屏，答完就停（不自动翻页，见下面的收尾）。
    // 页面切题往往整块重渲染，旧的 data-qq-ref 一定失效——所以每次写回前都会
    // 重新识别一遍（`align_options`），绝不复用上一轮的引用。
    let view = page;
    // 单题页同样要带课程名：编程题的语言往往只写在课程名里
    let context = page_context(&view);
    let mut visited = 0usize;
    let turn = 0usize;
    loop {
        let Some(item) = view.current().cloned() else {
            crate::diag::log("cert", "当前页没有再识别到题目，停止");
            break;
        };
        let no = turn + 1;
        visited = visited.max(no);
        crate::diag::log(
            "cert",
            &format!(
                "第 {} 题 收集 index={} kind={} 选项={} 把握={} 题干={}",
                no,
                item.index,
                item.kind,
                item.options.len(),
                item.confidence,
                brief(&item.stem, 60)
            ),
        );

        if item.stem.is_empty() && item.options.is_empty() {
            log.push(format!("第 {} 题：题干和选项都是空的，停止", no));
            crate::diag::log("cert", &format!("第 {} 题 空内容，停止", no));
            break;
        }
        if item.kind == "unknown" {
            log.push(format!(
                "第 {} 题：既没有选项也没有输入框，题型未支持，停止",
                no
            ));
            break;
        }
        // 题干只剩编辑器界面文字（「编写代码 全屏」）＝题面没认出来。这时候让模型
        // 硬答，它只能对着「编写代码」四个字写一段讲解，然后覆盖掉页面上已有的内容。
        if (item.kind == "editor" || item.kind == "code") && stem_is_ui_noise(&item.stem) {
            let shown = brief(&item.stem, 40);
            crate::diag::log(
                "cert",
                &format!("第 {no} 题 题干只有编辑器界面文字（{shown}），没认出题目正文，不答题"),
            );
            log.push(format!(
                "第 {no} 题：没认出题目正文（只看到「{shown}」），已跳过。请确认题面是否显示在这一屏"
            ));
            problems.push(format!("第 {no} 题：题面没认出来，未作答"));
            break;
        }
        let writable = item.writable();        if !writable {
            crate::diag::log(
                "cert",
                &format!(
                    "第 {} 题 没有题块引用（{}），只作答不写回",
                    no, item.confidence
                ),
            );
        }

        // 主观题：简答（多行文本框）与在线编程（代码编辑器）都走统一作答链路，
        // 只是写回方式不同。编程题只带中性课程上下文，语言以编辑器起始代码为准。
        if item.kind == "editor" || item.kind == "code" {
            let mut work = web_question(&item, turn);
            if item.kind == "code" {
                prepend_context(&mut work.stem, &context);
                append_starter_code(&mut work.stem, &item.code, turn);
                // 重做时把上一次的失败信息带上：页面结果面板里就有编译器/运行时的原话
                if let Some((status, text)) = code_failure_hint(app, label) {
                    append_code_failure(&mut work.stem, &status, &text);
                    say(app, label, "已带上上次运行结果，AI 会据此修正代码", "warn");
                }
            }
            match crate::answer_queue::ask(&agent, &client, &work, &task_dir).await {
                Ok(crate::answer_queue::AskOutcome::Answered(answer)) => {
                    crate::diag::log(
                        "cert",
                        &format!(
                            "第 {} 题 交付={} 正文 {} 字",
                            no,
                            answer.deliverable.label(),
                            answer.text.chars().count()
                        ),
                    );
                    // 主观题不套信封（正文本身就是交付物），但要先清洗：
                    // 把 think 块里的推演原样写进答题框，页面会把推演当正式答案收下。
                    let body = crate::agent::sanitize_model_text(&answer.text);
                    // 附件即答案：正文只是摘要，交上去是半成品。产物能传就传，
                    // 页面确实没有上传口时才如实报「请手动处理」（且不计成功）。
                    if item.kind == "editor" && answer.submits_attachment() && writable {
                        let files = match editor_payload(&answer) {
                            Ok((_, files)) => files,
                            Err(e) => {
                                crate::diag::log(
                                    "cert",
                                    &format!("第 {} 题 产物打包失败：{e}", no),
                                );
                                log.push(format!("第 {} 题：产物打包失败（{e}）", no));
                                Vec::new()
                            }
                        };
                        if files.is_empty() {
                            crate::diag::log(
                                "cert",
                                &format!(
                                    "第 {} 题 要求交付 {}，但没有可上传的产物文件",
                                    no,
                                    answer.deliverable.label()
                                ),
                            );
                            log.push(format!(
                                "第 {} 题：要求交附件（{}），但没有生成可上传的产物文件，请手动处理",
                                no,
                                answer.deliverable.label()
                            ));
                        } else if item.upload_ref.is_empty() {
                            crate::diag::log(
                                "cert",
                                &format!(
                                    "第 {} 题 要交 {} 个附件，但这一页没有找到上传口",
                                    no,
                                    files.len()
                                ),
                            );
                            log.push(format!(
                                "第 {} 题：页面上没有找到上传口，附件（{}）没能提交，请手动上传",
                                no,
                                files
                                    .iter()
                                    .map(|f| f.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(" / ")
                            ));
                        } else {
                            match crate::platform::page_upload_files(
                                app,
                                label,
                                &item.block_ref,
                                &item.upload_ref,
                                &files,
                            ) {
                                Ok(Some(out)) => {
                                    filled += 1;
                                    crate::diag::log(
                                        "cert",
                                        &format!(
                                            "第 {} 题 附件已上传 {} 个（{}）",
                                            no,
                                            out.uploaded,
                                            out.names.join(" / ")
                                        ),
                                    );
                                    log.push(format!(
                                        "第 {} 题：附件已上传 {} 个（{}）",
                                        no,
                                        out.uploaded,
                                        out.names.join(" / ")
                                    ));
                                }
                                Ok(None) => {
                                    log.push(format!(
                                        "第 {} 题：页面没有可用的上传通道，附件没能提交，请手动上传",
                                        no
                                    ));
                                }
                                Err(e) => {
                                    crate::diag::log(
                                        "cert",
                                        &format!("第 {} 题 附件上传失败：{e}", no),
                                    );
                                    log.push(format!("第 {} 题：附件上传失败（{e}）", no));
                                }
                            }
                        }
                    } else if !writable {
                        say(app, label, format!("第 {no} 题 没有题块引用，未写回"), "warn");
                        log.push(format!(
                            "第 {} 题（{}）：没定位到可写的元素（confidence={}），答案未写回页面，请手动填入：{}",
                            no,
                            item.index,
                            item.confidence,
                            brief(&body, 60)
                        ));
                    } else {
                        let written = if item.kind == "code" {
                            let (code, hits) = unescape_code_entities(&body);
                            if hits > 0 {
                                crate::diag::log(
                                    "cert",
                                    &format!(
                                        "第 {no} 题 模型输出里的 HTML 实体已还原 {hits} 处再写入编辑器"
                                    ),
                                );
                                say(
                                    app,
                                    label,
                                    format!("第 {no} 题：代码里的 HTML 转义符号（&lt; &gt; &amp;）已还原为源码写法"),
                                    "warn",
                                );
                            }
                            // Unicode 转义屏蔽只对人才呀生效：它的判题服务会把源码当 HTML
                    // 再过一遍；力扣的 monaco、牛客、学习通都是纯文本写入，转义字面
                    // 会留在编辑器里导致编译失败（实测已复现）。
                    let (code, shielded) = if is_rencaiya_page(app, label) {
                        shield_platform_escapes(&code, &item.code_lang)
                    } else {
                        (code, 0)
                    };
                            if shielded > 0 {
                                crate::diag::log(
                                    "cert",
                                    &format!(
                                        "第 {no} 题 已把 {shielded} 处运算符写成 Unicode 转义（绕过页面判题服务的 HTML 转义）"
                                    ),
                                );
                                say(
                                    app,
                                    label,
                                    format!("第 {no} 题：平台会把 < > & 转义坏，已改用等价的 Unicode 转义写法"),
                                    "warn",
                                );
                            }
                            crate::platform::page_set_code(app, label, &item.block_ref, &code)
                        } else {
                            crate::platform::page_set_prose(
                                app,
                                label,
                                &item.block_ref,
                                body.trim(),
                            )
                        };
                        match written {
                            Ok(via) => {
                                filled += 1;
                                crate::diag::log(
                                    "cert",
                                    &format!("第 {} 题 写入通道={via}", no),
                                );
                                log.push(if item.kind == "code" {
                                    format!(
                                        "第 {} 题（编程题）：代码已写入（{via}），请自行运行并点「下一题」",
                                        no
                                    )
                                } else {
                                    format!(
                                        "第 {} 题（简答）：已写入 {}（{via}）",
                                        no,
                                        brief(&body, 24)
                                    )
                                });
                            }
                            Err(e) => {
                                crate::diag::log(
                                    "cert",
                                    &format!("第 {} 题 写回失败：{e}", no),
                                );
                                log.push(format!("第 {} 题：写回失败（{e}）", no));
                            }
                        }
                    }
                }
                Ok(crate::answer_queue::AskOutcome::Skipped { reason }) => {
                    log.push(format!("第 {} 题：跳过（{reason}）", no));
                }
                Err(e) => {
                    crate::diag::log("cert", &format!("第 {} 题 作答失败：{e}", no));
                    log.push(format!("第 {} 题：作答失败（{e}）", no));
                }
            }
        } else {
            let prompt = cert_prompt(&item.stem, &item.options, cert_kind(&item));
            // 题面留一份给复核：`Ask::objective` 会把它拿走，而判出歧义时要拿同一份
            // 题面再问一次（`Ask::objective_checked` 的 payload 由智能体侧拼装）。
            let content = serde_json::Value::String(prompt);
            // 单题超时按思考档位取：Off 90s / Low 150s / Medium|High 240s。
            // 固定 120s 会把「深度思考仍在正常吐字」的请求判成超时，整题答案直接丢。
            let answer_wait = cert_answer_timeout(ai.thinking_scopes.objective);
            let answer = tokio::time::timeout(
                answer_wait,
                agent.answer(Ask::objective(content.clone()), &task_dir),
            )
            .await
            .map_err(|_| {
                AppError::Api(format!(
                    "第 {} 题作答超时（{}s，思考档位 {:?}）",
                    no,
                    answer_wait.as_secs(),
                    ai.thinking_scopes.objective
                ))
            })?
            .map_err(|e| AppError::Api(e.to_string()))?;
            crate::diag::log(
                "cert",
                &format!("第 {} 题 模型回答={}", no, brief(&answer.text, 80)),
            );

            // 写回：填空按空位数校验，选择按选项唯一匹配。
            // 判不出来的一律记为歧义、不写页面，但**绝不 continue** ——
            // 下面的翻页是唯一能推进页面的动作，跳过它会把同一题反复
            // 重答（外层 while 上限 60 次），比不写回还糟。
            //
            // 两条写回路径都必须先过 `sanitize_model_text` + `extract_envelope`
            // 再判定（见 `resolve_options` / `cert_blank_value`）：直接拿模型原文
            // 去匹配选项，`<answer>C</answer>` 里的 `answer` 会被当成选项字母，
            // 单选题会变成双选。
            let mut ambiguous: Option<String> = None;
            // 自审：客观题写回前逐项核对一遍（否定问法答反、多选漏项靠这一遍兜住）。
            // 只用第一遍的答案也照样能写，所以自审失败不阻断任何一步。
            let audited = if item.options.is_empty() {
                None
            } else {
                self_audit(&agent, &item, &answer.text, no, ai.thinking_scopes.recheck, &task_dir).await
            };
            let final_text = match audited {
                Some(text) if normalize_answer(&text) != normalize_answer(&answer.text) => {
                    // 两遍结论不同：不靠「后一遍总是对」这条拍脑袋规则，让第三遍
                    // 把两个候选摆在一起逐项定夺；仲裁失败就保留自审那一遍。
                    match tiebreak(
                        &agent,
                        &item,
                        &answer.text,
                        &text,
                        no,
                        ai.thinking_scopes.recheck,
                        &task_dir,
                    )
                    .await
                    {
                        Some(third) => third,
                        None => text,
                    }
                }
                Some(text) => text,
                None => answer.text.clone(),
            };
            // 判定 + 一次复核：`decide_fill` 只在判不出来时才去查资料再判一次。
            // 复核用的题面就是上面那份 `content`（已 clone 给主答一份）。
            let work_for_judge = web_question(&item, turn);
            let decided = decide_fill(
                &agent,
                &item,
                turn,
                &work_for_judge,
                &final_text,
                Some(content),
                &task_dir,
            )
            .await;
            match decided {
                // 填空题：答案原文就是要写进输入框的值。
                // 多空题先确认模型的段数与页面空位数一致：错位会把第 1 段塞进
                // 第 1 个框、后面的框空着交上去，比明确报错更伤人。
                Ok(CertFill::Text(value)) => {
                    if !writable {
                        say(app, label, format!("第 {no} 题 没有题块引用，未写回"), "warn");
                        log.push(format!(
                            "第 {} 题（{}）：没定位到可写的元素（confidence={}），答案未写回页面，请手动填入：{}",
                            no,
                            item.index,
                            item.confidence,
                            brief(value.trim(), 60)
                        ));
                    } else {
                        match crate::platform::page_set_fields(
                            app,
                            label,
                            &item.block_ref,
                            &value,
                        ) {
                            Ok(count) => {
                                filled += 1;
                                say(
                                    app,
                                    label,
                                    format!("第 {} 题 → {}", no, brief(value.trim(), 20)),
                                    "ok",
                                );
                                log.push(format!(
                                    "第 {} 题（{}）：填 {}（{} 个框）",
                                    no,
                                    item.index,
                                    brief(value.trim(), 24),
                                    count
                                ));
                            }
                            Err(e) => {
                                crate::diag::log(
                                    "cert",
                                    &format!("第 {} 题 写回失败：{e}", no),
                                );
                                log.push(format!("第 {} 题：写回失败（{e}）", no));
                            }
                        }
                    }
                }
                Ok(CertFill::Options(picks)) => {
                    let letters: String =
                        picks.iter().map(|i| (b'A' + *i as u8) as char).collect();
                    if !writable {
                        say(app, label, format!("第 {no} 题 没有题块引用，未写回"), "warn");
                        log.push(format!(
                            "第 {} 题（{}）：没定位到可点的选项（confidence={}），应选 {}，答案未写回页面，请手动点选",
                            no, item.index, item.confidence, letters
                        ));
                    } else {
                        crate::diag::log(
                            "cert",
                            &format!("第 {} 题 命中下标={:?}", no, picks),
                        );
                        // 写回前对一次页面：选项顺序若在作答期间变了，按正文重映射
                        let aligned = align_options(app, label, &item, &picks, no);
                        let (target, picks) = match aligned {
                            Ok(pair) => pair,
                            Err(reason) => {
                                log.push(format!("第 {} 题：{reason}", no));
                                problems.push(format!("第 {no} 题：{reason}"));
                                crate::diag::log("cert", &format!("第 {} 题 {reason}", no));
                                break;
                            }
                        };
                        match write_choices(app, label, &target, &picks) {
                            Ok(_confirmed) => {
                                filled += 1;
                                filled_choice += 1;
                                // 写后回读：点选项的成功判据只是「脚本没报错」，
                                // 点错元素同样不报错。回读一次页面确认真的记下了。
                                match crate::platform::page_detect(app, label) {
                                    Ok(after) => match after.current() {
                                        Some(after_q)
                                            if after_q.index != target.index
                                                && after_q.stem.trim() != target.stem.trim() =>
                                        {
                                            // 有的站点点完选项会自动跳到下一题，这时回读到的
                                            // 是另一道题的选择，比对只会制造假告警。
                                            crate::diag::log(
                                                "cert",
                                                &format!(
                                                    "第 {} 题 写回后页面已切到 [{}]，跳过回读比对",
                                                    no, after_q.index
                                                ),
                                            );
                                        }
                                        Some(after_q) => {
                                            let mut got = after_q.answered.clone();
                                            got.sort_unstable();
                                            let mut want = picks.clone();
                                            want.sort_unstable();
                                            if got == want {
                                                crate::diag::log(
                                                    "cert",
                                                    &format!(
                                                        "第 {} 题 回读确认：选中下标 {:?}",
                                                        no, got
                                                    ),
                                                );
                                            } else {
                                                crate::diag::log(
                                                    "cert.readback.mismatch",
                                                    &format!(
                                                        "第 {} 题 回读不符：写入 {:?}，页面显示 {:?}",
                                                        no, want, got
                                                    ),
                                                );
                                                log.push(format!(
                                                    "第 {} 题：写入 {:?} 后回读是 {:?}，可能点错了选项，请核对",
                                                    no, want, got
                                                ));
                                                problems.push(format!(
                                                    "第 {no} 题：应为 {want:?}，页面上只有 {got:?}"
                                                ));
                                            }
                                        }
                                        None => crate::diag::log(
                                            "cert",
                                            &format!("第 {} 题 回读没识别到题目，跳过比对", no),
                                        ),
                                    },
                                    Err(e) => crate::diag::log(
                                        "cert",
                                        &format!("第 {} 题 回读失败（不影响写回）：{e}", no),
                                    ),
                                }
                                say(app, label, format!("第 {} 题 → {}", no, letters), "ok");
                                log.push(format!(
                                    "第 {} 题（{}）：填 {}{}",
                                    no,
                                    item.index,
                                    letters,
                                    if item.answered.is_empty() {
                                        ""
                                    } else {
                                        "（原本已有选择）"
                                    }
                                ));
                            }
                            Err(e) => {
                                crate::diag::log(
                                    "cert",
                                    &format!("第 {} 题 写回失败：{e}", no),
                                );
                                log.push(format!("第 {} 题：写回失败（{e}）", no));
                                problems.push(format!("第 {no} 题：{e}"));
                            }
                        }
                    }
                }
                Err(reason) => {
                    crate::diag::log("cert", &format!("第 {} 题 未能判定：{reason}", no));
                    ambiguous = Some(reason);
                }
            }

            if let Some(reason) = ambiguous {
                // 文案里必须留「跳过」和「歧义」两个词：收尾弹幕只挑
                // 含 失败/跳过/配不上 的行，前端也按「歧义」认待人工。
                crate::diag::log(
                    "cert",
                    &format!("第 {} 题 跳过：解析有歧义（{reason}）", no),
                );
                say(app, label, format!("第 {} 题 跳过（解析有歧义）", no), "warn");
                log.push(format!(
                    "第 {} 题：跳过（解析有歧义，待人工确认：{reason}）",
                    no
                ));
                cert_ambiguous.push(format!(
                    "[{}] 第 {} 题（{}）解析歧义：{}\n  原始输出: {}",
                    chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                    no,
                    item.kind,
                    reason,
                    brief(answer.text.trim(), 80)
                ));
            }
        }

        // 不自动翻页（用户明确要求：取消「点击下一题翻页」）。
        // 「作答」和「推进」绑在一起时，写错一题也照样走掉，人来不及看；
        // 现在答完这一屏就停，翻页交给用户自己点。
        crate::diag::log(
            "cert",
            &format!("第 {} 题已作答，按设置不自动翻页，停在当前页", no),
        );
        log.push(format!(
            "第 {} 题已作答，停在这一页（不自动点「下一题」，请手动翻页后继续）",
            no
        ));
        break;
    }

    crate::diag::log(
        "cert",
        &format!(
            "填答结束：成功 {} 题（其中选择类 {} 题），共走过 {} 题",
            filled, filled_choice, visited
        ),
    );
    write_cert_ambiguous(&ambiguous_path, &cert_ambiguous);
    Ok(CertFillReport {
        filled,
        total: visited,
        log,
        problems,
    })
}

/// 在一份新的识别结果里找回同一道题
///
/// 优先按页内序号，序号对不上再按题干：有的站点点完选项会重排题号，
/// 但题干不会变。
#[cfg(target_os = "windows")]
fn same_question<'a>(
    after: &'a crate::site_detect::DetectPage,
    page: &crate::site_detect::PageQuestion,
) -> Option<&'a crate::site_detect::PageQuestion> {
    after
        .questions
        .iter()
        .find(|q| q.index == page.index)
        .or_else(|| {
            let stem = page.stem.trim();
            if stem.is_empty() {
                None
            } else {
                after.questions.iter().find(|q| q.stem.trim() == stem)
            }
        })
}

/// 按选项下标点选项，并**确认真的选上了**
///
/// 判据只有一条：停一帧后重新识别整页，看这一题的选中集合是不是等于目标集合。
/// 不再相信 `page_click_option` 返回的 `checked`——那是点击后同步读到的值，
/// React 受控组件在这一刻还没重渲染，永远是 false（2026-11-17 nowcoder 事故：
/// 多选题两个下标都「点成功」，页面只落下第一个，日志里五道题全都报没选中）。
///
/// 每点一个选项之间留 320ms：这类组件普遍带防抖动，连点只有第一下算数。
/// 目标没选全就再识别一次、拿新 ref 补点，最多补两轮；仍不全则报错，
/// 由调用方记成「没写回去」并阻断后续动作，而不是当成成功蒙混过去。
#[cfg(target_os = "windows")]
fn write_choices(
    app: &tauri::AppHandle,
    label: &str,
    page: &crate::site_detect::PageQuestion,
    picks: &[usize],
) -> Result<Vec<usize>> {
    if picks.is_empty() {
        return Err(AppError::Api(format!(
            "第 {} 题：没有可点的选项",
            page.index
        )));
    }
    let mut want = picks.to_vec();
    want.sort_unstable();
    want.dedup();

    // 读 → 补点 → 再读，最多三轮读取、两轮补点
    let mut got: Vec<usize> = Vec::new();
    // 整页一题都读不出选中态：说明这个站点的选中标记根本没有暴露成
    // 结构（纯 SVG 图标之类）。此时「读不到」不等于「没选上」，
    // 硬判失败会把每题都报成写回失败，比漏报更难用。
    let mut readback_blind = false;
    for round in 0..3usize {
        let after = crate::platform::page_detect(app, label)?;
        let Some(q) = same_question(&after, page) else {
            return Err(AppError::Api(format!(
                "第 {} 题 回读时没能再识别到这一题：页面已经切走了",
                page.index
            )));
        };
        got = q.answered.clone();
        got.sort_unstable();
        got.dedup();
        readback_blind = after.questions.iter().all(|q| q.answered.is_empty());
        if got == want {
            crate::diag::log(
                "cert",
                &format!(
                    "第 {} 题 点选确认：选中下标 {:?}（第 {} 轮）",
                    page.index,
                    got,
                    round + 1
                ),
            );
            return Ok(got);
        }
        if round == 2 {
            break;
        }
        let missing: Vec<usize> = want.iter().copied().filter(|i| !got.contains(i)).collect();
        crate::diag::log(
            "cert",
            &format!(
                "第 {} 题 第 {} 轮点选后页面是 {:?}，补点 {:?}",
                page.index,
                round + 1,
                got,
                missing
            ),
        );
        for idx in &missing {
            let Some(option_ref) = q.option_refs.get(*idx) else {
                return Err(AppError::Api(format!(
                    "第 {} 题 选项下标 {} 越界：页面只认出 {} 个选项",
                    page.index,
                    idx,
                    q.option_refs.len()
                )));
            };
            crate::platform::page_click_option(app, label, option_ref)?;
            std::thread::sleep(std::time::Duration::from_millis(320));
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
    }

    if readback_blind {
        crate::diag::log(
            "cert.readback.blind",
            &format!(
                "第 {} 题：整页读不出选中态，无法核对 {:?}（已按点击结果接受）",
                page.index, want
            ),
        );
        return Ok(want);
    }
    Err(AppError::Api(format!(
        "第 {} 题 目标下标 {:?}，页面上只选中 {:?}",
        page.index, want, got
    )))
}

/// 把这一轮的歧义题写进 `cert-ambiguous.txt`
///
/// 没有歧义就不建文件：空文件会让人以为扫描出问题了。
/// 写失败只记日志——留痕是辅助产物，不能因为它把整轮作答判失败。
fn write_cert_ambiguous(path: &std::path::Path, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let mut text = format!(
        "== {} 认证页解析歧义 {} 题（未写回，需人工确认）==\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        lines.len()
    );
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    if let Err(e) = std::fs::write(path, text) {
        crate::diag::log("cert", &format!("歧义留痕写入失败：{e}"));
    } else {
        crate::diag::log(
            "cert",
            &format!("歧义留痕 {} 题 → {}", lines.len(), path.display()),
        );
    }
}

/// 填空题的提交值：多空题先校验段数与页面空位数一致
///
/// 单空题（最常见）**不做段数校验**，但要先过 `clean_payload`：
/// 模型的原文里可能带着 `think` 块或信封标签，直接塞进输入框就是脏数据。
/// 只有 `blanks >= 2` 才走 `work::normalize_answer` 的严格校验——多空题
/// 错位是「静默写错」（第 1 段进第 1 个框，后面的框空着交上去），
/// 比明确报歧义伤害大得多。
#[cfg(target_os = "windows")]
fn cert_blank_value(
    page: &crate::site_detect::PageQuestion,
    n: usize,
    raw: &str,
) -> std::result::Result<String, String> {
    let (payload, _hit) = clean_payload(raw);
    if page.blanks <= 1 {
        return Ok(payload);
    }
    // 填空的规范化输出用换行分隔，正好对上 fill_js 的 `split("\n")`
    let work = web_question(page, n);
    match crate::api::work::normalize_answer(&work, &payload) {
        Ok(crate::api::work::Normalized::Certain(value)) => Ok(value),
        Ok(crate::api::work::Normalized::Ambiguous { reason, .. }) => Err(reason),
        Err(e) => Err(format!("空位数校验失败：{e}")),
    }
}

/// 页面题块 → 统一题目视图
///
/// 学习通的题型编码与「作业1」的 `timu_kind` 对齐：0 单选 / 1 多选 /
/// 2 填空 / 3 判断 / 4 简答。智能体只看这层，不再关心页面 DOM。
#[cfg(target_os = "windows")]
fn web_question(page: &crate::site_detect::PageQuestion, i: usize) -> crate::models::WorkQuestion {
    use crate::models::{WorkAttachment, WorkOption, WorkQuestion};

    let (kind, type_code) = match page.kind.as_str() {
        "choice" => ("single", 0),
        "multiple" => ("multiple", 1),
        "judge" => ("judge", 3),
        "input" => ("blank", 2),
        "editor" => ("short", 4),
        // 在线编程题：页面自带代码编辑器，答案是一段源码
        "code" => ("code", 5),
        _ => ("other", -1),
    };
    let options = page
        .options
        .iter()
        .enumerate()
        .map(|(k, text)| {
            let letter = (b'A' + k as u8) as char;
            WorkOption {
                label: letter.to_string(),
                // 页面文本自带「A.」编号：这里先剥一层，题面里再补字母，
                // 否则会印成「A. A. 哈希表」，模型也跟着把字母抄进答案
                text: option_body(text).to_string(),
                // 判断题的提交值是 radio 的 value（true/false）；选择题用字母
                value: page
                    .option_values
                    .get(k)
                    .filter(|v| !v.is_empty())
                    .cloned()
                    .unwrap_or_else(|| letter.to_string()),
                images: page
                    .option_images
                    .get(k)
                    .cloned()
                    .unwrap_or_default(),
            }
        })
        .collect();
    let attachments = page
        .attachments
        .iter()
        .map(|item| WorkAttachment {
            name: item.name.clone(),
            object_id: item.object_id.clone(),
            suffix: item.suffix.clone(),
            href: item.href.clone(),
        })
        .collect();
    WorkQuestion {
        qid: if page.qid.is_empty() {
            format!("web{}", i + 1)
        } else {
            page.qid.clone()
        },
        index: i,
        kind: kind.to_string(),
        type_code,
        label: format!("{}.", i + 1),
        stem: page.stem.clone(),
        options,
        blanks: page.blanks,
        images: page.images.clone(),
        attachments,
    }
}

/// 页面级上下文：课程名 + 页面标题
///
/// 只提供事实，不做语言推断：课程名里出现「Java」不代表这道题必须用 Java，
/// 非编程课程（计算机导论、软件工程概论）也可能出现代码题，硬套语言会直接写错。
/// 语言线索由题目自己的编辑器起始代码提供，见 `code` 分支。
fn page_context(page: &crate::site_detect::DetectPage) -> String {
    let course = page.course.trim();
    let title = page.title.trim();
    if course.is_empty() && title.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    if !course.is_empty() {
        out.push_str(&format!("【课程】{course}\n"));
    }
    if !title.is_empty() && title != course {
        let brief: String = title.chars().take(60).collect();
        out.push_str(&format!("【页面标题】{brief}\n"));
    }
    out
}

/// 把上下文放到题干最前面；已经带过就不重复加
fn prepend_context(stem: &mut String, context: &str) {
    if context.is_empty() || stem.starts_with(context) {
        return;
    }
    *stem = format!("{context}{stem}");
}

/// 还原代码文本里的 HTML 实体，直到不再有可识别的实体为止
///
/// 页面把代码投进 DOM 时常常转义：源码 `n <= N` 到了编辑器或结果面板里
/// 变成 `n &lt;= N`。这段文本一旦进了题干，模型会把它当成「题目给的写法」照抄，
/// 编译器随即报 `illegal start of expression`，之后每次重做都在复制同一份坏代码。
/// 代码交付的语义是源码原文，所以「进题干」和「写回编辑器」两个入口都还原。
///
/// 为什么按实体扫描而不是几张 `replace` 表：实体写法不止一种（`&lt;`、`&#60;`、
/// `&#x3C;`），而且页面可能转义两层（`&amp;lt;`）。一次扫描只剥一层，
/// 循环到没有实体为止，多层转义才能逐层还原干净。
fn unescape_code_entities(text: &str) -> (String, usize) {
    let mut out = text.to_string();
    let mut total = 0;
    // 每轮至少消掉一个实体，正常页面 1~2 轮；上限只为防病态输入无限循环
    for _ in 0..8 {
        let (next, hits) = unescape_entities_once(&out);
        if hits == 0 {
            break;
        }
        out = next;
        total += hits;
    }
    (out, total)
}

/// 一趟扫描：把 `&name;` / `&#nn;` / `&#xnn;` 解成字符
fn unescape_entities_once(text: &str) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut hits = 0;
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        // 实体名最长 `#x1F600` 这种也只有个位数，超过 12 个字符的一定不是实体，
        // 不往后找分号，避免把 `a & b; c` 误判成一整段
        let decoded = tail
            .find(';')
            .filter(|end| *end <= 12)
            .and_then(|end| entity_char(&tail[1..end]).map(|ch| (ch, end)));
        match decoded {
            Some((ch, end)) => {
                out.push(ch);
                hits += 1;
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    (out, hits)
}

/// 单个实体名 → 字符；认不出返回 None（保持原样）
fn entity_char(name: &str) -> Option<char> {
    match name {
        "lt" => return Some('<'),
        "gt" => return Some('>'),
        "amp" => return Some('&'),
        "quot" => return Some('"'),
        "apos" => return Some('\''),
        "nbsp" => return Some(' '),
        _ => {}
    }
    let number = name.strip_prefix('#')?;
    let code = match number.strip_prefix(['x', 'X']) {
        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
        None => number.parse::<u32>().ok()?,
    };
    char::from_u32(code)
}

/// 语言是否支持把运算符写成 Unicode 转义
///
/// JavaScript 的 `\u003c` 只能出现在标识符和字符串里，不能当运算符，必须先排除；
/// `javascript` 里也含 `java`，判断顺序不能反。
fn lang_accepts_unicode_escape(lang: &str) -> bool {
    let lang = lang.trim().to_ascii_lowercase();
    if lang.is_empty() || lang.contains("javascript") {
        return false;
    }
    lang.contains("java")
        || lang.contains("c++")
        || lang.contains("cpp")
        || lang.contains("csharp")
        || lang.contains("c#")
        || lang == "c"
        || lang.contains("text/x-c")
}

/// 当前页面是不是人才呀
///
/// 只有人才呀的判题服务会把源码当 HTML 再过一遍，需要 Unicode 转义屏蔽；
/// 其余站点必须写原生字符。这条判定按站点，不按语言。
fn is_rencaiya_page(app: &tauri::AppHandle, label: &str) -> bool {
    use tauri::Manager;
    app.get_webview(label)
        .and_then(|window| window.url().ok())
        .map(|url| url.as_str().contains("rencaiya.vip"))
        .unwrap_or(false)
}

/// 平台把源码当 HTML 处理时的应对：运算符改写成 Unicode 转义
///
/// 人才呀的判题接口在编译前把 `source_code` 当 HTML 过了一遍（实测同一份 Java
/// 代码，发原生 `<` 和发 `&lt;` 得到同一份 `')' expected`，回显里也都是 `&lt;`），
/// 运算符在到达编译器之前就已经变形，任何带比较的代码都不可能通过。
///
/// Java / C / C++ / C# 支持 Unicode 转义，且在词法分析之前就还原，所以把
/// `<` `>` `&` 写成 `\u003c` `\u003e` `\u0026` 语义完全等价（字符串、字符、
/// 注释里也一样），还能原样穿过这层 HTML 转义。实测 Accepted。
fn shield_platform_escapes(code: &str, lang: &str) -> (String, usize) {
    if !lang_accepts_unicode_escape(lang) {
        return (code.to_string(), 0);
    }
    let mut out = String::with_capacity(code.len());
    let mut hits = 0;
    for ch in code.chars() {
        match ch {
            '&' => {
                out.push_str("\\u0026");
                hits += 1;
            }
            '<' => {
                out.push_str("\\u003c");
                hits += 1;
            }
            '>' => {
                out.push_str("\\u003e");
                hits += 1;
            }
            _ => out.push(ch),
        }
    }
    (out, hits)
}

/// 编程题把编辑器里的代码补进题干
///
/// 这比「按课程名猜语言」可靠：编辑器里的代码带着这道题自己的语言与入口，
/// 模型照着往下写就不会把 Java 题写成 C。但要如实说明它可能只是上一次没通过的
/// 作答——页面会把历史答案回填进编辑器，把它当成「官方脚手架」就会整段照抄。
/// 没有代码时也要明确告诉模型，否则它可能以为「只改一行」而漏写完整程序。
fn append_starter_code(stem: &mut String, starter: &str, no: usize) {
    let (starter, hits) = unescape_code_entities(starter);
    if hits > 0 {
        crate::diag::log(
            "cert",
            &format!("编辑器现有代码里的 HTML 实体已还原 {hits} 处，避免模型照抄转义写法"),
        );
    }
    let starter = starter.trim();
    if starter.is_empty() {
        crate::diag::log(
            "cert",
            &format!("第 {no} 题 编辑器没有起始代码：按完整程序模式作答"),
        );
        stem.push_str("\n\n页面没有提供起始代码：请按题干要求写完整可运行程序。");
        return;
    }
    crate::diag::log(
        "cert",
        &format!("第 {no} 题 已注入编辑器起始代码 {} 字（待模型自判脚手架/历史残留）", starter.chars().count()),
    );
    stem.push_str(&format!(
        "\n\n以下是页面代码编辑器当前的完整内容。它通常是这道题的官方脚手架——\
判题机会把你的源码与它协同编译，并按它声明的入口调用你的代码；\
但它也可能混有历史作答的残留。请自行判断：与题面要求的函数名/签名一致、\
且只有空实现的是官方脚手架。写出与它协同可编译、可运行的源码：\n{starter}"
    ));
}

/// 读页面当前显示的代码运行结果（人才呀 `.result-status`）
///
/// 重做同一题时，上一次的失败信息还在结果面板里。不把它带进题干，
/// 模型看到的题面与上次完全相同，只能原样再写一遍错误的代码。
#[cfg(target_os = "windows")]
fn code_failure_hint(app: &tauri::AppHandle, label: &str) -> Option<(String, String)> {
    let raw = crate::platform::page_eval(app, label, &crate::site_detect::code_result_js()).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let status = value
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let text = value
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if !result_is_failure(&status, &text) {
        return None;
    }
    crate::diag::log(
        "cert",
        &format!(
            "页面运行结果：{} {}",
            brief(&status, 40),
            brief(&text, 160)
        ),
    );
    Some((status, text))
}

/// 页面结果是失败吗
///
/// 明确的「执行成功」优先：程序自己 print 出 error 不该触发返工。
/// 没有状态行时只认中文错误或明确的英文异常标记，避免把普通输出当错误。
fn result_is_failure(status: &str, text: &str) -> bool {
    let status_l = status.to_lowercase();
    if status_l.contains("执行成功") || (status_l.contains("通过") && !status_l.contains("不")) {
        return false;
    }
    const STATUS_KEYS: [&str; 8] = [
        "失败", "错误", "异常", "不通过", "编译", "超时", "error", "fail",
    ];
    if STATUS_KEYS.iter().any(|key| status_l.contains(key)) {
        return true;
    }
    const TEXT_KEYS: [&str; 7] = [
        "失败",
        "错误",
        "异常",
        "不通过",
        "exception",
        "traceback",
        "error:",
    ];
    let text_l = text.to_lowercase();
    TEXT_KEYS.iter().any(|key| text_l.contains(key))
}

/// 把上次运行结果接在题干末尾，模型才有机会修正
fn append_code_failure(stem: &mut String, status: &str, text: &str) {
    let (text, _hits) = unescape_code_entities(text);
    if !stem.contains("【页面当前显示的运行结果】") {
        stem.push_str("\n\n【页面当前显示的运行结果】");
    }
    if !status.is_empty() {
        stem.push_str(&format!("{status}\n"));
    }
    stem.push_str(text.trim());
    stem.push_str(
        "\n如果这是失败信息，请据此修正代码后重新输出完整源码；如果只是历史输出，不影响作答。",
    );
}

/// 规范化后的提交值 → 要点的选项下标
///
/// 曾经的 `picks_from`（只认字母）已删除：整页模式改走 `resolve_options` →
/// `pick_options`，判定逻辑只此一份，`WorkOption` 只经 `option_bodies` 投影成
/// 正文视图。字母 → 下标的换算由 `pick_options` 内部的 `letters_to_indices` 负责。
#[cfg(target_os = "windows")]
fn kind_label(kind: &str) -> &'static str {
    match kind {
        "single" => "单选",
        "multiple" => "多选",
        "judge" => "判断",
        "blank" => "填空",
        "short" => "简答",
        "term" => "名词解释",
        "essay" => "论述",
        "code" => "编程",
        _ => "作答",
    }
}

/// 题型行后面的那句提醒：题型是页面标注出来的，可能是错的
///
/// 真机上「多选被读成单选」是高频故障：徽标没读到、题干没有「哪些」这种线索，
/// 于是 `cert_kind` 落到 `choice`。如果复核时把「单选」当成铁律，就会把三个
/// 正确项硬压成一个（少选）。所以题型只作参考，逐项判定的结果优先。
#[cfg(target_os = "windows")]
fn kind_caveat(kind: &str) -> &'static str {
    match kind {
        "single" | "multiple" | "judge" | "choice" | "multi" => {
            "（取自页面标注；若逐项判定明显不止一个正确项，按判定结果为准，不要为了凑题型删掉正确项）"
        }
        _ => "",
    }
}

/// 题干只剩编辑器界面文字（「编写代码」「全屏」）？那就是题面没认出来
///
/// 真机事故：编程题的题干被识别成「编写代码 全屏」（编辑器卡片的标题栏），
/// 模型于是写了一段「什么是编写代码」的讲解贴进代码框，把真题目的事实、
/// 输入输出示例全丢了。这种情况宁可不答——写进去的是垃圾，还会覆盖页面内容。
#[cfg(target_os = "windows")]
fn stem_is_ui_noise(stem: &str) -> bool {
    const WORDS: &[&str] = &[
        "编写代码", "代码编写", "在线编程", "参考代码", "参考答案", "测试用例", "编辑器",
        "全屏", "运行代码", "提交代码", "恢复默认", "编写", "代码", "编辑", "编程", "运行",
        "执行", "提交", "保存", "重置", "清空", "格式化", "复制", "展开", "收起",
        // 学习通填空/简答的答案区在题面下自带这排提示，识别时会被并进题干
        "填写答案", "点击上传", "上传附件", "点击上传附件", "拖拽上传", "请输入答案",
        "请填写答案", "开始作答", "作答",
    ];
    // 标点与空白不算内容：「编写代码 / 全屏」和「编写代码 全屏」是同一串
    let text: String = stem
        .chars()
        .filter(|c| {
            !c.is_whitespace() && !"，。、；：！？…—·|/\\,.;:!?()（）【】[]{}<>\"'".contains(*c)
        })
        .collect();
    if text.is_empty() {
        return true;
    }
    let mut rest = text.as_str();
    for _ in 0..10 {
        let mut hit = false;
        for word in WORDS {
            if let Some(r) = rest.strip_prefix(word) {
                rest = r;
                hit = true;
            }
        }
        if !hit {
            break;
        }
    }
    rest.is_empty()
}

/// 一题写回之后的「落地证据」
///
/// 旧写法只看写回接口有没有报错就 `filled += 1`：正文 0 字、附件一个没传的题
/// 也计进成功，日志里同一个题号既出现「附件无法自动插入」又出现「第 N 题：简答 …」。
/// 现在成功必须有落地证据：有选项命中、有正文字数、或有附件真出现在页面上。
#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
struct WriteReport {
    /// 选择类命中并写回的选项下标
    picks: Vec<usize>,
    /// 正文真正写进页面的字数
    prose: usize,
    /// 页面上真出现的附件个数
    uploads: usize,
    /// 页面上真出现的附件名字
    uploaded: Vec<String>,
}

#[allow(dead_code)]
impl WriteReport {
    fn choices(picks: Vec<usize>) -> Self {
        Self {
            picks,
            ..Default::default()
        }
    }

    fn landed(&self) -> bool {
        !self.picks.is_empty() || self.prose > 0 || self.uploads > 0
    }
}

/// 主观题产物 → （富文本正文，需要在页面里上传的文件）
///
/// 正文与附件是两条腿：正文走富文本写回，产物走页面自己的上传口
/// （`platform::page_upload_files`，通用：只认 file input 与「上传/确认」按钮）。
#[cfg(target_os = "windows")]
fn editor_payload(
    answer: &crate::agent::AgentAnswer,
) -> Result<(String, Vec<crate::site_detect::EditorFile>)> {
    use crate::agent::ArtifactKind;

    // 附件即答案：答题框只放产物，模型正文是给自己看的摘要，不能交两遍
    // 正文先清洗：think 块里的推演进了编辑器，就变成正式答案的一部分了。
    let text = if answer.submits_attachment() {
        String::new()
    } else {
        crate::agent::sanitize_model_text(&answer.text)
    };
    let html = if text.trim().is_empty() {
        String::new()
    } else {
        crate::api::work::answer_html(&text, &[], &[])
    };

    // 组合形态会同时产出 PNG 与 DOCX：图已经在文档里，不再单独传一张
    let has_docx = answer.artifacts.iter().any(|a| a.kind == ArtifactKind::Docx);
    let mut files = Vec::new();
    for artifact in &answer.artifacts {
        match artifact.kind {
            ArtifactKind::Png if has_docx => {}
            ArtifactKind::Png => files.push(editor_file(&artifact.path, "image/png")?),
            ArtifactKind::Docx => files.push(editor_file(
                &artifact.path,
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            )?),
            // 网页通用输入没有「源码附件」通道：`Project` 只给博思主观作业用
            ArtifactKind::Source => {}
        }
    }
    Ok((html, files))
}

#[cfg(target_os = "windows")]
fn editor_file(path: &std::path::Path, mime: &str) -> Result<crate::site_detect::EditorFile> {
    use base64::Engine;

    let bytes = std::fs::read(path)
        .map_err(|e| AppError::Store(format!("读取产物失败 {}: {e}", path.display())))?;
    Ok(crate::site_detect::EditorFile {
        name: path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("answer")
            .to_string(),
        mime: mime.to_string(),
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

/// 题干附件落到本地，返回补给题干的资料说明
///
/// 地址在页面里解析（同源的 `/ananas/status`，卡片自己也是这么做的），
/// 字节由宿主下载：CDN 是 `http://d0.cldisk.com/...`，HTTPS 页面里 fetch
/// 会被混合内容规则直接拦掉。Word 抽正文给模型；表格类给本地路径读。
#[cfg(target_os = "windows")]
async fn prefetch_attachments(
    app: &tauri::AppHandle,
    label: &str,
    client: &crate::api::client::ChaoxingClient,
    page: &crate::site_detect::PageQuestion,
    task_dir: &std::path::Path,
    slot: usize,
) -> Result<(String, Vec<String>)> {
    use std::fmt::Write as _;

    // 题目 id 来自页面，不能直接拼路径；用题块下标保证唯一且安全
    let data_dir = task_dir.join(format!("web-{}-data", slot + 1));
    let _ = std::fs::remove_dir_all(&data_dir);
    std::fs::create_dir_all(&data_dir)
        .map_err(|e| AppError::Store(format!("创建附件目录失败: {e}")))?;

    let mut notes = String::new();
    // 附件里的图片统一收集成多模态输入：docx 内嵌公式/表格截图、直接下发的图片
    let mut images: Vec<String> = Vec::new();
    for (pos, item) in page.attachments.iter().enumerate() {
        let (bytes, real_name) = if !item.object_id.is_empty() {
            // 页面里有卡片会先问 `/ananas/status/<objectId>` 要签名地址，
            // 这里照做；真正落在 CDN 上的字节由宿主取（页面会被混合内容拦住）
            let (url, name) = crate::platform::page_resolve_attachment(app, label, &item.object_id)?;
            let bytes = client.get_file(&url, "https://mooc1-2.chaoxing.com/").await?;
            (bytes, name)
        } else if let Some(href) = item.href.as_deref().filter(|h| !h.trim().is_empty()) {
            (crate::platform::page_fetch_bytes(app, label, href)?, String::new())
        } else {
            continue;
        };

        let mut name = if item.name.trim().is_empty() {
            real_name
        } else {
            item.name.clone()
        };
        let suffix = if item.suffix.is_empty() {
            name.rsplit_once('.').map(|(_, ext)| ext.to_lowercase()).unwrap_or_default()
        } else {
            item.suffix.to_lowercase()
        };
        let file_name = safe_file_name(&name, pos, &suffix);
        name = file_name.clone();
        let path = data_dir.join(&file_name);
        std::fs::write(&path, &bytes)
            .map_err(|e| AppError::Store(format!("保存附件失败: {e}")))?;
        crate::diag::log(
            "cert",
            &format!("题干附件 {name}（{} 字节）已保存到 {}", bytes.len(), path.display()),
        );
        if suffix == "docx" {
            match crate::api::doc::docx_text(&bytes) {
                Ok(body) => {
                    let _ = write!(notes, "\n【题目附件 {name}】\n{body}\n");
                }
                Err(e) => {
                    let _ = write!(
                        notes,
                        "\n【题目附件 {name}】正文读取失败（{e}），文件在 {}\n",
                        path.display()
                    );
                }
            }
            // docx 里的公式、表格截图抽不进正文，必须当图交给多模态
            match crate::api::doc::docx_images(&bytes) {
                Ok(mut inner) => images.append(&mut inner),
                Err(e) => {
                    crate::diag::log("cert", &format!("题干附件 {name} 内嵌图片提取失败：{e}"));
                }
            }
        } else if matches!(suffix.as_str(), "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp") {
            // 直接下发的图片附件：不用落盘再读，直接转 data URL
            use base64::Engine;
            let mime = if suffix == "jpg" { "jpeg" } else { suffix.as_str() };
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            images.push(format!("data:image/{mime};base64,{encoded}"));
            let _ = write!(notes, "\n【题目附件 {name}】已作为图片交给模型\n");
        } else {
            let _ = write!(
                notes,
                "\n【题目附件 {name}】文件已下载到本地：{}\n（需要数据时用这个路径读取，不要重新下载）\n",
                path.display()
            );
        }
    }
    Ok((notes, images))
}

/// 附件名可能带路径分隔符或为空，落盘前收一下
#[cfg(target_os = "windows")]
fn safe_file_name(raw: &str, pos: usize, suffix: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let trimmed = cleaned.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    if suffix.is_empty() {
        format!("附件{}", pos + 1)
    } else {
        format!("附件{}.{}", pos + 1, suffix)
    }
}

/// 日志里截断长文本：题干和模型回答可能几百字，全量写会把日志冲成天书
fn brief(text: &str, max: usize) -> String {
    let one_line = text.replace(['\n', '\r'], " ");
    if one_line.chars().count() <= max {
        return one_line;
    }
    let head: String = one_line.chars().take(max).collect();
    format!("{head}…")
}

/// 题干指纹：把数字抹成 `#` 再比。
///
/// 认证页的题干常常连着倒计时/题号，`倒计时 01:29:46` 每秒都不同，
/// 直接比字符串会得出「页面变了」，于是同一页被反复作答几十遍。
///
/// 现在 Single 模式不再自动翻页，已经没有调用点了；留着是因为它是「判断
/// 两屏是不是同一题」的唯一正确做法——将来若恢复自动翻页（或做别的切题
/// 判定），直接用这个，别再写一次字符串相等。
#[allow(dead_code)]
fn stem_key(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_digit = false;
    for c in text.chars() {
        if c.is_numeric() {
            if !in_digit {
                out.push('#');
            }
            in_digit = true;
        } else {
            out.push(c);
            in_digit = false;
        }
    }
    out.trim().to_string()
}

/// 拼认证页的单题题面
///
/// 选项用 A/B/C 标注而不是 0/1/2：模型对字母的遵循度明显更高，
/// 也让 `pick_options` 的解析只需要认字母。
///
/// 输出格式**不在本地重复写**，直接引用 `work::ANSWER_ENVELOPE_RULES`：
/// 系统提示与题库提示词各抄一份的话，改一处漏一处就会出现
/// 「一个入口教 `<answer>`、另一个入口还在教逗号分隔」的分裂。
fn cert_prompt(stem: &str, options: &[String], kind: &str) -> String {
    let mut text = String::from("请作答下面这道题。\n\n");
    text.push_str(stem);
    text.push('\n');
    // 题型必须写进题面：页面上「多选/单选」的徽标在页头，模型看不到，
    // 只给一堆选项的话它只能猜——多选最容易因此只选一项（少选）。
    // 措辞对判错留了后路：单选也可能真的有多项正确。
    match kind {
        "multiple" => text.push_str(
            "题型：多选（答案可能不止一项：逐项判定，把所有正确的都写上）\n",
        ),
        "judge" => text.push_str("题型：判断（答案只有「对」或「错」）\n"),
        "input" => {}
        _ => text.push_str(
            "题型：单选（通常只有一项正确；若题目问「哪些/正确的有」，则可能不止一项）\n",
        ),
    }
    text.push_str("\n选项：\n");
    for (i, option) in options.iter().enumerate() {
        text.push_str(&format!(
            "{}. {}\n",
            (b'A' + i as u8) as char,
            option_body(option)
        ));
    }
    text.push('\n');
    // 这三条是正确率的直接来源（真机错题：问「哪个不是流程控制语句」答了 for；
    // 多选题只给一个字母；选项一多就只看最像的那个）。
    text.push_str(
        "答题纪律：\n\
         1. 先把题目要求读准：问的是「正确的是」还是「不是/不正确/不属于/除外」，否定问法要反着选。\n\
         2. 逐项判断每个选项，不要只看最像的那个；多选题要把每个选项都判一遍，别漏。\n\
         3. 判完对一遍：单选恰好 1 个、多选 2 个以上、判断题只有对/错。\n\n",
    );
    text.push_str(crate::api::work::ANSWER_ENVELOPE_RULES);
    text
}

/// 去掉选项自带的「A.」「A、」「A)」前缀
///
/// 页面上的 `.option-item` 文本本身就带字母编号，题面里再补一层
/// 会变成「A. A. 哈希表」，模型容易跟着抄坏。
///
/// **必须紧跟分隔符才算编号**。旧实现是「首字母是字母就砍掉、再砍分隔符」，
/// 于是没有编号的选项被削掉首字母：`for`→`or`、`if`→`f`、`return`→`eturn`。
/// 这既污染题面（模型看到的是 `or`），也让写回时的正文比对错位——正是
/// 「选项被截断」那一类错题的来源。
fn option_body(option: &str) -> &str {
    let trimmed = option.trim();
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return trimmed;
    };
    if !first.is_ascii_alphabetic() {
        return trimmed;
    }
    let rest = chars.as_str();
    // 允许「A .」这种字母与分隔符之间夹空格
    let after = rest.trim_start();
    let mut it = after.chars();
    match it.next() {
        Some(sep)
            if sep == '.'
                || sep == '、'
                || sep == ')'
                || sep == '）'
                || sep == ':'
                || sep == '：'
                || sep == '．' =>
        {
            let body = it.as_str().trim_start();
            if body.is_empty() {
                trimmed
            } else {
                body
            }
        }
        // 首字母后面不是分隔符：它是正文的一部分（`if`、`for`、`return`），
        // 或者是别的编号形态（`A 哈希表`），原样保留最安全
        _ => trimmed,
    }
}

/// 这道题按哪种题型来判（页面标签 + 题干问法两道保险）
///
/// 页面标签可能写在题块之外（真机：顶部「多选题 (1/5)」），探针拿不到
/// `type_hint`，但题干问法本身就判得出来。判题型、自审、写回三处都必须
/// 用同一份结论，否则自审按单选问、写回按多选判，等于自己跟自己打架。
#[cfg(target_os = "windows")]
fn cert_kind(page: &crate::site_detect::PageQuestion) -> &'static str {
    if matches!(page.kind.as_str(), "choice" | "judge")
        && page.options.len() >= 3
        && crate::site_detect::stem_says_multi(&page.stem)
    {
        return "multiple";
    }
    match page.kind.as_str() {
        "choice" => "choice",
        "multiple" => "multiple",
        "judge" => "judge",
        "input" => "input",
        _ => "choice",
    }
}

/// 自审提示词：同一道题再问一遍，但强制逐项判定
///
/// 第一遍答错的两大来源在真机上各有一例：否定问法（「哪个不是流程控制语句」
/// 答了 `for`）和多选漏项（只给一个字母）。这两类错误共有的特点是「看起来
/// 都像对的」，靠一次性的直觉判断躲不掉，必须让模型把每个选项都过一遍。
#[cfg(target_os = "windows")]
fn audit_prompt(stem: &str, options: &[String], kind: &str, first: &str) -> String {
    let mut text = String::from(
        "这是你刚做过的一道题，现在复核。不要迁就上一轮的结论，从头独立判断一遍。\n\n",
    );
    text.push_str(stem.trim());
    if !options.is_empty() {
        text.push_str("\n\n选项：\n");
        for (i, option) in options.iter().enumerate() {
            text.push_str(&format!(
                "{}. {}\n",
                (b'A' + i as u8) as char,
                option_body(option)
            ));
        }
    }
    text.push_str(&format!(
        "\n题型：{}{}\n上一轮答案：{}\n\n复核步骤：\n",
        kind_label(match kind {
            "multiple" => "multiple",
            "judge" => "judge",
            "input" => "blank",
            _ => "single",
        }),
        kind_caveat(kind),
        if first.trim().is_empty() { "（空）" } else { first.trim() }
    ));
    text.push_str(
        "1. 圈限定词：问的是「正确」还是「不正确／不属于／不是／除外」，有没有「最」「都」「必须」「至少」。否定问法最容易答反。\n\
         2. 逐项判定：每个选项一行，形如「A: 否 —— 不是流程控制语句」。所有选项都要判，包括看起来明显对的。\n\
         3. 对账：把判为「是」的选项数与题型要求对一遍（单选恰好 1 个，多选 2 个及以上）；对不上就回头重判，不要硬凑。\n\
         4. 与上一轮不同的话，以这一轮的结论为准。\n\n\
         本次例外：标签外允许逐项判断（每个选项一行），其余格式照下面执行。\n",
    );
    text.push_str(crate::api::work::ANSWER_ENVELOPE_RULES);
    text
}

/// 客观题自审：写回前再核对一遍，返回复核后的答案正文（判不出来就返回 `None`）
///
/// 四个「不许」：
/// 1. 不许因为自审失败就丢答案——超时、请求失败、输出读不懂，一律沿用第一遍；
/// 2. 不许自审无限重试——一题只审一次；
/// 3. 不许把自审的推理写进答题框——`Ask::objective` 已剥信封，这里再取一次正文；
/// 4. 不许静默改判——第一遍与复核不一致时写 `answer.selfcheck` 留痕，
///    让人能从日志里看出「这题是被自审救回来的」还是「被自审改坏的」。
/// 追加一遍「带指令的独立判断」，返回剥掉信封后的答案正文
///
/// 自审和仲裁共用这条通道。所有失败（超时 / 请求失败 / 输出读不懂）都返回
/// `None`，由调用方沿用上一遍的答案——一次复核失败不许把已经拿到的答案弄丢。
#[cfg(target_os = "windows")]
async fn extra_pass(
    agent: &crate::agent::AnswerAgent,
    prompt: String,
    no: usize,
    what: &str,
    level: crate::ai_store::ThinkingLevel,
    task_dir: &std::path::Path,
) -> Option<String> {
    let wait = cert_answer_timeout(level);
    let answered = tokio::time::timeout(
        wait,
        agent.answer(
            crate::agent::Ask::objective(serde_json::Value::String(prompt)),
            task_dir,
        ),
    )
    .await;
    let text = match answered {
        Err(_) => {
            crate::diag::log(
                "answer.selfcheck",
                &format!("第 {} 题 {what}超时（{}s），沿用已有答案", no, wait.as_secs()),
            );
            return None;
        }
        Ok(Err(e)) => {
            crate::diag::log(
                "answer.selfcheck",
                &format!("第 {} 题 {what}失败（{e}），沿用已有答案", no),
            );
            return None;
        }
        Ok(Ok(answer)) => answer.text,
    };
    let (payload, _hit) = clean_payload(&text);
    if payload.trim().is_empty() {
        crate::diag::log(
            "answer.selfcheck",
            &format!("第 {} 题 {what}没给出答案，沿用已有答案", no),
        );
        return None;
    }
    Some(payload)
}

#[cfg(target_os = "windows")]
async fn self_audit(
    agent: &crate::agent::AnswerAgent,
    page: &crate::site_detect::PageQuestion,
    first: &str,
    no: usize,
    level: crate::ai_store::ThinkingLevel,
    task_dir: &std::path::Path,
) -> Option<String> {
    if page.options.is_empty() {
        return None;
    }
    let kind = cert_kind(page);
    let prompt = audit_prompt(&page.stem, &page.options, kind, first);
    crate::study_overlay::activity("model", "自审：逐项核对这道题");
    let payload = extra_pass(agent, prompt, no, "自审", level, task_dir).await?;
    let changed = normalize_answer(&payload) != normalize_answer(first);
    crate::diag::log(
        "answer.selfcheck",
        &format!(
            "第 {} 题 自审：第一遍「{}」→ 复核「{}」（{}）",
            no,
            brief(first.trim(), 24),
            brief(payload.trim(), 24),
            if changed { "改判" } else { "维持" }
        ),
    );
    Some(payload)
}

/// 仲裁提示词：两遍结论不一致时，把两个候选一起摆出来让人判哪一个对
///
/// 没有这一步的话，「后一遍总是对」就是一条拍脑袋的规则：自审也可能被同一
/// 个误读带跑（题干里的「不是」两遍都漏掉），于是错误答案被"复核"确认为正确。
/// 摆出两个候选之后，模型必须回到逐项判定、再回头对候选，改判才有依据。
#[cfg(target_os = "windows")]
fn tiebreak_prompt(
    stem: &str,
    options: &[String],
    kind: &str,
    first: &str,
    second: &str,
) -> String {
    let mut text = String::from(
        "同一道题出现了两个不同的答案。不要客气，也不要默认后一个对：回到题目本身，逐项判一遍，再决定哪个候选站得住。\n\n",
    );
    text.push_str(stem.trim());
    text.push_str("\n\n选项：\n");
    for (i, option) in options.iter().enumerate() {
        text.push_str(&format!(
            "{}. {}\n",
            (b'A' + i as u8) as char,
            option_body(option)
        ));
    }
    text.push_str(&format!(
        "\n题型：{}{}\n候选答案：\n甲：{}\n乙：{}\n\n判定步骤：\n",
        kind_label(match kind {
            "multiple" => "multiple",
            "judge" => "judge",
            "input" => "blank",
            _ => "single",
        }),
        kind_caveat(kind),
        if first.trim().is_empty() {
            "（空）".to_string()
        } else {
            brief(first.trim(), 60)
        },
        if second.trim().is_empty() {
            "（空）".to_string()
        } else {
            brief(second.trim(), 60)
        }
    ));
    text.push_str(
        "1. 圈限定词：问的是「正确」还是「不正确／不属于／不是／除外」，有没有「最」「都」「必须」「至少」。\n\
         2. 逐项判定：每个选项一行，「A: 是 —— 理由」或「A: 否 —— 理由」，所有选项都要判。\n\
         3. 回到候选：与逐项判定一致的那个候选胜出；两个都不一致就以你自己的判定为准。\n\
         4. 对账：单选恰好 1 个、多选 2 个及以上，对不上就重判，不要硬凑。\n\n\
         本次例外：标签外允许逐项判断（每个选项一行），其余格式照下面执行。\n",
    );
    text.push_str(crate::api::work::ANSWER_ENVELOPE_RULES);
    text
}

/// 两遍不一致时仲裁：返回第三遍的结论（失败就保留自审那一遍）
#[cfg(target_os = "windows")]
async fn tiebreak(
    agent: &crate::agent::AnswerAgent,
    page: &crate::site_detect::PageQuestion,
    first: &str,
    second: &str,
    no: usize,
    level: crate::ai_store::ThinkingLevel,
    task_dir: &std::path::Path,
) -> Option<String> {
    if page.options.is_empty() {
        return None;
    }
    let kind = cert_kind(page);
    let prompt = tiebreak_prompt(&page.stem, &page.options, kind, first, second);
    crate::study_overlay::activity("model", "仲裁：两遍答案不一致，逐项定夺");
    let payload = extra_pass(agent, prompt, no, "仲裁", level, task_dir).await?;
    crate::diag::log(
        "answer.selfcheck",
        &format!(
            "第 {} 题 仲裁：甲「{}」/ 乙「{}」→ 定「{}」（{}）",
            no,
            brief(first.trim(), 20),
            brief(second.trim(), 20),
            brief(payload.trim(), 20),
            if normalize_answer(&payload) == normalize_answer(second) {
                "取自审那一遍"
            } else {
                "两遍都否掉，以仲裁为准"
            }
        ),
    );
    Some(payload)
}

/// 按选项**正文**把下标从旧顺序映射到新顺序（纯函数，便于单测）
///
/// 任何一项在新选项里找不到就整体失败：这时候写回就是在赌，赌错的代价是
/// 「选了另一个选项还不报错」，比不写回严重得多。
#[cfg(target_os = "windows")]
fn remap_by_body(old: &[String], new: &[String], picks: &[usize]) -> Option<Vec<usize>> {
    let mut mapped = Vec::with_capacity(picks.len());
    for i in picks {
        let body = option_body(old.get(*i)?).trim().to_string();
        let j = new.iter().position(|o| option_body(o).trim() == body)?;
        mapped.push(j);
    }
    Some(mapped)
}

/// 写回前对一次页面：模型看到的选项和页面此刻的选项必须是同一套
///
/// 页面重渲染、懒加载、翻页动画都可能让选项顺序在「识别」与「点击」之间变掉。
/// 拿着旧下标去点，点中的就是相邻的另一项——**这比答错更隐蔽**：日志里
/// 「命中下标=[2]」「点选确认：选中下标 [2]」全对，人却看到选了另一个选项。
/// 所以写回前重新识别一次，按**选项正文**把下标重映射到新顺序；正文在页面上
/// 已经找不到就不写，把这题交给人工，绝不按旧下标硬点。
#[cfg(target_os = "windows")]
fn align_options(
    app: &tauri::AppHandle,
    label: &str,
    item: &crate::site_detect::PageQuestion,
    picks: &[usize],
    no: usize,
) -> std::result::Result<(crate::site_detect::PageQuestion, Vec<usize>), String> {
    // 读不到就照旧写：这里是一道保险，不是必经闸门，别把本来能写的题卡死
    let Ok(page) = crate::platform::page_detect(app, label) else {
        return Ok((item.clone(), picks.to_vec()));
    };
    let Some(fresh) = same_question(&page, item) else {
        return Ok((item.clone(), picks.to_vec()));
    };
    if fresh.options == item.options {
        return Ok((fresh.clone(), picks.to_vec()));
    }
    let Some(mapped) = remap_by_body(&item.options, &fresh.options, picks) else {
        let lost = picks
            .iter()
            .find_map(|i| item.options.get(*i).map(|o| o.trim().to_string()))
            .unwrap_or_default();
        crate::diag::log(
            "cert.options.changed",
            &format!(
                "第 {} 题 选项在作答期间变了（「{}」已不在页面上），不写回",
                no,
                brief(&lost, 20)
            ),
        );
        return Err(format!(
            "选项在作答期间变了（「{}」已不在页面上），未写回，请人工核对",
            brief(&lost, 16)
        ));
    };
    crate::diag::log(
        "cert.options.changed",
        &format!(
            "第 {} 题 选项顺序/内容变化，下标 {:?} → {:?}（按选项正文重映射）",
            no, picks, mapped
        ),
    );
    Ok((fresh.clone(), mapped))
}

/// 模型原文 → 干净正文（先清洗，再取信封）
///
/// 顺序是硬约束，不能换、也不能省：
/// 1. `sanitize_model_text` 先摘掉 `think` / `analysis` 块、伪工具标记、
///    以及包着答案的围栏；
/// 2. `extract_envelope` 再取 `<answer>` 信封里的正文。
///
/// 省掉这两步（直接拿模型原文去匹配选项）是这条链上最严重的坑：
/// `<answer>C</answer>` 里的 `answer` 会被当成选项字母，
/// `strip_answer_prefix` 只认中文「答案」，滤完剩 `ANSWERCANSWER`，
/// 字母 A 和 C 同时命中 —— **单选题被写成双选**，而且不报错、静默提交。
///
/// 返回 `(payload, 是否命中信封)`；未命中时 payload 就是清洗后的全文，
/// 老格式（`答案是 B`）因此仍然可用。
fn clean_payload(raw: &str) -> (String, bool) {
    let cleaned = crate::agent::sanitize_model_text(raw);
    match crate::api::work::extract_envelope(&cleaned) {
        Some(inner) => (inner.trim().to_string(), true),
        None => (cleaned.trim().to_string(), false),
    }
}

/// 选择 / 判断题：模型原文 → 页面选项下标
///
/// 全链路只有这一处编排顺序（顺序的理由见 `clean_payload`），
/// 上层不要绕过它直接调 `pick_options`——字母判定与正文匹配都在
/// `pick_options` 里，自己拼一套「只认字母」的判法会把「栈」这种
/// 有效回答降级成假歧义。
/// `_where_` 保留位：信封缺失改由 `agent\mod.rs:485` 统一记
/// `answer.envelope.miss`（必须在 strip 之前判），这里不再重复判。
fn resolve_options(
    kind: &str,
    raw: &str,
    options: &[String],
    _where_: &str,
) -> std::result::Result<Vec<usize>, String> {
    let (payload, _hit) = clean_payload(raw);
    pick_options(kind, &payload, options)
}

/// 作业题（`WorkQuestion`）的选项 → `pick_options` 要的「选项正文」视图
///
/// 整页模式拿到的是作业题模型，选项带 `label`/`text`/`value` 三个字段；
/// 判定只认正文（字母由下标与 `letters_to_indices` 推出），所以这里取 `text`。
/// 下标与 `question.options` 严格一一对应，结果可以直接交给 `write_choices`。
///
/// 剥一层页面自带的「A.」编号：不剥的话题面会出现「A. A. 哈希表」，
/// 模型照着抄，写回时正文比对也跟着错位。`option_body` 是幂等的——
/// 已经剥干净、以字母开头的正文（`for`）不会二次被削。
fn option_bodies(question: &crate::models::WorkQuestion) -> Vec<String> {
    question
        .options
        .iter()
        .map(|o| option_body(&o.text).to_string())
        .collect()
}

/// 一道客观题算出来的写回值（**先算后写**：复核要再算一次，不能先把页面改了）
#[cfg(target_os = "windows")]
#[derive(Debug, Clone, PartialEq, Eq)]
enum CertFill {
    /// 选择题 / 判断题：命中选项的下标
    Options(Vec<usize>),
    /// 填空题：要写进输入框的文本（多空已用 `\n` 分好段）
    Text(String),
}

#[cfg(target_os = "windows")]
impl CertFill {
    /// 日志用的一句话描述
    fn label(&self) -> String {
        match self {
            CertFill::Options(picks) => picks.iter().map(|i| (b'A' + *i as u8) as char).collect(),
            CertFill::Text(value) => brief(value.trim(), 24),
        }
    }
}

/// 判一次（不含复核）：把模型原文算成「要写什么」
#[cfg(target_os = "windows")]
fn decide_once(
    page: &crate::site_detect::PageQuestion,
    n: usize,
    work: &crate::models::WorkQuestion,
    raw: &str,
) -> std::result::Result<CertFill, String> {
    if page.kind == "input" {
        cert_blank_value(page, n, raw).map(CertFill::Text)
    } else {
        // 题型第二道保险：页面标签可能写在题块之外（真机：顶部「多选题 (1/5)」），
        // 探针拿不到 `type_hint`，但题干问法本身就判得出来。
        let kind = cert_kind(page);
        resolve_options(kind, raw, &page.options, &format!("第 {} 题 qid={}", n + 1, work.qid))
            .map(CertFill::Options)
    }
}

/// 判一次；判不出来（歧义）就用复核链再判一次
///
/// 认证页是第二条客观链路：这里的歧义同样值得查一轮资料，否则「待人工」有一半
/// 出自这里。三条护栏：
/// - 只在**已经判不出**时才复核（先答后查，不是先查后答）；
/// - 复核需要 `recheck_content`（题面）与候选，两者缺一就放弃，原样报歧义；
/// - 复核后仍判不出来时，reason 前缀「复核后仍歧义」，让人知道查过一轮了。
#[cfg(target_os = "windows")]
async fn decide_fill(
    agent: &crate::agent::AnswerAgent,
    page: &crate::site_detect::PageQuestion,
    n: usize,
    work: &crate::models::WorkQuestion,
    raw: &str,
    recheck_content: Option<serde_json::Value>,
    task_dir: &std::path::Path,
) -> std::result::Result<CertFill, String> {
    let first = match decide_once(page, n, work, raw) {
        Ok(fill) => return Ok(fill),
        Err(reason) => reason,
    };
    crate::diag::log(
        "cert",
        &format!("第 {} 题 判定不出（{first}），尝试复核", n + 1),
    );
    let Some(content) = recheck_content else {
        return Err(first);
    };
    // 复核单独计时：`cert_answer_timeout` 是「单题主答」的预算，复核是另一笔请求，
    // 挤进同一份预算里会让人以为主答变慢；这里固定 90s 上限，检索那层自己还有 25s。
    // 超时/跳过一律保留原来的歧义结论——复核失败不能把可解释的歧义变成失败。
    let rechecked = tokio::time::timeout(
        std::time::Duration::from_secs(CERT_RECHECK_TIMEOUT_SECS),
        crate::answer_queue::recheck(agent, content, work, raw, task_dir),
    )
    .await;
    let Ok(Some((text, hint))) = rechecked else {
        crate::diag::log(
            "cert",
            &format!("第 {} 题 复核无结果（超时或跳过），保留原判定", n + 1),
        );
        return Err(first);
    };
    match decide_once(page, n, work, &text) {
        Ok(fill) => {
            crate::diag::log(
                "cert",
                &format!(
                    "第 {} 题 复核改判：{first} → {}（候选 {hint}）",
                    n + 1,
                    fill.label()
                ),
            );
            Ok(fill)
        }
        Err(again) => Err(crate::answer_queue::recheck_reason(&again)),
    }
}

/// 从模型回答里定位选项下标
///
/// 三级判定，每一级都只在上一级判不出来时才用，且**每一级都不猜**：
/// 1. 清洗后整串就是字母（`B` / `A,C` / `ABD`）——再按题型校验个数，
///    单选/判断必须恰好 1 个、多选至少 2 个，个数不对算歧义；
/// 2. 选项正文出现在回答里——只认**唯一命中**，且要么正文够长（≥4 字），
///    要么剥离前缀/标点后与正文完全相等；命中 2 个以上说明模型在罗列选项，
///    这时候取第一个就是猜；
/// 3. 回答里只有一个字母、其余都是「是」「选」这类虚词，才按该字母认。
///
/// 判不出来的返回 `Err(原因)`：上层把它记成「歧义待人工」而不是失败重答，
/// 因为同一道题重答几乎必然重现同样的歧义。
fn pick_options(
    kind: &str,
    answer: &str,
    options: &[String],
) -> std::result::Result<Vec<usize>, String> {
    if options.is_empty() {
        return Err("这一题没有选项可供匹配".to_string());
    }
    let norm = normalize_answer(answer);
    if norm.is_empty() {
        return Err(format!(
            "模型输出「{}」清洗后没有可识别内容",
            brief(answer.trim(), 30)
        ));
    }

    // 一级：整串字母
    if norm.chars().all(|c| c.is_ascii_uppercase()) {
        let count = norm.chars().count();
        let picks = letters_to_indices(&norm, options.len());
        // 越界字母（4 个选项却答 F）或被去重（`AA`）时下标数会少于字母数：
        // 连「答的是哪几项」都说不清，直接算歧义。
        if picks.len() != count {
            return Err(format!(
                "回答「{norm}」里有不存在的选项（共 {} 个选项）",
                options.len()
            ));
        }
        return check_pick_count(kind, picks);
    }

    // 二级 a：剥离前缀/标点后，回答正好等于某个选项正文（精确等值，可判定）
    let stripped = strip_answer_prefix(answer);
    if !stripped.is_empty() {
        let exact: Vec<usize> = options
            .iter()
            .enumerate()
            .filter(|(_, option)| option_body(option).trim() == stripped)
            .map(|(i, _)| i)
            .collect();
        if exact.len() == 1 {
            return check_pick_count(kind, exact);
        }
    }

    // 二级 b：正文出现在回答里且唯一命中，正文够长（≥4 字）才认
    let hits: Vec<usize> = options
        .iter()
        .enumerate()
        .filter(|(_, option)| {
            let body = option_body(option).trim();
            body.chars().count() >= 4 && answer.contains(body)
        })
        .map(|(i, _)| i)
        .collect();
    if hits.len() == 1 {
        return check_pick_count(kind, hits);
    }
    if hits.len() > 1 {
        return Err(format!(
            "回答同时命中 {} 个选项（{}），无法唯一确定",
            hits.len(),
            letters_of(&hits)
        ));
    }

    // 三级：只有一个字母，其余是「是」「选」这类虚词
    let letters: String = norm.chars().filter(|c| c.is_ascii_uppercase()).collect();
    let others = norm.chars().count().saturating_sub(letters.chars().count());
    if !letters.is_empty() && others <= 2 && letters.chars().count() <= options.len() {
        let picks = letters_to_indices(&letters, options.len());
        if picks.len() == letters.chars().count() {
            return check_pick_count(kind, picks);
        }
    }

    Err(format!(
        "回答「{}」里既没有可识别的字母，也没有唯一匹配的选项正文",
        brief(answer.trim(), 30)
    ))
}

/// 按题型校验命中个数
///
/// 单选给多个字母是**歧义**：那说明模型自己也没定下来，替它挑一个就是猜。
/// 多选只给一个字母则照写不误：它可能只认定这一项，判成歧义会让整题留白，
/// 而「点一个 + 记一条告警」至少把确定的那项交上去。
fn check_pick_count(kind: &str, picks: Vec<usize>) -> std::result::Result<Vec<usize>, String> {
    if picks.is_empty() {
        return Err("没有匹配到任何选项".to_string());
    }
    if matches!(kind, "choice" | "judge" | "single") {
        if picks.len() != 1 {
            // 真机事故：题型徽标在页头，Q3「在C语言中，关于多维数组的声明和访问，以下说法
            // 正确的是？」被认成 choice，模型答 BCD → 判歧义 → 复核 → 跳过，整页 0 分。
            // 题型判错不该直接丢答案：按多选**试写**，点选后回读就是最硬的判据
            // （单选控件的点击互斥，回读只会剩一个；多选则三个都在）。回读不符时
            // write_choices 会报「回读不符」并把实际选中写进日志，不静默提交。
            crate::diag::log(
                "cert.multi.inferred",
                &format!(
                    "单选题给了 {} 个答案（{}），按多选试写，以回读结果判定题型",
                    picks.len(),
                    letters_of(&picks)
                ),
            );
        }
    } else if kind == "multiple" && picks.len() < 2 {
        crate::diag::log(
            "cert.multi.one",
            &format!(
                "多选题只给了 1 个选项（{}），按单选写回并告警",
                letters_of(&picks)
            ),
        );
    }
    Ok(picks)
}

/// 下标 → 字母串（日志与歧义原因用）
fn letters_of(picks: &[usize]) -> String {
    picks.iter().map(|i| (b'A' + *i as u8) as char).collect()
}

/// 去掉「答案是」这类前缀与标点空白，用于和选项正文做精确等值比较
fn strip_answer_prefix(answer: &str) -> String {
    let mut text = answer.trim();
    // 长的先剥：「正确答案是」不能先被「答案」啃掉一半
    for prefix in [
        "正确答案是",
        "正确答案",
        "正确选项",
        "答案是",
        "答案",
        "选项",
        "选",
    ] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim_start();
        }
    }
    text.chars()
        .filter(|c| {
            !c.is_whitespace()
                && !"，、,;；。.：:！!？?（）()【】[]{}<>《》\"'“”‘’*_`#~".contains(*c)
        })
        .collect()
}

/// 去掉空白、标点、markdown 强调符号和「答案是」这类前缀
///
/// 模型偶尔会加粗输出（`**B**`）或写成「答案是B」，
/// 这些噪声不先清掉，纯字母判断永远过不去。
fn normalize_answer(answer: &str) -> String {
    let mut text: String = answer
        .chars()
        .filter(|c| !c.is_whitespace() && !"，、,;；。.：:！!？?（）()【】[]*_`#\"'".contains(*c))
        .collect();
    for prefix in ["正确答案是", "正确答案", "正确选项", "答案", "选项"] {
        text = text.replace(prefix, "");
    }
    text.to_uppercase()
}

/// 字母 → 选项下标（越界丢弃，重复合并）
fn letters_to_indices(letters: &str, count: usize) -> Vec<usize> {
    let mut picks: Vec<usize> = Vec::new();
    for c in letters.chars() {
        if !c.is_ascii_uppercase() {
            continue;
        }
        let index = (c as u8 - b'A') as usize;
        if index < count && !picks.contains(&index) {
            picks.push(index);
        }
    }
    picks
}

#[cfg(test)]
mod cert_tests {
    use super::{
        append_code_failure, append_starter_code, audit_prompt, cert_blank_value, cert_kind,
        cert_prompt, option_body, page_context, pick_options, prepend_context, remap_by_body,
        resolve_options, result_is_failure, stem_is_ui_noise, stem_key, tiebreak_prompt,
        unescape_code_entities, lang_accepts_unicode_escape, shield_platform_escapes,
    };
    use crate::site_detect::PageQuestion;

    /// 页面上下文只带课程名/标题，不做任何语言推断
    #[test]
    fn page_context_is_neutral_facts_only() {
        let page = crate::site_detect::DetectPage {
            title: "第三章作业 - 学习通".into(),
            course: "Java程序设计".into(),
            ..Default::default()
        };
        let context = page_context(&page);
        assert!(context.contains("【课程】Java程序设计"), "{context}");
        assert!(context.contains("【页面标题】第三章作业"), "{context}");
        // 课程名里有 Java 也不能替题目决定语言：非编程课程同样可能出代码题
        assert!(!context.contains("必须用"), "上下文不该出现语言指令: {context}");

        let mut stem = "编写程序输出斐波那契数列前 20 项".to_string();
        prepend_context(&mut stem, &context);
        assert!(stem.starts_with("【课程】Java程序设计"), "{stem}");
        let once = stem.clone();
        prepend_context(&mut stem, &context);
        assert_eq!(stem, once, "上下文不应重复叠加");
    }

    /// 平台会把 < > & 当 HTML 转义坏：Java 类语言要改成等价的 Unicode 转义
    #[test]
    fn platform_escapes_are_shielded_with_unicode() {
        let (code, hits) = shield_platform_escapes("if (a < b && c > d) {}", "text/x-java");
        assert_eq!(code, "if (a \\u003c b \\u0026\\u0026 c \\u003e d) {}");
        // `<`、`>` 加两个 `&` 一共 4 处
        assert_eq!(hits, 4);

        // 脚本语言的 `\u003c` 不是运算符，改了反而编译不过
        assert_eq!(
            shield_platform_escapes("if a < b: pass", "python").0,
            "if a < b: pass"
        );
        assert_eq!(
            shield_platform_escapes("if (a < b) {}", "javascript").0,
            "if (a < b) {}"
        );
        // 没认出语言时不猜
        assert_eq!(shield_platform_escapes("a < b", "").0, "a < b");

        assert!(lang_accepts_unicode_escape("text/x-java"));
        assert!(lang_accepts_unicode_escape("text/x-c++src"));
        assert!(lang_accepts_unicode_escape("c_cpp"));
        assert!(!lang_accepts_unicode_escape("javascript"));
        assert!(!lang_accepts_unicode_escape("python"));
    }

    /// 语言线索只来自这道题自己的起始代码；没有脚手架时明确说明，不能装作有
    #[test]
    fn starter_code_supplies_language_without_course_guess() {
        let mut stem = "补全下面的程序".to_string();
        append_starter_code(&mut stem, "public class Main { }", 1);
        assert!(stem.contains("public class Main"), "{stem}");
        // 判断权交给模型：注入的是事实（协同编译/按入口调用/可能有历史残留），
        // 不是行为禁令
        assert!(stem.contains("协同编译"), "{stem}");
        assert!(stem.contains("历史作答"), "{stem}");
        assert!(stem.contains("自行判断"), "{stem}");

        let mut plain = "编写一个排序程序".to_string();
        append_starter_code(&mut plain, "   ", 2);
        assert!(plain.contains("页面没有提供起始代码"), "{plain}");
        assert!(
            plain.contains("写完整可运行程序"),
            "没有脚手架时要说明按实际情况写完整程序: {plain}"
        );
    }

    /// 页面转义过的代码必须还原，否则模型会照抄 `&gt;=` / `&lt;=` 写坏源码
    #[test]
    fn escaped_code_entities_are_restored() {
        let (code, hits) = unescape_code_entities("for (int i = D - 1; i &gt;= 1; i--) {");
        assert_eq!(code, "for (int i = D - 1; i >= 1; i--) {");
        assert_eq!(hits, 1);

        // 小于等于：`while (left &lt;= right)` 是二分题最常踩的那处
        let (le, _) = unescape_code_entities("while (left &lt;= right) {");
        assert_eq!(le, "while (left <= right) {");

        // 数字实体与十六进制实体同样是转义，写法不同而已
        let (dec, _) = unescape_code_entities("n &#60;= N");
        assert_eq!(dec, "n <= N");
        let (hex, _) = unescape_code_entities("n &#x3C;= N");
        assert_eq!(hex, "n <= N");

        // 双转义要逐层剥干净：一层只解出 `&lt;=`，循环后必须变成 `<=`
        let (twice, _) = unescape_code_entities("n &amp;lt;= N");
        assert_eq!(twice, "n <= N", "双转义没有剥到源码");

        // 源码里合法的单个 `&`（位运算）不能被当成实体
        let plain = "int a = b & c; int d = 1;";
        let (kept, hits) = unescape_code_entities(plain);
        assert_eq!(kept, plain);
        assert_eq!(hits, 0);

        let mut stem = "实现 maxBoxes".to_string();
        append_starter_code(&mut stem, "i &gt;= 1", 3);
        assert!(stem.contains("i >= 1"), "{stem}");
        assert!(!stem.contains("&gt;"), "题干里不该留下转义写法: {stem}");

        let mut failed = "实现 maxBoxes".to_string();
        append_code_failure(&mut failed, "编译错误", "Main.java:12: i &gt;= 1 处语法错误");
        assert!(failed.contains("i >= 1"), "{failed}");
        assert!(!failed.contains("&gt;"), "{failed}");
    }

    /// 页面运行结果里哪些算失败：执行成功但输出带 error 不能触发返工
    #[test]
    fn code_failure_result_is_recognized() {
        assert!(result_is_failure(
            "执行失败",
            "Exception in thread \"main\" java.util.NoSuchElementException"
        ));
        assert!(result_is_failure(
            "编译错误",
            "Main.java:12: error: ';' expected"
        ));
        assert!(result_is_failure(
            "",
            "Traceback (most recent call last):\n  File \"x.py\", line 1"
        ));
        // 明确成功：程序自己打印 error 也不算失败
        assert!(!result_is_failure("执行成功", "error count: 0"));
        assert!(!result_is_failure("执行成功", "通过 3/3"));
        assert!(!result_is_failure("", "暂无运行结果"));
    }

    /// 失败结果要真的进题干，且重复注入不会叠加标题
    #[test]
    fn failed_code_result_reaches_prompt() {
        let mut stem = "题目：实现 maxBoxes".to_string();
        append_code_failure(&mut stem, "编译错误", "Main.java:12: error: ';' expected");
        assert!(stem.contains("【页面当前显示的运行结果】"), "{stem}");
        assert!(stem.contains("编译错误"), "{stem}");
        assert!(stem.contains("';' expected"), "{stem}");
        append_code_failure(&mut stem, "编译错误", "again");
        assert_eq!(
            stem.matches("【页面当前显示的运行结果】").count(),
            1,
            "标题不应重复叠加"
        );
    }

    /// 认证页题干常带倒计时，秒数一变字符串就不同 —— 抹掉数字后必须相等，
    /// 否则「同一页反复作答 39 遍」的失控会复发
    #[test]
    fn stem_key_ignores_countdown_ticks() {
        assert_eq!(stem_key("倒计时 01: 29: 46"), stem_key("倒计时 01: 30: 01"));
        assert_eq!(stem_key("第 4 题 下列哪个说法正确？"), stem_key("第 7 题 下列哪个说法正确？"));
        assert_ne!(stem_key("倒计时 01: 29: 46"), stem_key("下列哪个说法正确？"));
        assert_eq!(stem_key(""), "");
    }

    fn options() -> Vec<String> {
        vec![
            "A. 哈希表".to_string(),
            "B. 链表".to_string(),
            "C. 栈".to_string(),
            "D. 队列".to_string(),
        ]
    }

    /// 单选：能唯一确定才返回值，判不出来必须 `Err`
    fn single(answer: &str) -> Vec<usize> {
        pick_options("choice", answer, &options()).expect("单选应该能唯一确定")
    }

    /// 多选
    fn multiple(answer: &str) -> Vec<usize> {
        pick_options("multiple", answer, &options()).expect("多选应该能唯一确定")
    }

    fn page(kind: &str, blanks: usize) -> PageQuestion {
        PageQuestion {
            index: "1".to_string(),
            visible: true,
            qid: "q1".to_string(),
            stem: "题干".to_string(),
            kind: kind.to_string(),
            options: Vec::new(),
            option_values: Vec::new(),
            answered: Vec::new(),
            blanks,
            editor: String::new(),
            attachments: Vec::new(),
            images: Vec::new(),
            option_images: Vec::new(),
            code: String::new(),
            code_lang: String::new(),
            // 判定只看题干/选项/空位数，引用类字段这里留空即可
            block_ref: String::new(),
            option_refs: Vec::new(),
            option_input_refs: Vec::new(),
            control_ref: String::new(),
            upload_ref: String::new(),
            upload_hint: String::new(),
            confidence: "high".to_string(),
            source: "test".to_string(),
        }
    }

    #[test]
    fn picks_single_letter() {
        assert_eq!(single("B"), vec![1]);
    }

    #[test]
    fn picks_multiple_letters_with_separators() {
        assert_eq!(multiple("A, C。"), vec![0, 2]);
        assert_eq!(multiple("ac"), vec![0, 2]);
    }

    #[test]
    fn rejects_out_of_range_letter() {
        // 选项只有 4 个，F 不是选项：越界字母连「答的是哪项」都说不清 → 歧义
        assert!(pick_options("choice", "F", &options()).is_err());
    }

    #[test]
    fn tolerates_markdown_and_prefix() {
        // 模型加粗、或者写成「答案是B」「选C」，都得认成唯一那个字母
        assert_eq!(single("**B**"), vec![1]);
        assert_eq!(single("答案是 B"), vec![1]);
        assert_eq!(single("选C"), vec![2]);
    }

    #[test]
    fn tolerates_concatenated_letters() {
        // 系统提示要求多选「按字母升序拼接」，没有分隔符
        assert_eq!(multiple("ABD"), vec![0, 1, 3]);
    }

    #[test]
    fn single_multi_letter_is_tried_as_multi() {
        // 题型判错不该把答案丢掉：单选给了多个字母 → 按多选试写，
        // 由点选后的回读决定到底是单选还是多选（真机 Q3 事故）
        assert_eq!(pick_options("choice", "AB", &options()).unwrap(), vec![0, 1]);
        assert_eq!(pick_options("judge", "BCD", &options()).unwrap(), vec![1, 2, 3]);
    }

    #[test]
    fn multiple_single_letter_is_written_with_warning() {
        // 多选只给一个字母：可能漏选，但留白的代价更大——按单选写回，日志里留告警
        assert_eq!(pick_options("multiple", "A", &options()).unwrap(), vec![0]);
    }

    #[test]
    fn falls_back_to_text_match() {
        // 短选项（单字「栈」）只认「剥离前缀/标点后完全相等」这种可判定的情形
        assert_eq!(single("栈"), vec![2]);
        assert_eq!(single("正确答案是栈。"), vec![2]);
    }

    #[test]
    fn short_option_with_explanation_is_ambiguous() {
        // 旧实现靠 `answer.contains("栈")` 命中，纯属巧合：解释里出现选项正文
        // 并不等于模型在选它，所以这条从「取第一个」改成歧义
        assert!(pick_options("choice", "正确答案是栈，因为后进先出", &options()).is_err());
    }

    #[test]
    fn long_body_unique_hit_is_accepted() {
        // 正文 ≥4 字且唯一命中：模型把选项抄了一遍，这种情况可以直接认
        let options = vec![
            "A. 先进先出".to_string(),
            "B. 后进先出".to_string(),
            "C. 随机存取".to_string(),
        ];
        assert_eq!(
            pick_options("choice", "后进先出", &options).unwrap(),
            vec![1]
        );
    }

    #[test]
    fn text_match_needs_unique_hit() {
        // 「不是 X 而是 Y」是最常见的双命中：两个选项正文都出现在回答里，
        // 取第一个正好取反，所以必须判歧义
        let options = vec![
            "A. 先进先出队列".to_string(),
            "B. 先进先出栈".to_string(),
            "C. 随机存取".to_string(),
        ];
        assert!(pick_options("choice", "不是先进先出队列，而是先进先出栈", &options).is_err());
    }

    #[test]
    fn blank_multi_slot_mismatch_is_ambiguous() {
        // 护栏：单空题保持原行为，模型给多少写多少
        assert_eq!(cert_blank_value(&page("input", 1), 0, " 甲 ").unwrap(), "甲");
        // 多空题段数对不上：宁可不写，也不能把第 1 段塞进第 1 个框、后面空着
        assert!(cert_blank_value(&page("input", 2), 0, "甲").is_err());
        // 段数对得上：按换行交给 fill_js（它自己按 "\n" 分框）
        assert_eq!(
            cert_blank_value(&page("input", 2), 0, "甲|乙").unwrap(),
            "甲\n乙"
        );
    }

    #[test]
    fn prompt_labels_options_with_letters() {
        let text = cert_prompt("题干", &options(), "choice");
        // 页面文本自带「A.」，题面不能再叠一层
        assert!(text.contains("A. 哈希表\n"));
        assert!(text.contains("D. 队列\n"));
        assert!(!text.contains("A. A."));
    }

    #[test]
    fn envelope_answer_is_not_misread() {
        // 本次改造最容易踩的一个坑：`<answer>C</answer>` 直接进 `pick_options`，
        // `strip_answer_prefix` 只认中文「答案」，滤完剩 `ANSWERCANSWER`，
        // 字母 A 和 C 同时命中 —— 单选题被写成双选。
        // `resolve_options` 先取信封，标签本身不许参与选项匹配。
        assert_eq!(
            resolve_options("choice", "<answer>C</answer>", &options(), "test").unwrap(),
            vec![2]
        );
        // 多选同理，且顺序必须按字母升序（信封内 `ABD`）
        assert_eq!(
            resolve_options("multiple", "<answer>ABD</answer>", &options(), "test").unwrap(),
            vec![0, 1, 3]
        );
    }

    #[test]
    fn think_block_never_reaches_options() {
        // 思考过程里提到了选项字母，但交付边界是信封内的那一个字母
        let raw = "<think>先排除 A 和 B，C 更省空间</think><answer>C</answer>";
        assert_eq!(resolve_options("choice", raw, &options(), "test").unwrap(), vec![2]);
        // 题型判成单选但信封给了两个字母：按多选试写，交给回读判真伪
        // （删掉「直接判歧义」的理由：题型来自页面徽标，徽标能读错，答案不能替模型丢）
        assert_eq!(
            resolve_options("choice", "<think>犹豫</think><answer>AB</answer>", &options(), "test").unwrap(),
            vec![0, 1]
        );
    }

    #[test]
    fn blank_envelope_is_unwrapped_before_fill() {
        // 单空题也要摘信封：`<answer>甲</answer>` 原样塞进输入框就是提交了标签
        assert_eq!(
            cert_blank_value(&page("input", 1), 0, "<answer>甲</answer>").unwrap(),
            "甲"
        );
        assert_eq!(
            cert_blank_value(&page("input", 2), 0, "<answer>甲|乙</answer>").unwrap(),
            "甲\n乙"
        );
    }

    #[test]
    fn prompt_follows_shared_envelope_rules() {
        // 题面里的输出格式必须来自 work::ANSWER_ENVELOPE_RULES，
        // 不能本地另抄一份「多选用逗号分隔」——那样两个入口会教出两种格式
        let text = cert_prompt("题干", &options(), "choice");
        assert!(text.contains("<answer>A</answer>"));
        assert!(!text.contains("逗号分隔"));
        assert!(crate::api::work::ANSWER_ENVELOPE_RULES.contains("<answer>甲|乙|丙</answer>"));
    }

    #[test]
    fn whole_page_path_shares_the_same_judgement() {
        // 整页（Multi）模式曾经的回归：它用只认字母的 `picks_from` 自己判，
        // 模型回「栈」这种正文时单页能命中、整页却变成假歧义进待人工。
        // 现在两条链共用 `resolve_options` → `pick_options`，结果必须一致。
        let short = vec!["栈".to_string(), "队列".to_string(), "链表".to_string()];
        assert_eq!(
            resolve_options("choice", "栈", &short, "第 1 题"),
            Ok(vec![0])
        );
        // 单字正文靠「去前缀后与选项正文完全相等」这一条兜底
        assert_eq!(
            resolve_options("choice", "答案是栈", &short, "第 1 题"),
            Ok(vec![0])
        );

        let long = vec![
            "先进先出".to_string(),
            "后进先出".to_string(),
            "随机存取".to_string(),
        ];
        // 长正文唯一命中
        assert_eq!(
            resolve_options("choice", "后进先出", &long, "第 2 题"),
            Ok(vec![1])
        );
        // 字母与正文指向同一个下标：两条路不会给出矛盾的答案
        assert_eq!(
            resolve_options("choice", "B", &long, "第 2 题"),
            Ok(vec![1])
        );
        // 命中两个就不猜：整页模式此刻应当留痕待人工，而不是随便挑一个
        assert!(resolve_options("choice", "先进先出还是后进先出", &long, "第 2 题").is_err());
    }

    /// 题干只由编辑器界面文字组成时不许答题：真机事故里题干是「编写代码 全屏」，
    /// 模型只好解释「什么叫编写代码」，然后贴进代码框覆盖了页面内容。
    #[test]
    fn stem_that_is_only_editor_chrome_is_rejected() {
        assert!(stem_is_ui_noise("编写代码 全屏"));
        assert!(stem_is_ui_noise("编写代码"));
        assert!(stem_is_ui_noise("全屏"));
        assert!(stem_is_ui_noise(""));
        assert!(stem_is_ui_noise("运行 / 提交 / 重置"));
        // 真题目一律放行
        assert!(!stem_is_ui_noise(
            "请编写程序，输入一个三位整数，计算它的各位数字之和。 示例： 输入：123 输出：6"
        ));
        assert!(!stem_is_ui_noise("编写代码实现一个快速排序"));
        assert!(!stem_is_ui_noise("2 请编写程序"));
    }

    /// 自审不是「再问一遍」：它必须要求逐项判定、圈否定词、与题型对账，
    /// 并且把上一轮的答案摆出来让人知道改没改判。
    #[test]
    fn audit_prompt_forces_item_by_item_check() {
        let text = audit_prompt("下列哪个不是流程控制语句？", &options(), "choice", "C");
        assert!(text.contains("否定问法"));
        assert!(text.contains("逐项判定"));
        assert!(text.contains("上一轮答案：C"));
        assert!(text.contains("A: 否"));
        assert!(text.contains("<answer>A</answer>"));
        // 多选要按题型名字问，label 不能写成「单选」
        let multi = audit_prompt("以下哪些属于加密算法？", &options(), "multiple", "AB");
        assert!(multi.contains("题型：多选"));
        // 题型只作参考：页面把多选标成单选时，不许为凑题型删掉正确项
        assert!(text.contains("按判定结果为准"), "{text}");
        assert!(!audit_prompt("水的沸点是____", &[], "input", "").contains("按判定结果为准"));
    }

    /// 题型判定的第二道保险：徽标读不到时靠题干问法判多选，
    /// 而且自审/判定/写回必须看到同一个结论（都走 `cert_kind`）。
    #[test]
    fn cert_kind_uses_stem_cue_when_badge_missing() {
        let mut page = PageQuestion::default();
        page.kind = "choice".to_string();
        page.stem = "1 下列哪些选项是函数声明？".to_string();
        page.options = options();
        assert_eq!(cert_kind(&page), "multiple");

        page.stem = "1 以下关于main函数的描述，正确的是？".to_string();
        assert_eq!(cert_kind(&page), "choice");

        page.kind = "multiple".to_string();
        assert_eq!(cert_kind(&page), "multiple");
    }

    /// 选项顺序在作答期间变了：下标必须跟着**正文**走，不能跟着位置走
    #[test]
    fn option_remap_follows_text() {
        let old = vec![
            "A. if".to_string(),
            "B. switch".to_string(),
            "C. for".to_string(),
            "D. return".to_string(),
        ];
        // 页面把 D 和 C 换了位置：正确答案还是 return，但下标从 3 变成 2
        let new = vec![
            "A. if".to_string(),
            "B. switch".to_string(),
            "C. return".to_string(),
            "D. for".to_string(),
        ];
        assert_eq!(remap_by_body(&old, &new, &[3]), Some(vec![2]));
        assert_eq!(remap_by_body(&old, &new, &[0, 1]), Some(vec![0, 1]));
        // 选项内容整个换了：映射不上就必须放弃写回，而不是按下标硬点
        let changed = vec![
            "A. 甲".to_string(),
            "B. 乙".to_string(),
            "C. 丙".to_string(),
            "D. 丁".to_string(),
        ];
        assert_eq!(remap_by_body(&old, &changed, &[3]), None);
    }

    /// 「单选题给了多个字母」的记录没变，但多了一条：题型判错的自审兜底
    #[test]
    fn prompt_carries_answer_discipline() {
        let text = cert_prompt("下列哪个不是流程控制语句？", &options(), "choice");
        assert!(text.contains("不是/不正确/不属于/除外"));
        assert!(text.contains("逐项判断"));
    }

    /// 两遍不一致时不许默认「后一遍对」：仲裁提示词必须把两个候选摆出来，
    /// 并且要求先逐项判定、再回头对候选。
    #[test]
    fn tiebreak_prompt_weighs_both_candidates() {
        let text = tiebreak_prompt(
            "下列哪个不是流程控制语句？",
            &options(),
            "choice",
            "A",
            "C",
        );
        assert!(text.contains("甲：A"), "{text}");
        assert!(text.contains("乙：C"), "{text}");
        assert!(text.contains("逐项判定"));
        assert!(text.contains("两个都不一致"));
        assert!(text.contains("<answer>A</answer>"));
    }

    /// 题型必须写进题面，否则模型只能猜；多选最常见的结果就是少选一项
    #[test]
    fn prompt_states_question_kind() {
        let multi = cert_prompt("以下哪些属于加密算法？", &options(), "multiple");
        assert!(multi.contains("题型：多选"), "{multi}");
        assert!(multi.contains("答案可能不止一项"));
        let single = cert_prompt("下列哪个不是流程控制语句？", &options(), "choice");
        assert!(single.contains("题型：单选"), "{single}");
        // 单选也要留后路：题干问「哪些」时不能被题面按死成一项
        assert!(single.contains("可能不止一项"));
        let judge = cert_prompt("IPv4 地址长度是 32 位。", &[], "judge");
        assert!(judge.contains("题型：判断"));
    }

    /// 没有「A.」编号的选项不能被削掉首字母
    ///
    /// 这是真机错题的来源之一：选项 `for`/`if`/`return` 在旧实现里分别变成
    /// `or`/`f`/`eturn`——模型看到的题面和写回时的正文比对都是错的。
    #[test]
    fn option_body_keeps_first_letter_without_label() {
        assert_eq!(option_body("for"), "for");
        assert_eq!(option_body("if"), "if");
        assert_eq!(option_body("return"), "return");
        assert_eq!(option_body("f(x)"), "f(x)");
        // 带编号的照旧剥掉编号
        assert_eq!(option_body("A. 哈希表"), "哈希表");
        assert_eq!(option_body("A、哈希表"), "哈希表");
        assert_eq!(option_body("A）哈希表"), "哈希表");
        assert_eq!(option_body("A：哈希表"), "哈希表");
        // 字母后不是分隔符：它是正文的一部分，原样保留
        assert_eq!(option_body("A 哈希表"), "A 哈希表");
        // 题面里出现的也必须是不带编号的原文
        let short = vec!["if".to_string(), "for".to_string(), "switch".to_string()];
        let text = cert_prompt("下列哪个不是流程控制语句？", &short, "choice");
        assert!(text.contains("\nA. if\n"), "{text}");
        assert!(text.contains("\nB. for\n"), "{text}");
        assert!(!text.contains("A. f\n"));
    }
}

