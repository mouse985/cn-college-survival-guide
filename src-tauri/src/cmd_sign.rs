use crate::api;
use crate::cmd_accounts::parse_cookie_string;
use crate::entitlement;
use crate::error::{AppError, Result};
use crate::models::{
    AccountIssue, Course, CourseScan, FaceOutcome, Platform, SignNotice, SignScanOutcome,
};
use crate::platform;
use crate::sign_notify;
use crate::state::AppState;
use crate::user_auth;

/// 应用内拍照后的人脸采集：照片由前端 getUserMedia 采集，后端走官方上传/换基准/比对。
///
/// 成功后该章节的人脸锁解除，回到刷课页重新开队列即可继续上报。
/// 比对不通过返回 `passed=false`，界面允许重拍；基础设施失败直接 Err。
#[tauri::command]
pub(crate) async fn collect_face(
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: i64,
    class_id: i64,
    cpi: i64,
    chapter_id: i64,
    image_base64: String,
) -> Result<FaceOutcome> {
    use base64::Engine;

    let image = base64::engine::general_purpose::STANDARD
        .decode(image_base64.trim())
        .map_err(|e| AppError::Api(format!("人脸照片不是合法 base64: {e}")))?;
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
    let outcome = api::face::collect_face(&session.client, &course, chapter_id, image).await?;

    // 官方人脸接口可能轮换会话 Cookie，必须回写内存与账号库
    let current = session.client.cookie_map();
    let mut data = state.store.load()?;
    if let Some(account) = data
        .accounts
        .iter_mut()
        .find(|a| a.platform == Platform::Chaoxing && a.uid == uid)
    {
        account.cookies = current;
        state.store.save(&data)?;
    }
    Ok(outcome)
}

/// 在原生 WebView 里打开验证码页，用户手动验证后同步会话 Cookie。
///
/// 注入的是该账号当前 Cookie：验证码校验作用在同一条服务端会话上，
/// 验证完成后服务端可能轮换 Cookie，必须回写内存会话与账号库，否则后续请求仍判未登录。
#[tauri::command]
pub(crate) async fn open_captcha(
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle,
    uid: String,
    url: String,
) -> Result<()> {
    if url.is_empty() {
        return Err(AppError::Api("验证码地址为空".into()));
    }
    let session = state.session(&uid)?;
    let cookies = session.client.cookie_map();
    let cookie_text = cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");

    let returned = platform::solve_captcha(
        &app,
        &url,
        &cookie_text,
        crate::models::Platform::Chaoxing,
        &uid,
    )
    .await?;
    let incoming = parse_cookie_string(&returned);
    if incoming.is_empty() {
        return Err(AppError::Platform("验证码验证没有回传登录信息".into()));
    }
    session.client.merge_cookies(&incoming);

    let mut data = state.store.load()?;
    let account = data
        .accounts
        .iter_mut()
        .find(|a| a.platform == Platform::Chaoxing && a.uid == uid)
        .ok_or_else(|| AppError::Store(format!("账号 {uid} 不在账号库，无法保存验证结果")))?;
    for (name, value) in &incoming {
        if value.is_empty() {
            account.cookies.remove(name);
        } else {
            account.cookies.insert(name.clone(), value.clone());
        }
    }
    state.store.save(&data)?;
    Ok(())
}

/// 位置签到扫描进度事件（Channel 推送给前端）
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScanProgress {
    current: usize,
    total: usize,
}

/// 扫描某账号全部课程，一次遍历同时找位置签到与手势签到
///
/// 两者数据源完全相同（课程活动列表 + presign），合并成一次遍历后请求量减半；
/// 以前分两个命令各扫一遍，正是「请勿频繁操作」的主要诱因。
/// 活动列表走网页版原始接口（activelist），失败才回落 APP 原生通道。
///
/// 进度经 on_progress Channel 实时推送。单门课/单个活动失败只进 failures，
/// 不中断整次扫描；命中限流则整个命令报错，由界面明确提示稍后再试。
#[tauri::command]
pub(crate) async fn scan_sign_activities(
    state: tauri::State<'_, AppState>,
    uid: String,
    on_progress: tauri::ipc::Channel<ScanProgress>,
) -> Result<SignScanOutcome> {
    let session = state.session(&uid)?;
    // 全量扫描一次要遍历所有未结课课程，连点会把请求量成倍放大。
    // 这里同时拦住「运行中的第二轮」和「结束后 30 秒内的重试」。
    state.begin_sign_full_scan(&uid).map_err(AppError::Api)?;
    let result = api::sign::scan_sign_activities(&session, |current, total| {
        let _ = on_progress.send(ScanProgress { current, total });
    })
    .await;
    // 成功或失败都要收尾，否则 running 会一直挂住，之后再也扫不了
    state.end_sign_full_scan(&uid);
    let outcome = result?;
    state.store_location_scan(outcome.locations.clone());
    Ok(outcome)
}

