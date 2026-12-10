//! 课程活动列表：**网页通道优先，原生通道兜底**
//!
//! 同一份数据有两个入口，形状和脾气都不一样：
//!
//! - 网页通道 `v2/apis/active/student/activelist`：网页版（课程页「活动」面板）
//!   自己用的那条路径，浏览器 UA + 页面 Referer，活动数组在 `data.activeList`。
//!   这是「原始获取路径」，字段最全（含 url / 图标 / 已读标记），但网页域有
//!   行为风控，连发会被判脚本。
//! - 原生通道 `ppt/activeAPI/taskactivelist`：APP 下发的活动列表，只认 APP UA，
//!   活动数组在 JSON 根层级，不限速——但也正因为不限速，一旦账号被平台判定
//!   异常，这里会直接下发 `您已被限制访问，解除时间 …`，整账号在一段时间内
//!   一条活动都拿不到（2026-11 的真实故障就是这样：签到全部扫不到）。
//!
//! 所以默认走网页通道（用户要的原始路径），失败再回落原生通道；
//! 网页通道一旦判为风控/限流，整账号静默冷却一段时间，冷却期内直接走原生通道，
//! 不再每门课都去撞一次网页风控。网页通道「返回空」也要拿原生通道复核一次：
//! 空的真假分不清，界面上的「没有签到」和「拿不到签到」是两件事。

use crate::api::client::ChaoxingClient;
use crate::error::{AppError, Result};
use crate::models::Activity;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 网页通道被拒后的自锁时长
///
/// 网页 activelist 的风控是账号级的：判成脚本后，每一次重试都只是再被拒一次，
/// 还会把窗口往后推。命中一次就静默这么久，期间扫描直接走原生通道——
/// 网页路径仍然保留在代码里，但不拿账号去换一次注定失败的请求。
const WEB_CHANNEL_COOLDOWN: Duration = Duration::from_secs(300);

/// 活动列表来源通道
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Channel {
    /// 网页版原始路径（浏览器 UA + 页面 Referer + 网页闸门）
    Web,
    /// APP 下发的原生路径（APP UA，不限速）
    App,
}

impl Channel {
    fn label(self) -> &'static str {
        match self {
            Channel::Web => "网页通道",
            Channel::App => "原生通道",
        }
    }
}

/// 拉课程活动列表：网页通道优先，失败回落原生通道
///
/// 两条都失败时按「谁的信息更有用」合并，绝不降级成「这门课没有活动」——
/// 界面上的「没有签到」和「拿不到签到」是两件事，混起来会把真实故障藏掉。
/// 网页通道返回空列表时同样要复核（见下），否则一次静默空结果就等于漏签。
pub async fn fetch_activities(
    client: &ChaoxingClient,
    course_id: i64,
    class_id: i64,
    uid: &str,
    fid: &str,
) -> Result<Vec<Activity>> {
    if let Some(left) = web_channel_blocked(uid) {
        eprintln!(
            "[活动列表] 网页通道仍在冷却（剩余 {} 秒），课程 {course_id} 直接走原生通道",
            left.as_secs()
        );
        return fetch_activities_app(client, course_id, class_id, uid).await;
    }

    match fetch_activities_web(client, course_id, class_id, fid).await {
        Ok(list) if !list.is_empty() => Ok(list),
        // 网页通道回空：可能是这门课真的没有活动，也可能是网页通道少给了东西
        // （缺字段/缺分组）。空结果会让界面显示「没有签到」，把真实故障藏掉，
        // 所以拿原生通道复核一次——原生通道不限速，多这一发不心疼。
        Ok(_) => match fetch_activities_app(client, course_id, class_id, uid).await {
            Ok(list) => {
                if !list.is_empty() {
                    eprintln!(
                        "[活动列表] 课程 {course_id} 网页通道返回空，原生通道有 {} 条活动，采用原生结果",
                        list.len()
                    );
                }
                Ok(list)
            }
            // 复核失败不影响「网页通道确实没有活动」这个结论
            Err(e) => {
                eprintln!("[活动列表] 课程 {course_id} 空结果复核失败（按无活动处理）: {e}");
                Ok(Vec::new())
            }
        },
        Err(web_err) => {
            // 网页通道被判风控/限流：整账号静默，别再让后面几十门课继续撞
            if let AppError::RateLimited { until, .. } = &web_err {
                block_web_channel(uid, *until);
            }
            eprintln!("[活动列表] 课程 {course_id} 网页通道失败: {web_err}，回落原生通道");
            match fetch_activities_app(client, course_id, class_id, uid).await {
                Ok(list) => Ok(list),
                Err(app_err) => Err(merge_channel_errors(web_err, app_err)),
            }
        }
    }
}

