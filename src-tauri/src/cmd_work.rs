use crate::answer_queue;
use crate::api;
use crate::api::work::WorkCard;
use crate::core;
use crate::diag;
use crate::entitlement;
use crate::error::{AppError, Result};
use crate::models::{
    AnswerQueueSnapshot, Course, WorkQueueItem, WorkQueueSnapshot, WorkStatus, WorkTask,
};
use crate::state::{self, AppState};
use crate::study_overlay;
use crate::tools;
use crate::user_auth;

/// 作业任务点扫描事件：进度 + 本章新扫到的任务点
///
/// 分批推送而不是等整门课扫完一次性返回：章节与卡片是串行节流的只读请求，
/// 几十章要扫十几秒，中途没有任何反馈用户会以为软件卡死。
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkScanEvent {
    current: usize,
    total: usize,
    tasks: Vec<WorkTask>,
}

/// 自动扫描某门课的「作业/考试」列表
///
/// 只发 GET：课程页 → 页面里的「作业」入口 → 逐份 `isExpire` 取 standardEnc。
/// 不需要用户粘贴链接，切课程只要能拿到 courseId/classId/cpi 就能用。
#[tauri::command]
pub(crate) async fn scan_course_works(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: i64,
    class_id: i64,
    cpi: i64,
) -> Result<Vec<api::work::WorkCard>> {
    let session = state.session(&uid)?;
    let course = Course {
        class_id,
        course_id,
        cpi,
        name: String::new(),
        teacher: String::new(),
        image_url: String::new(),
        ended: false,
    };
    // 原文落盘目录：结构对不上时直接看文件，避免反复猜
    let dir = tools::output_dir(&app, "work")?;
    api::work::scan_works_for_course(&session.client, &course, &dir).await
}

