//! 签到扫描：一次遍历全部课程，找「进行中」的签到活动并逐页判定类型
//!
//! 位置签到和手势签到共用同一次遍历：活动来源一样（网页版 activelist 优先，
//! 失败回落 APP 原生 taskactivelist）、类型判定一样（presign 页），区别只在
//! 位置签到还需要解析教师坐标。
//! 因此结果按类型分两个桶返回，而不是分两次命令各扫一遍——那会让同一账号的
//! 请求量直接翻倍，正是「请勿频繁操作」的诱因。

use crate::api::active_detail::{self, SignPage};
use crate::api::{activities, courses};
use crate::error::{AppError, Result};
use crate::models::{
    Activity, Course, CourseScan, GestureActivity, LocationActivity, SignCodeActivity,
    SignScanOutcome,
};
use crate::state::AccountSession;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// 命中限流后的冷却时长。
///
/// 服务端按滑动窗口计数，冷却必须覆盖窗口，否则重试会立刻再撞一次。
/// 冷却后只重试一次；仍被拒绝就整账号停止本轮扫描，不做无上限重试——
/// 继续打请求只会把账号推进风控页。
const RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(45);

/// 单课程扫描结果的复用时长。
///
/// 课程页进入、签到台全量扫描共用同一份结果：30 秒内重复进入或重复扫描
/// 不再打活动列表与 `presign`。手动「重新扫描」传 force 绕过缓存。
const COURSE_SCAN_TTL: Duration = Duration::from_secs(30);

/// 同一门课里连续拉 presign 页的最小间隔。
///
/// 一门课同时开多个签到时，活动的 presign 会挤在一起，短时间内的请求数
/// 是整轮扫描里最密的一段。串行加这个间隔后，突发速率被压到每秒个位数，
/// 不会因为「一次扫到好几个活动」突然触发风控。
const PRESIGN_INTERVAL: Duration = Duration::from_millis(250);

/// 单门课的扫描结果：按签到类型分桶，失败明细保持原样
#[derive(Clone)]
struct CourseSigns {
    locations: Vec<LocationActivity>,
    gestures: Vec<GestureActivity>,
    codes: Vec<SignCodeActivity>,
    /// 本人已签到的 activeId。presign 页会直接给「已签到」提示页，
    /// 判定不需要额外请求，丢掉这个分支等于白白浪费一次已经付过费的调用。
    signed_ids: Vec<i64>,
    /// activeType != 2 的活动（作业伪活动、问卷），单课程扫描时一并带回
    tasks: Vec<Activity>,
    /// activeType == 2 的全部活动（含已签到、已结束）。
    /// 只有 ongoing 且未签到的才会落到 locations/gestures，
    /// 界面要展示「已处理」分组就必须留着原始列表。
    sign_acts: Vec<Activity>,
    failures: Vec<String>,
}

/// 扫描某账号所有课程，一次遍历同时产出位置签到与手势签到
///
/// 进度经 on_progress(current, total) 透出（按已完成课程数计）。
/// 单门课/单个活动失败收进 failures 随结果返回；限流则整轮失败，
/// 由上层明确报错，绝不降级成「这门课没有签到」。
pub async fn scan_sign_activities<F>(
    session: &Arc<AccountSession>,
    mut on_progress: F,
) -> Result<SignScanOutcome>
where
    F: FnMut(usize, usize),
{
    let scanned = scan_all_courses(session, &mut on_progress).await?;
    let mut locations = Vec::new();
    let mut gestures = Vec::new();
    let mut codes = Vec::new();
    let mut failures = Vec::new();
    for (course_name, signs) in scanned {
        locations.extend(signs.locations);
        gestures.extend(signs.gestures);
        codes.extend(signs.codes);
        failures.extend(
            signs
                .failures
                .into_iter()
                .map(|f| format!("{course_name}: {f}")),
        );
    }
    Ok(SignScanOutcome {
        locations,
        gestures,
        codes,
        failures,
    })
}

/// 遍历全部课程并串行扫描，进度按已完成课程数透出
///
/// 串行而不是并发：请求闸门本身就是互斥的，spawn 一批任务只是在闸门上排队；
/// 而排队中的任务在命中限流后无法立刻停手，会继续把请求打出去。
async fn scan_all_courses<F>(
    session: &Arc<AccountSession>,
    on_progress: &mut F,
) -> Result<Vec<(String, CourseSigns)>>
where
    F: FnMut(usize, usize),
{
    let course_list = match session.cached_courses() {
        Some(c) => c,
        None => {
            let c = courses::fetch_courses(&session.client).await?;
            session.store_courses(c.clone());
            c
        }
    };
    // 已结课的班级不会再发签到，扫描它们只是白打请求
    let total_all = course_list.len();
    let course_list: Vec<Course> = course_list.into_iter().filter(|c| !c.ended).collect();
    if course_list.len() != total_all {
        eprintln!(
            "[签到扫描] 跳过 {} 门已结课课程",
            total_all - course_list.len()
        );
    }
    let total = course_list.len();
    on_progress(0, total);

    let mut out = Vec::with_capacity(total);
    for (index, course) in course_list.iter().enumerate() {
        // 全量扫描复用单课程缓存：最近 30 秒内已经扫过的课程不再重复打接口
        let signs = scan_course_cached(
            session,
            course.course_id,
            course.class_id,
            &course.name,
            false,
        )
        .await?;
        out.push((course.name.clone(), signs));
        on_progress(index + 1, total);
    }
    Ok(out)
}

