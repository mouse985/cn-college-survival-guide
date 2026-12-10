//! 通用站点探针（第一期：只读）
//!
//! 旧的 `site.rs`（已删除）是「人写选择器 → 编译进脚本」。这一层换成运行期判定：
//!
//! 1. **列能力**：扫页面上所有可写、可见、可点的元素，按 HTML/ARIA 语义归类
//!    （`writable:text` / `writable:rich` / `writable:code` / `choice` / `action` /
//!    `upload`），这份清单里没有任何站点常量；
//! 2. **反推题块**：以作答控件为锚点向上找「只含一处作答控件、且自带题干文字」
//!    的最近祖先，题干取控件之前的文本；
//! 3. **给每个元素打 `data-qq-ref`**：后续的点击 / 粘贴 / 上传都按 ref 找元素，
//!    不再依赖选择器。
//!
//! 只读：不点、不写、不滚，只在 DOM 上打标记（`data-qq-ref`）。快照与 ref 是
//! [`crate::site_detect`] 的唯一入口：识别与写回都在那边，这里只回答「页面上有什么」。
//!
//! 已知边界（写在代码里，避免后来的人误以为这是万能的）：
//! - 跨域 iframe 拿不到 `contentDocument`，只记一条 warning，不参与快照；
//! - 只进 `open` 的 Shadow DOM，`closed` 的进不去；
//! - 无 ARIA、无原生 input 的「纯 div 选项」只能靠同级结构猜：猜得成（≥2 个选项、
//!   题干有内容）标 `medium`，否则 `low`。**把握等级只是标签**，不决定写不写回——
//!   写回之后会回读页面核对选中态，猜错了会当场发现，先把答案咽掉反而丢一题；
//! - 永远不点提交类按钮：`submit_like` 只做标记，交给上层拒绝。

use serde::{Deserialize, Serialize};

/// 页内标记属性：快照分配、动作按它找元素
pub const REF_ATTR: &str = "data-qq-ref";

/// 快照里的一个选项
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct GenericOption {
    #[serde(default, rename = "ref")]
    pub node: String,
    #[serde(default)]
    pub text: String,
    /// 原生控件的提交值（判断题是 true/false）
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub checked: bool,
    /// 原生 input 的 ref（没有原生控件时为空）
    #[serde(default)]
    pub input_ref: String,
    /// 选项里的图片（「A. 图一」这类题只看文字等于没题面）
    #[serde(default)]
    pub images: Vec<String>,
}

fn yes() -> bool {
    true
}

/// 快照里的一个题块
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct GenericBlock {
    pub index: usize,
    /// 题块当前是否真的渲染在页面上
    ///
    /// 学习通考试页把未展开的分页整块 `display:none`，这些题在 DOM 里能读到
    /// 题干和选项，但点击不会生效。据此跳过，比反复点三轮再报「写回失败」准确。
    #[serde(default = "yes")]
    pub visible: bool,
    /// 题块自带 qid（取自 data / data-qid / id 里的数字段）
    #[serde(default)]
    pub qid: String,
    #[serde(default, rename = "ref")]
    pub node: String,
    #[serde(default)]
    pub stem: String,
    #[serde(default)]
    pub stem_ref: String,
    /// `choice` / `multiple` / `judge` / `editor` / `input` / `code` / `unknown`
    pub kind: String,
    /// 控件来源：`native` / `aria` / `sibling` / `textarea` / `input` / `rich` / `code`
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub options: Vec<GenericOption>,
    /// 作答控件的 ref（选择组取组容器，可写区取控件本身）
    #[serde(default)]
    pub control_ref: String,
    /// 这一题的上传口 ref：可能是 `input[type=file]`，也可能是「点了才生成
    /// file input」的按钮（学习通的附件按钮就是后者）。空 = 这一题没有上传口。
    #[serde(default)]
    pub upload_ref: String,
    /// `file`（本身就是文件选择框）/ `trigger`（点它才拉起上传）/ 空
    #[serde(default)]
    pub upload_hint: String,
    #[serde(default)]
    pub images: Vec<String>,
    /// 代码编辑器里的现有内容（脚手架）。
    ///
    /// 编程题常把「在哪个函数里写、参数是什么、Main 怎么调」放在起始代码里，
    /// 只读题干会漏掉这一半要求；没有脚手架时为空，上层不要凭空补。
    #[serde(default)]
    pub code: String,
    /// 代码编辑器的语言标识（Monaco languageId / CodeMirror mode / Ace mode）
    ///
    /// 判题服务对源码的转义处理与语言相关：Java/C/C++/C# 能把 `<` 写成
    /// Unicode 转义绕过平台的 HTML 转义，脚本语言不行，所以写回前先认清语言。
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub text_len: usize,
    #[serde(default)]
    pub stem_len: usize,
    /// 题型标签原文（页面上写的「单选题」「多选题」…），没有就空
    ///
    /// 没有它就只能从控件形状猜单/多选：纯 div 选项在页面上长得一模一样，
    /// 猜错一次就是「把多选按单选作答」，模型给出 ACD 时被判成歧义整题跳过。
    #[serde(default)]
    pub type_hint: String,
    #[serde(default)]
    pub confidence: String,
    /// 反推时的层级深度：越浅越可能是「整页」而不是「一题」
    #[serde(default)]
    pub depth: usize,
    #[serde(default)]
    pub frame: usize,
}