/// 单门课程扫描：签到详情 + 任务条目
///
/// 课程已由用户选定，所以没有「遍历课程」这一步，也不需要进度 Channel。
/// 任务分栏的作业/问卷条目复用这次活动列表响应，不再单独请求。
#[tauri::command]
pub(crate) async fn scan_course(
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: i64,
    class_id: i64,
    course_name: String,
    force: bool,
) -> Result<CourseScan> {
    let session = state.session(&uid)?;
    let outcome =
        api::sign::scan_one_course(&session, course_id, class_id, &course_name, force).await?;
    state.store_location_scan(outcome.locations.clone());
    Ok(outcome)
}

/// 位置签到「网络直发」：把坐标直接写进签到报文，不经过系统定位。
///
/// 与 `start_location_sync` 是两条互不影响的路径：那条注册系统 test provider、
/// 由学习通 App 提交，报文里必然带 `Location.isMock`；这条只发一次 HTTP，
/// 坐标是我们自己拼的表单字段，报文里没有任何 mock 痕迹。
///
/// 坐标由前端传入（手动选点优先，否则教师位置），本命令不读也不改系统定位状态。
/// 课程/班级同样由前端随活动一起传入：`active_id` 单独不足以定位课程，
/// 扫描结果表是全局的，多账号/多课程互相覆盖后反查会拿到别的课程。
#[tauri::command]
pub(crate) async fn sign_location_direct(
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle,
    uid: String,
    active_id: i64,
    course_id: i64,
    class_id: i64,
    lat: f64,
    lng: f64,
    address: String,
    from_gcj02: bool,
    // 等待认证的秒数：>0 表示「人先去学习通做验证，青签持续敲门，一通过就先到」
    wait_secs: Option<u64>,
) -> Result<api::sign_submit::DirectSignOutcome> {
    // 与「位置同步」同一个功能点：直发是位置签到的另一条投递路径，不单独收费
    user_auth::ensure_feature_access(&app, entitlement::Feature::MockLocation).await?;
    let session = state.session(&uid)?;
    // 网页登录不保证回姓名（手机号登录尤其常见），缺了就当场问一次服务端，
    // 别为了一个字段逼用户重新登录。补到就写回账号库，下次直接可用。
    let mut name = session.info.name.clone().unwrap_or_default();
    if name.trim().is_empty() {
        if let Some(fetched) = api::profile::fetch_name(&session.client, &uid).await {
            state.remember_account_name(&uid, &fetched);
            name = fetched;
        }
    }
    // 仍然空着不阻断：sign_submit 会再从签到页隐藏域里捞一次，
    // 真捞不到就让服务端回话（它的报错比我们猜的准）。
    if name.trim().is_empty() {
        crate::diag::log("sign", &format!("账号 {uid} 没有姓名，改从签到页隐藏域兜底"));
    }
    // 服务端要的是 WGS84（手机 GPS 原生就是这样）。教师坐标本来就是 WGS84，
    // 地图选点是高德 GCJ02，必须转换——与 start_manual_location_sync 保持同一口径。
    let (w_lng, w_lat) = if from_gcj02 {
        api::geo::gcj02_to_wgs84(lng, lat)
    } else {
        (lng, lat)
    };
    // 教师开了人机验证/人脸时，服务端拦的是「接收」而不是坐标。这种情况不能一发定生死：
    // 传了 wait_secs 就走等待模式，用户在做验证的同时我们每秒敲一次，谁先到谁算数。
    match wait_secs {
        Some(secs) if secs > 0 => {
            crate::diag::log("sign", &format!("直发改为等待认证模式，窗口 {secs} 秒"));
            api::sign_submit::submit_location_sign_watch(
                &session.client,
                &uid,
                name.trim(),
                &session.info.fid,
                active_id,
                course_id,
                class_id,
                w_lat,
                w_lng,
                address.trim(),
                secs,
            )
            .await
        }
        _ => {
            api::sign_submit::submit_location_sign_located(
                &session.client,
                &uid,
                name.trim(),
                &session.info.fid,
                active_id,
                course_id,
                class_id,
                w_lat,
                w_lng,
                address.trim(),
            )
            .await
        }
    }
}

/// 当前进行中的签到通知（两个平台合并）
#[tauri::command]
pub(crate) fn list_sign_notices(state: tauri::State<'_, AppState>) -> Result<Vec<SignNotice>> {
    Ok(state.notices())
}/// 监控发现的凭证问题（Cookie 过期 / token 失效），前端提示重新登录
#[tauri::command]
pub(crate) fn list_account_issues(state: tauri::State<'_, AppState>) -> Result<Vec<AccountIssue>> {
    Ok(state.credential_issues())
}

/// 取走「通知栏被点击」留下的签到 key，前端据此直接跳转取码页
#[tauri::command]
pub(crate) async fn take_pending_sign_notice(app: tauri::AppHandle) -> Result<Option<String>> {
    sign_notify::take_pending(&app).await
}
