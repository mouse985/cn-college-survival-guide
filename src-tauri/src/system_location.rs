//! 系统级定位：能力探测、提权通道与退出清理框架。
//!
//! Windows 上真正能影响所有程序的官方接口是
//! `Windows.Devices.Geolocation.Provider.GeolocationProvider`，但它属于
//! 微软的受限访问功能（LAF）：
//!
//! 1. 进程必须有 MSIX/稀疏包身份，并在清单声明 `runFullTrust`；
//! 2. 必须拿到 `com.microsoft.windows.geolocationprovider` 的解锁 token。
//!
//! 本模块不伪造成功：只把「当前系统具备哪一步」如实探测出来，并提供
//! UAC 提权通道与退出清理钩子。真正调用 `SetOverridePosition` 的代码
//! 等 LAF token 到位后再接，届时 `SystemLocationState` 负责在进程退出时
//! 调用 `ClearOverridePosition`。
//!
//! 注意：`Drop` / Tauri `RunEvent::Exit` 只能覆盖正常退出和可控关闭。
//! 一旦真正开始系统级覆盖，还必须再加一个独立清理进程（父进程句柄失效
//! 就清除 override），否则进程被强杀会留下系统级覆盖。这个约束写在这里，
//! 避免以后接注入时误以为当前框架已经覆盖崩溃场景。

use crate::error::{AppError, Result};

/// 微软 LAF 功能 ID。
pub const LAF_FEATURE: &str = "com.microsoft.windows.geolocationprovider";

/// 提权子进程的参数：`--system-location-probe <结果 JSON 路径>`。
const HELPER_ARG: &str = "--system-location-probe";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemLocationReport {
    pub platform: String,
    pub windows_version: String,
    pub build: u32,
    pub elevated: bool,
    pub packaged: bool,
    pub package_name: Option<String>,
    pub run_full_trust: bool,
    /// 读取包身份/清单时的附加说明；正常时为 None
    pub package_note: Option<String>,
    /// GeolocationProvider 类本身是否可激活
    pub laf_supported: bool,
    /// LAF 是否已解锁（IsOverridden 能成功返回）
    pub laf_unlocked: bool,
    pub laf_feature: String,
    pub laf_error: Option<String>,
    pub recommended: String,
    pub checked_at: u64,
}

/// 进程内的系统级定位会话状态。
///
/// 现在只搭框架，不启动覆盖；`active` 由以后的 `SetOverridePosition`
/// 成功分支置位，退出时只清理自己拥有的会话。
#[derive(Default)]
pub struct SystemLocationState {
    active: std::sync::atomic::AtomicBool,
}

impl SystemLocationState {
    pub fn shutdown(&self) {
        if !self.active.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        #[cfg(windows)]
        clear_override();
    }
}

