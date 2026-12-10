//! 人才呀刷课：按用户扫描旧版学院课程，生成章节清单并串行上报观看进度。
//!
//! 复用学习通刷课的「扫描 → 章节清单 → 队列 → 进度/停止」结构，
//! 只把队列里的取任务/上报接口换成人才呀旧版学院（rencaiya.vip）的接口。
//!
//! 这里是**输入口/输出口适配**：扫描与章节解析留在主进程（只读接口，不产生行为），
//! 逐节上报交给 `:core` 的 `rencaiya_study_core` worker，主进程被划掉也不会中断。

use serde_json::Value;
use tauri::{AppHandle, State};

use crate::api::rencaiya::RenCaiYaClient;
use crate::core;
use crate::entitlement::Feature;
use crate::error::{AppError, Result};
use crate::models::{
    RenCaiYaStudyChapter, RenCaiYaStudyCourse, RenCaiYaStudyDetail, RenCaiYaStudyItem,
    RenCaiYaStudyQueueSnapshot,
};
use crate::state::AppState;
use crate::{study_overlay, user_auth};

fn client_for(state: &AppState, uid: &str) -> Result<RenCaiYaClient> {
    RenCaiYaClient::new(state.rencaiya_token(uid)?)
}

fn int_of(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.round() as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

fn str_of(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or("").to_string()
}

/// 旧版学院返回的 `videolength` 是 `HH:MM:SS`，统一转秒
fn parse_duration(raw: &str) -> i64 {
    let parts: Vec<i64> = raw
        .split(':')
        .map(|p| p.trim().parse().unwrap_or(0))
        .collect();
    match parts.as_slice() {
        [h, m, s] => h * 3600 + m * 60 + s,
        [m, s] => m * 60 + s,
        [s] => *s,
        _ => 0,
    }
}

fn child_is_video(child: &Value) -> bool {
    let show_type = child.get("mainShowType");
    if let Some(t) = show_type {
        if int_of(Some(t)) != 0 {
            return int_of(Some(t)) == 1;
        }
        if let Some(s) = t.as_str() {
            if !s.is_empty() {
                return s == "1";
            }
        }
    }
    video_duration(child) > 0
}

fn video_duration(child: &Value) -> i64 {
    let Some(list) = child.get("resourceList").and_then(Value::as_array) else {
        return int_of(child.get("videolength"));
    };
    for res in list {
        if int_of(res.get("type")) != 1 {
            continue;
        }
        for key in ["videolength", "videoLength", "duration"] {
            if let Some(raw) = res.get(key) {
                if let Some(s) = raw.as_str() {
                    if !s.is_empty() {
                        return parse_duration(s);
                    }
                }
                let n = int_of(Some(raw));
                if n > 0 {
                    return n;
                }
            }
        }
    }
    0
}

/// 章节树里未完成的视频章节数
fn count_pending(tree: &Value) -> usize {
    let Some(parents) = tree.get("data").and_then(Value::as_array) else {
        return 0;
    };
    let mut n = 0;
    for parent in parents {
        let Some(children) = parent
            .get("eduChildrenChapterVoList")
            .and_then(Value::as_array)
        else {
            continue;
        };
        for child in children {
            if child_is_video(child) && int_of(child.get("progress")) < 98 {
                n += 1;
            }
        }
    }
    n
}

async fn detail_internal(
    client: &RenCaiYaClient,
    uid: &str,
    course_id: i64,
) -> Result<RenCaiYaStudyDetail> {
    let course_json = client.college_course(course_id, uid).await?;
    let tree = client.college_progress(course_id, uid).await?;
    let name = str_of(course_json.pointer("/data/courseName"));
    let parents = tree
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut chapters = Vec::new();
    for parent in parents {
        let parent_name = str_of(parent.get("chapterName"));
        let Some(children) = parent
            .get("eduChildrenChapterVoList")
            .and_then(Value::as_array)
        else {
            continue;
        };
        for child in children {
            if !child_is_video(child) {
                continue;
            }
            let Some(chapter_id) = child.get("chapterId").and_then(Value::as_i64) else {
                continue;
            };
            chapters.push(RenCaiYaStudyChapter {
                chapter_id,
                chapter_name: str_of(child.get("chapterName")),
                parent_name: parent_name.clone(),
                progress: int_of(child.get("progress")),
                duration_secs: video_duration(child),
            });
        }
    }
    Ok(RenCaiYaStudyDetail {
        course_id,
        course_name: if name.is_empty() {
            "人才呀课程".to_string()
        } else {
            name
        },
        chapters,
    })
}

/// 扫描当前用户所有需要刷课的旧版学院课程，生成卡片
#[tauri::command]
pub(crate) async fn scan_rencaiya_study_courses(
    state: State<'_, AppState>,
    uid: String,
) -> Result<Vec<RenCaiYaStudyCourse>> {
    let client = client_for(&state, &uid)?;
    let courses = client.courses().await?;
    let mut out = Vec::new();
    for course in courses {
        // 单门课取进度失败不应拖垮整轮扫描（例如未加入的课返回业务错误）
        let rows = match client.course_progress(&course.id).await {
            Ok(rows) => rows,
            Err(_) => continue,
        };
        for (sop_id, sop_name, progress) in rows {
            if progress >= 100 {
                continue;
            }
            let pending = match client.college_progress(sop_id, &uid).await {
                Ok(tree) => count_pending(&tree),
                Err(_) => 0,
            };
            out.push(RenCaiYaStudyCourse {
                ims_course_id: course.id.clone(),
                ims_course_name: course.name.clone(),
                sop_course_id: sop_id,
                sop_course_name: if sop_name.is_empty() {
                    course.name.clone()
                } else {
                    sop_name
                },
                progress,
                pending_count: pending,
            });
        }
    }
    Ok(out)
}

/// 课程详情：父章节 + 视频子章节 + 当前进度/时长
#[tauri::command]
pub(crate) async fn get_rencaiya_study_detail(
    state: State<'_, AppState>,
    uid: String,
    sop_course_id: i64,
) -> Result<RenCaiYaStudyDetail> {
    let client = client_for(&state, &uid)?;
    detail_internal(&client, &uid, sop_course_id).await
}

/// 开始刷课：扫描章节后把未完成视频章节交给 `:core` 串行上报
#[tauri::command]
pub(crate) async fn start_rencaiya_study_queue(
    app: AppHandle,
    state: State<'_, AppState>,
    uid: String,
    sop_course_id: i64,
    course_name: String,
    speed: f64,
) -> Result<RenCaiYaStudyQueueSnapshot> {
    if !matches!(speed, 1.0 | 1.5 | 2.0) {
        return Err(AppError::Api(format!(
            "倍速只支持 1.0 / 1.5 / 2.0，收到 {speed}"
        )));
    }
    let core_state = core::read_state(&app)?;
    if let Some(same) = core_state
        .rencaiya_studies
        .iter()
        .find(|q| q.uid == uid && q.course_id == sop_course_id && q.running)
    {
        return Ok(same.clone());
    }
    if let Some(other) = core_state
        .rencaiya_studies
        .iter()
        .find(|q| q.uid == uid && q.running)
    {
        return Err(AppError::Api(format!(
            "该账号正在刷人才呀课程「{}」，同一账号同一时间只能跑一项任务",
            other.course_name
        )));
    }

    user_auth::ensure_feature_access(&app, Feature::Study).await?;

    let client = client_for(&state, &uid)?;
    let detail = detail_internal(&client, &uid, sop_course_id).await?;
    let items: Vec<RenCaiYaStudyItem> = detail
        .chapters
        .iter()
        .filter(|c| c.progress < 98)
        .map(|c| RenCaiYaStudyItem {
            chapter_id: c.chapter_id,
            chapter_name: c.chapter_name.clone(),
            parent_name: c.parent_name.clone(),
            duration_secs: c.duration_secs,
            progress: c.progress,
            // 平台已有进度换算成秒，首条心跳之前悬浮窗显示的也是真实断点
            learned_secs: if c.duration_secs > 0 {
                c.duration_secs * c.progress.clamp(0, 100) / 100
            } else {
                0
            },
            last_beat_at: 0,
            status: "pending".to_string(),
            error: None,
        })
        .collect();
    if items.is_empty() {
        return Err(AppError::Api("这门课没有需要刷的视频章节".into()));
    }
    let course_name = if course_name.is_empty() {
        detail.course_name
    } else {
        course_name
    };

    // 悬浮窗兼作 `:core` 的保活外壳：与刷课/刷题共用同一个前台 Service
    study_overlay::start(&app)?;
    if let Err(e) = study_overlay::lock_task(&app, true) {
        study_overlay::stop(&app);
        return Err(e);
    }

    let payload = serde_json::json!({
        "uid": uid,
        "course_id": sop_course_id,
        "course_name": course_name,
        "speed": speed,
        "items": items,
    });
    let value = match core::send_and_wait_rencaiya_study(
        &app,
        "start_rencaiya_study",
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

    serde_json::from_value(value)
        .map_err(|e| AppError::Api(format!("核心进程回执缺少人才呀刷课快照: {e}")))
}

/// 读取某门课的刷课队列（没有该队列时返回 null）
#[tauri::command]
pub(crate) fn get_rencaiya_study_queue(
    app: AppHandle,
    uid: String,
    sop_course_id: i64,
) -> Result<Option<RenCaiYaStudyQueueSnapshot>> {
    Ok(core::read_state(&app)?
        .rencaiya_studies
        .into_iter()
        .find(|q| q.uid == uid && q.course_id == sop_course_id))
}

/// 列出全部刷课队列（页面轮询/悬浮窗共用）
#[tauri::command]
pub(crate) fn list_rencaiya_study_queues(
    app: AppHandle,
) -> Result<Vec<RenCaiYaStudyQueueSnapshot>> {
    Ok(core::read_state(&app)?.rencaiya_studies)
}

/// 停止指定队列：给 `:core` 发停止位，worker 在下一节前收尾
#[tauri::command]
pub(crate) fn stop_rencaiya_study_queue(
    app: AppHandle,
    uid: String,
    sop_course_id: i64,
) -> Result<Option<RenCaiYaStudyQueueSnapshot>> {
    core::send(
        &app,
        "stop_rencaiya_study",
        serde_json::json!({ "uid": uid, "course_id": sop_course_id }),
    )?;
    get_rencaiya_study_queue(app, uid, sop_course_id)
}