/// 网页通道：课程页「活动」面板用的学生活动列表（网页版原始路径）
async fn fetch_activities_web(
    client: &ChaoxingClient,
    course_id: i64,
    class_id: i64,
    fid: &str,
) -> Result<Vec<Activity>> {
    let url = web_active_url(course_id, class_id, fid);
    let text = client
        .get_ajax_web_gated(&url, &web_active_referer(course_id, class_id, fid))
        .await?;
    parse_activities(&text, Channel::Web)
}

/// 原生通道：APP 下发的活动列表
async fn fetch_activities_app(
    client: &ChaoxingClient,
    course_id: i64,
    class_id: i64,
    uid: &str,
) -> Result<Vec<Activity>> {
    let text = client
        .get(&task_active_url(course_id, class_id, uid))
        .await?;
    parse_activities(&text, Channel::App)
}

fn task_active_url(course_id: i64, class_id: i64, uid: &str) -> String {
    format!(
        "https://mobilelearn.chaoxing.com/ppt/activeAPI/taskactivelist?courseId={course_id}&classId={class_id}&uid={uid}"
    )
}

/// 网页通道活动列表地址
///
/// `_` 是页面上的防缓存毫秒戳，官方网页每次调用都会换一个值；
/// 固定值会被 CDN / 服务端当成重复请求。`fid=0` 合法（机构无关的通用活动）。
fn web_active_url(course_id: i64, class_id: i64, fid: &str) -> String {
    let fid = if fid.trim().is_empty() {
        "0"
    } else {
        fid.trim()
    };
    format!(
        "https://mobilelearn.chaoxing.com/v2/apis/active/student/activelist?fid={fid}&courseId={course_id}&classId={class_id}&_={}",
        now_millis()
    )
}

/// 网页通道 Referer：活动列表所在的 H5 页面
///
/// 这批 JSON 接口按「是否从页面发起」判别来源，Referer 缺失时服务端不一定报错，
/// 而是返回一份空 data——比报错更难排查，所以固定按页面地址拼。
fn web_active_referer(course_id: i64, class_id: i64, fid: &str) -> String {
    let fid = if fid.trim().is_empty() {
        "0"
    } else {
        fid.trim()
    };
    format!(
        "https://mobilelearn.chaoxing.com/page/active/activeList?fid={fid}&courseId={course_id}&classId={class_id}"
    )
}

/// 解析活动列表响应（两条通道共用）
///
/// 形状差异：
/// - 原生通道：活动数组在根级 `activeList`，错误文案在 `errorMsg`；
/// - 网页通道：活动数组在 `data.activeList`，错误文案在 `msg`，成功标志是
///   `status: true`；没有活动时 `data` 为空而不是空数组。
///
/// 字段也可能换名（`activeId` / `type`），统一按别名取值——两条通道共用一份
/// `Activity`，签到类型（activeType）读不出来就等于永远筛不到签到。
fn parse_activities(text: &str, channel: Channel) -> Result<Vec<Activity>> {
    let json: serde_json::Value = serde_json::from_str(text)
        .map_err(|e| AppError::Api(format!("{}活动列表响应不是 JSON: {e}", channel.label())))?;

    if let Some(err) = reject_message(&json) {
        return match rate_limited_error(&err) {
            Some(e) => Err(e),
            None => Err(AppError::Api(format!(
                "{}活动接口拒绝: {err}",
                channel.label()
            ))),
        };
    }

    let Some(active_list) = find_active_list(&json) else {
        // 网页通道「真的没有活动」：status 成功但 data 为空对象/null。
        // 这不是故障，不能当解析失败——新课/未开课的课程天天是这种响应。
        if channel == Channel::Web && json_status_true(&json) {
            return Ok(Vec::new());
        }
        // 其余情况（字段改名 / 被网关换成 HTML / 无权限空壳）必须报错，
        // 否则界面会静默显示「没有签到」，把真实问题掩盖掉
        let snippet: String = text.chars().take(200).collect();
        return Err(AppError::Api(format!(
            "{}活动列表响应缺少 activeList 字段: {snippet}",
            channel.label()
        )));
    };

    let activities = active_list.iter().map(activity_from_item).collect();
    Ok(activities)
}

