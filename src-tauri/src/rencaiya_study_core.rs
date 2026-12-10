//! 人才呀刷课队列 worker（跑在 `:core` 进程）
//!
//! 与学习通刷课同构：主进程只负责扫描课程/章节并下发任务点，
//! 真正的逐节上报在 `:core` 里串行执行，主进程被回收后仍然继续。
//! 悬浮窗由 `core::publish_loop` 统一发布。
//!
//! ## 为什么要按真实时间上报
//!
//! 人才呀旧版学院（`updateMyCourse`）和学习通一样，只接受
//! 「进度增量 ≤ 距上次上报的真实流逝时间」。如果把整节直接写成
//! `progress=100 / learnedTime=时长`，服务端能明显看出学时是伪造的，
//! 进度不会落库。所以这里按视频时长实时推进：每条心跳只在上一条
//! 之后真实等待 `HEARTBEAT_SECS` 秒，`learnedTime` 也只增加这段真实时间。

use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::api::rencaiya::RenCaiYaClient;
use crate::models::{RenCaiYaStudyItem, RenCaiYaStudyQueueSnapshot};
use crate::state::lock_slot;
use crate::store::now_unix;

/// 两条进度上报之间的最小间隔（秒）
///
/// 人才呀的视频页没有像学习通那样下发 `reportTimeInterval`，
/// 这里取 30 秒一条，既贴近真实播放器的上报频率，也不会制造
/// 「几秒钟堆满一整节」的异常特征。等待必须真的睡够墙钟时间，
/// 否则下一跳的 `learnedTime` 增量会超过真实流逝，同样会被拒。
const HEARTBEAT_SECS: i64 = 30;

/// 停止检查与睡眠的切片粒度
///
/// 每 500ms 醒一次：用户点停止最多半秒生效，同时不必把等待拆成
/// 30 个 1 秒定时器。
const SLEEP_SLICE: Duration = Duration::from_millis(500);

pub struct RenCaiYaStudyQueueState {
    pub uid: String,
    pub course_id: i64,
    pub course_name: String,
    pub speed: f64,
    pub running: bool,
    pub status: String,
    pub total: usize,
    pub done: usize,
    pub current: Option<String>,
    pub error: Option<String>,
    pub items: Vec<RenCaiYaStudyItem>,
    pub stop: Arc<AtomicBool>,
    pub updated_at: i64,
}

impl RenCaiYaStudyQueueState {
    pub fn new(
        uid: &str,
        course_id: i64,
        course_name: &str,
        speed: f64,
        items: Vec<RenCaiYaStudyItem>,
    ) -> Self {
        Self {
            uid: uid.to_string(),
            course_id,
            course_name: course_name.to_string(),
            speed,
            running: false,
            status: "pending".to_string(),
            total: items.len(),
            done: 0,
            current: None,
            error: None,
            items,
            stop: Arc::new(AtomicBool::new(false)),
            updated_at: 0,
        }
    }

    pub fn snapshot(&self) -> RenCaiYaStudyQueueSnapshot {
        RenCaiYaStudyQueueSnapshot {
            uid: self.uid.clone(),
            course_id: self.course_id,
            course_name: self.course_name.clone(),
            speed: self.speed,
            running: self.running,
            status: self.status.clone(),
            total: self.total,
            done: self.done,
            current: self.current.clone(),
            error: self.error.clone(),
            items: self.items.clone(),
        }
    }