/// 启动学习通「作业/考试」作答队列
///
/// 取题、逐题问模型、逐题提交全部搬进 `:core`：作业动辄几分钟、还可能被系统回收，
/// 只有活在 core 里才能「划掉最近任务也不中断」，悬浮窗上也才有进度可显示。
///
/// 提交不可撤销，前端必须先做二次确认；这里不做任何「自动重试提交」，
/// 单份作业失败只记录在它自己身上，不连坐其它作业。
#[tauri::command]
pub(crate) async fn start_work_queue(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: i64,
    class_id: i64,
    course_name: String,
    works: Vec<WorkCard>,
) -> Result<WorkQueueSnapshot> {
    let items: Vec<WorkQueueItem> = works
        .into_iter()
        .filter(|card| !card.url.trim().is_empty())
        .map(|card| WorkQueueItem {
            work_id: card.work_id,
            title: card.title,
            url: card.url,
            status: WorkStatus::Pending,
            questions: 0,
            answered: 0,
            submitted: false,
            error: None,
        })
        .collect();
    if items.is_empty() {
        return Err(AppError::Api("没有可作答的作业（卡片缺少直链）".into()));
    }
    let ai = state.ai_store.load()?;
    if ai.api_key.trim().is_empty() {
        return Err(AppError::Api(
            "尚未接入 AI 模型：请先填写 DeepSeek API Key".into(),
        ));
    }

    // 主进程先做一次快速失败，最终互斥判定在 `:core`
    let core_state = core::read_state(&app)?;
    if let Some(same) = core_state
        .works
        .iter()
        .find(|q| q.uid == uid && q.course_id == course_id && q.class_id == class_id && q.running)
    {
        return Ok(same.clone());
    }
    if let Some(other) = core_state.works.iter().find(|q| q.uid == uid && q.running) {
        return Err(AppError::Api(format!(
            "该账号正在做「{}」的作业，同一账号同一时间只能跑一项任务",
            other.course_name
        )));
    }
    if let Some(other) = core_state.queues.iter().find(|q| q.uid == uid && q.running) {
        return Err(AppError::Api(format!(
            "该账号正在代看「{}」，同一账号同一时间只能跑一项任务，请等代看结束后再开始作业",
            other.course_name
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
    if let Some(other) = core_state
        .homeworks
        .iter()
        .find(|q| q.uid == uid && q.running)
    {
        return Err(AppError::Api(format!(
            "该账号正在做人才呀作业「{}」，同一账号同一时间只能跑一项任务，请等它结束后再开始",
            other.homework_name
        )));
    }

    // 启动闸门：放在判重与互斥之后——队列已在跑时直接回快照，不算一次新的启动。
    // 桌面端没有青签权益与悬浮窗约束，作业/考试的 AI 作答不走权益判定；
    // 但技能卡要来自服务端参数包，所以仍然要把会话密钥与参数包准备好。
    #[cfg(target_os = "android")]
    user_auth::ensure_feature_access(&app, entitlement::Feature::Answer).await?;
    #[cfg(not(target_os = "android"))]
    user_auth::ensure_params(&app).await?;

    // 悬浮窗兼作 `:core` 的保活外壳：和刷课共用同一个前台 Service
    study_overlay::start(&app)?;
    if let Err(e) = study_overlay::lock_task(&app, true) {
        study_overlay::stop(&app);
        return Err(e);
    }

    let count = items.len();
    let payload = serde_json::json!({
        "uid": uid,
        "course_id": course_id,
        "class_id": class_id,
        "course_name": course_name,
        "items": items,
    });
    let value = match core::send_and_wait_work(
        &app,
        "start_work",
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

    diag::log(
        "work",
        &format!("作业队列启动：课程={course_name} 作业数={count}"),
    );
    serde_json::from_value(value)
        .map_err(|e| AppError::Api(format!("核心进程回执缺少作业快照: {e}")))
}

/// 停止作业队列：worker 在题目之间收尾，已暂存的题保留，绝不交半份卷子
#[tauri::command]
pub(crate) fn stop_work_queue(
    app: tauri::AppHandle,
    uid: String,
    course_id: i64,
    class_id: i64,
) -> Result<Option<WorkQueueSnapshot>> {
    core::send(
        &app,
        "stop_work",
        serde_json::json!({ "uid": uid, "course_id": course_id, "class_id": class_id }),
    )?;
    get_work_queue(app, uid, course_id, class_id)
}

/// 全部作业队列快照
#[tauri::command]
pub(crate) fn list_work_queues(app: tauri::AppHandle) -> Result<Vec<WorkQueueSnapshot>> {
    Ok(core::read_state(&app)?.works)
}

/// 某门课的作业队列快照（没有该课程的队列时返回 null）
#[tauri::command]
pub(crate) fn get_work_queue(
    app: tauri::AppHandle,
    uid: String,
    course_id: i64,
    class_id: i64,
) -> Result<Option<WorkQueueSnapshot>> {
    Ok(core::read_state(&app)?
        .works
        .into_iter()
        .find(|q| q.uid == uid && q.course_id == course_id && q.class_id == class_id))
}

/// 扫描某门课的全部答题任务点（章节测验 / 课后作业）
///
/// 扫描只读课程页面，没有任何作答行为，因此不需要进入 `:core`；
/// 扫描结果交给前端确认后再启动答题队列。
#[tauri::command]
pub(crate) async fn scan_work_tasks(
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: i64,
    class_id: i64,
    cpi: i64,
    course_name: String,
    on_progress: tauri::ipc::Channel<WorkScanEvent>,
) -> Result<Vec<WorkTask>> {
    // 单飞：同一门课同一时间只允许一轮扫描。
    // 扫描本身是串行请求，但「重进页面 + 点重新扫描」会让两轮串行叠在一起并发跑，
    // 对服务端来说就是请求量翻倍
    let key = state::video_scan_key(&uid, class_id, course_id);
    if !state.try_begin_work_scan(&key) {
        return Err(AppError::Api(
            "该课程正在扫描作业任务点，请等这一轮扫完".into(),
        ));
    }

    let result = async {
        let session = state.session(&uid)?;
        let course = Course {
            class_id,
            course_id,
            cpi,
            name: course_name,
            teacher: String::new(),
            image_url: String::new(),
            ended: false,
        };
        // 每扫完一章就把这一章的任务点推给前端，界面边扫边显示
        api::work::list_work_tasks(&session.client, &course, |current, total, tasks| {
            let _ = on_progress.send(WorkScanEvent {
                current,
                total,
                tasks,
            });
        })
        .await
    }
    .await;

    state.end_work_scan(&key);
    result
}

/// 启动（或复用）某门课的答题队列
///
/// 与刷课一致，队列活在 `:core` 里：答题耗时可能跨几十分钟，必须靠前台服务 + 精确闹钟
/// 在 Activity 被划掉后继续跑。互斥由 `:core` 做最终判定，这里先做一次快速失败，
/// 让用户在前端就能看到原因。
#[tauri::command]
pub(crate) async fn start_answer_queue(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: i64,
    class_id: i64,
    cpi: i64,
    course_name: String,
    // 答题节奏："fast" 每题固定 2 秒；"human" 按题量动态分配且整卷至少 1 分钟
    pace: String,
    tasks: Vec<WorkTask>,
) -> Result<AnswerQueueSnapshot> {
    if tasks.is_empty() {
        return Err(AppError::Api("没有可作答的任务点".into()));
    }
    let ai = state.ai_store.load()?;
    if ai.api_key.trim().is_empty() {
        return Err(AppError::Api(
            "尚未接入 AI 模型：请先填写 DeepSeek API Key".into(),
        ));
    }

    let core_state = core::read_state(&app)?;
    if let Some(same) = core_state
        .answers
        .iter()
        .find(|q| q.uid == uid && q.course_id == course_id && q.class_id == class_id && q.running)
    {
        return Ok(same.clone());
    }
    if let Some(other) = core_state
        .answers
        .iter()
        .find(|q| q.uid == uid && q.running)
    {
        return Err(AppError::Api(format!(
            "该账号正在答题「{}」，同一账号同一时间只能跑一门课，请等它结束后再开始",
            other.course_name
        )));
    }
    if let Some(other) = core_state.queues.iter().find(|q| q.uid == uid && q.running) {
        return Err(AppError::Api(format!(
            "该账号正在代看「{}」，同一账号同一时间只能跑一项任务，请等代看结束后再开始",
            other.course_name
        )));
    }

    // 启动闸门：放在判重与互斥之后——队列已在跑时直接回快照，不算一次新的启动
    user_auth::ensure_feature_access(&app, entitlement::Feature::Answer).await?;

    // 悬浮窗兼作 `:core` 的保活外壳：和刷课共用同一个前台 Service
    study_overlay::start(&app)?;
    if let Err(e) = study_overlay::lock_task(&app, true) {
        study_overlay::stop(&app);
        return Err(e);
    }

    let payload = serde_json::json!({
        "uid": uid,
        "course_id": course_id,
        "class_id": class_id,
        "cpi": cpi,
        "course_name": course_name,
        "pace": pace,
        "items": answer_queue::build_items(&tasks),
    });
    let value = match core::send_and_wait_answer(
        &app,
        "start_answer",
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

    diag::log(
        "answer",
        &format!("答题队列启动：节奏={} 任务点={}", pace, tasks.len()),
    );
    serde_json::from_value(value)
        .map_err(|e| AppError::Api(format!("核心进程回执缺少答题快照: {e}")))
}

/// 全部答题队列快照
#[tauri::command]
pub(crate) fn list_answer_queues(app: tauri::AppHandle) -> Result<Vec<AnswerQueueSnapshot>> {
    Ok(core::read_state(&app)?.answers)
}

/// 读取答题队列当前快照（没有该课程的队列时返回 null）
#[tauri::command]
pub(crate) fn get_answer_queue(
    app: tauri::AppHandle,
    uid: String,
    course_id: i64,
    class_id: i64,
) -> Result<Option<AnswerQueueSnapshot>> {
    Ok(core::read_state(&app)?
        .answers
        .into_iter()
        .find(|q| q.uid == uid && q.course_id == course_id && q.class_id == class_id))
}

/// 停止答题：给 `:core` 发停止位，worker 在题目之间收尾
#[tauri::command]
pub(crate) fn stop_answer_queue(
    app: tauri::AppHandle,
    uid: String,
    course_id: i64,
    class_id: i64,
) -> Result<Option<AnswerQueueSnapshot>> {
    core::send(
        &app,
        "stop_answer",
        serde_json::json!({ "uid": uid, "course_id": course_id, "class_id": class_id }),
    )?;
    get_answer_queue(app, uid, course_id, class_id)
}