/// 单个活动条目 → `Activity`
fn activity_from_item(item: &serde_json::Value) -> Activity {
    Activity {
        id: as_i64(pick(item, &["id", "activeId", "activePrimaryId"])).unwrap_or(0),
        active_type: as_i64(pick(item, &["activeType", "active_type", "type"])).unwrap_or(0) as i32,
        name_one: as_str(pick(item, &["nameOne", "name"])),
        name_two: as_str(pick(item, &["nameTwo", "name2", "description"])),
        status: as_i64(pick(item, &["status"])).unwrap_or(0) as i32,
        group_id: as_i64(pick(item, &["groupId", "group_id"])).unwrap_or(0) as i32,
        start_time: as_i64(pick(item, &["startTime", "start_time", "createTime"])).unwrap_or(0),
        attend_num: as_i64(pick(item, &["attendNum", "attend_num"])).unwrap_or(0) as i32,
        // 只有作业/考试伪活动会下发 url；签到活动该字段缺失，按空串处理
        url: as_str(pick(item, &["url"])),
    }
}

/// 按候选路径依次找活动数组（网页版/原生版/灰度版本的形状都在这里收口）
fn find_active_list(json: &serde_json::Value) -> Option<&Vec<serde_json::Value>> {
    const PATHS: [&[&str]; 4] = [
        &["activeList"],
        &["data", "activeList"],
        &["data", "list"],
        &["list"],
    ];
    PATHS.iter().find_map(|path| {
        let mut cur = json;
        for key in path.iter() {
            cur = cur.get(*key)?;
        }
        cur.as_array()
    })
}

