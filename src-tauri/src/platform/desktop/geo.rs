//! 内置浏览器的模拟定位覆盖。
//!
//! Windows 没有系统级位置注入接口，只能把坐标快照塞进青签自己开的 WebView；
//! 认证/考试窗口与普通浏览窗口都要在页面脚本执行前挂上这层。

use std::sync::OnceLock;

use tauri::{AppHandle, Manager};
use tauri_plugin_mock_location::MockLocationExt;

use super::scripts::MOCK_GEO_SCRIPT;
use super::window::BROWSE_WINDOW;

/// 页面里用来接收坐标更新的通道名。
///
/// 以前是写死的 `window.__qqSetGeo` / `window.__qqClearGeo`：站点只要写一行
/// `if (window.__qqSetGeo)` 就能认出「这台机器在伪造定位」，甚至能识别出是青签。
/// 现在名字每次进程启动随机生成，而且通道只是一条同名 CustomEvent——页面上
/// 既没有可枚举的全局，也没有原型属性可查，连监听器都枚举不到。
///
/// 名字必须在初始化脚本与后续 `eval` 之间保持一致，所以只在进程内生成一次。
fn chan() -> &'static str {
    static CHAN: OnceLock<String> = OnceLock::new();
    CHAN.get_or_init(|| {
        // 纳秒时间 + 进程号 + 静态地址做混洗，够用且不引入 rand 依赖
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9e37_79b9_7f4a_7c15);
        let pid = u64::from(std::process::id());
        let addr = std::ptr::addr_of!(CHAN) as u64;
        let mut x = nanos ^ (pid << 32) ^ addr.rotate_left(17);
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        let v = x.wrapping_mul(0x2545_f491_4f6c_dd1d);
        format!("g{:010x}", v & 0xff_ffff_ffff)
    })
}

pub(crate) fn mock_geo_script(app: &AppHandle) -> String {
    let snapshot = match app.mock_location().simulated() {
        Some((lat, lng)) => format!("{{ lat: {lat}, lng: {lng} }}"),
        None => "null".to_string(),
    };
    MOCK_GEO_SCRIPT
        .replace("__QQ_GEO__", &snapshot)
        .replace("__QQ_CHAN__", chan())
}

/// 坐标变化时 eval 到页面里的那段脚本。
///
/// 只派发一条名字随机的 CustomEvent：安装脚本里注册了同名监听器，收到 detail
/// 就换锚点。通道不落在 `window` 也没有原型属性，页面枚举不到。
pub(crate) fn mock_geo_update_script(app: &AppHandle) -> String {
    let c = chan();
    let detail = match app.mock_location().simulated() {
        Some((lat, lng)) => format!("{{ lat: {lat}, lng: {lng} }}"),
        None => "null".to_string(),
    };
    format!(
        "(function(){{try{{\
         window.dispatchEvent(new CustomEvent(\"{c}\",{{detail:{detail}}}));\
         }}catch(e){{}}}})();"
    )
}

/// 模拟坐标变化后刷新已打开的内置浏览窗口。
///
/// 初始化脚本里是建窗口时的快照；页面内跳转会重新执行初始化脚本，所以
/// 每次加载完成后再补一次「当前坐标」，避免用户改了点却被旧快照覆盖。
pub fn refresh_mock_geolocation(app: &AppHandle) {
    let script = mock_geo_update_script(app);
    if let Some(window) = app.get_webview_window(BROWSE_WINDOW) {
        if let Err(e) = window.eval(&script) {
            crate::diag::log("web", &format!("刷新模拟定位失败（{BROWSE_WINDOW}）：{e}"));
        }
    }
    // 多标签浏览器的每个标签都吃同一份坐标
    for label in super::page::live_tabs(app) {
        let Some(tab) = app.get_webview(&label) else {
            continue;
        };
        if let Err(e) = tab.eval(&script) {
            crate::diag::log("web", &format!("刷新模拟定位失败（{label}）：{e}"));
        }
    }
}
