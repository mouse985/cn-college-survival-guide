//! Windows 端平台层单测：注入脚本。

use super::scripts::{INJECT_BOOT_JS, MARK_PROBE_JS};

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
