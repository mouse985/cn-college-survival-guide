//! 代看队列 worker
//!
//! 一个课程内按扫描顺序串行推进：每个视频任务点按官方心跳节奏（`reportTimeInterval`）
//! 把我方进度真实上报，全部任务点处理完才结束。
//!
//! 三个设计要点：
//! 1. **不并发**：同一账号同时挂多条播放会话，服务端容易判异常，也拿不到稳定的 dtoken；
//! 2. **每心跳落盘**：写 `study_queue.json` 的是 `progress`，关掉软件后按它续跑；
//! 3. **停止在 1 秒内生效**：worker 把 `stop` 原子位传给上报循环，等待心跳时每秒检查。

use crate::api::video;
use crate::diag;
use crate::error::AppError;
use crate::models::{Course, QueueStatus, StudyLimit, StudyQueueItem, VideoTask};
use crate::queue_store::{QueueStore, StoredQueue};
use crate::state::{AccountSession, StudyQueueState, VideoScanState};
use crate::store::now_unix;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// 判定「服务端把进度清了」的阈值（秒）
///
/// 卡片 playTime 比本地缓存低这么多，就不是节点旧快照的抖动（抖动幅度只有几十秒），
/// 而是平台侧真的回退/清零。此时必须以卡片为准，否则会从旧高位继续上报，
/// 在服务端看来是一段没有真实播放过程的异常跳变。
const PROGRESS_ROLLBACK_SECS: i64 = 120;

/// 传输中断后原地重跑的轮数
///
/// 切网、息屏解冻会让已建连接被系统中止（ECONNABORTED），这与任务点本身无关，
/// 但可能持续几十秒。每轮等 20 秒后从落盘进度续跑同一个任务点，覆盖约 1 分钟恢复窗口；
/// 超过轮数才交回用户手动继续。
const NET_RETRY_ROUNDS: u32 = 3;

/// 每轮等待网络恢复的秒数（1 秒切片，停止按钮仍然 1 秒内生效）
const NET_RETRY_WAIT_SECS: u64 = 20;

/// 软风控重看的最大次数
///
/// 系统软风控的表现是「时长堆满但任务点不给过」。此时继续原地上报毫无意义，
/// 唯一有效动作是从头重看一遍；重看一次仍不过就不再重复——反复堆时长
/// 反而更像异常行为，交回用户判断（换通道 / 稍后再试）。
const SOFT_BLOCK_REWATCH_ROUNDS: u32 = 1;

/// 判定软风控后、重看之前的停顿（秒），避免两次播放会话无缝衔接
const SOFT_BLOCK_REWATCH_WAIT_SECS: u64 = 3;

/// 单个扫描结果 → 队列条目
fn item_from_task(task: &VideoTask, cached: Option<&StoredQueue>) -> StudyQueueItem {
    let cached_item = cached.and_then(|c| c.items.iter().find(|i| i.object_id == task.object_id));
    let cached_progress = cached_item.map(|i| i.progress).unwrap_or(0);
    let card_progress = task.play_time_ms / 1000;
    // 完成状态唯一看本次扫描的 isPassed：本地缓存「已完成」不能作为依据，
    // 平台清零后本地仍会显示完成，继续跳过等于永远修不回来。
    let rolled_back = cached_progress - card_progress > PROGRESS_ROLLBACK_SECS;
    if rolled_back {
        diag::log(
            "queue",
            &format!(
                "object={} 服务端进度回退：本地={}s 卡片={}s，以卡片为准",
                task.object_id, cached_progress, card_progress
            ),
        );
    }
    let progress = if rolled_back {
        card_progress
    } else {
        card_progress.max(cached_progress)
    };
    StudyQueueItem {
        object_id: task.object_id.clone(),
        title: task.title.clone(),
        chapter_id: task.chapter_id,
        chapter_name: task.chapter_name.clone(),
        card_index: task.card_index,
        duration: task.duration,
        progress,
        status: if task.is_passed {
            QueueStatus::Done
        } else {
            QueueStatus::Pending
        },
        error: None,
        updated_at: now_unix(),
        // 还没开始跑：没有任何一次心跳被服务端接受过
        last_beat_at: 0,
        // 卡片真实的 reportTimeInterval 要等 complete_one 读到卡片才知道，
        // 这里先放默认 60 秒；进入条目时 `last_beat_at` 会重置，窗口重新起算。
        report_interval: 60,
    }
}

