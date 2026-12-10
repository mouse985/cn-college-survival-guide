//! 签到监控（仅博思）：定时扫描「进行中签到」，推给通知页与系统通知
//!
//! 学习通已从这里的周期扫描中移除：
//! - 签到只保留两种入口：进入课程页时自动扫一次（仅本节课）、签到台手动扫描。
//! 这样就不会再有「后台每 30 秒把所有课程的活动列表打一遍」的请求形状，
//! 从源头消掉学习通的「请勿频繁操作 / 限制访问」。
//!
//! 博思没有推送通道，继续按原来的节拍扫描：
//! 教学时段（07:30–21:30）30 秒一轮，夜间 90 秒一轮；
//! 单轮内账号并发、课程列表 10 分钟缓存，请求总数不增加，只压缩单轮耗时。

use std::collections::HashSet;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager};

use crate::api::rencaiya::RenCaiYaClient;
use crate::models::{Platform, SignNotice, StoredAccount};
use crate::state::AppState;

/// 教学时段起止（一天中的第几分钟）：这个区间内高频轮询
const HOT_START_MINUTE: u32 = 7 * 60 + 30;
const HOT_END_MINUTE: u32 = 21 * 60 + 30;

/// 教学时段 30 秒一轮，夜间 90 秒一轮
const HOT_INTERVAL: Duration = Duration::from_secs(30);
const COLD_INTERVAL: Duration = Duration::from_secs(90);

/// 每轮额外随机等待的上限（毫秒）
const JITTER_MAX_MS: u64 = 3000;

/// 启动监控循环（应用启动时调用一次）
pub fn spawn(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            let started = std::time::Instant::now();
            let interval = next_interval();
            if let Err(e) = scan_once(&app).await {
                // 空账号等属于预期状态，不打日志；只有扫描器自身错误才输出
                eprintln!("[签到监控] 扫描失败: {e}");
            }
            // 固定节拍：本轮扫描花掉的时间从下一次等待里扣掉
            tokio::time::sleep(interval.saturating_sub(started.elapsed()) + jitter()).await;
        }
    });
}

/// 当天当前分钟数（本地时区，与博思活动时间字符串同一基准）
fn minute_of_day() -> u32 {
    use chrono::{Local, Timelike};
    let now = Local::now();
    now.hour() * 60 + now.minute()
}

/// 当前应使用的轮询间隔
fn next_interval() -> Duration {
    let now = minute_of_day();
    if (HOT_START_MINUTE..=HOT_END_MINUTE).contains(&now) {
        HOT_INTERVAL
    } else {
        COLD_INTERVAL
    }
}

/// 0..=JITTER_MAX_MS 的伪随机毫秒数
///
/// 只为打散等间隔特征，不需要密码学质量：取系统时钟的纳秒低位即可，
/// 不必为此引入 rand 依赖。
fn jitter() -> Duration {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::from(d.subsec_nanos()))
        .unwrap_or(0);
    Duration::from_millis(nanos % (JITTER_MAX_MS + 1))
}

async fn scan_once(app: &AppHandle) -> crate::error::Result<()> {
    let data = app.state::<AppState>().store.load()?;

    // 只有博思账号需要后台扫描；学习通签到已改为「进课程扫一次 + 手动扫描」
    let mut handles = Vec::new();
    for stored in data
        .accounts
        .into_iter()
        .filter(|account| account.platform == Platform::RenCaiYa)
    {
        let app = app.clone();
        handles.push(tauri::async_runtime::spawn(async move {
            scan_rencaiya(&app.state::<AppState>(), stored).await
        }));
    }

    let mut all: Vec<SignNotice> = Vec::new();
    for h in handles {
        match h.await {
            Ok(list) => all.extend(list),
            Err(e) => eprintln!("[签到监控] 账号扫描任务异常: {e}"),
        }
    }

    let state = app.state::<AppState>();
    // 同一条签到只提醒一次：首次出现才发事件 + 系统通知
    for n in &all {
        if state.mark_notified(&n.key) {
            let _ = app.emit("sign-notice", n.clone());
            let course = if n.course_name.is_empty() {
                "课程".to_string()
            } else {
                n.course_name.clone()
            };
            let body = match &n.account_name {
                Some(name) => format!("{name} · {} · 点击直接签到", n.title),
                None => format!("UID {} · {} · 点击直接签到", n.uid, n.title),
            };
            crate::sign_notify::push(app, &n.key, &format!("{course} · 有新的签到"), &body);
        }
    }

    // 已经结束的签到从提醒记录里清掉，集合不会越滚越大
    let alive: HashSet<String> = all.iter().map(|n| n.key.clone()).collect();
    state.retain_notified(&alive);
    state.replace_notices(all);

    Ok(())
}

/// 扫一个博思账号，返回本轮找到的进行中签到
///
/// 单账号失败只影响自己：凭证异常记进 credential_issues，返回空列表，
/// 不打断其它账号这一轮。
async fn scan_rencaiya(state: &AppState, stored: StoredAccount) -> Vec<SignNotice> {
    let Some(token) = stored.cookies.get("token").cloned() else {
        eprintln!("[签到监控] 博思账号 {} 缺少 token，跳过", stored.uid);
        state.set_credential_issue(
            Platform::RenCaiYa,
            &stored.uid,
            "本地缺少 token，请重新登录".to_string(),
        );
        return Vec::new();
    };
    let client = match RenCaiYaClient::new(token) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[签到监控] 博思账号 {} 客户端构建失败: {e}", stored.uid);
            state.set_credential_issue(Platform::RenCaiYa, &stored.uid, e.to_string());
            return Vec::new();
        }
    };

    // 课程清单 10 分钟内复用：签到扫描的前置请求不该每轮都白等一个 RTT
    let courses = match state.cached_rencaiya_courses(&stored.uid) {
        Some(c) => c,
        None => match client.courses().await {
            Ok(c) => {
                state.store_rencaiya_courses(&stored.uid, c.clone());
                c
            }
            Err(e) => {
                eprintln!("[签到监控] 博思账号 {} 课程列表失败: {e}", stored.uid);
                state.set_credential_issue(Platform::RenCaiYa, &stored.uid, e.to_string());
                return Vec::new();
            }
        },
    };

    match client
        .in_progress_signs(&stored.uid, stored.name.clone(), &courses)
        .await
    {
        Ok(list) => {
            state.clear_credential_issue(Platform::RenCaiYa, &stored.uid);
            list
        }
        Err(e) => {
            eprintln!("[签到监控] 博思账号 {} 扫描失败: {e}", stored.uid);
            state.set_credential_issue(Platform::RenCaiYa, &stored.uid, e.to_string());
            Vec::new()
        }
    }
}
