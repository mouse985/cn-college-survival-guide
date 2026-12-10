use crate::api;
use crate::entitlement;
use crate::error::{AppError, Result};
use crate::state::AppState;
use crate::user_auth;
use tauri_plugin_mock_location::MockLocationExt;

/// 模拟坐标变化后刷新已打开的内置浏览窗口。
///
/// Windows 的「模拟定位」只作用于青签自己开的 WebView；坐标一改就要让
/// 已经打开的页面立刻读到新值，而不是等用户重新开窗。
#[cfg(target_os = "windows")]
fn refresh_mock_geo(app: &tauri::AppHandle) {
    crate::platform::refresh_mock_geolocation(app);
}

#[cfg(not(target_os = "windows"))]
fn refresh_mock_geo(_app: &tauri::AppHandle) {}

/// 位置注入的启动闸门。
///
/// 已经在注入时不再校验：拖动地图、切换签到点都属于同一次运行内的坐标切换，
/// 只有「从停止到开始」才算一次新的启动。状态查询本身是阻塞的（插件内部走
/// 系统 ContentProvider），所以和 `start` 一样丢进 spawn_blocking。
async fn ensure_mock_gate(app: &tauri::AppHandle) -> Result<()> {
    let probe = app.clone();
    let status = tauri::async_runtime::spawn_blocking(move || probe.mock_location().status())
        .await
        .map_err(|e| AppError::LocationSync(format!("任务执行失败: {e}")))?
        .map_err(|e| AppError::LocationSync(e.to_string()))?;
    if status.mocking {
        return Ok(());
    }
    user_auth::ensure_feature_access(app, entitlement::Feature::MockLocation).await
}

/// 开启「同步教师位置」：把扫描得到的教师坐标交给 mock-location 插件注入 GPS
#[tauri::command]
pub(crate) async fn start_location_sync(
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle,
    active_id: i64,
) -> Result<()> {
    let act = state.location_activity(active_id)?;
    let (lat, lng) = (act.lat, act.lng);
    ensure_mock_gate(&app).await?;
    let hook = app.clone();
    tauri::async_runtime::spawn_blocking(move || app.mock_location().start(lat, lng))
        .await
        .map_err(|e| AppError::LocationSync(format!("任务执行失败: {e}")))?
        .map_err(|e| AppError::LocationSync(e.to_string()))?;
    refresh_mock_geo(&hook);
    Ok(())
}

/// 开启「手动位置同步」：前端地图选点传入 GCJ02 坐标，
/// 转成 WGS84 后注入 GPS。优先级高于教师位置。
#[tauri::command]
pub(crate) async fn start_manual_location_sync(
    app: tauri::AppHandle,
    lat: f64,
    lng: f64,
) -> Result<()> {
    ensure_mock_gate(&app).await?;
    // 地图选点是高德 GCJ02，注入系统 GPS 需要 WGS84
    let (w_lng, w_lat) = api::geo::gcj02_to_wgs84(lng, lat);
    let hook = app.clone();
    tauri::async_runtime::spawn_blocking(move || app.mock_location().start(w_lat, w_lng))
        .await
        .map_err(|e| AppError::LocationSync(format!("任务执行失败: {e}")))?
        .map_err(|e| AppError::LocationSync(e.to_string()))?;
    refresh_mock_geo(&hook);
    Ok(())
}

/// 逆地理编码：GCJ02 坐标 → 地址文本（地图选点显示用）
#[tauri::command]
pub(crate) async fn reverse_geocode(lat: f64, lng: f64) -> Result<String> {
    api::geo::reverse_geocode(lng, lat).await
}

/// 地图显示用坐标点（GCJ02）
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct GcjPoint {
    lat: f64,
    lng: f64,
}

/// 取一次自身真实定位（返回 GCJ02，供地图显示）。
/// 注入进行中会报错——test provider 已接管系统 GPS。
#[tauri::command]
pub(crate) async fn locate_self(app: tauri::AppHandle) -> Result<GcjPoint> {
    let loc = tauri::async_runtime::spawn_blocking(move || app.mock_location().locate())
        .await
        .map_err(|e| AppError::LocationSync(format!("任务执行失败: {e}")))?
        .map_err(|e| AppError::LocationSync(e.to_string()))?;
    // 系统 GPS 是 WGS84，地图显示需要 GCJ02
    let (g_lng, g_lat) = api::geo::wgs84_to_gcj02(loc.lng, loc.lat);
    Ok(GcjPoint {
        lat: g_lat,
        lng: g_lng,
    })
}

/// WGS84 → GCJ02（教师位置等存储坐标上地图显示用）
#[tauri::command]
pub(crate) fn to_gcj02(lat: f64, lng: f64) -> GcjPoint {
    let (g_lng, g_lat) = api::geo::wgs84_to_gcj02(lng, lat);
    GcjPoint {
        lat: g_lat,
        lng: g_lng,
    }
}

/// 校园跑实时状态（坐标已转回 GCJ02，可直接上高德地图）
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CampusRunStatus {
    running: bool,
    paused: bool,
    /// 会话是否仍有效：running=false 且 enabled=true = 后台进程刚被回收、正在等闹钟复活
    enabled: bool,
    lat: f64,
    lng: f64,
    /// 圈内已跑里程（米）
    traveled: f64,
    /// 折线总长（米）
    total: f64,
    /// 已完成整圈数
    lap: u32,
    /// 当前瞬时速度（m/s）
    speed: f64,
    last_error: Option<String>,
}