/// 扫描结果 → 队列条目
///
/// 断点起点默认取「卡片 playTime」与「本地缓存 progress」的较大值：
/// `/knowledge/cards` 会返回旧节点快照，单看卡片可能倒退。
/// 但回退幅度超过 `PROGRESS_ROLLBACK_SECS` 时判定为平台清零，改以卡片为准。
pub fn build_items(tasks: &[VideoTask], cached: Option<&StoredQueue>) -> Vec<StudyQueueItem> {
    tasks
        .iter()
        .map(|task| item_from_task(task, cached))
        .collect()
}

/// 扫描过程中新发现的任务点直接并入队列（按 object_id 去重）
///
/// worker 每轮都会重新读 `items.len()`，因此运行中途追加也能接着处理。
/// 返回 true 表示确有新增，调用方据此决定是否立刻落盘。
pub fn append_tasks(state: &mut StudyQueueState, tasks: &[VideoTask]) -> bool {
    let mut added = false;
    for task in tasks {
        if state.items.iter().any(|i| i.object_id == task.object_id) {
            continue;
        }
        state.items.push(item_from_task(task, None));
        added = true;
    }
    added
}

/// 把当前内存状态写回断点缓存
pub fn persist(store: &QueueStore, uid: &str, state: &StudyQueueState) {
    let data = StoredQueue {
        uid: uid.to_string(),
        course_id: state.course_id,
        class_id: state.class_id,
        course_name: state.course_name.clone(),
        items: state.items.clone(),
        cpi: Some(state.cpi),
        channel: Some(state.channel),
        speed: Some(state.speed),
        saved_at: now_unix(),
    };
    if let Err(e) = store.put(data) {
        // 缓存写失败不影响正在跑的队列，但要在日志里留痕
        eprintln!("[queue] 写断点缓存失败: {e}");
    }
}

