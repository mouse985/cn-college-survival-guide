use crate::api;
use crate::core;
use crate::diag;
use crate::entitlement;
use crate::error::{AppError, Result};
use crate::models::{Course, ReportChannel, StudyQueueSnapshot, VideoScanSnapshot};
use crate::queue;
use crate::state::{self, AccountSession, AppState, VideoScanState};
use crate::study_overlay;
use crate::user_auth;
use std::sync::{Arc, Mutex};

/// 起一个后台扫描 worker，返回初始快照
///
/// 扫描留在主进程：它只需要网络，不需要悬浮窗权限；搬到 `:core` 反而会逼着用户在
/// 只想「看看有哪些任务点」的时候也被要求授予悬浮窗。
///
/// 扫描回调把结果**实时推给 `:core`**：该课程此刻已有（或扫描途中新建）代看队列时，
/// 新发现的任务点会立刻追加到队尾，实现「一键刷课后继续扫到的自动入队」。
/// 主进程被划掉后这些推送自然停止，`:core` 的扫描闸门按心跳超时放开，队列照常跑完。
fn spawn_scan_worker(
    app: tauri::AppHandle,
    state: &AppState,
    session: Arc<AccountSession>,
    course: Course,
    key: String,
) -> VideoScanSnapshot {
    // 先把上一轮扫描停掉再开新的：用户连点「重新扫描」时，
    // 旧 worker 不会自己消失，两轮同时打同一批接口正是验证码的诱因
    if let Some(old) = state.video_scan_slot(&key) {
        old.lock().unwrap().request_cancel();
    }
    let slot = Arc::new(Mutex::new(VideoScanState::new()));
    let initial = slot.lock().unwrap().snapshot();
    let cancel_flag = slot.lock().unwrap().cancel.clone();
    // 扫描结束后要再读一次取消位：被取消的这一轮不能发 `scan_done`，
    // 否则会把新一轮刚登记的扫描闸门一起关掉
    let cancel_after = cancel_flag.clone();
    state.put_video_scan(key.clone(), slot.clone());

    let progress_slot = slot.clone();
    let task_slot = slot.clone();
    let progress_app = app.clone();
    let task_app = app.clone();
    let progress_key = key.clone();
    let task_key = key.clone();
    let done_app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = api::study::scan_video_tasks(
            &session.client,
            &course,
            || cancel_flag.load(std::sync::atomic::Ordering::Relaxed),
            |current, total| {
                let mut st = progress_slot.lock().unwrap();
                st.current = current;
                st.total = total;
                drop(st);
                core::publish_scan_alive(&progress_app, &progress_key);
            },
            |task| {
                {
                    let mut st = task_slot.lock().unwrap();
                    st.items.push(task.clone());
                }
                core::publish_scan_tasks(&task_app, &task_key, std::slice::from_ref(task));
            },
        )
        .await;

        let mut st = slot.lock().unwrap();
        st.running = false;
        st.finished = true;
        match result {
            Ok(out) => {
                st.captcha_url = out.captcha_url;
                st.face_locked = out.face_locked;
            }
            Err(e) => st.error = Some(e.to_string()),
        }
        drop(st);
        // 被取消的这一轮不发 done：新一轮扫描会自己发 alive/done，
        // 否则这里会把刚登记的新闸门提前关掉
        if !cancel_after.load(std::sync::atomic::Ordering::Relaxed) {
            // 扫描收工必须显式告诉 core，否则队列要等心跳超时才会放开闸门
            core::publish_scan_done(&done_app, &key);
        }
    });
    initial
}

/// 启动（或复用）后台扫描，立即返回当前快照
///
/// 扫描在 tauri 运行时后台执行，状态存 AppState；前端只轮询 get_video_scan。
/// 因此「扫到即显示」，用户切走页面扫描也不会中断。
/// force=true 丢弃旧状态重新扫描，否则同一门课复用已有结果。
#[tauri::command]
pub(crate) fn start_video_scan(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: i64,
    class_id: i64,
    cpi: i64,
    course_name: String,
    force: bool,
) -> Result<VideoScanSnapshot> {
    let key = state::video_scan_key(&uid, class_id, course_id);
    if !force {
        if let Some(slot) = state.video_scan_slot(&key) {
            return Ok(slot.lock().unwrap().snapshot());
        }
    }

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
    Ok(spawn_scan_worker(app, state.inner(), session, course, key))
}

