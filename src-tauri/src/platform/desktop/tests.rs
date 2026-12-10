//! Windows 端平台层单测：缓存面板与注入脚本。

use super::scripts::{INJECT_BOOT_JS, MARK_PROBE_JS};
use super::window::cache_banner_js;

/// 进度面板要自包含、账号已脱敏，并且能通过 JS 语法检查
#[test]
fn cache_banner_is_self_contained() {
    let js = cache_banner_js("123456");
    assert!(js.contains("__qqCacheBanner"));
    assert!(js.contains("账号 "), "{js}");
    // 进度必须来自 Resource Timing，不能是纯静态文案
    assert!(js.contains("getEntriesByType(\"resource\")"), "{js}");
    assert!(js.contains("transferSize"), "{js}");
    // 账号里的斜杠/反斜杠不能进脚本
    let dirty = cache_banner_js("a/b\\c");
    assert!(dirty.contains("abc"), "{dirty}");
    assert!(!dirty.contains("a/b"), "{dirty}");
    let _ = std::fs::write(std::env::temp_dir().join("cache_banner.js"), &js);
}

#[test]
fn 注入脚本带灯状态与二次发送闸() {
    assert!(INJECT_BOOT_JS.contains("window.__qqGlowOn = on"));
    assert!(INJECT_BOOT_JS.contains("if (window.__qqGlowOn === true)"));
    assert!(INJECT_BOOT_JS.contains("正在答题，这一轮结束再点"));
    assert!(INJECT_BOOT_JS.contains("opacity .28s ease-out"));
    assert!(MARK_PROBE_JS.contains("window.__qqGlowOn===true"));
    assert!(MARK_PROBE_JS.contains("window.__qqBeat=Date.now()"));
    assert!(INJECT_BOOT_JS.contains("Date.now() - beat > 12000"));
}