impl Drop for SystemLocationState {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 在 Tauri 启动前拦截提权子进程参数。
///
/// 返回 true 表示当前进程是探测 helper，已经处理完并应立即退出。
pub fn run_cli_helper() -> bool {
    #[cfg(windows)]
    {
        let mut args = std::env::args_os().skip(1);
        let Some(flag) = args.next() else {
            return false;
        };
        if flag.to_string_lossy() != HELPER_ARG {
            return false;
        }
        let Some(path) = args.next() else {
            return false;
        };

        let report = probe_windows();
        let bytes = serde_json::to_vec_pretty(&report).unwrap_or_default();
        let target = std::path::PathBuf::from(path);
        let tmp = target.with_extension("tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::remove_file(&target);
            let _ = std::fs::rename(&tmp, &target);
        }
        return true;
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// 非提权探测：当前进程能做什么。
#[tauri::command]
pub async fn system_location_probe() -> Result<SystemLocationReport> {
    tauri::async_runtime::spawn_blocking(probe_here)
        .await
        .map_err(|e| AppError::LocationSync(format!("任务执行失败: {e}")))
}

/// 以管理员身份重新探测：拉起自身 helper，等待它写出结果。
///
/// LAF 解锁不依赖管理员，这一步主要为未来的「驱动安装/服务注册」路线
/// 保留同一条提权通道；探测结果会带上 `elevated = true`。
#[tauri::command]
pub async fn system_location_elevate_probe() -> Result<SystemLocationReport> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(elevate_and_probe)
            .await
            .map_err(|e| AppError::LocationSync(format!("任务执行失败: {e}")))?
    }
    #[cfg(not(windows))]
    {
        Err(AppError::LocationSync(
            "系统级定位探测仅支持 Windows 桌面端".into(),
        ))
    }
}

fn probe_here() -> SystemLocationReport {
    #[cfg(windows)]
    {
        probe_windows()
    }
    #[cfg(not(windows))]
    {
        SystemLocationReport {
            platform: std::env::consts::OS.to_string(),
            windows_version: String::new(),
            build: 0,
            elevated: false,
            packaged: false,
            package_name: None,
            run_full_trust: false,
            package_note: None,
            laf_supported: false,
            laf_unlocked: false,
            laf_feature: LAF_FEATURE.to_string(),
            laf_error: None,
            recommended: "系统级定位仅支持 Windows 桌面端".to_string(),
            checked_at: now_secs(),
        }
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(windows)]
fn probe_windows() -> SystemLocationReport {
    let (windows_version, build) = windows_version();
    let elevated = is_elevated();
    let package = current_package();
    let run_full_trust = package
        .path
        .as_deref()
        .map(manifest_has_full_trust)
        .unwrap_or(false);
    let (laf_supported, laf_unlocked, laf_error) = probe_laf();

    SystemLocationReport {
        platform: "windows".to_string(),
        windows_version,
        build,
        elevated,
        packaged: package.packaged,
        package_name: package.full_name,
        run_full_trust,
        package_note: package.note,
        laf_supported,
        laf_unlocked,
        laf_feature: LAF_FEATURE.to_string(),
        laf_error,
        recommended: recommend(package.packaged, run_full_trust, laf_unlocked),
        checked_at: now_secs(),
    }
}

#[cfg(windows)]
fn recommend(packaged: bool, run_full_trust: bool, laf_unlocked: bool) -> String {
    if !packaged {
        return "当前进程没有 MSIX 包身份：系统级覆盖要求 MSIX/稀疏包，并声明 runFullTrust".to_string();
    }
    if !run_full_trust {
        return "包清单缺少 runFullTrust 受限能力：在 AppxManifest.xml 中声明后重新打包".to_string();
    }
    if !laf_unlocked {
        return format!(
            "runFullTrust 已就绪，但 LAF 未解锁：向微软申请 {LAF_FEATURE} 的解锁 token"
        );
    }
    "系统级位置覆盖已就绪；下一步接入 SetOverridePosition 与独立清理进程".to_string()
}

#[cfg(windows)]
fn clear_override() {
    use windows::Devices::Geolocation::Provider::GeolocationProvider;

    if let Ok(provider) = GeolocationProvider::new() {
        let _ = provider.ClearOverridePosition();
    }
}

#[cfg(windows)]
fn probe_laf() -> (bool, bool, Option<String>) {
    use windows::Devices::Geolocation::Provider::GeolocationProvider;

    match GeolocationProvider::new() {
        Ok(provider) => match provider.IsOverridden() {
            Ok(_) => (true, true, None),
            Err(e) => (true, false, Some(e.to_string())),
        },
        Err(e) => (false, false, Some(e.to_string())),
    }
}

#[cfg(windows)]
struct PackageInfo {
    packaged: bool,
    full_name: Option<String>,
    path: Option<std::path::PathBuf>,
    note: Option<String>,
}

#[cfg(windows)]
fn current_package() -> PackageInfo {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{APPMODEL_ERROR_NO_PACKAGE, ERROR_INSUFFICIENT_BUFFER};
    use windows::Win32::Storage::Packaging::Appx::{
        GetCurrentPackageFullName, GetCurrentPackagePath,
    };

    let mut len = 0u32;
    let err = unsafe { GetCurrentPackageFullName(&mut len, None) };
    if err == APPMODEL_ERROR_NO_PACKAGE {
        return PackageInfo {
            packaged: false,
            full_name: None,
            path: None,
            note: None,
        };
    }
    if err != ERROR_INSUFFICIENT_BUFFER {
        return PackageInfo {
            packaged: false,
            full_name: None,
            path: None,
            note: Some(format!("读取包身份失败：{}", err.0)),
        };
    }

    let mut buf = vec![0u16; len as usize];
    let err = unsafe { GetCurrentPackageFullName(&mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    if err.0 != 0 {
        return PackageInfo {
            packaged: false,
            full_name: None,
            path: None,
            note: Some(format!("读取包全名失败：{}", err.0)),
        };
    }
    let full_name = String::from_utf16_lossy(&buf[..len.saturating_sub(1) as usize]);

    let mut path_len = 0u32;
    let path_err = unsafe { GetCurrentPackagePath(&mut path_len, None) };
    let path = if path_err == ERROR_INSUFFICIENT_BUFFER {
        let mut path_buf = vec![0u16; path_len as usize];
        let path_err =
            unsafe { GetCurrentPackagePath(&mut path_len, Some(PWSTR(path_buf.as_mut_ptr()))) };
        if path_err.0 == 0 {
            Some(std::path::PathBuf::from(String::from_utf16_lossy(
                &path_buf[..path_len.saturating_sub(1) as usize],
            )))
        } else {
            None
        }
    } else {
        None
    };

    PackageInfo {
        packaged: true,
        full_name: Some(full_name),
        path,
        note: None,
    }
}

#[cfg(windows)]
fn manifest_has_full_trust(path: &std::path::Path) -> bool {
    std::fs::read_to_string(path.join("AppxManifest.xml"))
        .map(|text| text.contains("runFullTrust"))
        .unwrap_or(false)
}

#[cfg(windows)]
pub(crate) fn is_elevated() -> bool {
    use std::ffi::c_void;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

#[cfg(windows)]
fn windows_version() -> (String, u32) {
    use std::ffi::c_void;
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{
        RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
    };

    fn read(name: &str) -> Option<String> {
        let subkey = HSTRING::from(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
        let value = HSTRING::from(name);
        let mut size = 0u32;
        let err = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &subkey,
                &value,
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut size),
            )
        };
        if err.0 != 0 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize + 1) / 2];
        let err = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &subkey,
                &value,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut c_void),
                Some(&mut size),
            )
        };
        if err.0 != 0 {
            return None;
        }
        let len = (size as usize / 2).saturating_sub(1);
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    let build = read("CurrentBuildNumber")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    // Win11 的注册表 ProductName 仍写着 "Windows 10"，只能按 build 号纠正
    let mut product = read("ProductName").unwrap_or_else(|| "Windows".to_string());
    if build >= 22000 && product.contains("Windows 10") {
        product = product.replace("Windows 10", "Windows 11");
    }
    let display = read("DisplayVersion");
    let version = match display {
        Some(display) => format!("{product} {display}"),
        None => product,
    };
    (version, build)
}