/// 单课程扫描缓存：键 = `uid:courseId:classId`
fn course_scan_cache() -> &'static Mutex<HashMap<String, (Instant, CourseSigns)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, CourseSigns)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn course_scan_key(session: &AccountSession, course_id: i64, class_id: i64) -> String {
    format!("{}:{course_id}:{class_id}", session.info.uid)
}

/// 带缓存的单课程扫描
///
/// `force = true` 只给用户手动「重新扫描」用：绕过缓存，保证看到最新状态。
/// 扫描失败不写入缓存，下一轮会重新尝试。
async fn scan_course_cached(
    session: &AccountSession,
    course_id: i64,
    class_id: i64,
    course_name: &str,
    force: bool,
) -> Result<CourseSigns> {
    let key = course_scan_key(session, course_id, class_id);
    if !force {
        let cached = {
            let guard = course_scan_cache().lock().unwrap();
            guard
                .get(&key)
                .filter(|(at, _)| at.elapsed() < COURSE_SCAN_TTL)
                .map(|(_, signs)| signs.clone())
        };
        if let Some(signs) = cached {
            return Ok(signs);
        }
    }
    let signs = scan_course(session, course_id, class_id, course_name).await?;
    course_scan_cache()
        .lock()
        .unwrap()
        .insert(key, (Instant::now(), signs.clone()));
    Ok(signs)
}

/// 单门课扫描：活动列表 → 对每个「进行中的签到类活动」拉 presign 页判定类型
async fn scan_course(
    session: &AccountSession,
    course_id: i64,
    class_id: i64,
    course_name: &str,
) -> Result<CourseSigns> {
    let acts = match fetch_activities_with_retry(session, course_id, class_id).await {
        Ok(acts) => acts,
        // 限流/封禁是账号级状态：整轮必须停下，不能降级成「这门课没签到」。
        // 继续扫后面几十门课，只会把账号推进风控页。
        Err(e @ AppError::RateLimited { .. }) => {
            return Err(e);
        }
        // 其它失败（UA、权限、网络）只记录，不连坐其它课程
        Err(e) => {
            return Ok(CourseSigns {
                locations: Vec::new(),
                gestures: Vec::new(),
                codes: Vec::new(),
                signed_ids: Vec::new(),
                tasks: Vec::new(),
                sign_acts: Vec::new(),
                failures: vec![format!("活动列表获取失败: {e}")],
            });
        }
    };

    let mut signs = CourseSigns {
        locations: Vec::new(),
        gestures: Vec::new(),
        codes: Vec::new(),
        signed_ids: Vec::new(),
        tasks: Vec::new(),
        sign_acts: Vec::new(),
        failures: Vec::new(),
    };
    // 非签到类活动原样带回：任务分栏（作业/考试、问卷）直接用这一份，
    // 不再为它单独拉一次活动列表
    signs.tasks = acts
        .iter()
        .filter(|a| a.active_type != 2)
        .cloned()
        .collect();
    // 签到活动整份留底：locations/gestures 只装「进行中且未签到」，
    // 「已签到 / 已结束」这些卡片没有别的地方能拿到标题与时间
    signs.sign_acts = acts
        .iter()
        .filter(|a| a.active_type == 2)
        .cloned()
        .collect();
    // activeType==2 是「签到类活动」；nameOne 是老师自定义标题，不能用来判类型
    for (seq, act) in acts
        .iter()
        .filter(|a| a.status == 1 && a.active_type == 2)
        .enumerate()
    {
        if seq > 0 {
            tokio::time::sleep(PRESIGN_INTERVAL).await;
        }
        match active_detail::inspect_sign_page(
            &session.client,
            course_id,
            class_id,
            act.id,
            &session.info.uid,
        )
        .await
        {
            Ok(SignPage::Location(loc)) => signs.locations.push(LocationActivity {
                course_name: course_name.to_string(),
                course_id,
                class_id,
                active_id: act.id,
                name_two: act.name_two.clone(),
                start_time: act.start_time,
                address: loc.address,
                lat: loc.lat,
                lng: loc.lng,
                accuracy: loc.accuracy,
                label: loc.label,
            }),
            // 位置签到但没解析到地址/坐标：照样列出来，坐标靠手动选点补
            Ok(SignPage::LocationUnknown) => signs.locations.push(LocationActivity {
                course_name: course_name.to_string(),
                course_id,
                class_id,
                active_id: act.id,
                name_two: act.name_two.clone(),
                start_time: act.start_time,
                address: String::new(),
                lat: 0.0,
                lng: 0.0,
                accuracy: 0.0,
                label: "未取到教师地址，请手动选点".to_string(),
            }),
            Ok(SignPage::Gesture(sign_code)) => signs.gestures.push(GestureActivity {
                course_name: course_name.to_string(),
                course_id,
                class_id,
                active_id: act.id,
                name_two: act.name_two.clone(),
                start_time: act.start_time,
                sign_code,
            }),
            Ok(SignPage::SignCode(sign_code)) => signs.codes.push(SignCodeActivity {
                course_name: course_name.to_string(),
                course_id,
                class_id,
                active_id: act.id,
                name_two: act.name_two.clone(),
                start_time: act.start_time,
                sign_code,
            }),
            // 普通/二维码/拍照等：不需要位置注入也不需要手势画布
            Ok(SignPage::NotLocation) => {}
            // 「已签到」是免费拿到的事实：presign 页已经是提示页，不再多发请求
            Ok(SignPage::AlreadySigned) => signs.signed_ids.push(act.id),
            Ok(SignPage::Expired) => {
                signs
                    .failures
                    .push(format!("活动 {} 已过教师设置的截止时间", act.id));
            }
            // presign 是网页通道，同样会被限流；和活动列表一样，账号级状态整轮停
            Err(e @ AppError::RateLimited { .. }) => return Err(e),
            Err(e) => signs
                .failures
                .push(format!("活动 {} 解析签到页失败: {e}", act.id)),
        }
    }
    Ok(signs)
}