/// 快照里的一个能力节点（调试用清单）
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct GenericNode {
    #[serde(default, rename = "ref")]
    pub node: String,
    /// `writable:input` / `writable:text` / `writable:rich` / `writable:code` /
    /// `choice` / `action` / `upload`
    pub cap: String,
    #[serde(default)]
    pub tag: String,
    /// 控件可读文本：aria-label / placeholder / value / 按钮文字
    #[serde(default)]
    pub text: String,
    /// 提交类按钮（提交/交卷/submit…）：只标记，永不自动点
    #[serde(default)]
    pub submit_like: bool,
    #[serde(default)]
    pub frame: usize,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct GenericStats {
    #[serde(default)]
    pub elements: usize,
    #[serde(default)]
    pub frames: usize,
    #[serde(default)]
    pub shadow_roots: usize,
    #[serde(default)]
    pub writables: usize,
    #[serde(default)]
    pub choice_groups: usize,
    #[serde(default)]
    pub codes: usize,
    #[serde(default)]
    pub rich: usize,
    #[serde(default)]
    pub actions: usize,
    #[serde(default)]
    pub uploads: usize,
    /// 「点了才出现文件框」的候选数（按钮类上传口）
    #[serde(default)]
    pub upload_triggers: usize,
    #[serde(default)]
    pub ms: u64,
}

/// 一次页面能力快照
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct GenericSnapshot {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    /// 课程名：页面顶部/面包屑里能认出来就填。
    ///
    /// 编程题最容易出的事故是「Java 课写成 C 语言」：题面常常只说「编写程序」，
    /// 语言只写在课程名里。认不出就留空，由上层回退到页面标题。
    #[serde(default)]
    pub course: String,
    #[serde(default)]
    pub frame_count: usize,
    /// 页面结构指纹：只由「块结构」算出，不含题目文字，可做缓存键
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub blocks: Vec<GenericBlock>,
    #[serde(default)]
    pub nodes: Vec<GenericNode>,
    #[serde(default)]
    pub stats: GenericStats,
    #[serde(default)]
    pub warnings: Vec<String>,
}

fn clip(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

/// 把快照画成多行摘要：页面上有什么就说什么，不含任何比对结论
pub fn snapshot_lines(snap: &GenericSnapshot) -> Vec<String> {
    let mut out = Vec::new();
    out.push("通用探针 · 无适配器（只读快照）".to_string());
    out.push(format!(
        "{} 块 · 指纹 {} · {} 个元素 / {} 个 iframe",
        snap.blocks.len(),
        snap.fingerprint,
        snap.stats.elements,
        snap.stats.frames
    ));
    out.push(format!(
        "可写 {} · 选择组 {} · 代码编辑器 {} · 富文本 {}",
        snap.stats.writables, snap.stats.choice_groups, snap.stats.codes, snap.stats.rich
    ));
    for b in snap.blocks.iter().take(20) {
        out.push(format!(
            "#{} {}（{}，{} 选项，{}）",
            b.index,
            b.kind,
            b.source,
            b.options.len(),
            b.confidence
        ));
        out.push(format!("  题干：{}", clip(&b.stem, 90)));
    }
    for note in snap.warnings.iter().take(6) {
        out.push(format!("· {note}"));
    }
    out
}

/// 生成「能力快照」脚本（无占位符，直接执行）
pub fn probe_js() -> String {
    PROBE_TMPL.to_string()
}

/// 能力快照脚本
///
/// 全是运行期判定，没有一处站点选择器。返回一个 JSON 对象（WebView2 的
/// ExecuteScript 负责序列化）。约束和函数分层见模块文档。
const PROBE_TMPL: &str = r#"
(function () {
  "use strict";
  var started = Date.now();
  var REF_ATTR = "data-qq-ref";
  var MAX_ELEMS = 20000;
  var MAX_NODES = 160;
  // 整卷一次页面上可能有 85 道题（真机：创业创新执行力 85 题，原来卡 60 → 后 25 道
  // 判断题压根没进结果，用户看到的就是「整卷预览效果低」）。给足余量，
  // 但仍然是硬的：没有上限的探针在超长页上会把主线程拖死。
  var MAX_BLOCKS = 400;
  var MAX_OPTIONS = 16;
  var WARN = [];
  var seq = 0;

  function norm(s) {
    return String(s == null ? "" : s).replace(/\u00a0/g, " ").replace(/\s+/g, " ").trim();
  }
  function clip(s, n) {
    s = norm(s);
    return s.length > n ? s.slice(0, n) + "\u2026" : s;
  }
  function attr(el, name) {
    try { return el && el.getAttribute ? (el.getAttribute(name) || "") : ""; } catch (e) { return ""; }
  }
  function tagOf(el) { return el && el.tagName ? String(el.tagName).toLowerCase() : ""; }
  function roleOf(el) { return attr(el, "role").toLowerCase(); }
  function classOf(el) { return attr(el, "class"); }
  // 这些标签里的字是代码，不是给人看的题目文字。
  // 真机事故（学习通）：题干里混进整段 `@charset "utf-8"; body {min-width: 1130px…`，
  // 模型把 `min-width: 1130px` 里的 1130 当成填空答案写了上去。
  // 注意 `<style>` 是 display:none，浏览器对「没有被渲染的元素」取 innerText 会退回
  // textContent —— 所以只靠 innerText 挡不住，必须按标签名先挡掉。
  var NO_TEXT_TAGS = { style: 1, script: 1, noscript: 1, template: 1, title: 1, meta: 1, link: 1, head: 1 };
  function noTextNode(n) {
    return !!(n && n.nodeType === 1 && NO_TEXT_TAGS[tagOf(n)]);
  }
  function textOf(el) {
    if (!el) return "";
    if (noTextNode(el)) return "";
    var raw = el.innerText;
    return norm(raw == null ? el.textContent : raw);
  }
  function textLen(el) { return textOf(el).length; }
  // 文本框要能写字，才配当作答框。学习通顶上有个 10×10 的搜索框，只按「可见」判
  // 会把它当成填空题，连带把整段 CSS 抓去当题干（真机日志里那题「填空 1130」）。
  var TINY_INPUT_W = 40, TINY_INPUT_H = 12;
  function textInputUsable(el) {
    var r = boxOf(el);
    if (!r) return false;
    if (!shown(el, false)) return false;
    return r.width >= TINY_INPUT_W && r.height >= TINY_INPUT_H;
  }

  // ---- 跨文档的「含」关系 ----
  // 学习通的富文本编辑器（UEditor）把真正能写的正文放在一个 `javascript:` iframe 里，
  // body 是 contenteditable。题块在父文档、控件在子文档，`el.contains(控件)` 恒为 false：
  // 结果整页六道填空/简答全被当成「没有作答控件」，题块一个都认不出来。
  // 这里把「含」判定改成跨文档：控件在子文档里时，先找到承载它的 iframe，再看父文档有没有包住这个 iframe。
  function docOf(node) {
    try { return (node && node.ownerDocument) || document; } catch (e) { return document; }
  }
  function hostFrame(doc) {
    if (!doc || doc === document) return null;
    var frames;
    try { frames = document.querySelectorAll("iframe,frame"); } catch (e) { return null; }
    for (var i = 0; i < frames.length; i++) {
      var d = null;
      try { d = frames[i].contentDocument; } catch (e) { d = null; }
      if (d && d === doc) return frames[i];
    }
    return null;
  }
  function owns(el, node) {
    if (!el || !node) return false;
    if (docOf(node) === docOf(el)) {
      try { return el === node || el.contains(node); } catch (e) { return false; }
    }
    var f = hostFrame(docOf(node));
    for (var guard = 0; f && guard < 8; guard++) {
      if (owns(el, f)) return true;
      f = hostFrame(docOf(f));
    }
    return false;
  }
  // 上一层节点：子文档里的元素爬到顶以后，跳到承载它的 iframe 在父文档里的位置继续爬
  function upOf(el) {
    if (!el) return null;
    if (el.parentElement) return el.parentElement;
    var f = hostFrame(docOf(el));
    return f ? f.parentElement : null;
  }
  function atDocRoot(el) {
    var t = tagOf(el);
    return !el || t === "body" || t === "html";
  }
  function boxOf(el) {
    try { return el.getBoundingClientRect(); } catch (e) { return null; }
  }
  function styleOf(el) {
    try { return getComputedStyle(el); } catch (e) { return null; }
  }
  function shown(el, loose) {
    if (!el) return false;
    var r = boxOf(el);
    if (!r || r.width < (loose ? 1 : 3) || r.height < (loose ? 1 : 3)) return false;
    var cs = styleOf(el);
    if (cs) {
      if (cs.display === "none" || cs.visibility === "hidden" || cs.visibility === "collapse") return false;
      if (!loose && Number(cs.opacity) === 0) return false;
    }
    return true;
  }
  function inCode(el) {
    try {
      return !!(el && el.closest && el.closest(".monaco-editor,.CodeMirror,.cm-editor,.ace_editor"));
    } catch (e) { return false; }
  }
  // ---- 上传口 ----
  // 附件题的关键是「这一题有没有上传口、从哪个元素拉起它」。很多编辑器
  // （UEditor 的附件按钮就是一例）平时页面上没有 input[type=file]，
  // 点一下按钮才在弹窗里生成——静态扫 file input 会得到「没有上传通道」的
  // 假结论，附件就此被丢掉。这里给每题记一个「上传锚点」：优先 file input，
  // 其次「看起来会拉起上传」的小控件；判据只有属性 / 短文案 / 已渲染卡片，
  // 没有任何站点选择器。
  var UPLOAD_ATTR = /上传|附件|添加文件|选择文件|上传文件|添加附件|选择附件|choose\s*file|upload|attach/i;
  var UPLOAD_CLASS = /upload|attach|filepicker|file-picker|btn-?file|browse/i;
  var UPLOAD_LOSS = /图片|插图|image|img|视频|video|音乐|music|audio|表情|emoji|地图|map|录音|record/i;
  // 已经渲染出来的附件卡片是「下载口」不是「上传口」：它们内部带 objectid / .dataName
  function isCard(el) {
    if (!el || !el.querySelector) return false;
    var hit = null;
    try { hit = el.querySelector("[data],[objectid],.dataName,[data-objectid]"); } catch (e) { hit = null; }
    return !!hit;
  }
  function buttonish(el) {
    var tag = tagOf(el);
    if (tag === "button" || tag === "a" || tag === "label") return true;
    if (roleOf(el) === "button") return true;
    var cls = classOf(el);
    if (cls && /btn|button|edui-button|toolbar|pointer|link/i.test(cls)) return true;
    var cs = styleOf(el);
    if (cs && cs.cursor === "pointer") return true;
    return false;
  }
  // 0 = 不是上传口；越大越像「交文件」的那个按钮
  //
  // 顺序有讲究：先只看字符串（属性 / 类名 / 极短文案），够分再判「能不能点」，
  // 否则两万个元素逐个取 computedStyle 会把识别拖成秒级。
  function uploadScore(el) {
    if (!el) return 0;
    var tag = tagOf(el);
    if (tag === "textarea" || tag === "select") return 0;
    if (tag === "input") {
      return String(el.type || "").toLowerCase() === "file" ? 100 : 0;
    }
    var bag = attr(el, "title") + " " + attr(el, "aria-label") + " " + attr(el, "name") + " " +
      attr(el, "alt") + " " + classOf(el) + " " + attr(el, "id");
    var kids = el.children ? el.children.length : 0;
    var text = kids <= 2 ? norm(clip(textOf(el), 12)) : "";
    // 文案要「以关键词开头」才算：页面上到处是含「文件」二字的正文链接
    // （实测「加密传输文件」把一道选择题块判成了有上传口），包含匹配太松。
    var head = text.replace(/^[+＋]\s*/, "");
    var attrHit = UPLOAD_ATTR.test(bag) || UPLOAD_CLASS.test(bag);
    var textHit = /^(上传|附件|添加附件|选择附件|上传文件|添加文件|选择文件|choose\s*file|upload|attach)/i.test(head);
    var score = 0;
    if (attrHit || textHit) score += 10;
    if (/附件|attach/i.test(bag) || /^附件/.test(head)) score += 8;
    if (/上传|upload/i.test(bag) || /^上传/.test(head)) score += 5;
    if (/文件|file/i.test(bag)) score += 3;
    if (UPLOAD_LOSS.test(bag + " " + head)) score -= 12;
    if (score <= 0) return 0;
    if (kids > 6) return 0;
    if (!buttonish(el)) return 0;
    if (isCard(el)) return 0;
    return score;
  }
  function submitLike(s) {
    return /提交|交卷|保存并|确定提交|submit|finish|hand ?in/i.test(s);
  }
  function refOf(el) {
    if (!el) return "";
    var old = attr(el, REF_ATTR);
    if (old) return old;
    var r = "ref-" + (++seq);
    try { el.setAttribute(REF_ATTR, r); } catch (e) {}
    return r;
  }
  // 题块是否真的渲染在页面上：未展开的分页整块 display:none，尺寸为 0。
  // 这类题能读到题干和选项，但点击不生效，必须和「能点的题」分开。
  function visibleOf(el) {
    if (!el) return false;
    try {
      var r = el.getBoundingClientRect();
      if (!r || r.width <= 0 || r.height <= 0) return false;
      var st = window.getComputedStyle(el);
      if (st && (st.display === "none" || st.visibility === "hidden")) return false;
      return true;
    } catch (e) {
      return true;
    }
  }
  // 收集元素里的题面图片：跳过图标/表情与选项区，绝对化地址
  function imagesIn(el, max, skip) {
    var out = [];
    if (!el || !el.querySelectorAll) return out;
    var imgs;
    try { imgs = el.querySelectorAll("img"); } catch (e) { return out; }
    for (var i = 0; i < imgs.length && out.length < max; i++) {
      var im = imgs[i];
      if (skip && skip(im)) continue;
      var w = im.naturalWidth || 0, h = im.naturalHeight || 0;
      if (w && h && (w < 40 || h < 40)) continue;
      var s = im.getAttribute("data-src") || im.getAttribute("data-original") || im.currentSrc || im.src || "";
      if (!s) continue;
      if (/^data:image\//i.test(s)) {
        if (out.indexOf(s) < 0) out.push(s);
        continue;
      }
      var abs = s;
      try { abs = new URL(s, location.href).href; } catch (e) {}
      if (!/^https?:/i.test(abs)) continue;
      if (out.indexOf(abs) < 0) out.push(abs);
    }
    return out;
  }
  function clearRefs(root) {
    var olds;
    try { olds = root.querySelectorAll("[" + REF_ATTR + "]"); } catch (e) { return; }
    for (var i = 0; i < olds.length; i++) {
      try { olds[i].removeAttribute(REF_ATTR); } catch (e) {}
    }
  }

  // ---- 1. 收集文档根：同源 iframe + open shadow root ----
  function roots() {
    var list = [{ root: document, frame: 0 }];
    var queue = [document];
    var frames = 0, shadows = 0, elems = 0;
    for (var q = 0; q < queue.length && elems < MAX_ELEMS; q++) {
      var doc = queue[q];
      var all;
      try { all = doc.querySelectorAll("*"); } catch (e) { continue; }
      for (var i = 0; i < all.length && elems < MAX_ELEMS; i++) {
        var el = all[i];
        elems++;
        if (el.shadowRoot) {
          shadows++;
          list.push({ root: el.shadowRoot, frame: 0 });
          queue.push(el.shadowRoot);
        }
        if (tagOf(el) === "iframe") {
          var inner = null;
          try { inner = el.contentDocument; } catch (e) { inner = null; }
          if (!inner) {
            WARN.push("跨域 iframe 未纳入快照：" + clip(attr(el, "src"), 60));
            continue;
          }
          frames++;
          list.push({ root: inner, frame: frames });
          queue.push(inner);
        }
      }
    }
    return { list: list, frames: frames, shadows: shadows, elems: elems };
  }

  // ---- 2. 能力清单 ----
  var TEXT_INPUTS = ["text", "search", "tel", "url", "email", "number", "password", "date", "time", "month", "week", "datetime-local"];
  function isTextInput(el) {
    var t = String(el.type || "text").toLowerCase();
    return TEXT_INPUTS.indexOf(t) >= 0;
  }
  function isCodeHost(el) {
    var c = " " + classOf(el) + " ";
    return c.indexOf(" monaco-editor ") >= 0 || c.indexOf(" CodeMirror ") >= 0 ||
           c.indexOf(" cm-editor ") >= 0 || c.indexOf(" ace_editor ") >= 0;
  }
  function labelOf(el) {
    if (!el) return "";
    var aria = attr(el, "aria-label");
    if (aria) return aria;
    var lb = null;
    try { lb = el.closest ? el.closest("label") : null; } catch (e) { lb = null; }
    if (lb && !el.contains(lb)) {
      var t = textOf(lb);
      if (t) return t;
    }
    var ph = attr(el, "placeholder");
    if (ph) return ph;
    var nm = attr(el, "name");
    if (nm) return nm;
    return clip(attr(el, "value"), 60);
  }

  function scan() {
    var rs = roots();
    var writables = [], rich = [], codes = [], native = [], arias = [], actions = [], uploads = [];
    // 上传锚点候选（含「点了才生成 file input」的按钮），按分数降序取第一个
    var upTriggers = [];
    var siblingGroups = [];
    for (var k = 0; k < rs.list.length; k++) {
      var root = rs.list[k].root, frame = rs.list[k].frame;
      var all;
      try { all = root.querySelectorAll("*"); } catch (e) { continue; }
      for (var i = 0; i < all.length; i++) {
        var el = all[i];
        var tag = tagOf(el);
        var upScore = uploadScore(el);
        // file input 常常是 display:none 的（WebUploader 的 invisible），可见性只管按钮
        if (upScore > 0 && (upScore >= 100 || shown(el, true))) {
          upTriggers.push({ el: el, frame: frame, score: upScore });
        }
        if (tag === "input") {
          var it = String(el.type || "text").toLowerCase();
          if (it === "radio" || it === "checkbox") {
            if (!shown(el, true) && !hasVisibleLabel(el)) continue;
            native.push({ el: el, frame: frame });
            continue;
          }
          if (it === "file") {
            uploads.push({ el: el, frame: frame });
            continue;
          }
          if (it === "button" || it === "submit") {
            actions.push({ el: el, frame: frame });
            continue;
          }
          if (isTextInput(el) && !el.disabled && !el.readOnly && !inCode(el) && textInputUsable(el)) {
            writables.push({ el: el, frame: frame, subtype: "input" });
          }
          continue;
        }
        if (tag === "textarea") {
          if (el.disabled || el.readOnly || inCode(el) || !shown(el, false)) continue;
          writables.push({ el: el, frame: frame, subtype: "textarea" });
          continue;
        }
        if (el.hasAttribute("contenteditable")) {
          var ed = String(el.getAttribute("contenteditable")).toLowerCase();
          if ((ed === "" || ed === "true" || ed === "plaintext-only") && !inCode(el) && shown(el, false)) {
            rich.push({ el: el, frame: frame });
            continue;
          }
        }
        if (isCodeHost(el)) {
          if (shown(el, false) && !codeHostAncestor(el, codes)) {
            codes.push({ el: el, frame: frame });
          }
          continue;
        }
        var r = roleOf(el);
        if (r === "radio" || r === "checkbox" || r === "switch") {
          arias.push({ el: el, frame: frame });
          continue;
        }
        if (r === "button" || tag === "button") {
          actions.push({ el: el, frame: frame });
          continue;
        }
        // 纯 div 选项：没有 ARIA、没有原生控件，只能看同级结构
        if (el.children && el.children.length >= 2 && el.children.length <= 12) {
          var g = siblingGroup(el);
          if (g) siblingGroups.push(g);
        }
      }
    }
    return {
      writables: writables, rich: rich, codes: codes, native: native, arias: arias,
      actions: actions, uploads: uploads, upTriggers: upTriggers, siblingGroups: siblingGroups,
      frames: rs.frames, shadows: rs.shadows, elems: rs.elems, list: rs.list
    };
  }

  function codeHostAncestor(el, codes) {
    for (var i = 0; i < codes.length; i++) {
      if (codes[i].el !== el && codes[i].el.contains(el)) return true;
    }
    return false;
  }
  function hasVisibleLabel(el) {
    try {
      var labels = el.labels || [];
      for (var i = 0; i < labels.length; i++) {
        if (shown(labels[i], true)) return true;
      }
    } catch (e) {}
    return false;
  }

  // 类名是站点自由命名的，子串匹配一定会误伤：Tailwind 的 items-center 里就有 "item"，
  // 于是任意一个 flex 横排（点赞数 / 回复 / 展开）都被当成选项组。改成按 - _ . 空格 拆词后整词匹配。
  var HINT_WORD = /^(option|options|choice|choices|answer|answers|item|opt|radio|checkbox|check|select|selected|xuanxiang|timu|stem|subject|ques)$/i;
  function hintedClass(el) {
    // Tailwind / Ant 的工具类里也带 option/select 这些词：`user-select-none` 按 `-`
    // 拆词就得到 `select`，于是整块栅格布局被当成选项组。真机事故：
    // `div.ant-row exam-layout user-select-no` 被认成 2 项选项组，真正的 4 个选项
    // 一个都没进模型，整页 0 题。工具类和 CSS Modules 的哈希先抹掉再拆词。
    var cls = classOf(el)
      .replace(/user-select-[\w-]+/gi, " ")
      .replace(/pointer-events-[\w-]+/gi, " ")
      .replace(/\bcss-[0-9a-z]{4,}\b/gi, " ");
    if (!cls || !cls.trim()) return false;
    var toks = cls.split(/[\s_]+/);
    for (var i = 0; i < toks.length; i++) {
      var parts = toks[i].split(/[-.:/]+/);
      for (var j = 0; j < parts.length; j++) {
        var part = parts[j].replace(/\d+$/, "");
        if (part && HINT_WORD.test(part)) return true;
      }
    }
    return false;
  }
  // 导航/工具栏里的「同级小块」不是选项，先按语义排除，省得整页导航被当成题块
  var NAV = "nav,header,footer,[role=navigation],[role=menubar],[role=tablist],[role=toolbar]";
  function siblingGroup(parent) {
    if (parent.closest && parent.closest(NAV)) return null;
    var r = roleOf(parent);
    var hinted = r === "radiogroup" || r === "listbox";
    if (!hinted) {
      if (!hintedClass(parent)) return null;
    }
    var kids = parent.children;
    if (!kids || kids.length < 2 || kids.length > 12) return null;
    if (String(parent.textContent || "").length > 1500) return null;
    var tag = tagOf(kids[0]);
    if (!tag || tag === "script" || tag === "style" || tag === "a" || tag === "button") return null;
    var texts = [];
    // 一个格子里塞了好几个选项（两列栅格、`.ant-col` 里放 A+B）：那是布局，
    // 不是选项组。选项正文里最多出现一个「A.」标记。
    var marker = /(^|[\s\u3000(（])([A-H])[.、．)]/g;
    for (var i = 0; i < kids.length; i++) {
      var kid = kids[i];
      if (tagOf(kid) !== tag) return null;
      if (!shown(kid, true)) return null;
      var raw = norm(kid.textContent);
      if (!raw || raw.length > 140) return null;
      var hits = raw.match(marker);
      if (hits && hits.length >= 2) return null;
      texts.push(textOf(kid));
    }
    var opts = [];
    for (var j = 0; j < kids.length; j++) {
      opts.push({ el: kids[j], wrap: kids[j], text: texts[j], value: "", checked: stateOf(kids[j]) });
    }
    return { lca: parent, opts: opts, source: "sibling" };
  }

  // ---- 3. 归组：原生 radio/checkbox、ARIA 单选组、纯结构同级组 ----
  function commonAncestor(list) {
    if (!list.length) return null;
    var node = list[0];
    for (var i = 1; i < list.length; i++) {
      while (node && !node.contains(list[i])) node = node.parentElement;
      if (!node) return null;
    }
    return node;
  }
  function wrapUnder(lca, el) {
    var node = el;
    while (node && node.parentElement && node.parentElement !== lca) node = node.parentElement;
    return node || el;
  }
  // 选项「已选中」的判定：原生属性之外，很多组件库只加一个 class（active/selected/checked…），
  // 或者在选项里放一个高亮子元素。只看 aria 会把「明明点上了」误报成没选中。
  var ACTIVE_CLS = /(^|[\s_-])(active|selected|checked|current|cur|chosen|on|highlight)([\s_-]|$)/i;
  // 学习通系（exam-ans / mooc2 那一族）把「已选中」只写在选项的 `check_answer`
  // 类上：容器不设 aria-checked、也没有原生 radio，真值同步进隐藏域
  // `#answer<qid>`。只认类名会在取消选中后仍判选中，所以拿隐藏域复核一次。
  function chaoxingChecked(el) {
    try {
      var cls = " " + (el.getAttribute("class") || "") + " ";
      if (!/(^|[\s_-])check_answer([\s_-]|$)/i.test(cls)) return false;
      var qid = el.getAttribute("qid") || "";
      if (!qid) return true;
      var doc = el.ownerDocument || document;
      var box = doc.getElementById("answer" + qid);
      if (!box) return true;
      return String(box.value == null ? "" : box.value).trim() !== "";
    } catch (e) { return false; }
  }
  function stateOf(el) {
    if (!el) return false;
    if (chaoxingChecked(el)) return true;
    try {
      if (el.checked === true) return true;
    } catch (e) {}
    var aria = "";
    try { aria = el.getAttribute("aria-checked") || el.getAttribute("aria-selected") || ""; } catch (e) {}
    if (aria === "true") return true;
    // 原生控件在里层时，真值只在 input.checked 上，外层容器不带任何标记
    var box = null;
    try {
      if (el.tagName && String(el.tagName).toLowerCase() === "input") box = el;
      else if (el.querySelector) box = el.querySelector('input[type=radio],input[type=checkbox]');
    } catch (e) { box = null; }
    if (box) {
      try { if (box.checked === true) return true; } catch (e) {}
    }
    // React 受控组件：选中态只存在于 props 里，DOM 上看不见
    try {
      var own = Object.keys(el);
      for (var k = 0; k < own.length; k++) {
        if (own[k].indexOf("__reactProps$") !== 0) continue;
        var props = el[own[k]];
        if (props && (props.checked === true || props.selected === true)) return true;
      }
    } catch (e) {}
    var fiberOwner = el;
    for (var f = 0; f < 6 && fiberOwner; f++) {
      try {
        var fkeys = Object.keys(fiberOwner);
        for (var q2 = 0; q2 < fkeys.length; q2++) {
          if (fkeys[q2].indexOf("__reactFiber$") !== 0 && fkeys[q2].indexOf("__reactInternalInstance$") !== 0) continue;
          var fiberNode = fiberOwner[fkeys[q2]];
          for (var up = 0; up < 8 && fiberNode; up++) {
            var mp = fiberNode.memoizedProps;
            if (mp && (mp.checked === true || mp.selected === true)) return true;
            fiberNode = fiberNode.return;
          }
        }
      } catch (e) {}
      fiberOwner = fiberOwner.parentElement;
    }
    var node = el;
    for (var d = 0; d < 3 && node; d++, node = node.parentElement) {
      var cls = "";
      try { cls = " " + (node.getAttribute("class") || "") + " "; } catch (e) {}
      if (cls.trim() && ACTIVE_CLS.test(cls)) return true;
    }
    var inner = [];
    try { inner = el.querySelectorAll("[class]"); } catch (e) { inner = []; }
    for (var i = 0; i < inner.length && i < 8; i++) {
      var c2 = "";
      try { c2 = " " + (inner[i].getAttribute("class") || "") + " "; } catch (e) {}
      if (c2.trim() && ACTIVE_CLS.test(c2)) return true;
    }
    return false;
  }
  // 题型标签：页面上往往在题干旁边写一个小小的「单选题 / 多选题 / 判断题」。
  // 纯 div 选项的分组看不出单多选，这个标签是唯一可靠的信号，必须带出去。
  var TYPE_WORD = /^(单选|多选|不定项选择|判断|填空|简答|问答|编程|论述|名词解释)题?$/;
  // 「要写正文」的题型：判断题/选择题的页面上也常有这类字眼（进度条、导航、说明），
  // 一旦这一题已经有选项，它们就必然是别人的文字，不能拿来改题型
  var EDITORISH_WORD = /^(填空|简答|问答|编程|论述|名词解释)题?$/;
  // 页面外壳（倒计时/进度/阶段/交卷/页头提示）的文字。题干里出现它，说明抓到的是外壳不是题。
  // 「请考生回答/提交答案后不可返回/只填不交」都是考试页的固定页头页脚（真机 fixture
  // 里这串文字被当成题干，整题等于没题）。
  var CHROME_TEXT = /倒计时|剩余时间|考试时间|答题进度|答题卡|第\s*\d+\s*阶段|提交试卷|交卷|退出考试|重新开始|请考生回答|提交答案后|不可返回|请谨慎作答|只填不交|已填\s*\d+\s*\/\s*\d+\s*题/;
  // 已经批改过的题：题干里直接写着「正确答案是B」「你的答案」「答案解析」。
  // 这种题再作一次也改不了分数，只会白花一次模型调用，写上去还可能点到别的题。
  var GRADED_TEXT = /正确答案\s*[是：:]|你的答案|答案解析|本题得分|已答对|已答错|参考答案\s*[是：:]/;
  var CHROME_HOST = /(^|[\s_-])(progress|progressbar|stepper|steps|step|stage|nav|navbar|navi|tabs?|breadcrumb|menu|header|footer|countdown|timer|clock|status|toolbar|aside|sidebar)([\s_-]|$)/i;
  function inChromeHost(el) {
    var node = el;
    for (var d = 0; d < 6 && node && node.nodeType === 1; d++, node = node.parentElement) {
      var tn = tagOf(node).toUpperCase();
      if (tn === "NAV" || tn === "HEADER" || tn === "FOOTER" || tn === "ASIDE") return true;
      var r = roleOf(node);
      if (/navigation|toolbar|status|progressbar|tablist|menubar/.test(r)) return true;
      var sig = " " + classOf(node) + " " + attr(node, "id") + " ";
      if (CHROME_HOST.test(sig)) return true;
    }
    return false;
  }
  // 题型徽标常常写在题块**外面**（真机：题块上方写着「多选题 (1/5)」），
  // 块内的 typeHintOf 扫不到，只能按「紧贴题块上方的那个短标签」补一次
  var PAGE_HINT_HEAD = /^(单选题|多选题|多项选择题|不定项选择题|判断题|填空题|简答题|问答题|编程题|论述题|名词解释)/;
  function nearbyTypeHint(blockEl) {
    var bb = boxOf(blockEl);
    if (!bb) return "";
    var all = [];
    try { all = document.querySelectorAll("span,div,p,em,strong,b,label,i"); } catch (e) { return ""; }
    var best = "", bestDy = 1e9;
    // 全页候选：一屏一题时徽标只有一处，块的位置怎么算都能用它
    var anywhere = [];
    for (var i = 0; i < all.length && i < 3000; i++) {
      var x = all[i];
      if (x.children && x.children.length > 0) continue;
      var t = norm(x.textContent);
      if (!t || t.length > 16) continue;
      var m = PAGE_HINT_HEAD.exec(t);
      if (!m) continue;
      if (inChromeHost(x)) continue;
      // 徽标也可能**落在块内部**（块是整块考试面板时），所以不排除块内元素；
      // 只要求它是一个短叶子、且以题型词开头
      var r = boxOf(x);
      if (!r) continue;
      anywhere.push({ el: x, word: m[1].replace(/题$/, ""), r: r });      // 只认「在题块附近」的徽标：远处那个是上一题的。
      // 上下各 300px 都算（真机：题块容器比徽标高一点点时，徽标其实在块顶之上）
      var dy = bb.top - (r.top + r.height);
      if (dy < -300 || dy > 300) continue;
      var ady = Math.abs(dy);
      if (ady < bestDy) { bestDy = ady; best = m[1].replace(/题$/, ""); }
    }
    if (best) return best;
    // 附近一个都没找到，但整页只有一个题型徽标：那就是这一屏的题型
    // （一屏一题的分页考试几乎都长这样，块被撑高到顶掉出 ±300px 时靠这条兜底）
    if (anywhere.length === 1) return anywhere[0].word;
    return "";
  }
  function typeHintOf(el, hasOptions) {
    var all = [];
    try { all = el.querySelectorAll("*"); } catch (e) { return ""; }
    for (var i = 0; i < all.length && i < 240; i++) {
      var x = all[i];
      if (x.children && x.children.length > 0) continue;
      var t = norm(x.textContent);
      // 徽标常带序号：「多选题 (3/5)」「多选题（3/5）」——先去掉计分括号再认
      t = t.replace(/[（(]\s*\d+\s*\/\s*\d+\s*[)）]/g, "").trim();
      if (!t || t.length > 10) continue;
      if (!TYPE_WORD.test(t) && !PAGE_HINT_HEAD.test(t)) continue;
      // 进度条里的「第2阶段：简答题」不是题型标签
      if (inChromeHost(x)) continue;
      // 有选项就不是简答题
      if (hasOptions && EDITORISH_WORD.test(t)) continue;
      return t;
    }
    return "";
  }
  function nativeGroups(natives) {
    var buckets = [];
    function bucket(key, item) {
      for (var i = 0; i < buckets.length; i++) {
        if (buckets[i].key === key) { buckets[i].items.push(item); return; }
      }
      buckets.push({ key: key, items: [item] });
    }
    for (var i = 0; i < natives.length; i++) {
      var it = natives[i];
      var el = it.el;
      var name = attr(el, "name");
      // 有 name 按 name 归组；没有 name 时按「label 的父级」（选项列表容器）归组。
      // 这里必须用元素本身作 key：同 class 的容器在两道题里都存在，字符串 key 会把它们并成一组。
      var key;
      if (name) {
        key = "n:" + it.frame + ":" + name;
      } else {
        var lb = null;
        try { lb = el.closest ? el.closest("label") : null; } catch (e) { lb = null; }
        key = lb && lb.parentElement ? lb.parentElement : (el.parentElement || el);
      }
      bucket(key, it);
    }
    var out = [];
    for (var b = 0; b < buckets.length; b++) {
      var items = buckets[b].items;
      if (items.length < 2) continue;
      var els = items.map(function (x) { return x.el; });
      var lca = commonAncestor(els);
      if (!lca) continue;
      if (textLen(lca) > 1500) continue;
      out.push({
        lca: lca,
        source: "native",
        opts: items.map(function (x) {
          var wrap = wrapUnder(lca, x.el);
          var t = textOf(wrap);
          if (!t) t = labelOf(x.el);
          if (!t) t = clip(attr(x.el, "value"), 60);
          return { el: x.el, wrap: wrap, text: t, value: String(x.el.value == null ? "" : x.el.value), checked: !!x.el.checked };
        })
      });
    }
    return out;
  }
  function ariaGroups(arias) {
    var byParent = new Map();
    for (var i = 0; i < arias.length; i++) {
      var el = arias[i].el;
      var p = el.parentElement;
      if (!p) continue;
      if (!byParent.has(p)) byParent.set(p, []);
      byParent.get(p).push(arias[i]);
    }
    var out = [];
    byParent.forEach(function (items) {
      if (items.length < 2 || items.length > 16) return;
      for (var i = 0; i < items.length; i++) {
        if (inCode(items[i].el)) return;
        if (!shown(items[i].el, true)) return;
      }
      var lca = items[0].el.parentElement;
      if (textLen(lca) > 1500) return;
      out.push({
        lca: lca,
        source: "aria",
        opts: items.map(function (x) {
          var t = textOf(x.el) || labelOf(x.el);
          return {
            el: x.el, wrap: x.el, text: t, value: "",
            checked: attr(x.el, "aria-checked") === "true" || attr(x.el, "aria-selected") === "true" || stateOf(x.el)
          };
        })
      });
    });
    return out;
  }
  var JUDGE_WORD = /^(对|错|正确|错误|是|否|√|×|true|false)$/i;
  function judgeText(raw) {
    var t = norm(raw).replace(/^[A-Ha-h][.、:：)）]?\s*/, "");
    return JUDGE_WORD.test(t);
  }
  function groupKind(g) {
    var inputs = g.opts.filter(function (o) { return tagOf(o.el) === "input"; });
    if (inputs.length > 0) {
      if (inputs.some(function (o) { return String(o.el.type) === "checkbox"; })) return "multiple";
      var values = inputs.map(function (o) { return String(o.el.value); });
      var verdict = values.every(function (v) { return v === "true" || v === "false"; });
      return verdict ? "judge" : "choice";
    }
    if (roleOf(g.lca) === "listbox" && attr(g.lca, "aria-multiselectable") === "true") return "multiple";
    if (g.opts.some(function (o) { return roleOf(o.el) === "checkbox"; })) return "multiple";
    // 没有原生控件时只能靠语义线索：一组「对/错」就是判断题；
    // 容器或选项的 class 里写着 multi/checkbox 的是多选（单选组不会带这个词）
    if (g.opts.length === 2 && g.opts.every(function (o) { return judgeText(o.text); })) {
      return "judge";
    }
    var hint = classOf(g.lca);
    for (var i = 0; i < g.opts.length && i < 3; i++) hint += " " + classOf(g.opts[i].el);
    if (/multi|checkbox/i.test(hint)) return "multiple";
    return "choice";
  }

  function pickGroups(groups) {
    // 同一个容器上既有原生组又有 ARIA 组时，保留原生组（带提交值）
    var byLca = [];
    for (var i = 0; i < groups.length; i++) {
      var g = groups[i];
      var hit = null;
      for (var j = 0; j < byLca.length; j++) {
        if (byLca[j].lca === g.lca) { hit = byLca[j]; break; }
      }
      if (!hit) { byLca.push(g); continue; }
      if (hit.source !== "native" && g.source === "native") byLca[byLca.indexOf(hit)] = g;
    }
    // 嵌套时留**选项多的**那个：
    // - 外层若是栅格布局（`ant-row` 里两个 `ant-col`），它的「选项」只有 2 个，
    //   真正的选项组在内层（4 个）→ 留内层；
    // - 内层若是选项内部结构（`option-item` 里的 前缀+正文），它只有 2 个 → 留外层。
    // 老规则「外层含内层就留内层」只看位置不看数量，两种情形会选反：真机事故里
    // `div.ant-row exam-layout user-select-no` 变成 2 项选项组，整页 4 个选项全丢。
    var kept = [];
    for (var a = 0; a < byLca.length; a++) {
      var drop = false;
      for (var b = 0; b < byLca.length; b++) {
        if (a === b) continue;
        var A = byLca[a], B = byLca[b];
        if (A.lca === B.lca) continue;
        if (!A.lca.contains(B.lca) && !B.lca.contains(A.lca)) continue;
        if (A.opts.length < B.opts.length) { drop = true; break; }
        if (A.opts.length === B.opts.length && B.lca.contains(A.lca)) { drop = true; break; }
      }
      if (!drop) kept.push(byLca[a]);
    }
    return kept;
  }

  // ---- 3.5 结构圈题：同构兄弟块 ----
  // 一页多题时，题目本身是重复出现的同级块，每个块内部恰好有一处作答候选。
  // 这条路径不从控件向上爬，所以对「选项是纯 div」的点选型组件同样有效。
  // 组先做一次清洗：落在另一个更大的组的选项元素内部的组，是选项内部结构
  // （比如 option-item 里的 label+content），不是选项组本身。
  function inSomeOption(el, g) {
    for (var i = 0; i < g.opts.length; i++) {
      var o = g.opts[i].wrap || g.opts[i].el;
      if (!o) continue;
      if (o === el) return true;
      if (o.contains && o.contains(el)) return true;
    }
    return false;
  }
  // ---- 3.4 字母前缀兜底：整页找「A. …」「B. …」这种以选项字母开头的行 ----
  // 有的站点压根没有能成组的父容器（真机事故：`ant-row` 两列栅格，A/B 在一列、
  // C/D 在另一列），类名和同级结构全认不出来。字母前缀是内容里唯一的硬线索。
  var LETTER_LINE = /^[（(]?([A-H])[)）.、．:：]\s*\S/;
  function letterGroup() {
    var all = document.body ? document.body.getElementsByTagName("*") : [];
    var hits = [];
    for (var i = 0; i < all.length && i < MAX_ELEMS; i++) {
      var el = all[i];
      if (!shown(el, true)) continue;
      var own = norm(el.textContent);
      if (!own || own.length < 3 || own.length > 140) continue;
      // 只留「自己就是一行选项」的最内层：子元素文本与自己相同说明还有更内层
      if (el.firstElementChild && norm(el.firstElementChild.textContent) === own) continue;
      var m = own.match(LETTER_LINE);
      if (!m) continue;
      hits.push({ el: el, letter: m[1].toUpperCase(), text: textOf(el) });
    }
    if (hits.length < 2) return [];
    // 每个字母只取第一处（多题同页时会重复出现 A/B/C/D）
    var keep = [], seen = {};
    for (var h = 0; h < hits.length; h++) {
      if (seen[hits[h].letter]) continue;
      seen[hits[h].letter] = true;
      keep.push(hits[h]);
    }
    // 字母必须从 A 起连续：A、AB、ABC、ABCD…
    var want = "ABCDEFGH".slice(0, keep.length);
    var got = "";
    for (var k = 0; k < keep.length; k++) got += keep[k].letter;
    if (got !== want || keep.length < 2) return [];
    var flat = [];
    for (var f = 0; f < keep.length; f++) flat.push(keep[f].el);
    var lca = commonAncestor(flat);
    if (!lca || lca === document.body || lca === document.documentElement) return [];
    if (String(lca.textContent || "").length > 4000) return [];
    var opts = [];
    for (var o = 0; o < keep.length; o++) {
      opts.push({ el: keep[o].el, wrap: keep[o].el, text: keep[o].text, value: "", checked: stateOf(keep[o].el) });
    }
    return [{ lca: lca, opts: opts, source: "letters" }];
  }
  function cleanGroups(groups) {
    var out = [];
    // 包住另一个真选项组的组，是题干+选项的外壳，不是选项组本身
    for (var w = 0; w < groups.length; w++) {
      groups[w].isWrapperPseudo = false;
      for (var v = 0; v < groups.length; v++) {
        if (v === w) continue;
        if (groups[v].opts.length <= groups[w].opts.length) continue;
        if (groups[w].lca === groups[v].lca) continue;
        if (groups[w].lca.contains(groups[v].lca)) { groups[w].isWrapperPseudo = true; break; }
      }
    }
    for (var a = 0; a < groups.length; a++) {
      var fake = false;
      for (var b = 0; b < groups.length; b++) {
        if (a === b) continue;
        if (groups[b].opts.length <= groups[a].opts.length) continue;
        if (!groups[b].lca.contains(groups[a].lca)) continue;
        if (inSomeOption(groups[a].lca, groups[b])) { fake = true; break; }
      }
      if (!fake && !groups[a].isWrapperPseudo) out.push(groups[a]);
    }
    return out;
  }
  // 块内单元：选项组 / 代码框 / 富文本 / 可写输入，都算一处作答位置
  function unitsIn2(el, groups, s) {
    var list = [];
    for (var i = 0; i < groups.length; i++) {
      if (owns(el, groups[i].lca)) list.push({ group: groups[i], el: groups[i].lca, kind: groupKind(groups[i]), source: groups[i].source });
    }
    for (var c = 0; c < s.codes.length; c++) if (owns(el, s.codes[c].el)) list.push({ el: s.codes[c].el, kind: "code", source: "code" });
    for (var r = 0; r < s.rich.length; r++) if (owns(el, s.rich[r].el)) list.push({ el: s.rich[r].el, kind: "editor", source: "rich" });
    var w = [];
    for (var k = 0; k < s.writables.length; k++) if (owns(el, s.writables[k].el)) w.push(s.writables[k]);
    if (w.length > 0) list.push({ el: w[0].el, kind: w[0].subtype === "textarea" ? "editor" : "input", source: w[0].subtype });
    return list;
  }
  // 块内的上传锚点：分数最高、且确实落在这一块里（跨 iframe 也认）
  //
  // 一块里可能同时有「附件」「图片」两个按钮：图片那个会让模型把 Word 当图片贴，
  // 所以按分数挑，而不是按 DOM 顺序挑第一个。
  function bestUploadIn(el, list) {
    var best = null, bestScore = 0;
    for (var i = 0; i < list.length; i++) {
      if (!owns(el, list[i].el)) continue;
      if (list[i].score > bestScore) { best = list[i]; bestScore = list[i].score; }
    }
    return best;
  }
  // 块内取「选项最多的那处作答单元」；单元等于块自己不算（那是控件本身，不是题）
  function bestUnit(kid, groups, s) {    var cand = unitsIn2(kid, groups, s);
    var best = null, bn = -1;
    for (var i = 0; i < cand.length; i++) {
      var u = cand[i];
      if (u.el === kid) continue;
      var n = u.group ? u.group.opts.length : 1;
      if (n > bn) { best = u; bn = n; }
    }
    return best;
  }
  function findBlockContainers(groups, s) {
    var out = [];
    var all = document.querySelectorAll("div,section,article,ul,ol,tbody,main,form,dl");
    for (var i = 0; i < all.length && i < 8000; i++) {
      var p = all[i];
      var kids = p.children;
      if (!kids || kids.length < 2 || kids.length > 40) continue;
      if (p.closest && p.closest(NAV)) continue;
      var tag = tagOf(kids[0]);
      if (!tag || tag === "script" || tag === "style") continue;
      var ok = true;
      for (var k = 0; k < kids.length; k++) {
        var kid = kids[k];
        if (tagOf(kid) !== tag || !shown(kid, true)) { ok = false; break; }
        var tl = textLen(kid);
        if (tl < 12 || tl > 3000) { ok = false; break; }
        // 每个块里至少一处作答单元，而且这处单元不等于块自己
        if (!bestUnit(kid, groups, s)) { ok = false; break; }
      }
      if (ok) out.push(p);
    }
    var kept = [];
    for (var a = 0; a < out.length; a++) {
      var inner = true;
      for (var b = 0; b < out.length; b++) {
        if (a === b) continue;
        if (out[a].contains(out[b])) { inner = false; break; }
      }
      if (inner) kept.push(out[a]);
    }
    return kept;
  }

  // ---- 4. 题块反推 ----
  // 编辑器卡片上的固定字（「编写代码」「全屏」「运行」）是控件标签，不是题干。
  // 真机事故：编程题的题干被认成「编写代码 全屏」，模型只好写一段「什么叫编写代码」
  // 的讲解贴进编辑器，真正的题面（请编写程序…输入一个三位整数…）根本没送到模型面前。
  var UI_STEM = /^(编写代码|代码编写|代码|编写|编辑|编辑器|在线编程|编程|全屏|运行|运行代码|执行|提交|提交代码|保存|重置|恢复默认|清空|格式化|复制|展开|收起|收起面板|收起代码|测试|测试用例|参考代码|参考答案|填写答案|点击上传|上传附件|点击上传附件|拖拽上传|请输入答案|请填写答案|开始作答|作答)$/;
  // 同一个词表去掉尾部 `$` 就是「前缀」版：「填写答案 点击上传」是两段拼起来的一串，
  // 用整串匹配永远吃不动，必须能一段一段往下剥
  var UI_HEAD = new RegExp(UI_STEM.source.replace(/\$$/, ""));
  function uiOnlyStem(text) {
    var t = norm(String(text || "")).replace(/[\s\u3000]+/g, "");
    if (!t) return false;
    // 整串都能被这张词表吃干净，才算「只有界面文字」（「编写代码全屏」→ ""）
    for (var guard = 0; guard < 10; guard++) {
      var m = t.match(UI_HEAD);
      if (!m || !m[0]) break;
      t = t.slice(m[0].length);
    }
    return t === "";
  }
  function stemText(block, anchor) {
    var parts = [];
    var stemEl = null;
    var kids = block.childNodes || [];
    for (var i = 0; i < kids.length; i++) {
      var n = kids[i];
      if (n === anchor) break;
      if (n.nodeType === 1 && anchor && owns(n, anchor)) {
        // 控件被包在中间层容器里（题干和选项同属一个 wrapper）：往下钻，
        // 把该容器里排在控件之前的文字取出来，而不是直接放弃这一层
        var inner = stemText(n, anchor);
        if (inner.text) {
          parts.push(inner.text);
          if (inner.el) stemEl = inner.el;
        }
        break;
      }
      if (noTextNode(n)) continue;
      if (n.nodeType === 1 || n.nodeType === 3) {
        var t = textOf(n);
        // 工具条文字（「编写代码」「全屏」）不是题干：留着它，题干就成了界面说明
        if (t && !uiOnlyStem(t)) {
          parts.push(t);
          if (n.nodeType === 1) stemEl = n;
        }
      }
    }
    var out = norm(parts.join(" "));
    // 题号/题型标签跟着题干一起进来没关系，但开头的「1.」对相似度是噪声
    out = out.replace(/^\s*(单选题?|多选题?|判断题?|填空题?|简答题?|问答题?|不定项选择题?)\s*/, "");
    out = out.replace(/^\s*\d+\s*[.．、)）]\s*/, "");
    return { text: out, el: stemEl };
  }
  function unitsIn(el, model) {
    var n = 0, w = 0;
    for (var i = 0; i < model.groups.length; i++) if (owns(el, model.groups[i].lca)) n++;
    for (var c = 0; c < model.codes.length; c++) if (owns(el, model.codes[c].el)) n++;
    for (var r = 0; r < model.rich.length; r++) if (owns(el, model.rich[r].el)) n++;
    for (var d = 0; d < model.writables.length; d++) if (owns(el, model.writables[d].el)) w++;
    // 一题多个空（3 个 input）算同一处作答控件
    if (w > 0) n += 1;
    return n;
  }
  function unitOf(anchor, model) {
    for (var i = 0; i < model.groups.length; i++) {
      var g = model.groups[i];
      for (var j = 0; j < g.opts.length; j++) {
        if (g.opts[j].el === anchor || g.opts[j].wrap === anchor) return { kind: groupKind(g), source: g.source, group: g };
      }
    }
    for (var c = 0; c < model.codes.length; c++) if (model.codes[c].el === anchor) return { kind: "code", source: "code", el: anchor };
    for (var r = 0; r < model.rich.length; r++) if (model.rich[r].el === anchor) return { kind: "editor", source: "rich", el: anchor };
    for (var w = 0; w < model.writables.length; w++) {
      if (model.writables[w].el === anchor) {
        return { kind: model.writables[w].subtype === "textarea" ? "editor" : "input", source: model.writables[w].subtype, el: anchor };
      }
    }
    return null;
  }
  function blockOf(anchor, unit, model) {
    var el = anchor;
    // 控件在 iframe 子文档里时，先在子文档里往上爬；爬到 body/html 就跳回承载它的
    // iframe，再从 iframe 的父节点继续往上找题块（学习通的填空正文就是这么丢的）
    for (var d = 0; d < 14 && el; d++) {
      if (atDocRoot(el)) {
        var host = hostFrame(docOf(el));
        el = host ? host.parentElement : null;
        continue;
      }
      var tl = textLen(el);
      if (tl >= 8 && tl <= 3000 && unitsIn(el, model) === 1) {
        var stem = stemText(el, anchor);
        if (stem.text.length >= 4) {
          var up = upOf(el);
          var pl = up ? textLen(up) : 0;
          var r = boxOf(el);
          if (r && r.width >= 120 && (pl === 0 || pl >= tl + 8)) {
            return { el: el, stem: stem.text, stemEl: stem.el, depth: d };
          }
        }
      }
      el = upOf(el);
    }
    return null;
  }
  function blockQid(el) {
    var cands = [attr(el, "data"), attr(el, "data-qid"), attr(el, "data-id"), attr(el, "id"), attr(el, "qid")];
    for (var i = 0; i < cands.length; i++) {
      var m = String(cands[i]).match(/\d{3,}/);
      if (m) return m[0];
    }
    return "";
  }
  // 题块落在第几个 iframe 里：第二期的 click/paste 要按 frame 定位
  function frameOf(el, list) {
    for (var i = list.length - 1; i >= 0; i--) {
      try {
        if (list[i].root.contains && list[i].root.contains(el)) return list[i].frame;
      } catch (e) {}
    }
    return 0;
  }
  function containsUnit(el, model) {
    return unitsIn(el, model) > 0;
  }
  function longestStem(model, anchor) {
    var all = document.querySelectorAll("div,section,article,main,p,td");
    var best = null, bestLen = 0, bestDepth = 0;
    var ab = boxOf(anchor);
    for (var i = 0; i < all.length && i < 4000; i++) {
      var el = all[i];
      if (containsUnit(el, model)) continue;
      if (!shown(el, false)) continue;
      var tl = textLen(el);
      if (tl < 20 || tl > 1500) continue;
      // 顶部进度条 / 侧栏 / 倒计时 这类外壳永远不是题干，也不该按「最长」胜出
      if (inChromeHost(el)) continue;
      var tt = textOf(el);
      if (CHROME_TEXT.test(tt)) continue;
      // 以选项字母开头的块是选项列，不是题干（真机事故：两列栅格页面把
      // 「C. 可返回void D. 是程序入口点」当成题干，整题等于问了四个选项）
      if (LETTER_LINE.test(clip(tt, 40))) continue;
      // 题干得跟作答控件在同一屏：外壳离控件很远，靠这个把「整页导航」筛掉
      if (ab) {
        var eb = boxOf(el);
        if (eb) {
          var dy = Math.abs((eb.top + eb.height / 2) - (ab.top + ab.height / 2));
          if (dy > 900) continue;
        }
      }
      var depth = 0, p = el;
      while (p && p !== document.body) { depth++; p = p.parentElement; }
      if (tl > bestLen || (tl === bestLen && depth > bestDepth)) {
        best = el;
        bestLen = tl;
        bestDepth = depth;
      }
    }
    if (!best) return null;
    return { el: best, stem: textOf(best), depth: 0 };
  }
  // Monaco 不一定挂在 window.monaco：走 AMD loader 的页面要 require 一次；
  // 编辑器在 iframe 里时，实例挂在那一层的 window 上，不是顶层。
  function monacoApi(el) {
    var wins = [];
    try {
      if (el && el.ownerDocument && el.ownerDocument.defaultView) {
        wins.push(el.ownerDocument.defaultView);
      }
    } catch (e) {}
    wins.push(window);
    for (var i = 0; i < wins.length; i++) {
      var win = wins[i];
      try {
        if (win.monaco && win.monaco.editor) return win.monaco;
        if (typeof win.require === "function") {
          var loaded = win.require("vs/editor/editor.main");
          if (loaded && loaded.editor) return loaded;
        }
      } catch (e) {}
    }
    return null;
  }

  // 代码编辑器里的现有内容（脚手架）。有些题给起始代码和 Javadoc 填写要求，
  // 只读题干会漏掉「在哪个函数里写、参数是什么、Main 怎么调」。
  // 优先读编辑器实例的真实值，读不到再按行拼 DOM。
  function codeText(el, scope) {
    if (!el) return "";
    // 1) Monaco：编辑器实例的 model 就是完整源码，缩进和空行都不丢
    try {
      var m = monacoApi(el);
      if (m && m.editor) {
        var eds = typeof m.editor.getEditors === "function" ? (m.editor.getEditors() || []) : [];
        for (var i = 0; i < eds.length; i++) {
          var dom = typeof eds[i].getDomNode === "function" ? eds[i].getDomNode() : null;
          if (!dom || (dom !== el && !dom.contains(el) && !el.contains(dom))) continue;
          var model = eds[i].getModel();
          if (model && typeof model.getValue === "function") {
            var value = String(model.getValue() || "");
            if (value.trim()) return value;
          }
        }
        // 页面没暴露 getEditors 时退回「最长的一个 model」
        if (typeof m.editor.getModels === "function") {
          var models = m.editor.getModels() || [];
          var best = "";
          for (var k = 0; k < models.length; k++) {
            var v = String((models[k] && models[k].getValue && models[k].getValue()) || "");
            if (v.length > best.length) best = v;
          }
          if (best.trim()) return best;
        }
      }
    } catch (e) {}
    // 2) CodeMirror 5 / Ace 的实例挂载点
    try {
      if (el.CodeMirror && typeof el.CodeMirror.getValue === "function") {
        return String(el.CodeMirror.getValue() || "");
      }
    } catch (e) {}
    try {
      var ace = el.env && el.env.editor;
      if (ace && typeof ace.getValue === "function") return String(ace.getValue() || "");
    } catch (e) {}
    // 3) 纯 DOM：Monaco 的 view-line、CodeMirror 6 的 cm-line、CM5 / Ace 的行
    var lines = el.querySelectorAll(".view-line, .cm-line, .CodeMirror-line, .ace_line");
    if (lines.length) {
      var out = [];
      for (var j = 0; j < lines.length; j++) {
        var text = String(lines[j].textContent || "").replace(/\u00a0/g, " ");
        out.push(text.replace(/\s+$/, ""));
      }
      return out.join("\n");
    }
    // 4) 最后才看 textarea：Monaco 的 inputarea 只有当前行，但不少平台会在题块里
    // 藏一个 name=code 的 textarea 保存完整脚手架，取最长的那个
    var area = el.querySelector("textarea");
    if (area && area.value && area.value.trim()) return String(area.value);
    if (scope && scope !== el) {
      var areas = scope.querySelectorAll("textarea");
      var longest = "";
      for (var a = 0; a < areas.length; a++) {
        var value = String(areas[a].value || "");
        if (value.length > longest.length) longest = value;
      }
      if (longest.trim()) return longest;
    }
    return "";
  }

  // 代码编辑器的语言（Monaco 才有）：题干里要写清，否则模型给 Python 而页面是 C++
  function codeLang(el) {
    try {
      var m = monacoApi(el);
      if (!m || !m.editor || typeof m.editor.getEditors !== "function") return "";
      var eds = m.editor.getEditors() || [];
      for (var i = 0; i < eds.length; i++) {
        var dom = typeof eds[i].getDomNode === "function" ? eds[i].getDomNode() : null;
        if (!dom || !el) continue;
        if (dom !== el && !dom.contains(el) && !el.contains(dom)) continue;
        var mm = eds[i].getModel();
        return mm && typeof mm.getLanguageId === "function" ? String(mm.getLanguageId() || "") : "";
      }
    } catch (e) {}
    return "";
  }
  // 代码编辑器的语言标识：判题服务对源码的转义处理与语言相关，写回前要认清语言。
  // Monaco 走 languageId，CodeMirror 5 / Ace 走 mode；都没有就留空，上层不猜。
  function editorLang(el, scope) {
    var mon = codeLang(el);
    if (mon) return mon;
    var hosts = [];
    try { if (el) hosts.push(el); } catch (e) {}
    try { if (scope && scope !== el) hosts.push(scope); } catch (e) {}
    for (var i = 0; i < hosts.length; i++) {
      var h = hosts[i];
      if (!h || !h.querySelector) continue;
      try {
        var cmEl = h.classList && h.classList.contains("CodeMirror") ? h : h.querySelector(".CodeMirror");
        if (cmEl && cmEl.CodeMirror && typeof cmEl.CodeMirror.getOption === "function") {
          var mode = cmEl.CodeMirror.getOption("mode");
          if (typeof mode === "string" && mode) return mode;
          if (mode && mode.name) return String(mode.name);
        }
      } catch (e) {}
      try {
        var aceEl = h.classList && h.classList.contains("ace_editor") ? h : h.querySelector(".ace_editor");
        if (aceEl && aceEl.env && aceEl.env.editor && aceEl.env.editor.session) {
          var am = aceEl.env.editor.session.getMode();
          if (am && (am.$id || am.name)) return String(am.$id || am.name);
        }
      } catch (e) {}
    }
    return "";
  }
  // 编程页的题干：题目描述通常是一整块（远长于 1500 字），要放开长度上限，
  // 并往里钻到「文本几乎等于这一块」的最深后代，避免题干里混进导航和标签页文字
  function progStem(codeEl) {
    // 先找「像正文的容器」里带样例标记的那一块（示例/输入/Example/Constraints…）：
    // 题面通常就是这一块，而评论卡片虽然也长，却不会长成 description/statement 这种类名
    var MARKER = /示例|样例|Example|Input|Output|输入|输出|说明|提示|Constraints/i;
    var NICE = /(html|content|description|problem|statement|article|question|subject|rich)/i;
    var all = document.querySelectorAll("div,section,article,main,p,td,pre");
    var best = null, bestNice = false, bestLen = 0;
    for (var i = 0; i < all.length && i < 4000; i++) {
      var el = all[i];
      if (el === codeEl || (el.contains && el.contains(codeEl))) continue;
      if (!shown(el, false)) continue;
      var t = String(el.innerText || "");
      // 短题面也要认（「输入一个三位整数，求各位数字之和 示例：…」不到 80 字），
      // 门槛只用来挡住「输入框标签」「评论框」这类碎片
      if (t.length < 30 || t.length > 6000) continue;
      // 题面不能混进评论区：带「条回复 / 全部评论 / 发布评论」的容器一律不要
      if (/条回复|全部评论|发布评论|写下你的评论|暂无评论/.test(t)) continue;
      if (!MARKER.test(t)) continue;
      var nice = NICE.test(String((el.getAttribute && el.getAttribute("class")) || ""));
      if (nice && !bestNice) {
        best = el; bestNice = true; bestLen = t.length;
      } else if (nice === bestNice && t.length > bestLen) {
        best = el; bestLen = t.length;
      }
    }
    if (best) return { el: best, stem: progText(best), depth: 0 };
    // 兜底：没有样例标记的编程页，取「最长且不含评论区文字」的容器，再往里钻到最内层
    var far = null, farLen = 0;
    var wide = document.querySelectorAll("div,section,article,main");
    for (var j = 0; j < wide.length && j < 3000; j++) {
      var w = wide[j];
      if (w === codeEl || (w.contains && w.contains(codeEl))) continue;
      if (!shown(w, false)) continue;
      var wt = String(w.innerText || w.textContent || "");
      if (wt.length < 30 || wt.length > 12000) continue;
      if (/条回复|全部评论|发布评论|写下你的评论|暂无评论/.test(wt)) continue;
      if (wt.length > farLen) { far = w; farLen = wt.length; }
    }
    if (!far) return null;
    var deep = far;
    for (var guard = 0; guard < 8; guard++) {
      var nx = null;
      for (var k = 0; k < deep.children.length; k++) {
        var kid = deep.children[k];
        var kt = String(kid.innerText || kid.textContent || "");
        if (kt.length >= farLen * 0.9) { nx = kid; break; }
      }
      if (!nx) break;
      deep = nx;
    }
    return { el: deep, stem: progText(deep), depth: 0 };
  }  function progText(el) {
    var raw = String((el && el.innerText != null) ? el.innerText : (el ? el.textContent : "") || "");
    var cut = raw.search(/(贡献者|©|版权|备案号|Powered by|All rights reserved|关于我们|条回复|全部评论|发布评论)/i);
    if (cut > 40) raw = raw.slice(0, cut);
    return norm(raw);
  }

  function build() {
    var s = scan();
    // ref 只对最近一次快照有效：先清掉上一轮的标记，再按本次遍历重新分配
    for (var q = 0; q < s.list.length; q++) clearRefs(s.list[q].root);
    var rawGroups = nativeGroups(s.native).concat(ariaGroups(s.arias)).concat(s.siblingGroups);
    // 结构/类名都没认出选项组时，用「A. B. C. D.」字母前缀兜底
    if (rawGroups.length === 0) rawGroups = rawGroups.concat(letterGroup());
    var groups = pickGroups(rawGroups);
    var model = { groups: groups, codes: s.codes, rich: s.rich, writables: s.writables };

    var found = [];
    var clean = cleanGroups(rawGroups);
    var containers = findBlockContainers(clean, s);
    for (var ci = 0; ci < containers.length; ci++) {
      var kids = containers[ci].children;
      for (var ki = 0; ki < kids.length && found.length < MAX_BLOCKS; ki++) {
        var kid = kids[ki];
        var unitS = bestUnit(kid, clean, s);
        if (!unitS) continue;
        var anchorS = unitS.group ? (unitS.group.opts[0].wrap || unitS.group.opts[0].el) : unitS.el;
        var st = stemText(kid, anchorS);
        found.push({
          el: kid, stem: st.text, stemEl: st.el, depth: 0,
          unit: unitS, anchor: anchorS, structural: true
        });
      }
    }

    // 编程页：整页只要有一个代码编辑器（Monaco / CodeMirror / cm-editor / ace）又没有
    // 选项组、也没圈出题块，就把它当一道编程题——不然回退路径会把「评论框」
    // 「测试用例框」当成题交上去。有多个编辑器时取**最大的**那个：页面常带隐藏的
    // 或测试用例用的小编辑器，选错就等于在错误的框里作答。
    if (found.length === 0 && s.codes.length >= 1 && groups.length === 0) {
      var codeEl = null, codeArea = 0;
      for (var ci2 = 0; ci2 < s.codes.length; ci2++) {
        var cb = boxOf(s.codes[ci2].el);
        var ca = cb ? cb.width * cb.height : 0;
        if (ca > codeArea) { codeArea = ca; codeEl = s.codes[ci2].el; }
      }
      var box = codeEl ? boxOf(codeEl) : null;
      if (box && box.height >= 100) {
        var far2 = progStem(codeEl);
        var ttl = clip(String(document.title || ""), 120);
        var body = far2 ? far2.stem : "";
        if (body.length >= 24) {
          var lang = codeLang(codeEl);
          var pStem = (ttl && body.indexOf(ttl) < 0 ? ttl + "\n" : "") + body;
          if (lang) pStem += "\n（这一页的代码编辑器语言是 " + lang + "，请直接给该语言能跑的完整代码）";
          found.push({
            el: codeEl, stem: pStem, stemEl: far2 ? far2.el : null, depth: 0,
            unit: { kind: "code", source: "code", el: codeEl }, anchor: codeEl, structural: true
          });
          WARN.push("整页只有一个代码编辑器，按一道编程题处理");        }
      }
    }

    // 从每个作答控件向上爬，找出它所属的题块。
    // 这一趟**始终**要跑，不能只在「结构没圈出题块」时兜底：学习通是混合版式
    // （单选/判断在 div.TiMu 里能结构圈题，填空/简答的正文在 UEditor 的 iframe 里），
    // 只跑结构那一趟，六道填空题一条都不会出现。
    var anchors = [];
    var trace = [];
    for (var g = 0; g < groups.length; g++) anchors.push({ el: groups[g].opts[0].wrap || groups[g].opts[0].el, group: groups[g] });
    for (var c = 0; c < s.codes.length; c++) anchors.push({ el: s.codes[c].el });
    for (var r = 0; r < s.rich.length; r++) anchors.push({ el: s.rich[r].el });
    for (var w = 0; w < s.writables.length; w++) anchors.push({ el: s.writables[w].el });
    for (var a = 0; a < anchors.length; a++) {
      var unit = unitOf(anchors[a].el, model);
      var tr = { i: a, at: clip(tagOf(anchors[a].el) + "." + classOf(anchors[a].el), 44), frame: anchors[a].el.ownerDocument !== document };
      trace.push(tr);
      if (!unit) { tr.noUnit = 1; continue; }
      tr.kind = unit.kind;
      var hit = blockOf(anchors[a].el, unit, model);
      if (!hit) { tr.noBlock = 1; continue; }
      tr.block = clip(tagOf(hit.el) + "." + classOf(hit.el), 44);
      tr.depth = hit.depth;
      tr.stem = clip(hit.stem, 30);
      // 题干短得不像题（评论框的「评论 (3K)」、测试用例框的「nums =」）就别硬认成题。
      // 选择题门槛压到 4：真有「7+8=?」这种短题面，定 12 会把整块题丢掉
      var minStem = (unit.kind === "code" || unit.kind === "editor") ? 6 : 4;
      if (hit.stem.length < minStem) { tr.shortStem = 1; continue; }
      // 全是符号的「题干」是编辑器工具条（「← → ⟳」），去掉符号连两个字都没有就不是题
      if ((hit.stem.match(/[0-9A-Za-z\u4e00-\u9fa5]/g) || []).length < 2) { tr.noWords = 1; continue; }
      if (GRADED_TEXT.test(hit.stem)) { tr.graded = 1; continue; }
      tr.took = 1;
      found.push({
        el: hit.el, stem: hit.stem, stemEl: hit.stemEl, depth: hit.depth,
        unit: unit, anchor: anchors[a].el
      });
    }

    // 同一题块被多个锚点命中时只留一份；块套块时留内层
    var blocks = [];
    for (var f = 0; f < found.length; f++) {
      var dup = false;
      for (var k = 0; k < blocks.length; k++) {
        if (blocks[k].el === found[f].el) { dup = true; break; }
        if (blocks[k].el.contains(found[f].el)) { dup = true; break; }
      }
      if (!dup) blocks.push(found[f]);
    }
    blocks = blocks.filter(function (b) {
      for (var i = 0; i < blocks.length; i++) {
        if (blocks[i] !== b && b.el.contains(blocks[i].el)) return false;
      }
      return true;
    });
    blocks.sort(function (x, y) {
      if (x.el === y.el) return 0;
      var pos = x.el.compareDocumentPosition(y.el);
      return pos & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1;
    });

    if (blocks.length === 0 && anchors.length === 1) {
      // 单题且题干不在控件祖先里（力扣那种左右分栏）：退回「页面上最长的一段无控件文字」
      var unit = unitOf(anchors[0].el, model);
      var far = longestStem(model, anchors[0].el);
      if (unit && far) {
        blocks.push({
          el: far.el, stem: far.stem, stemEl: far.el, depth: 0,
          unit: unit, anchor: anchors[0].el, loose: true
        });
        WARN.push("题干与作答控件不在同一祖先里，题干按「页面最长文本块」兜底");
      }
    }

    // 外壳文字（倒计时/答题进度/阶段）冒充题干的块一律丢掉：交上去只会把题号带偏，
    // 连「这一题没有可写的文本框」这种写回失败也会把整卷刷成 0 分
    blocks = blocks.filter(function (b) {
      if (b.structural) return true;
      if (inChromeHost(b.el)) return false;
      return !CHROME_TEXT.test(clip(b.stem, 80));
    });
    if (blocks.length === 0) {
      // 认不出题时把「为什么认不出」写进告警：真机日志是定位的唯一入口，
      // 只报「没认出题」不看结构等于蒙
      var head0 = model.groups.length
        ? "；首个选项组 " + tagOf(model.groups[0].lca) + "." + clip(classOf(model.groups[0].lca), 40) +
          " 选项 " + model.groups[0].opts.length + " 文本 " + textLen(model.groups[0].lca)
        : "";
      WARN.push("没认出题块：选项组 " + model.groups.length + "、可写框 " + s.writables.length +
        "、可写富文本 " + s.rich.length + "、代码编辑器 " + s.codes.length +
        "、锚点 " + anchors.length + head0);
      // 再补两份结构证据：锚点往上 6 层的 tag.class(子节点数|文本长度)，
      // 以及所有候选选项组。下次不用再猜「是控件没扫到还是选项组没成形」
      var chain = [];
      for (var a3 = 0; a3 < anchors.length && a3 < 2; a3++) {
        var up = [], n3 = anchors[a3].el;
        for (var d3 = 0; d3 < 6 && n3 && n3.nodeType === 1; d3++, n3 = n3.parentElement) {
          up.push(tagOf(n3) + "." + clip(classOf(n3), 30) + "(" + (n3.children ? n3.children.length : 0) + "|" + textLen(n3) + ")");
        }
        chain.push(up.join(" < "));
      }
      if (chain.length) WARN.push("锚点祖先链 " + chain.join(" || "));
      var cand = [];
      for (var g3 = 0; g3 < model.groups.length && g3 < 6; g3++) {
        cand.push(tagOf(model.groups[g3].lca) + "." + clip(classOf(model.groups[g3].lca), 28) +
          "×" + model.groups[g3].opts.length + "/" + (model.groups[g3].source || ""));
      }
      if (cand.length) WARN.push("候选选项组 " + cand.join("、"));
    }

    var out = [];
    for (var b = 0; b < blocks.length && b < MAX_BLOCKS; b++) {
      var B = blocks[b];
      var u = B.unit;
      var opts = [];
      var optionNodes = [];
      if (u.group) {
        for (var oi = 0; oi < u.group.opts.length; oi++) optionNodes.push(u.group.opts[oi].wrap || u.group.opts[oi].el);
      }
      // 题干图不能把选项图算进来：选项区已经在下面单独收
      function inOptions(im) {
        for (var k = 0; k < optionNodes.length; k++) {
          try { if (optionNodes[k].contains(im)) return true; } catch (e) {}
        }
        return false;
      }
      if (u.group) {
        for (var o = 0; o < u.group.opts.length && o < MAX_OPTIONS; o++) {
          var opt = u.group.opts[o];
          opts.push({
            ref: refOf(opt.wrap || opt.el),
            text: clip(opt.text, 120),
            value: String(opt.value == null ? "" : opt.value),
            checked: !!opt.checked,
            input_ref: tagOf(opt.el) === "input" ? refOf(opt.el) : "",
            images: imagesIn(opt.wrap || opt.el, 2)
          });
        }
      }
      var controlRef = "";
      if (u.group) controlRef = refOf(u.group.lca);
      else controlRef = refOf(B.anchor);
      // 这一题的上传口：有就写回侧点它、灌字节；没有就老实报「交不了」
      var up = bestUploadIn(B.el, s.upTriggers);
      var conf = "high";
      if (B.loose) conf = "low";
      else if (B.structural) conf = (opts.length >= 2 && B.stem.length >= 8) ? "high" : "medium";
      else if (B.depth > 3) conf = "medium";
      else if (u.source === "sibling") conf = (opts.length >= 2 && B.stem.length >= 8) ? "medium" : "low";
      out.push({
        index: b + 1,
        visible: visibleOf(B.el),
        qid: blockQid(B.el),
        ref: refOf(B.el),
        stem: clip(B.stem, 4000),
        stem_ref: B.stemEl ? refOf(B.stemEl) : "",
        images: imagesIn(B.stemEl || B.el, 6, inOptions),
        // 编程题把脚手架一起带出去：有些题的要求写在起始代码的 Javadoc 里
        code: u.kind === "code" ? clip(codeText(u.el || B.anchor, B.el), 8000) : "",
        lang: u.kind === "code" ? clip(editorLang(u.el || B.anchor, B.el), 40) : "",
        kind: u.kind,
        source: u.source || "",
        options: opts,
        control_ref: controlRef,
        upload_ref: up ? refOf(up.el) : "",
        upload_hint: up ? (up.score >= 100 ? "file" : "trigger") : "",
        text_len: textLen(B.el),
        stem_len: B.stem.length,
        type_hint: typeHintOf(B.el, opts.length >= 2) || nearbyTypeHint(B.el),
        confidence: conf,
        depth: B.depth,
        frame: frameOf(B.el, s.list)
      });
    }
    return { blocks: out, scan: s, model: model, trace: trace };
  }

  // ---- 5. 调试清单 ----
  function nodesOf(s) {
    var out = [];
    function push(el, cap, frame) {
      if (out.length >= MAX_NODES) return;
      out.push({
        ref: refOf(el),
        cap: cap,
        tag: tagOf(el),
        text: clip(labelOf(el) || textOf(el), 80),
        submit_like: cap === "action" ? submitLike((textOf(el) || attr(el, "value") || "")) : false,
        frame: frame || 0
      });
    }
    for (var i = 0; i < s.writables.length; i++) push(s.writables[i].el, s.writables[i].subtype === "textarea" ? "writable:text" : "writable:input", s.writables[i].frame);
    for (var r = 0; r < s.rich.length; r++) push(s.rich[r].el, "writable:rich", s.rich[r].frame);
    for (var c = 0; c < s.codes.length; c++) push(s.codes[c].el, "writable:code", s.codes[c].frame);
    for (var a = 0; a < s.actions.length; a++) push(s.actions[a].el, "action", s.actions[a].frame);
    for (var u = 0; u < s.uploads.length; u++) push(s.uploads[u].el, "upload", s.uploads[u].frame);
    return out;
  }
  function hash(s) {
    var h = 2166136261 >>> 0;
    for (var i = 0; i < s.length; i++) {
      h ^= s.charCodeAt(i);
      h = Math.imul(h, 16777619) >>> 0;
    }
    return ("00000000" + h.toString(16)).slice(-8);
  }

  // 课程名：只认「页面上明确写着课程名」的位置，认不出就留空。
  // 不做「取标题第一段」这种猜测——猜错会把课程名换成考试名，比没有更糟。
  function courseName() {
    var pats = [
      "[class*='courseName' i]", "[class*='course-name' i]", "[class*='course_name' i]",
      "[id*='courseName' i]", "[id*='course-name' i]", "[id*='course_name' i]",
      "[class*='courseTitle' i]", "[class*='course-title' i]", "[class*='course_title' i]",
      ".course-name", ".courseName", ".course-title", ".courseTitle", ".course_name"
    ];
    for (var i = 0; i < pats.length; i++) {
      var el = null;
      try { el = document.querySelector(pats[i]); } catch (e) { continue; }
      if (!el) continue;
      var text = String(el.innerText || el.textContent || "").replace(/\s+/g, " ").trim();
      // 「课程名称：」这种标签不算课程名
      text = text.replace(/^课程(名称|名)?[：:]\s*/, "");
      if (text.length >= 2 && text.length <= 60) return clip(text, 60);
    }
    return "";
  }

  try {
    var built = build();
    var rs = built.scan;
    var sig = built.blocks.map(function (b) {
      return [b.kind, b.source, b.options.length, Math.round(b.stem_len / 8)].join(":");
    }).join("|");
    return {
      url: String(location.href || ""),
      title: clip(document.title, 120),
      course: courseName(),
      frame_count: rs.frames,
      fingerprint: hash(sig),
      blocks: built.blocks,
      nodes: nodesOf(rs),
      stats: {
        elements: rs.elems,
        frames: rs.frames,
        shadow_roots: rs.shadows,
        writables: rs.writables.length,
        choice_groups: built.model.groups.length,
        codes: rs.codes.length,
        rich: rs.rich.length,
        actions: rs.actions.length,
        uploads: rs.uploads.length,
        upload_triggers: rs.upTriggers.length,
        ms: Date.now() - started
      },
      // 选项组的原始来历：认错题时得说清「是哪一层被当成了选项组」
      groups: (built.model.groups || []).map(function (g) {
        return {
          el: tagOf(g.lca) + "." + clip(classOf(g.lca), 40),
          opts: g.opts.length,
          source: g.source || "",
          first: clip(g.opts && g.opts.length ? g.opts[0].text : "", 40),
          len: textLen(g.lca)
        };
      }),
      // 每个作答锚点「爬到哪一层、为什么没成块」的流水，认错/认漏题时先看这个
      trace: built.trace || [],
      warnings: WARN
    };
  } catch (e) {
    return {
      url: String(location.href || ""),
      title: clip(document.title, 120),
      course: "",
      frame_count: 0,
      fingerprint: "error",
      blocks: [],
      nodes: [],
      stats: { elements: 0, frames: 0, shadow_roots: 0, writables: 0, choice_groups: 0, codes: 0, rich: 0, actions: 0, uploads: 0, ms: Date.now() - started },
      warnings: ["快照脚本异常：" + String((e && e.message) || e)]
    };
  }
})()
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 探针脚本自包含() {
        let js = probe_js();
        // 只看「有没有留下没替换的占位符」：React 内部属性名里本来就有 __reactProps$ 这种双下划线
        assert!(!js.contains("${"), "模板里不该留占位符");
        assert!(!js.contains("%s"), "模板里不该留占位符");
        // 三条通用化抓手：能力清单、ref 注入、同源 iframe 递归
        assert!(js.contains("data-qq-ref"));
        assert!(js.contains("contenteditable"));
        assert!(js.contains("contentDocument"));
        // 编程题脚手架：Monaco 的实例取值 + DOM 行兜底
        assert!(js.contains("function codeText"));
        assert!(js.contains("function editorLang"), "要带走编辑器语言，写回时才敢按语言处理运算符");
        assert!(js.contains(".view-line"));
        assert!(js.contains("getModels"));
        assert!(js.contains("monaco-editor"));
        // 只读：不能出现点击/写值
        assert!(!js.contains(".click("), "第一期是只读探针，不点任何东西");
        assert!(!js.contains("dispatchEvent"), "第一期不派发事件");
        // 留一份给 node --check 复核：探针脚本拼错一个括号，整页就会识别成 0 题
        let out = std::env::temp_dir().join("site_probe.js");
        let _ = std::fs::write(&out, &js);
        // 页面外壳（倒计时/答题进度/阶段）不许冒充题干或题型标签
        assert!(js.contains("function inChromeHost"));
        assert!(js.contains("答题进度"));
        assert!(js.contains("typeHintOf(B.el, opts.length >= 2)"));
        assert!(js.contains("function nearbyTypeHint"));
    // 工具类里的 user-select-none 不许再把栅格布局变成选项组
    assert!(js.contains("user-select-"));
    assert!(js.contains("function letterGroup"));
    assert!(js.contains("LETTER_LINE"));
    // 编辑器卡片的标题栏（「编写代码」「全屏」）不许冒充题干
    assert!(js.contains("function uiOnlyStem"));
    assert!(js.contains("uiOnlyStem(t)"));
    }
}