#[cfg(windows)]
fn elevate_and_probe() -> Result<SystemLocationReport> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let exe = std::env::current_exe()
        .map_err(|e| AppError::LocationSync(format!("读取当前程序路径失败：{e}")))?;
    let out = std::env::temp_dir().join(format!(
        "qingqian-location-probe-{}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&out);

    let params = format!("\"{}\" \"{}\"", HELPER_ARG, out.display());
    let verb = HSTRING::from("runas");
    let file = HSTRING::from(exe.to_string_lossy().to_string());
    let params = HSTRING::from(params);
    let ret = unsafe {
        ShellExecuteW(
            None,
            &verb,
            &file,
            &params,
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = ret.0 as isize;
    if code <= 32 {
        let reason = match code {
            5 => "系统拒绝提权",
            1223 => "已取消管理员授权",
            _ => "提权失败",
        };
        return Err(AppError::LocationSync(format!(
            "{reason}（ShellExecuteW={code}）"
        )));
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if let Ok(bytes) = std::fs::read(&out) {
            let _ = std::fs::remove_file(&out);
            return serde_json::from_slice(&bytes)
                .map_err(|e| AppError::LocationSync(format!("解析提权探测结果失败：{e}")));
        }
        if std::time::Instant::now() >= deadline {
            return Err(AppError::LocationSync(
                "提权探测超时（20 秒），请检查 UAC 是否被安全软件拦截".into(),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_is_idempotent() {
        let state = SystemLocationState::default();
        state.shutdown();
        state.shutdown();
    }
}