/// 单门课程扫描：签到详情 + 任务条目
///
/// 与 `scan_sign_activities` 的唯一区别是不遍历课程列表——课程已由用户选定，
/// 再打一次课程列表接口只是白白多一次请求。
pub async fn scan_one_course(
    session: &AccountSession,
    course_id: i64,
    class_id: i64,
    course_name: &str,
    force: bool,
) -> Result<CourseScan> {
    let signs = scan_course_cached(session, course_id, class_id, course_name, force).await?;
    Ok(CourseScan {
        locations: signs.locations,
        gestures: signs.gestures,
        codes: signs.codes,
        signed_ids: signs.signed_ids,
        tasks: signs.tasks,
        sign_acts: signs.sign_acts,
        failures: signs.failures,
    })
}

/// 拉活动列表，命中软限流时冷却后重试一次
///
/// 活动列表本身已经是「网页通道优先、原生通道兜底」，只有两条都被拒才会
/// 走到这里——同样的错误再打一遍未必有救，所以只冷却后重试一次。
///
/// 限流是账号级的，换一门课再试没有意义，冷却后重发的是同一个课程。
/// 第二次仍被拒绝就把错误上抛，由调用方整轮停止并明确报错。
///
/// 但账号级封禁（带「解除时间」）不重试：那不是节奏问题，是窗口期封禁，
/// 等 45 秒再打一次只会白等一轮、又把封禁时间往前推。
///
/// 首页被限流时 `fetch_activities` 已经把网页通道整账号锁进冷却了，
/// 所以这里的重试会直接落到原生通道上，不会再撞一次网页风控。
async fn fetch_activities_with_retry(
    session: &AccountSession,
    course_id: i64,
    class_id: i64,
) -> Result<Vec<Activity>> {
    let first = activities::fetch_activities(
        &session.client,
        course_id,
        class_id,
        &session.info.uid,
        &session.info.fid,
    )
    .await;
    let (message, until) = match first {
        Ok(acts) => return Ok(acts),
        Err(AppError::RateLimited { message, until }) => (message, until),
        Err(other) => return Err(other),
    };
    if until.is_some() {
        return Err(AppError::RateLimited { message, until });
    }

    eprintln!(
        "[签到扫描] 活动接口限流，冷却 {} 秒后重试: {message}",
        RATE_LIMIT_COOLDOWN.as_secs()
    );
    tokio::time::sleep(RATE_LIMIT_COOLDOWN).await;

    activities::fetch_activities(
        &session.client,
        course_id,
        class_id,
        &session.info.uid,
        &session.info.fid,
    )
    .await
    .map_err(|e| match e {
        AppError::RateLimited { message, until } => AppError::RateLimited {
            message: format!(
                "{message}（已冷却 {} 秒仍被拒绝，请稍后再扫描）",
                RATE_LIMIT_COOLDOWN.as_secs()
            ),
            until,
        },
        other => other,
    })
}