/// 开启校园跑：地图折线（GCJ02）+ 速度定义域（m/s），逐点转 WGS84 后交给前台服务推进
#[tauri::command]
pub(crate) async fn start_campus_run(
    app: tauri::AppHandle,
    path: Vec<GcjPoint>,
    min_speed: f64,
    max_speed: f64,
) -> Result<()> {
    // 桌面端没有系统级位置注入，校园跑无法成立；在权益校验之前就明确拒绝，
    // 避免用户先看到一个和平台能力无关的付费提示。
    #[cfg(not(target_os = "android"))]
    {
        let _ = (&app, &path, min_speed, max_speed);
        return Err(AppError::LocationSync(
            tauri_plugin_mock_location::ROUTE_UNSUPPORTED.into(),
        ));
    }

    #[cfg(target_os = "android")]
    {
        if path.len() < 2 {
            return Err(AppError::LocationSync("路线至少需要 2 个折点".into()));
        }
        if !min_speed.is_finite() || min_speed <= 0.0 {
            return Err(AppError::LocationSync(
                "配速下界必须是大于 0 的有限数".into(),
            ));
        }
        if !max_speed.is_finite() || max_speed < min_speed {
            return Err(AppError::LocationSync("配速上界不得小于下界".into()));
        }
        // 校园跑必须独立过闸门：它可以在「未注入位置」的状态下直接开跑，
        // 不能借用 ensure_mock_gate（那条只在位置注入停着时才校验）
        user_auth::ensure_feature_access(&app, entitlement::Feature::CampusRun).await?;
        // 折线在地图上画的是高德瓦片（GCJ02），注入系统 GPS 必须是 WGS84
        let wgs: Vec<(f64, f64)> = path
            .iter()
            .map(|p| {
                let (lng, lat) = api::geo::gcj02_to_wgs84(p.lng, p.lat);
                (lat, lng)
            })
            .collect();
        tauri::async_runtime::spawn_blocking(move || {
            app.mock_location().start_route(&wgs, min_speed, max_speed)
        })
        .await
        .map_err(|e| AppError::LocationSync(format!("任务执行失败: {e}")))?
        .map_err(|e| AppError::LocationSync(e.to_string()))
    }
}

/// 暂停校园跑：坐标停在原地，注入不中断（避免目标 App 回退真实定位）
#[tauri::command]
pub(crate) async fn pause_campus_run(app: tauri::AppHandle) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || app.mock_location().pause_route())
        .await
        .map_err(|e| AppError::LocationSync(format!("任务执行失败: {e}")))?
        .map_err(|e| AppError::LocationSync(e.to_string()))
}

/// 继续校园跑：从暂停处接着推进
#[tauri::command]
pub(crate) async fn resume_campus_run(app: tauri::AppHandle) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || app.mock_location().resume_route())
        .await
        .map_err(|e| AppError::LocationSync(format!("任务执行失败: {e}")))?
        .map_err(|e| AppError::LocationSync(e.to_string()))
}

/// 校园跑实时状态（前端轮询刷新 HUD）
#[tauri::command]
pub(crate) async fn campus_run_status(app: tauri::AppHandle) -> Result<CampusRunStatus> {
    let st = tauri::async_runtime::spawn_blocking(move || app.mock_location().route_status())
        .await
        .map_err(|e| AppError::LocationSync(format!("任务执行失败: {e}")))?
        .map_err(|e| AppError::LocationSync(e.to_string()))?;
    // 注入用的是 WGS84，HUD 上的地图是 GCJ02，出口统一转回来
    let (lng, lat) = api::geo::wgs84_to_gcj02(st.lng, st.lat);
    Ok(CampusRunStatus {
        running: st.running,
        paused: st.paused,
        enabled: st.enabled,
        lat,
        lng,
        traveled: st.traveled,
        total: st.total,
        lap: st.lap,
        speed: st.speed,
        last_error: st.last_error,
    })
}

/// 关闭「同步教师位置」：停止注入，GPS 恢复真实
#[tauri::command]
pub(crate) async fn stop_location_sync(app: tauri::AppHandle) -> Result<()> {
    let hook = app.clone();
    tauri::async_runtime::spawn_blocking(move || app.mock_location().stop())
        .await
        .map_err(|e| AppError::LocationSync(format!("任务执行失败: {e}")))?
        .map_err(|e| AppError::LocationSync(e.to_string()))?;
    refresh_mock_geo(&hook);
    Ok(())
}

/// mock GPS 当前状态（页面加载时恢复开关真实状态用）
#[tauri::command]
pub(crate) async fn mock_location_status(
    app: tauri::AppHandle,
) -> Result<tauri_plugin_mock_location::MockStatus> {
    tauri::async_runtime::spawn_blocking(move || app.mock_location().status())
        .await
        .map_err(|e| AppError::LocationSync(format!("任务执行失败: {e}")))?
        .map_err(|e| AppError::LocationSync(e.to_string()))
}
