use std::sync::Mutex;
use tauri::Runtime;

use crate::error::{Error, Result};
use crate::{LocateResult, MockStatus, RouteStatus};

/// 非 Android 平台的位置能力。
///
/// Windows 没有 Android `LocationManager` 的 test provider，无法把坐标写进
/// 系统 GPS。这里只做两件真实可做的事：
/// - `locate()`：WinRT `Geolocator` 读本机真实定位（WGS84）；
/// - `start/stop/status`：把「模拟坐标」保存在进程内，供内置浏览器覆盖
///   `navigator.geolocation` 时读取。
///
/// 校园跑依赖系统级持续注入，桌面端明确不支持，不伪装成功。
pub struct MockLocation<R: Runtime> {
    simulated: Mutex<Option<(f64, f64)>>,
    _marker: std::marker::PhantomData<fn() -> R>,
}

impl<R: Runtime> MockLocation<R> {
    pub fn new() -> Self {
        Self {
            simulated: Mutex::new(None),
            _marker: std::marker::PhantomData,
        }
    }

    pub fn start(&self, lat: f64, lng: f64) -> Result<()> {
        *self.lock() = Some((lat, lng));
        Ok(())
    }

    pub fn stop(&self) -> Result<()> {
        *self.lock() = None;
        Ok(())
    }

    pub fn status(&self) -> Result<MockStatus> {
        let current = *self.lock();
        let (lat, lng) = current.unwrap_or((0.0, 0.0));
        Ok(MockStatus {
            mocking: current.is_some(),
            lat,
            lng,
            last_error: None,
        })
    }

    /// 当前模拟坐标（WGS84）。
    ///
    /// 内置浏览器建窗口时取一次快照，交给注入脚本覆盖 `navigator.geolocation`。
    pub fn simulated(&self) -> Option<(f64, f64)> {
        *self.lock()
    }

    pub fn locate(&self) -> Result<LocateResult> {
        #[cfg(target_os = "windows")]
        {
            locate_windows()
        }
        #[cfg(not(target_os = "windows"))]
        {
            Err(Error::LocateUnsupported)
        }
    }

    pub fn start_route(
        &self,
        _path: &[(f64, f64)],
        _min_speed: f64,
        _max_speed: f64,
    ) -> Result<()> {
        Err(Error::RouteUnsupported)
    }

    pub fn pause_route(&self) -> Result<()> {
        Err(Error::RouteUnsupported)
    }

    pub fn resume_route(&self) -> Result<()> {
        Err(Error::RouteUnsupported)
    }

    pub fn route_status(&self) -> Result<RouteStatus> {
        Err(Error::RouteUnsupported)
    }

    /// 锁中毒时取回内部值：模拟坐标只是一对 f64，没有需要回滚的不变量。
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<(f64, f64)>> {
        self.simulated
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// WinRT `Geolocator` 读取真实定位。
///
/// `RequestAccessAsync` 会先走 Windows 的定位权限开关；未授权时直接返回
/// 可读错误，不做 IP 定位降级（精度只有公里级，等于假装定位成功）。
#[cfg(target_os = "windows")]
fn locate_windows() -> Result<LocateResult> {
    use windows::Devices::Geolocation::{GeolocationAccessStatus, Geolocator, PositionAccuracy};

    let access = wait_async(
        Geolocator::RequestAccessAsync()
            .map_err(|e| Error::Locate(format!("请求定位权限失败：{e}")))?,
    )?;
    if access != GeolocationAccessStatus::Allowed {
        return Err(Error::LocateDenied);
    }

    let locator =
        Geolocator::new().map_err(|e| Error::Locate(format!("创建定位器失败：{e}")))?;
    locator
        .SetDesiredAccuracy(PositionAccuracy::High)
        .map_err(|e| Error::Locate(format!("设置定位精度失败：{e}")))?;

    let position = wait_async(
        locator
            .GetGeopositionAsync()
            .map_err(|e| Error::Locate(format!("发起定位失败：{e}")))?,
    )?;
    let coordinate = position
        .Coordinate()
        .map_err(|e| Error::Locate(format!("读取定位坐标失败：{e}")))?;
    let lat = coordinate
        .Latitude()
        .map_err(|e| Error::Locate(format!("读取纬度失败：{e}")))?;
    let lng = coordinate
        .Longitude()
        .map_err(|e| Error::Locate(format!("读取经度失败：{e}")))?;

    Ok(LocateResult { lat, lng })
}

/// 同步等待 WinRT 异步操作。
///
/// 调用方都在 `spawn_blocking` 线程里，这里用 50ms 轮询 + 15 秒上限，
/// 既不依赖消息泵，也不会因为定位服务无响应把线程永久挂住。
#[cfg(target_os = "windows")]
fn wait_async<T: windows::core::RuntimeType + 'static>(
    op: windows_future::IAsyncOperation<T>,
) -> Result<T> {
    use windows_future::AsyncStatus;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let status = op
            .Status()
            .map_err(|e| Error::Locate(format!("读取定位状态失败：{e}")))?;
        if status == AsyncStatus::Completed {
            break;
        }
        if status == AsyncStatus::Canceled {
            return Err(Error::Locate("系统定位请求已取消".into()));
        }
        if status == AsyncStatus::Error {
            return Err(Error::Locate("系统定位请求失败".into()));
        }
        if std::time::Instant::now() >= deadline {
            return Err(Error::Locate("系统定位超时（15 秒）".into()));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    op.GetResults()
        .map_err(|e| Error::Locate(format!("读取定位结果失败：{e}")))
}
