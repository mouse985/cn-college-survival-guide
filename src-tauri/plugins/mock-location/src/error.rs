use serde::{ser::Serializer, Serialize};

pub type Result<T> = std::result::Result<T, Error>;

/// 校园跑依赖系统级持续位置注入，只有 Android 具备；
/// 桌面端命令层也用这条文案，避免两处各写一份。
pub const ROUTE_UNSUPPORTED: &str = "校园跑仅支持 Android 设备（依赖系统级位置注入）";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("读取系统定位仅支持 Windows 桌面端")]
    LocateUnsupported,
    #[error("Windows 定位权限未开启：设置 → 隐私和安全性 → 定位 → 允许桌面应用访问位置")]
    LocateDenied,
    #[error("{0}")]
    Locate(String),
    #[error("{}", ROUTE_UNSUPPORTED)]
    RouteUnsupported,
    #[cfg(target_os = "android")]
    #[error(transparent)]
    PluginInvoke(#[from] tauri::plugin::mobile::PluginInvokeError),
}

impl Serialize for Error {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.to_string().as_ref())
    }
}
