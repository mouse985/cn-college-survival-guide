//! 运行宿主判定：桌面 / 安卓。
//!
//! 只回答「这是哪类设备」这一个事实，不承载任何执行逻辑。

pub fn is_android() -> bool {
    cfg!(target_os = "android")
}