/// 读取后台扫描的当前快照（扫描不存在时返回 null）
#[tauri::command]
pub(crate) fn get_video_scan(
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: i64,
    class_id: i64,
) -> Result<Option<VideoScanSnapshot>> {
    let key = state::video_scan_key(&uid, class_id, course_id);
    Ok(state
        .video_scan_slot(&key)
        .map(|slot| slot.lock().unwrap().snapshot()))
}

/// 完成后把任务点从后台快照移除，避免前端轮询又把它刷回列表
#[tauri::command]
pub(crate) fn mark_video_done(
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: i64,
    class_id: i64,
    chapter_id: i64,
    card_index: i32,
    object_id: String,
) -> Result<()> {
    let key = state::video_scan_key(&uid, class_id, course_id);
    if let Some(slot) = state.video_scan_slot(&key) {
        slot.lock().unwrap().items.retain(|t| {
            !(t.chapter_id == chapter_id && t.card_index == card_index && t.object_id == object_id)
        });
    }
    Ok(())
}

/// 启动（或复用）某门课的代看队列
///
/// 队列本身活在 `:core` 独立进程里，这里只做三件事：
/// 1. 参数校验（倍速白名单、同账号互斥）；
/// 2. 把当前扫描到的任务点打包发过去，并在还没有扫描时顺手补一个；
/// 3. 用 `:core` 的回执把刚建好的快照原样返回。
///
/// 之后扫到的任务点不再经过这个函数，扫描 worker 直接推给 `:core` 追加到队尾。
/// 续跑起点取「卡片 playTime」与 `study_queue.json` 缓存进度的较大值。
#[tauri::command]
pub(crate) async fn start_study_queue(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: i64,
    class_id: i64,
    cpi: i64,
    course_name: String,
    channel: ReportChannel,
    speed: f64,
) -> Result<StudyQueueSnapshot> {
    // 白名单校验，不做「夹取到最近合法值」这种隐式降级：传错就是调用方的问题
    if !matches!(speed, 1.0 | 1.5 | 2.0) {
        return Err(AppError::Api(format!(
            "倍速只支持 1.0 / 1.5 / 2.0，收到 {speed}"
        )));
    }

    // 判重只能看 `:core` 发布的快照：队列不归主进程管，本地的 study_queues 永远是空的
    let running = core::read_state(&app)?.queues;
    if let Some(same) = running
        .iter()
        .find(|q| q.uid == uid && q.course_id == course_id && q.class_id == class_id && q.running)
    {
        return Ok(same.clone());
    }
    // 同一账号同一时刻只允许一条队列在跑：多门课并行上报，服务端看到的是
    // 同一个 userid 同时推进两个 objectId，属于可以确定排除的正常行为。
    if let Some(other) = running.iter().find(|q| q.uid == uid && q.running) {
        return Err(AppError::Api(format!(
            "该账号正在代看「{}」，同一账号同一时间只能跑一门课，请等它结束后再开始",
            other.course_name
        )));
    }

    // 启动闸门：真正要新建队列了才向服务端确认青签会话有效。
    // 放在判重之后——重复调用（队列已在跑）直接回快照，不构成一次「启动」。
    user_auth::ensure_feature_access(&app, entitlement::Feature::Study).await?;

    // 队列的数据源是扫描：没有就等这条命令发完再补一个。
    // 顺序不能反：扫描回调是往邮箱里写 `append_tasks` 的，`:core` 收到时队列还不存在
    // 就会把任务点丢掉；先建队列、后起扫描，那些推送才有落点。
    let key = state::video_scan_key(&uid, class_id, course_id);
    let scan_session = if state.video_scan_slot(&key).is_none() {
        Some(state.session(&uid)?)
    } else {
        None
    };
    let (tasks, scan_finished) = match state.video_scan_slot(&key) {
        Some(scan) => {
            let guard = scan.lock().unwrap();
            if let Some(e) = &guard.error {
                return Err(AppError::Api(format!("任务点扫描失败: {e}")));
            }
            (guard.items.clone(), guard.finished)
        }
        // 扫描还没开始：闸门留开，等扫描把它收尾
        None => (Vec::new(), false),
    };

    let cached = state.queue_store.get(&uid, course_id, class_id)?;
    let items = queue::build_items(&tasks, cached.as_ref());

    // 悬浮窗兼作 `:core` 的保活外壳：拿不到权限直接报错，
    // 不降级成「应用内悬浮窗」——那东西活在 WebView 里，Activity 一销毁就没了。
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
        "channel": channel,
        "speed": speed,
        "items": items,
        "scan_finished": scan_finished,
    });
    let value = match core::send_and_wait(
        &app,
        "start_queue",
        payload,
        std::time::Duration::from_secs(10),
    )
    .await
    {
        Ok(value) => value,
        Err(e) => {
            // 队列没建起来就把刚开的悬浮窗收回去，否则会留下一个空转的前台服务
            study_overlay::stop(&app);
            return Err(e);
        }
    };

    diag::log("queue", &format!("队列启动：通道={channel:?} 倍速={speed}"));
    // 队列已经在 `:core` 里跑起来了，现在起扫描：扫到的任务点会一路追加到队尾
    if let Some(session) = scan_session {
        let course = Course {
            class_id,
            course_id,
            cpi,
            name: course_name,
            teacher: String::new(),
            image_url: String::new(),
            ended: false,
        };
        spawn_scan_worker(app.clone(), state.inner(), session, course, key);
    }
    serde_json::from_value(value)
        .map_err(|e| AppError::Api(format!("核心进程回执缺少队列快照: {e}")))
}