    pub fn should_stop(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// 章节树里取某一节的平台进度（0~100）
fn chapter_progress(tree: &Value, chapter_id: i64) -> Option<i64> {
    let parents = tree.get("data")?.as_array()?;
    for parent in parents {
        let Some(children) = parent
            .get("eduChildrenChapterVoList")
            .and_then(Value::as_array)
        else {
            continue;
        };
        for child in children {
            if child.get("chapterId").and_then(Value::as_i64) != Some(chapter_id) {
                continue;
            }
            let raw = child.get("progress")?;
            if let Some(n) = raw.as_i64() {
                return Some(n);
            }
            if let Some(f) = raw.as_f64() {
                return Some(f.round() as i64);
            }
            if let Some(s) = raw.as_str() {
                return s.trim().parse::<f64>().ok().map(|f| f.round() as i64);
            }
            return None;
        }
    }
    None
}

/// 上报完成后重新拉一次章节进度，确认服务端真的把这一节记为完成。
///
/// 平台写库可能有一点延迟，所以最多读 3 轮；返回最后一次读到的进度。
/// 读取本身失败返回 `None`，由调用方决定如何记录，不臆断成功或失败。
async fn confirm_chapter_done(
    client: &RenCaiYaClient,
    course_id: i64,
    user_id: i64,
    chapter_id: i64,
) -> Option<i64> {
    let uid = user_id.to_string();
    let mut last = None;
    for round in 0..3 {
        match client.college_progress(course_id, &uid).await {
            Ok(tree) => {
                if let Some(progress) = chapter_progress(&tree, chapter_id) {
                    last = Some(progress);
                    if progress >= 98 {
                        return Some(progress);
                    }
                }
            }
            Err(e) => {
                crate::diag::log(
                    "rencaiya-study",
                    &format!("章节 {chapter_id} 完成校验读取失败（第 {} 轮）: {e}", round + 1),
                );
            }
        }
        if round < 2 {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }
    last
}

/// 同步地访问一次队列状态
///
/// `async fn` 里绝对不能直接留一个 `MutexGuard` 变量：只要它在某条路径上跨过
/// `.await`，整个 future 就不是 `Send`，`tokio::spawn` 会直接编译失败。
/// 把加锁收进这个同步函数，guard 的创建与释放都发生在调用内部，
/// async 状态机里只会留下普通数据。
fn with_state<R>(
    slot: &Mutex<RenCaiYaStudyQueueState>,
    f: impl FnOnce(&mut RenCaiYaStudyQueueState) -> R,
) -> R {
    let mut guard = lock_slot(slot);
    f(&mut guard)
}

pub async fn run(
    client: RenCaiYaClient,
    user_id: i64,
    course_id: i64,
    speed: f64,
    slot: Arc<Mutex<RenCaiYaStudyQueueState>>,
) {
    with_state(&slot, |state| {
        state.running = true;
        state.status = "running".to_string();
        state.updated_at = now_unix();
    });

    let mut failed_any = false;
    let mut stopped = false;
    let total = with_state(&slot, |state| state.total);

    'chapters: for idx in 0..total {
        if with_state(&slot, |state| state.should_stop()) {
            stopped = true;
            break;
        }

        let Some((chapter_id, chapter_name, duration_secs, start_progress)) =
            with_state(&slot, |state| {
                if idx >= state.items.len() {
                    return None;
                }
                state.items[idx].status = "running".to_string();
                state.current = Some(state.items[idx].chapter_name.clone());
                state.updated_at = now_unix();
                Some((
                    state.items[idx].chapter_id,
                    state.items[idx].chapter_name.clone(),
                    state.items[idx].duration_secs,
                    state.items[idx].progress,
                ))
            })
        else {
            break;
        };

        // 没有时长就没法按真实时间推进；宁可不刷，也不伪造一条「1 秒看完」
        if duration_secs <= 0 {
            crate::diag::log(
                "rencaiya-study",
                &format!("章节 {chapter_id} 缺少视频时长，跳过（不伪造学时）"),
            );
            with_state(&slot, |state| {
                if let Some(item) = state.items.get_mut(idx) {
                    item.status = "failed".to_string();
                    item.error = Some("缺少视频时长，无法按真实时间上报".to_string());
                }
                state.current = None;
                state.updated_at = now_unix();
            });
            failed_any = true;
            continue;
        }

        let duration = duration_secs;
        // 起点沿用平台已有进度，至少 1 秒（0 会被服务端当成无效上报）
        let mut position = (duration * start_progress.clamp(0, 100) / 100)
            .max(1)
            .min(duration);
        let mut last_report_ms = crate::diag::now_ms();
        let mut chapter_failed = false;

        crate::diag::log(
            "rencaiya-study",
            &format!("开始章节 {chapter_id}「{chapter_name}」时长={duration}s 起点={position}s"),
        );

        loop {
            if with_state(&slot, |state| state.should_stop()) {
                stopped = true;
                break 'chapters;
            }

            // 只按当前进度上报；服务端接受后再推进下一段真实时间
            let progress = (position * 100 / duration).clamp(0, 100);
            match client
                .college_update_progress(user_id, course_id, chapter_id, progress, position)
                .await
            {
                Ok(()) => {
                    crate::diag::log(
                        "rencaiya-study",
                        &format!(
                            "章节 {chapter_id} 上报 {progress}% 已学 {position}s/{duration}s"
                        ),
                    );
                    with_state(&slot, |state| {
                        if let Some(item) = state.items.get_mut(idx) {
                            item.progress = progress;
                            item.learned_secs = position;
                            item.last_beat_at = now_unix();
                            item.error = None;
                        }
                        state.updated_at = now_unix();
                    });
                }
                Err(e) => {
                    let reason = e.to_string();
                    crate::diag::log(
                        "rencaiya-study",
                        &format!("章节 {chapter_id} 上报失败: {reason}"),
                    );
                    with_state(&slot, |state| {
                        if let Some(item) = state.items.get_mut(idx) {
                            item.status = "failed".to_string();
                            item.error = Some(reason);
                        }
                        state.current = None;
                        state.updated_at = now_unix();
                    });
                    failed_any = true;
                    chapter_failed = true;
                    break;
                }
            }

            if position >= duration {
                break;
            }

            // 真实节奏：两条上报之间至少隔 HEARTBEAT_SECS 秒墙钟。
            // 用墙钟而不是纯 sleep，是为让进程被冻结期间的真实时间也能补齐。
            let remaining = duration - position;
            let due_ms = HEARTBEAT_SECS.min(remaining).max(1) * 1000;
            loop {
                if with_state(&slot, |state| state.should_stop()) {
                    stopped = true;
                    break 'chapters;
                }
                if crate::diag::now_ms() - last_report_ms >= due_ms {
                    break;
                }
                tokio::time::sleep(SLEEP_SLICE).await;
            }
            // 进度增量以真实流逝秒数为基准；倍速只放大增量，不改心跳间隔。
            // 1.0 时增量与真实时间完全一致，是服务端唯一稳定认可的节奏。
            let elapsed_secs = ((crate::diag::now_ms() - last_report_ms) / 1000).max(1);
            let step = ((elapsed_secs as f64) * speed).floor() as i64;
            let remaining = duration - position;
            position += step.clamp(1, remaining);
            last_report_ms = crate::diag::now_ms();
        }

        if chapter_failed {
            continue;
        }

        // 服务端不一定照单全收：真实节奏之外，再确认一次进度是否真的落库
        let verified = confirm_chapter_done(&client, course_id, user_id, chapter_id).await;
        let verify_failed = with_state(&slot, |state| {
            match verified {
                Some(progress) if progress >= 98 => {
                    if let Some(item) = state.items.get_mut(idx) {
                        item.progress = 100;
                        item.learned_secs = duration;
                        item.status = "done".to_string();
                        item.error = None;
                    }
                    state.done += 1;
                    state.current = None;
                    state.updated_at = now_unix();
                    false
                }
                Some(progress) => {
                    // 平台没把这一节记为完成：如实标记，交回用户稍后补刷
                    crate::diag::log(
                        "rencaiya-study",
                        &format!(
                            "章节 {chapter_id} 上报完成但服务端仍为 {progress}%，判定未通过"
                        ),
                    );
                    if let Some(item) = state.items.get_mut(idx) {
                        item.progress = progress;
                        item.status = "failed".to_string();
                        item.error = Some(format!(
                            "服务端未确认完成（当前 {progress}%），可稍后重新扫描补刷"
                        ));
                    }
                    state.current = None;
                    state.updated_at = now_unix();
                    true
                }
                None => {
                    // 校验接口暂时不可用：本次上报已成功，不据此判失败，
                    // 留日志交给下一次扫描核对
                    crate::diag::log(
                        "rencaiya-study",
                        &format!("章节 {chapter_id} 完成校验不可用，暂时按上报成功处理"),
                    );
                    if let Some(item) = state.items.get_mut(idx) {
                        item.progress = 100;
                        item.learned_secs = duration;
                        item.status = "done".to_string();
                        item.error = None;
                    }
                    state.done += 1;
                    state.current = None;
                    state.updated_at = now_unix();
                    false
                }
            }
        });
        if verify_failed {
            failed_any = true;
        }

        // 章节之间留 1 秒，避免上一节最后一跳与下一节第一跳贴在一起
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    with_state(&slot, |state| {
        if stopped {
            // 停止时本节还没完成：把 running 退回 pending，UI 才能重新开始
            for item in state.items.iter_mut() {
                if item.status == "running" {
                    item.status = "pending".to_string();
                }
            }
        }
        state.running = false;
        state.current = None;
        state.status = if stopped {
            "stopped".to_string()
        } else if failed_any && state.done == 0 {
            "failed".to_string()
        } else {
            "done".to_string()
        };
        if failed_any {
            state.error = Some("部分章节上报失败，可重新开始补刷".to_string());
        }
        state.updated_at = now_unix();
    });

    let done = with_state(&slot, |state| state.done);
    crate::diag::log(
        "rencaiya-study",
        &format!(
            "人才呀刷课结束：course={} 状态={} 完成={}/{}",
            course_id,
            if stopped { "stopped" } else { "done" },
            done,
            total
        ),
    );
}