/// 取出服务端的拒绝文案（两条通道字段名不同）
fn reject_message(json: &serde_json::Value) -> Option<String> {
    for key in ["errorMsg", "msg", "message", "error"] {
        if let Some(v) = json.get(key).and_then(|v| v.as_str()) {
            let v = v.trim();
            // 网页通道成功时同样会带 msg = "查询成功"，不能当拒绝
            if !v.is_empty() && !SUCCESS_MESSAGES.contains(&v) {
                return Some(v.to_string());
            }
        }
    }
    // 部分版本把错误塞进 data 里
    for key in ["errorMsg", "msg"] {
        if let Some(v) = json
            .pointer(&format!("/data/{key}"))
            .and_then(|v| v.as_str())
        {
            let v = v.trim();
            if !v.is_empty() && !SUCCESS_MESSAGES.contains(&v) {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// 网页通道的成功文案白名单（这些 msg 不代表失败）
const SUCCESS_MESSAGES: [&str; 3] = ["查询成功", "success", "ok"];

fn json_status_true(json: &serde_json::Value) -> bool {
    match json.get("status") {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::String(s)) => s == "true" || s == "1",
        Some(serde_json::Value::Number(n)) => n.as_i64() == Some(1),
        _ => false,
    }
}

/// 按别名取第一个非空字段
fn pick<'a>(item: &'a serde_json::Value, keys: &[&str]) -> Option<&'a serde_json::Value> {
    keys.iter()
        .find_map(|k| item.get(*k).filter(|v| !v.is_null()))
}

fn as_str(v: Option<&serde_json::Value>) -> String {
    v.and_then(|v| v.as_str()).unwrap_or("").to_string()
}

/// 学习通字段类型不统一：真实响应里 activeType 是字符串 "2"，
/// id/status/startTime 等是数字。统一按 i64 解析，
/// 否则字符串字段会被静默读成 0，签到类活动就永远筛不出来。
fn as_i64(v: Option<&serde_json::Value>) -> Option<i64> {
    let v = v?;
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

/// 网页通道冷却表：键 = uid
fn web_cooldown_store() -> &'static Mutex<HashMap<String, Instant>> {
    static STORE: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 网页通道是否还在冷却；顺手清掉过期条目
fn web_channel_blocked(uid: &str) -> Option<Duration> {
    let mut guard = web_cooldown_store().lock().unwrap();
    let until = guard.get(uid).copied()?;
    let now = Instant::now();
    if until > now {
        Some(until - now)
    } else {
        guard.remove(uid);
        None
    }
}

/// 把网页通道整账号静默一段时间
///
/// 服务端给了「解除时间」就按它算（那是权威时刻），否则用本地保守冷却值。
/// 上限一小时：解析出错时不至于把网页通道永久关掉。
fn block_web_channel(uid: &str, until: Option<i64>) {
    let span = match until {
        Some(ts) => {
            let left = ts - chrono::Local::now().timestamp();
            Duration::from_secs(left.clamp(1, 3600) as u64)
        }
        None => WEB_CHANNEL_COOLDOWN,
    };
    web_cooldown_store()
        .lock()
        .unwrap()
        .insert(uid.to_string(), Instant::now() + span);
}

/// 两条通道都失败时合并错误
///
/// 优先级：带解除时刻的账号级封禁 > 软限流 > 普通错误。
/// 上层靠 `RateLimited` 决定「整轮停 + 冷却」，把封禁降级成普通 `Api`
/// 会让扫描继续往下跑几十门课，每次都在同一个封禁窗口里撞一次。
fn merge_channel_errors(web: AppError, app: AppError) -> AppError {
    let (web_msg, web_until) = split_error(&web);
    let (app_msg, app_until) = split_error(&app);
    if let Some(until) = web_until.or(app_until) {
        return AppError::RateLimited {
            message: format!("网页通道: {web_msg}；原生通道: {app_msg}"),
            until: Some(until),
        };
    }
    let both_limited =
        matches!(web, AppError::RateLimited { .. }) && matches!(app, AppError::RateLimited { .. });
    let message = format!("网页通道: {web_msg}；原生通道: {app_msg}");
    if both_limited {
        AppError::RateLimited {
            message,
            until: None,
        }
    } else {
        AppError::Api(message)
    }
}

fn split_error(e: &AppError) -> (String, Option<i64>) {
    match e {
        AppError::RateLimited { message, until } => (message.clone(), *until),
        other => (other.to_string(), None),
    }
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// 服务端限流 / 封禁文案识别。
///
/// 实测两种形态，处置完全不同：
/// - 「请勿频繁操作」「操作过快」：请求节奏过快，冷却后重试有意义；
/// - 「您已被限制访问，解除时间 2026-11-10 16:05:04」：账号级封禁，带解除时刻，
///   在此之前无论重试多少次都只会在同一天被再拒一次（还会延迟解封）。
///
/// 只匹配这些特征词，不把任意 `errorMsg` 都当限流——UA 不对、无权限
/// 这类错误重试没有任何意义，必须走普通报错。
fn rate_limited_error(msg: &str) -> Option<AppError> {
    let until = restricted_until(msg);
    let limited = until.is_some()
        || msg.contains("频繁")
        || msg.contains("操作过快")
        || msg.contains("限制访问");
    limited.then(|| AppError::RateLimited {
        message: msg.to_string(),
        until,
    })
}

/// 解析「您已被限制访问，解除时间 2026-11-10 16:05:04」里的解除时刻（unix 秒）
///
/// 服务端给的是本机时区（Asia/Shanghai）的墙上时间，不带时区标记。
/// 解析不出来就返回 `None`：退化成普通限流（冷却几秒后重试一次），
/// 也不会因为文案小改就把账号关进一个算错的冷却窗口。
fn restricted_until(msg: &str) -> Option<i64> {
    use chrono::{Local, NaiveDateTime};

    let rest = msg.split("解除时间").nth(1)?.trim();
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '-' || c == ':' || c == ' '))
        .unwrap_or(rest.len());
    let naive = NaiveDateTime::parse_from_str(rest[..end].trim(), "%Y-%m-%d %H:%M:%S").ok()?;
    naive
        .and_local_timezone(Local)
        .single()
        .map(|dt| dt.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 封禁文案必须带出解除时刻：monitor 靠它整段停发，而不是每轮再撞一次
    #[test]
    fn restricted_message_carries_unlock_time() {
        use chrono::{Local, TimeZone};

        let err = rate_limited_error("您已被限制访问，解除时间 2026-11-10 16:05:04")
            .expect("应识别为限流/封禁");
        let expected = Local
            .with_ymd_and_hms(2026, 11, 10, 16, 5, 4)
            .single()
            .expect("本地时区应能解析该时刻")
            .timestamp();
        match err {
            AppError::RateLimited {
                until: Some(ts), ..
            } => assert_eq!(ts, expected),
            other => panic!("应带解除时刻，实际: {other}"),
        }
    }

    /// 软限流没有解除时刻，交给上层「冷却后重试一次」
    #[test]
    fn soft_rate_limit_has_no_unlock_time() {
        assert!(matches!(
            rate_limited_error("请勿频繁操作"),
            Some(AppError::RateLimited { until: None, .. })
        ));
    }

    /// 普通业务错误不能当限流，否则会白白停掉整轮扫描
    #[test]
    fn plain_error_is_not_rate_limited() {
        assert!(rate_limited_error("请用学习通客户端打开").is_none());
    }

    /// 网页通道真实形状：活动数组在 data.activeList，字段名与原生一致
    #[test]
    fn parses_web_channel_shape() {
        let text = r#"{"status":true,"msg":"查询成功","data":{"activeList":[
            {"id":"1000176789383","activeType":2,"nameOne":"第六章2","nameTwo":"结束时间：10-29 19:34",
             "status":1,"groupId":1,"startTime":1793322488000,"attendNum":46,
             "url":"https://mobilelearn.chaoxing.com/newsign/preSign?activePrimaryId=1000176789383"},
            {"id":1000176789000,"activeType":19,"nameOne":"作业","status":1,"groupId":1}
        ]}}"#;
        let acts = parse_activities(text, Channel::Web).expect("网页形状应能解析");
        assert_eq!(acts.len(), 2);
        assert_eq!(acts[0].id, 1000176789383);
        assert_eq!(acts[0].active_type, 2);
        assert_eq!(acts[0].attend_num, 46);
        assert!(acts[0]
            .url
            .starts_with("https://mobilelearn.chaoxing.com/newsign/preSign"));
        assert_eq!(acts[1].active_type, 19);
    }

    /// 原生通道形状：活动数组在根层级（回归保护，别为了网页通道改坏）
    #[test]
    fn parses_native_channel_shape() {
        let text = r#"{"groupList":[{"id":1,"name":"进行中(1)"}],"result":1,
            "activeList":[{"id":1000176789383,"activeType":"2","nameOne":"手势签到",
            "status":1,"groupId":1,"startTime":1793322488000,"attendNum":12}]}"#;
        let acts = parse_activities(text, Channel::App).expect("原生形状应能解析");
        assert_eq!(acts.len(), 1);
        // activeType 在真实响应里是字符串，必须读成 2 而不是 0
        assert_eq!(acts[0].active_type, 2);
        assert_eq!(acts[0].name_one, "手势签到");
    }

    /// 网页通道「这节课没有活动」是正常响应，不是解析失败
    #[test]
    fn web_empty_data_is_empty_not_error() {
        let acts = parse_activities(
            r#"{"status":true,"msg":"查询成功","data":{}}"#,
            Channel::Web,
        )
        .expect("空 data 应视为没有活动");
        assert!(acts.is_empty());
    }

    /// 网页通道风控文案必须归到限流，交给上层冷却
    #[test]
    fn web_rate_limit_message_is_rate_limited() {
        let err = parse_activities(r#"{"status":false,"msg":"请勿频繁操作"}"#, Channel::Web)
            .expect_err("限流文案应报错");
        assert!(matches!(err, AppError::RateLimited { until: None, .. }));
    }

    /// 结构异常（网关 HTML / 字段改名）不能被当成「没有签到」
    #[test]
    fn missing_list_is_error_not_empty() {
        let err = parse_activities("<html>很抱歉，您没有权限访问这个页面</html>", Channel::Web)
            .expect_err("非 JSON 应报错");
        assert!(format!("{err}").contains("不是 JSON"));
    }
}
