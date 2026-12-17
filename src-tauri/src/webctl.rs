//! 平台级浏览器控制层：让智能体直接接管内置浏览器，不需要用户手动操作。
//!
//! 复用答题链路验证过的 `data-qq-ref` 元素识别机制（[`crate::site_generic`]
//! 的能力快照 + [`crate::site_detect`] 的按 ref 点击），把「元素快照 → 按
//! ref 点/写/读 → 回读验证」公共成平台级原语。所有智能体都能在这套原语上
//! 组装自己的浏览器工具（当前接入：科研助手；答题链路有自己的封装，不走这里）。
//!
//! 目标 webview 的解析顺序（[`resolve_target`]）：
//! 1. 科研工作台的内嵌浏览器（主窗口子 webview，`research-web`）；
//! 2. 多标签浏览器窗口的当前活动标签（`q-tab-N`）；
//! 3. 都没有 → 明确报错，智能体先 navigate 拉起浏览器再继续。
//!
//! 与答题链路的差异（为什么单独补扫链接）：
//! - site_generic 的探针按「题块」设计，普通 `<a href>` 链接不在能力清单里，
//!   而浏览网页最常用的就是点链接。这里在快照后单独给可见链接补打
//!   `lnk-*` 前缀的 ref，语义与题块 ref 完全一致（按属性找元素，不用选择器）。
//!
//! ref 的生命周期：探针每次扫描会先清掉旧 ref 再重新编号，页面导航或重渲染
//! 也会让旧 ref 落空——所以快照与动作必须配套使用，工具回执里写明了这一点。

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::error::{AppError, Result};

/// 科研工作台内嵌浏览器的 webview 标签（research/webview.rs 同名常量的镜像）
pub const RESEARCH_WEB: &str = "research-web";

/// 补扫链接的条数上限：超长页面把主线程拖死没有任何收益
const MAX_LINKS: usize = 80;
/// 回读文本的默认截断长度
const READ_LIMIT: usize = 6000;

// ---------- 平台差异 ----------

/// 在目标 webview 里执行一段脚本，返回序列化 JSON。
/// 底层就是答题链路用的 WebView2 ExecuteScript（page_eval）。
#[cfg(target_os = "windows")]
fn eval_on(app: &AppHandle, label: &str, js: &str) -> Result<String> {
    let t0 = crate::diag::now_ms();
    let out = crate::platform::page_eval(app, label, js);
    crate::diag::log(
        "research",
        &format!(
            "[web.ipc] {label} {}B {}ms{}",
            js.len(),
            crate::diag::now_ms() - t0,
            if out.is_err() { " 失败" } else { "" }
        ),
    );
    out
}

#[cfg(not(target_os = "windows"))]
fn eval_on(_app: &AppHandle, _label: &str, _js: &str) -> Result<String> {
    Err(AppError::Platform("浏览器接管仅 Windows 端可用".into()))
}

// ---------- 目标解析 ----------

/// 找到「智能体现在该操作哪个 webview」。
/// 优先内嵌浏览器（它在用户视线正中央），其次内置浏览器窗口的活动标签。
#[cfg(target_os = "windows")]
pub fn resolve_target(app: &AppHandle) -> Result<String> {
    if app.get_webview(RESEARCH_WEB).is_some() {
        return Ok(RESEARCH_WEB.to_string());
    }
    if let Some(label) = crate::browser::active_tab_label() {
        return Ok(label);
    }
    Err(AppError::Platform(
        "没有可控制的网页：先调用 browser_navigate 打开页面（会自动拉起浏览器）".into(),
    ))
}

#[cfg(not(target_os = "windows"))]
pub fn resolve_target(_app: &AppHandle) -> Result<String> {
    Err(AppError::Platform("浏览器接管仅 Windows 端可用".into()))
}

// ---------- 基础设施 ----------

fn parse_json(raw: &str) -> Result<Value> {
    let head: String = raw.chars().take(300).collect();
    serde_json::from_str(raw)
        .map_err(|e| AppError::Platform(format!("页面返回不是合法 JSON：{e}；原文：{head}")))
}