/// 串行推进整条队列
///
/// `scan_slot` 用来判断任务点扫描是否还在跑：队列暂时跑空时不能立刻收工，
/// 要等扫描把剩余任务点追加进来（否则会出现「点了一键刷课却什么都没刷」）。
///
/// 这个函数跑在 `:core` 进程的 runtime 里，不持有任何 Tauri `AppHandle`：
/// 收尾（撤窗 / 取消闹钟）由 `core.rs` 的发布循环按队列快照统一判断。
pub async fn run(
    session: Arc<AccountSession>,
    course: Course,
    uid: String,
    store: QueueStore,
    slot: Arc<Mutex<StudyQueueState>>,
    scan_slot: Option<Arc<Mutex<VideoScanState>>>,
) {
    let mut index = 0usize;
    // 传输中断后原地重跑的轮次；推进到下一个任务点时必须清零
    let mut net_round = 0u32;
    // 当前任务点因软风控重看过的次数；推进到下一个任务点时必须清零
    let mut rewatch_round = 0u32;
    // 下一次 complete_one 是否忽略卡片进度、从 0 秒重播
    let mut restart_from_zero = false;
    // 活体声明由 worker 自己打，并且用 Drop 守卫兜底：
    // 正常返回时下面会显式把 running 置 false，守卫看到 false 就不做事；
    // 万一中途 panic，栈展开会执行 Drop，此刻 running 仍是 true，守卫负责纠正。
    // 没有这一步，panic 会留下一条「永远在跑」的尸体，悬浮窗就会一直自己爬时间。
    let _alive = ActiveGuard { slot: slot.clone() };
    {
        let mut state = slot.lock().unwrap();
        state.running = true;
        state.finished = false;
    }
    let (channel, speed) = {
        // 通道在建队列时定死：运行中切换会让人分不清是哪条链路的实测结果，
        // 要换必须停止队列后重新开始。
        //
        // 上一轮留下的停机原因/休息截止时间属于历史状态：新一次启动必须先清掉，
        // 否则「今日任务点已达上限」会一直挂在界面上，看起来像本轮又被拦。
        let mut state = slot.lock().unwrap();
        state.blocked_reason = None;
        state.rest_until = None;
        // 上一轮在休息中被用户停掉时，条目会停在 Resting：这只是一个临时态，
        // 不清回 Pending 的话列表里会一直显示「休息中」，实际早已不在等。
        for item in &mut state.items {
            if item.status == QueueStatus::Resting {
                item.status = QueueStatus::Pending;
            }
        }
        // 倍速与通道一样启动时定死
        (state.channel, state.speed)
    };

    loop {
        // 每轮重读长度：扫描期间新发现的任务点会被追加到队尾，这里能接着处理
        let total = slot.lock().unwrap().items.len();
        if index >= total {
            let stopped = slot.lock().unwrap().should_stop();
            if stopped {
                break;
            }
            // 扫描还在跑就等它：任务点是一张一张发现的，队列可能先跑空
            let scanning = scan_slot
                .as_ref()
                .map(|s| !s.lock().unwrap().finished)
                .unwrap_or(false);
            if !scanning {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            continue;
        }

        // 进入下一个任务点前先看停止位：已完成的直接跳过
        let skip = {
            let mut state = slot.lock().unwrap();
            if state.should_stop() {
                break;
            }
            let done = state.items[index].status == QueueStatus::Done;
            if !done {
                state.current_index = Some(index);
                let now = now_unix();
                let item = &mut state.items[index];
                item.status = QueueStatus::Running;
                item.error = None;
                item.updated_at = now;
                // 信任窗口从「进入条目」起算，而不是沿用上一个任务点的时间戳。
                // 首个心跳在 complete_one 里是立刻发出的；如果它一直发不出去，
                // 窗口到期后悬浮窗就会翻成「上报已停」，不会继续外推进度。
                item.last_beat_at = now;
            }
            done
        };
        if skip {
            index += 1;
            net_round = 0;
            continue;
        }
        persist(&store, &uid, &slot.lock().unwrap());

        let (object_id, chapter_id, card_index, resume_from, title) = {
            let state = slot.lock().unwrap();
            let item = &state.items[index];
            (
                item.object_id.clone(),
                item.chapter_id,
                item.card_index,
                item.progress,
                item.title.clone(),
            )
        };
        eprintln!(
            "[queue] {}/{} 开始「{}」，从 {}s 续跑",
            index + 1,
            total,
            title,
            resume_from
        );
        diag::log(
            "queue",
            &format!(
                "{}/{} 开始「{}」object={} 通道={:?} 从 {}s 续跑",
                index + 1,
                total,
                title,
                object_id,
                channel,
                resume_from
            ),
        );

        // 回调里不能持有 slot 的锁去做别的锁操作，这里只做「更新进度 + 落盘」
        let tick_slot = slot.clone();
        let tick_store = store.clone();
        let tick_uid = uid.clone();
        let stop_flag = slot.lock().unwrap().stop.clone();

        let outcome = video::complete_one(
            &session.client,
            &session.info.fid,
            &uid,
            &course,
            chapter_id,
            card_index as usize,
            &object_id,
            resume_from,
            // 重看标志是一次性消费：本次从 0 起之后，后续中断续跑要按新落盘的进度走
            restart_from_zero,
            speed,
            channel,
            move |done, _total_secs, interval| {
                let mut state = tick_slot.lock().unwrap();
                if let Some(item) = state.items.get_mut(index) {
                    let now = now_unix();
                    item.progress = done;
                    item.updated_at = now;
                    // 只有「心跳真的被服务端接受」才会走到这个回调：
                    // 这是 running 之外唯一能证明业务还活着的证据。
                    item.last_beat_at = now;
                    item.report_interval = interval;
                }
                persist(&tick_store, &tick_uid, &state);
            },
            || stop_flag.load(Ordering::Relaxed),
        )
        .await;
        // 重看标志只对上面这一次调用有效：之后的续跑一律按落盘进度走
        restart_from_zero = false;

        let mut captcha = None;
        // 平台要求的强制休息秒数；有的情况下本次结果要「原地重跑同一个任务点」
        let mut rest_secs: Option<i64> = None;
        // 传输中断的详细信息：非空表示要原地等网络恢复后重跑同一个任务点
        let mut net_wait: Option<String> = None;
        // 软风控重看：为 true 表示停几秒后从 0 秒重跑同一个任务点
        let mut rewatch_wait = false;
        // 今日任务点已达上限：整条队列当天停机
        let mut stop_day = false;
        // 用户点了停止：本次上报只是被中断，卡片仍可续跑，不能算失败
        let stop_requested = stop_flag.load(Ordering::Relaxed);
        {
            let mut state = slot.lock().unwrap();
            let item = &mut state.items[index];
            match outcome {
                Ok(out) if out.is_passed => {
                    item.status = QueueStatus::Done;
                    item.progress = out.duration;
                    item.error = None;
                }
                Ok(out) if out.face_required => {
                    item.status = QueueStatus::FaceRequired;
                    item.error = out.face_reason;
                }
                Ok(out) if out.captcha_url.is_some() => {
                    item.status = QueueStatus::Failed;
                    item.error = Some("触发验证码，请在浏览器完成验证后再继续".into());
                    captcha = out.captcha_url;
                }
                // 今日任务点封顶：任务点本身没失败，保留 Pending，等明天/换课再跑
                Ok(out) if out.limit == Some(StudyLimit::JobLimit) => {
                    item.status = QueueStatus::Pending;
                    item.error = Some("今日任务点已达上限".into());
                    stop_day = true;
                }
                // 只是这个视频今日可计入时长用完，换视频仍有意义
                Ok(out) if out.limit == Some(StudyLimit::VideoTimeLimit) => {
                    item.status = QueueStatus::Pending;
                    item.error = Some("该视频今日可计入时长已达上限".into());
                }
                // 平台要求强制休息：休息期间上报一律不计学时，必须原地等
                Ok(out) if out.rest_seconds.is_some() => {
                    rest_secs = out.rest_seconds;
                    item.status = QueueStatus::Resting;
                    item.error = None;
                }
                Ok(_) if stop_requested => {
                    item.status = QueueStatus::Pending;
                    item.error = None;
                }
                // 系统软风控：时长已经堆满却不给任务点。再原地发心跳只是重复堆时长，
                // 唯一的有效动作是放弃这段进度、从头重看一遍。
                Ok(out)
                    if out.soft_blocked
                        && rewatch_round < SOFT_BLOCK_REWATCH_ROUNDS
                        && !stop_requested =>
                {
                    rewatch_round += 1;
                    restart_from_zero = true;
                    item.status = QueueStatus::Pending;
                    item.progress = 0;
                    item.error = Some("系统软风控：时长已满未通过，正在从头重看一遍".into());
                    rewatch_wait = true;
                }
                // 重看一轮仍不过：不再循环堆时长，交回用户（换通道/稍后再试）
                Ok(out) if out.soft_blocked => {
                    item.status = QueueStatus::Failed;
                    item.error =
                        Some("已重看一遍仍未通过（系统软风控），建议稍后再试或切换上报通道".into());
                }
                Ok(_) => {
                    item.status = QueueStatus::Failed;
                    item.error = Some("上报结束但卡片仍未通过".into());
                }
                // 传输中断（切网/解冻后旧连接被中止）不是任务点失败：
                // 进度已随上一条成功心跳落盘，原地等网络恢复后从断点续跑
                Err(AppError::Transient(kind, msg))
                    if net_round < NET_RETRY_ROUNDS && !stop_requested =>
                {
                    net_round += 1;
                    net_wait = Some(format!("{kind}: {msg}"));
                    item.status = QueueStatus::Pending;
                    item.error = Some("网络中断，等待恢复后自动继续".into());
                }
                // 轮数用完：不判任务点失败，保留进度，交回用户手动继续
                Err(AppError::Transient(kind, msg)) => {
                    diag::log(
                        "net-retry",
                        &format!("object={object_id} 已重试 {net_round} 轮仍中断（{kind}）: {msg}"),
                    );
                    item.status = QueueStatus::Pending;
                    item.error = Some("网络中断，进度已保留，重新开始队列可继续".into());
                }
                Err(e) => {
                    item.status = QueueStatus::Failed;
                    item.error = Some(e.to_string());
                }
            }
            item.updated_at = now_unix();
            // 诊断：每个任务点的最终状态与本地进度，用来对照服务端卡片读数
            diag::log(
                "queue",
                &format!(
                    "「{}」status={:?} 本地进度={}s err={:?}",
                    item.title, item.status, item.progress, item.error
                ),
            );
            state.current_index = None;
        }
        persist(&store, &uid, &slot.lock().unwrap());

        // 软风控：先停几秒再从头重看，避免两次播放会话无缝衔接；
        // 1 秒切片等待保证停止按钮仍然 1 秒内生效。之后原地重跑同一个任务点。
        if rewatch_wait {
            diag::log(
                "soft-block",
                &format!(
                    "object={object_id} 准备从 0 秒重看（等待 {SOFT_BLOCK_REWATCH_WAIT_SECS}s）"
                ),
            );
            let mut left = SOFT_BLOCK_REWATCH_WAIT_SECS;
            while left > 0 {
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                left -= 1;
            }
            if stop_flag.load(Ordering::Relaxed) {
                break;
            }
            continue;
        }

        if let Some(url) = captcha {
            // 验证码必须人工过，队列就此挂起，等用户处理完再点继续
            let mut state = slot.lock().unwrap();
            state.captcha_url = Some(url);
            state.stop.store(true, Ordering::Relaxed);
            break;
        }

        // 今日封顶：整条队列停机，剩余任务点保持 Pending（明天再跑还能接着来）
        if stop_day {
            let mut state = slot.lock().unwrap();
            state.blocked_reason =
                Some("今日任务点已达上限，队列已停止；剩余任务点可明天继续".into());
            state.stop.store(true, Ordering::Relaxed);
            drop(state);
            persist(&store, &uid, &slot.lock().unwrap());
            diag::log("rest", "今日任务点已达上限，队列停机");
            break;
        }

        // 强制休息：按 1 秒切片等，停止按钮照样 1 秒内生效；醒来重跑同一个任务点
        if let Some(secs) = rest_secs {
            let until = now_unix() + secs;
            slot.lock().unwrap().rest_until = Some(until);
            persist(&store, &uid, &slot.lock().unwrap());
            diag::log(
                "rest",
                &format!("平台要求休息 {secs}s（至 {until}），暂停上报 object={object_id}"),
            );
            while now_unix() < until {
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
            {
                let mut state = slot.lock().unwrap();
                state.rest_until = None;
                let item = &mut state.items[index];
                item.status = QueueStatus::Pending;
                item.updated_at = now_unix();
            }
            persist(&store, &uid, &slot.lock().unwrap());
            if stop_flag.load(Ordering::Relaxed) {
                break;
            }
            // 不推进 index：休息结束后要接着把同一个视频刷完
            continue;
        }
        // 传输中断：不推进 index，等网络恢复后从落盘断点重跑同一个任务点。
        // 每轮等 20 秒（1 秒切片，停止按钮照样 1 秒内生效），最多 NET_RETRY_ROUNDS 轮。
        if let Some(msg) = net_wait.take() {
            diag::log(
                "net-retry",
                &format!(
                    "第 {net_round}/{NET_RETRY_ROUNDS} 轮等待网络恢复（{NET_RETRY_WAIT_SECS}s）object={object_id}: {msg}"
                ),
            );
            for _ in 0..NET_RETRY_WAIT_SECS {
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
            if stop_flag.load(Ordering::Relaxed) {
                // 用户主动停止：把「网络中断」的提示清掉，进度仍在，下次继续
                let mut state = slot.lock().unwrap();
                state.items[index].error = None;
                state.items[index].updated_at = now_unix();
                persist(&store, &uid, &state);
                break;
            }
            continue;
        }
        index += 1;
        // 换到下一个任务点：中断轮次与软风控重看次数都从头计数
        net_round = 0;
        rewatch_round = 0;
        restart_from_zero = false;
    }

    let mut state = slot.lock().unwrap();
    state.running = false;
    // 只有「全部任务点都完成」才算 finished；用户中途停止时保持 false，便于前端区分
    state.finished = state
        .items
        .iter()
        .all(|item| item.status == QueueStatus::Done);
    state.current_index = None;
    persist(&store, &uid, &state);
    eprintln!("[queue] 结束");
    diag::log("queue", &format!("队列结束 finished={}", state.finished));
    // 收尾动作（撤销悬浮窗、取消唤醒闹钟）全部交给 `:core` 的发布循环：
    // 它以「还有没有 running 的队列」为唯一依据，不需要 worker 反向持有 AppHandle。
}

/// worker 存活守卫
///
/// `running = true` 是「我还在推进」的活体声明，必须由 worker 自己撤销：
/// 正常收尾在函数末尾显式置 false，这个守卫只负责异常路径（panic 栈展开）。
///
/// 为什么不能只靠函数末尾那一句：panic 会跳过后续所有语句，`tokio::spawn`
/// 也不会把错误传回来，于是 `running` 永远停在 true，悬浮窗就永远认为还在刷。
struct ActiveGuard {
    slot: Arc<Mutex<StudyQueueState>>,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        // panic 可能发生在持锁期间，此时锁已被 poison：`lock()` 返回 Err。
        // Drop 里再 panic 会直接 abort 进程，所以这里取回数据而不 unwrap。
        let mut state = match self.slot.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !state.running {
            return;
        }
        state.running = false;
        state.current_index = None;
        state.error = Some("刷课线程异常退出（已停止推进）".into());
        eprintln!("[queue] worker 异常退出，running 已置回 false");
        diag::log("queue", "worker 异常退出：running 已置回 false");
    }
}