/// 全部代看队列快照（软件内悬浮窗轮询，不依赖当前页面）
#[tauri::command]
pub(crate) fn list_study_queues(app: tauri::AppHandle) -> Result<Vec<StudyQueueSnapshot>> {
    Ok(core::read_state(&app)?.queues)
}

/// 读取代看队列当前快照（没有该课程的队列时返回 null）
#[tauri::command]
pub(crate) fn get_study_queue(
    app: tauri::AppHandle,
    uid: String,
    course_id: i64,
    class_id: i64,
) -> Result<Option<StudyQueueSnapshot>> {
    Ok(core::read_state(&app)?
        .queues
        .into_iter()
        .find(|q| q.uid == uid && q.course_id == course_id && q.class_id == class_id))
}

/// 停止代看：给 `:core` 发停止位，worker 在 1 秒内收尾并保留已上报的进度
#[tauri::command]
pub(crate) fn stop_study_queue(
    app: tauri::AppHandle,
    uid: String,
    course_id: i64,
    class_id: i64,
) -> Result<Option<StudyQueueSnapshot>> {
    core::send(
        &app,
        "stop_queue",
        serde_json::json!({ "uid": uid, "course_id": course_id, "class_id": class_id }),
    )?;
    get_study_queue(app, uid, course_id, class_id)
}

/// 是否已授予「显示在其他应用上层」权限（刷课悬浮窗 / 前台保活的前提）
#[tauri::command]
pub(crate) fn study_overlay_status(app: tauri::AppHandle) -> Result<bool> {
    study_overlay::status(&app)
}

/// 跳系统设置页申请悬浮窗权限
#[tauri::command]
pub(crate) fn open_study_overlay_settings(app: tauri::AppHandle) -> Result<()> {
    study_overlay::request_permission(&app)
}

/// 停止全部代看队列（悬浮窗面板的「停止」最终也走这里收尾）
#[tauri::command]
pub(crate) fn stop_study_overlay(app: tauri::AppHandle) -> Result<()> {
    core::send(&app, "stop_all", serde_json::json!({}))
}