fn clip(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

/// 把一段文本安全地嵌进 JS 字面量（含引号、反斜杠、控制字符）
fn js_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 把动作回执里的 ok 校验掉：失败一律报错，不把「页面没给出原因」吞成成功
fn ensure_ok(mut v: Value, what: &str) -> Result<Value> {
    if v.get("ok").and_then(|x| x.as_bool()) != Some(true) {
        let why = v
            .get("error")
            .and_then(|x| x.as_str())
            .unwrap_or("页面没有给出失败原因");
        return Err(AppError::Platform(format!("{what}：{why}")));
    }
    if let Some(obj) = v.as_object_mut() {
        obj.remove("ok");
    }
    Ok(v)
}

// ---------- 页面状态 ----------

/// 当前页面的 URL / 标题 / 加载状态
fn state_of(app: &AppHandle, label: &str) -> Result<Value> {
    let raw = eval_on(
        app,
        label,
        r#"(function () { return { url: location.href, title: document.title, ready: document.readyState }; })()"#,
    )?;
    parse_json(&raw)
}

// ---------- 快照 ----------

/// 给可见链接补打 ref 的脚本模板（`{MAXL}` 由运行时替换为条数上限）
const LINKS_TMPL: &str = r#"
(function () {
  var REF = "data-qq-ref";
  var out = [];
  var seq = 10000;
  var all = document.querySelectorAll("a[href]");
  for (var i = 0; i < all.length && out.length < MAXL; i++) {
    var el = all[i];
    var r = null;
    try { r = el.getBoundingClientRect(); } catch (e) {}
    if (!r || r.width <= 0 || r.height <= 0) continue;
    var st = null;
    try { st = window.getComputedStyle(el); } catch (e) {}
    if (st && (st.display === "none" || st.visibility === "hidden")) continue;
    var ref = el.getAttribute(REF);
    if (!ref) { ref = "lnk-" + (++seq); try { el.setAttribute(REF, ref); } catch (e) { continue; } }
    var text = String(el.innerText || el.textContent || "").trim().replace(/\s+/g, " ").slice(0, 60);
    var href = "";
    try { href = new URL(el.getAttribute("href") || "", location.href).href; } catch (e) {}
    if (text || href) out.push({ ref: ref, text: text, href: href });
  }
  return { links: out };
})()"#;

fn links_js() -> String {
    LINKS_TMPL.replace("MAXL", &MAX_LINKS.to_string())
}

/// 元素快照：页面里所有可交互元素 + 可见链接，每个都带 ref。
/// 这是点击/输入/读取的唯一入口：ref 在重新快照或导航后失效。
pub fn snapshot(app: &AppHandle) -> Result<Value> {
    let label = resolve_target(app)?;
    let raw = eval_on(app, &label, &crate::site_generic::probe_js())?;
    let snap: crate::site_generic::GenericSnapshot = serde_json::from_str(&raw)
        .map_err(|e| AppError::Platform(format!("页面快照解析失败：{e}")))?;
    let links_raw = eval_on(app, &label, &links_js())?;
    let links = parse_json(&links_raw)?;

    let elements: Vec<Value> = snap
        .nodes
        .iter()
        .map(|n| {
            json!({
                "ref": n.node,
                "cap": n.cap,
                "tag": n.tag,
                "text": clip(&n.text, 60),
                // 提交/交卷类按钮只标记不拦截，拦截规则在提示词与审批层
                "submit_like": n.submit_like,
            })
        })
        .collect();
    let blocks: Vec<Value> = snap
        .blocks
        .iter()
        .filter(|b| b.visible)
        .take(30)
        .map(|b| {
            let options: Vec<Value> = b
                .options
                .iter()
                .take(16)
                .map(|o| json!({ "ref": o.node, "text": clip(&o.text, 60), "checked": o.checked }))
                .collect();
            json!({
                "ref": b.node,
                "kind": b.kind,
                "stem": clip(&b.stem, 120),
                "control_ref": b.control_ref,
                "options": options,
            })
        })
        .collect();

    let state = state_of(app, &label).unwrap_or_default();
    Ok(json!({
        "url": state.get("url").and_then(|v| v.as_str()).unwrap_or(snap.url.as_str()),
        "title": state.get("title").and_then(|v| v.as_str()).unwrap_or(snap.title.as_str()),
        "elements": elements,
        "blocks": blocks,
        "links": links.get("links").cloned().unwrap_or_else(|| json!([])),
        "warnings": snap.warnings,
        "note": "ref 与本次快照绑定：导航或页面重渲染后必须重新 snapshot；点击/输入后回读验证结果",
    }))
}

// ---------- 点击 ----------

/// 按 ref 点击元素（原生控件点 input，其余点元素本身），返回选中态回执。
pub fn click(app: &AppHandle, target: Option<&str>, r: &str) -> Result<Value> {
    let label = match target {
        Some(t) => t.to_string(),
        None => resolve_target(app)?,
    };
    let raw = eval_on(app, &label, &crate::site_detect::click_js(r))?;
    let v = parse_json(&raw)?;
    ensure_ok(v, "点击失败").map(|mut v| {
        v["ref"] = json!(r);
        v
    })
}

// ---------- 输入 ----------

/// 按 ref 往元素里写文本。支持三类元素：input/textarea（原生）、
/// contenteditable（富文本）、容器（往里找第一个可写控件）。
/// 写入后派发 input/change 事件，React/Vue 这类框架才能感知到。
/// `{ref}`/`{text}` 由运行时 replace 成 JS 字面量（format! 不能用 const，故不用它）。
const TYPE_JS_TMPL: &str = r#"
(function () {
  var el = document.querySelector('[data-qq-ref=' + {ref} + ']');
  if (!el) return { ok: false, error: "元素已不在页面上（页面可能重新渲染过，请重新 snapshot）" };
  var SKIP = ["hidden","radio","checkbox","file","submit","button","image","reset","range","color"];
  function classify(node) {
    var tag = (node.tagName || "").toLowerCase();
    var ce = node.getAttribute ? node.getAttribute("contenteditable") : null;
    if (ce !== null && String(ce).toLowerCase() !== "false") return "rich";
    if (tag === "input") {
      var t = String(node.type || "text").toLowerCase();
      if (SKIP.indexOf(t) >= 0) return null;
      return "field";
    }
    if (tag === "textarea") return "field";
    return "container";
  }
  function setField(node, v) {
    node.focus();
    node.value = v;
    node.dispatchEvent(new Event("input", { bubbles: true }));
    node.dispatchEvent(new Event("change", { bubbles: true }));
    node.blur();
  }
  function setRich(node, v) {
    node.focus();
    try {
      var sel = window.getSelection();
      sel.removeAllRanges();
      var rg = document.createRange();
      rg.selectNodeContents(node);
      rg.collapse(true);
      sel.addRange(rg);
    } catch (e) {}
    try { document.execCommand("insertText", false, v); } catch (e) { node.textContent = v; }
    node.dispatchEvent(new Event("input", { bubbles: true }));
  }
  var kind = classify(el);
  if (kind === "container") {
    var inner = el.querySelector('input:not([type="hidden"]):not([type="file"]):not([type="radio"]):not([type="checkbox"]):not([type="submit"]):not([type="button"]),textarea,[contenteditable="true"]');
    if (!inner) return { ok: false, error: "这个元素不是可写控件，里面也没有输入框" };
    el = inner;
    kind = classify(el);
  }
  if (kind === null) return { ok: false, error: "这个元素不接受文本输入（type=" + String(el.type || "") + "）" };
  try { el.scrollIntoView({ block: "center", inline: "nearest" }); } catch (e) {}
  if (kind === "rich") setRich(el, {text}); else setField(el, {text});
  var tag = (el.tagName || "").toLowerCase();
  var ce = el.getAttribute ? el.getAttribute("contenteditable") : null;
  var got = (tag === "input" || tag === "textarea") ? String(el.value || "") : String(el.innerText || el.textContent || "");
  return { ref: {ref}, kind: kind, length: got.length };
})()"#;

pub fn type_text(app: &AppHandle, target: Option<&str>, r: &str, text: &str) -> Result<Value> {
    let label = match target {
        Some(t) => t.to_string(),
        None => resolve_target(app)?,
    };
    let js = TYPE_JS_TMPL
        .replace("{ref}", &js_str(r))
        .replace("{text}", &js_str(text));
    let raw = eval_on(app, &label, &js)?;
    ensure_ok(parse_json(&raw)?, "输入失败")
}

// ---------- 读取 ----------

/// 读元素或整页正文。不带 ref 时读 `document.body.innerText`（截断）。
/// `{max}`/`{ref}` 由运行时 replace 成 JS 字面量。
const READ_JS_TMPL: &str = r#"
(function () {
  var MAX = {max};
  var ref = {ref};
  if (ref === "") {
    var body = document.body ? (document.body.innerText || "") : "";
    return { ok: true, url: location.href, title: document.title, text: body.slice(0, MAX), total: body.length };
  }
  var el = document.querySelector('[data-qq-ref=' + JSON.stringify(ref) + ']');
  if (!el) return { ok: false, error: "元素已不在页面上（请重新 snapshot）" };
  var tag = (el.tagName || "").toLowerCase();
  var isBox = tag === "input" || tag === "textarea";
  var text = String(isBox ? (el.value || "") : (el.innerText || el.textContent || "")).trim();
  return { ok: true, url: location.href, title: document.title, tag: tag, value: isBox ? String(el.value || "") : "", text: text.slice(0, MAX), total: text.length };
})()"#;

pub fn read(app: &AppHandle, target: Option<&str>, r: Option<&str>) -> Result<Value> {
    let label = match target {
        Some(t) => t.to_string(),
        None => resolve_target(app)?,
    };
    let js = READ_JS_TMPL
        .replace("{max}", &READ_LIMIT.to_string())
        .replace("{ref}", &js_str(r.unwrap_or("")));
    let raw = eval_on(app, &label, &js)?;
    let v = parse_json(&raw)?;
    ensure_ok(v, "读取失败")
}

// ---------- 等待 ----------

/// 等待条件满足：页面加载完成 +（可选）出现文本 +（可选）ref 元素存在。
/// 条件都不给时只等加载完成。上限 30s。
pub fn wait_for(
    app: &AppHandle,
    target: Option<&str>,
    secs: u64,
    text: Option<&str>,
    ref_: Option<&str>,
) -> Result<Value> {
    let label = match target {
        Some(t) => t.to_string(),
        None => resolve_target(app)?,
    };
    let secs = secs.clamp(1, 30);
    let started = std::time::Instant::now();
    let deadline = started + std::time::Duration::from_secs(secs);
    let mut polls: u32 = 0;
    let js = format!(
        r#"(function () {{
  var text = {text};
  var ref = {ref};
  return {{
    url: location.href,
    title: document.title,
    ready: document.readyState,
    hasText: text === "" ? null : (document.body && document.body.innerText.indexOf(text) >= 0),
    hasRef: ref === "" ? null : !!document.querySelector('[data-qq-ref=' + JSON.stringify(ref) + ']')
  }};
}})()"#,
        text = js_str(text.unwrap_or("")),
        ref = js_str(ref_.unwrap_or("")),
    );
    loop {
        polls += 1;
        let v = if let Ok(raw) = eval_on(app, &label, &js) {
            parse_json(&raw).unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let ready = v.get("ready").and_then(|x| x.as_str()) == Some("complete");
        let ok_text = match v.get("hasText") {
            Some(Value::Bool(b)) => *b,
            _ => true,
        };
        let ok_ref = match v.get("hasRef") {
            Some(Value::Bool(b)) => *b,
            _ => true,
        };
        if ready && ok_text && ok_ref {
            crate::diag::log(
                "research",
                &format!("[web.wait] 就绪 轮询{polls}次 {}ms", started.elapsed().as_millis()),
            );
            return Ok(v);
        }
        if std::time::Instant::now() >= deadline {
            crate::diag::log(
                "research",
                &format!("[web.wait] 超时 上限{secs}s 轮询{polls}次 {}ms", started.elapsed().as_millis()),
            );
            return Ok(json!({
                "ok": false,
                "url": v.get("url").cloned().unwrap_or(Value::Null),
                "ready": v.get("ready").cloned().unwrap_or(Value::Null),
                "error": format!("等待超时（{secs}s）：条件未满足"),
            }));
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

// ---------- 任意 JS 执行与网络观测（DevTools Console / Network 等价） ----------

/// 页面上下文执行任意 JS，等价 DevTools 的 Console：返回值原样解析；
/// DOM 查询、fetch、performance 时间线等一切页面内能力都经这里表达。
/// 这是浏览器工具里权限最高的一个（能改页面状态、发起请求），调用方按风险级走审批。
#[cfg(target_os = "windows")]
pub fn eval_js(app: &AppHandle, js: &str) -> Result<Value> {
    let label = resolve_target(app)?;
    let raw = eval_on(app, &label, js)?;
    let url = state_of(app, &label)
        .ok()
        .and_then(|s| s["url"].as_str().map(String::from))
        .unwrap_or_default();
    // ExecuteScript 对 undefined 返回字面量 "undefined"（不是合法 JSON），原样带回
    let result = serde_json::from_str::<Value>(raw.trim())
        .unwrap_or_else(|_| json!({ "raw": clip(raw.trim(), 200) }));
    Ok(json!({ "url": url, "result": result }))
}

#[cfg(not(target_os = "windows"))]
pub fn eval_js(_app: &AppHandle, _js: &str) -> Result<Value> {
    Err(AppError::Platform("浏览器接管仅 Windows 端可用".into()))
}

/// 近期网络请求与响应体：读 capture 的常开请求环（完整 Network 面板数据），
/// 返回最新的 50 条。
#[cfg(target_os = "windows")]
pub fn network(app: &AppHandle) -> Result<Value> {
    let label = resolve_target(app)?;
    let mut v = crate::capture::recent(Some(&label), 50);
    if let Some(url) = state_of(app, &label).ok().and_then(|s| s["url"].as_str().map(String::from)) {
        v["url"] = json!(url);
    }
    Ok(v)
}

#[cfg(not(target_os = "windows"))]
pub fn network(_app: &AppHandle) -> Result<Value> {
    Err(AppError::Platform("浏览器接管仅 Windows 端可用".into()))
}

// ---------- 导航 ----------

/// 打开一个网址：内嵌浏览器已挂载就在里面导航，否则在内置浏览器窗口
/// 新开标签（窗口也没开会自动创建）。返回时页面已加载完成（最多等 8s）。
#[cfg(target_os = "windows")]
pub fn navigate(app: &AppHandle, url: &str) -> Result<Value> {
    let t0 = crate::diag::now_ms();
    if app.get_webview(RESEARCH_WEB).is_some() {
        crate::research::webview::navigate(app, url)?;
    } else {
        crate::browser::open(app, url)?;
    }
    let opened_ms = crate::diag::now_ms() - t0;
    // 新标签从创建到页面就绪有窗口期；这里等到 readyState=complete 再返回，
    // 智能体拿到回执就可以直接 snapshot，不用自己轮询。
    let _ = wait_for(app, None, 8, None, None);
    let waited_ms = crate::diag::now_ms() - t0 - opened_ms;
    let state = state_of(app, &resolve_target(app)?);
    crate::diag::log(
        "research",
        &format!(
            "[lat] 导航 {} 打开{}ms 等就绪{}ms",
            url.chars().take(60).collect::<String>(),
            opened_ms,
            waited_ms
        ),
    );
    state
}

#[cfg(not(target_os = "windows"))]
pub fn navigate(_app: &AppHandle, _url: &str) -> Result<Value> {
    Err(AppError::Platform("浏览器接管仅 Windows 端可用".into()))
}

// ---------- 测试 ----------

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    #[test]
    fn links_js_no_placeholder_left() {
        let js = links_js();
        assert!(!js.contains("MAXL"), "链接补扫脚本里不该留占位符");
        assert!(js.contains("80"), "条数上限应该被替换进去");
        assert!(js.contains("data-qq-ref"));
        assert!(js.contains("lnk-"));
    }

    #[test]
    fn type_js_embeds_args_safely() {
        let js = TYPE_JS_TMPL
            .replace("{ref}", &js_str("ref-1"))
            .replace("{text}", &js_str("含\"引号\"\n换行"));
        assert!(!js.contains("{ref}"), "模板里不该留占位符");
        assert!(!js.contains("{text}"), "模板里不该留占位符");
        assert!(!js.contains("{{"), "模板里不该残留转义大括号");
        assert!(js.contains("含\\\"引号\\\""));
        assert!(js.contains("\\n换行"));
    }

    #[test]
    fn js_str_escapes_controls() {
        assert_eq!(js_str("a\nb"), "\"a\\nb\"");
        assert_eq!(js_str("q\"w"), "\"q\\\"w\"");
    }

    #[test]
    fn clip_marks_overflow() {
        let s = "字".repeat(100);
        assert_eq!(clip(&s, 10).chars().count(), 11);
    }
}
