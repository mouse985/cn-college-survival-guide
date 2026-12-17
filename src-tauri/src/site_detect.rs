//! 统一页面识别：**没有站点规则，只有结构**
//!
//! 旧的 `site.rs` 用三条硬编码选择器描述「题干 / 选项 / 翻页按钮在哪」，于是每加一个
//! 站点就要改代码，未适配的站点直接失效。这里换掉那个前提：
//!
//! 1. **认题靠结构**——题块的共性是「一坨文字 + 一处作答控件」，与 class 名无关。
//!    探测器从作答控件出发往上爬，找到「只含一处作答控件、文字长度 8~3000」的容器，
//!    那就是一道题；同一页里这样找到 ≥2 个块就是一屏多题。
//! 2. **写回靠引用**——识别时给每个用得到的元素打 `data-qq-ref`，之后所有动作
//!    （点选项、写字、切题）都按 ref 找元素，不看选择器。页面重渲染后 ref 失效会
//!    明确报错，而不是像旧模板那样「点到了就算成功」。
//! 3. **探测代码只有一份**——真正遍历 DOM 的脚本是 [`crate::site_generic::probe_js`]，
//!    本模块只做两件事：把快照转成答题用的视图、生成按 ref 动作的脚本。
//!
//! 代价（写在这里，别指望它自己变好）：图片型题目、canvas 绘制页面、跨域 iframe
//! 里的作答控件，结构识别拿不到东西——它们不是「再加一条规则」能解决的，
//! 只能靠视觉层。
//!
//! 这里已经彻底移除了以下东西，且不提供任何回退路径：内置适配器、`sites/*.json`
//! 配置、候选/只读/写回状态机、离线规则校验器、智能体写规则的三个工具。
//! 旧实现归档在 `.trae/archive/legacy-site-rules-20261117/`。

use serde::{Deserialize, Serialize};

/// 页面组织方式：由识别结果**运行时**决定，不再是站点属性
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PageMode {
    /// 一屏一题，答完要靠翻页动作切到下一题
    Single,
    /// 一屏多题，一次收集、逐题写回，没有切题动作
    Multi,
}

impl PageMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Single => "Single",
            Self::Multi => "Multi",
        }
    }
}

/// 题干附件：老师把题目做进 Word/CSV 时，真正的题目在文件里
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PageAttachment {
    pub name: String,
    pub object_id: String,
    pub suffix: String,
    pub href: Option<String>,
}

/// 要塞进富文本编辑器的附件（Word / 图片）
///
/// 内容是标准 base64：页面侧只有 `page_upload_files` 一条通道（`DataTransfer`
/// 灌 `input.files`），不区分具体站点，所以这里只带「名字 + 类型 + 字节」。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EditorFile {
    pub name: String,
    pub mime: String,
    /// 文件内容的标准 base64（不含 `data:` 前缀）
    pub data: String,
}

fn visible_default() -> bool {
    true
}

/// 识别出的一道题
///
/// 字段沿用旧结构的命名——答题链路（`cmd_rencaiya`、`api::work::normalize_answer`）
/// 只看这层，不关心 DOM。新增的 `*_ref` 是写回时唯一可用的定位方式。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PageQuestion {
    /// 页内序号（1 起），也是日志里的题号
    pub index: String,
    /// 题块当前是否渲染在页面上：false 表示在未展开的分页里，点击不会生效
    #[serde(default = "visible_default")]
    pub visible: bool,
    /// 题块自带的 qid（DOM 上有 `data-*` 数字段才有）
    #[serde(default)]
    pub qid: String,
    pub stem: String,
    /// `choice` 单选 / `multiple` 多选 / `judge` 判断 / `input` 填空 /
    /// `editor` 简答 / `code` 编程 / `unknown` 没认出来
    pub kind: String,
    /// 选项文字，下标与 `option_refs` 严格一一对应
    pub options: Vec<String>,
    /// 原生控件的提交值（判断题是 true/false）
    #[serde(default)]
    pub option_values: Vec<String>,
    /// 已经被选中的选项下标（回读校验用）
    #[serde(default)]
    pub answered: Vec<usize>,
    /// 空位数：结构识别数不出一题几个空，统一按 1 处理（单空不触发严格校验）
    #[serde(default)]
    pub blanks: usize,
    /// 富文本编辑器的 textarea id（UEditor 取实例用；没有则为空）
    #[serde(default)]
    pub editor: String,
    #[serde(default)]
    pub attachments: Vec<PageAttachment>,
    #[serde(default)]
    pub images: Vec<String>,
    /// 每个选项自带的图片（下标与 `options` 对齐）
    #[serde(default)]
    pub option_images: Vec<Vec<String>>,
    /// 代码编辑器里的现有内容
    #[serde(default)]
    pub code: String,
    /// 代码编辑器的语言标识（Monaco languageId / CM mode / Ace mode）
    #[serde(default)]
    pub code_lang: String,
    /// 题块容器 ref
    #[serde(default)]
    pub block_ref: String,
    /// 每个选项的可点元素 ref（下标与 `options` 对齐）
    #[serde(default)]
    pub option_refs: Vec<String>,
    /// 每个选项背后的原生 input ref（有才有）
    #[serde(default)]
    pub option_input_refs: Vec<String>,
    /// 作答控件 ref（选择组是组容器，可写区是控件本身）
    #[serde(default)]
    pub control_ref: String,
    /// 这一题的上传口 ref（`input[type=file]` 或「点了才生成文件框」的按钮）。
    ///
    /// 附件题的全部难点都在这一个字段上：很多富文本编辑器平时页面上没有
    /// file input，点一下「附件」按钮才在弹窗里生成，静态扫描只会得出
    /// 「这页没有上传通道」的假结论，于是产物被丢掉、题面留空。
    #[serde(default)]
    pub upload_ref: String,
    /// `file`（本身就是文件选择框）/ `trigger`（点它才拉起上传）/ 空（没有上传口）
    #[serde(default)]
    pub upload_hint: String,
    /// `high` / `medium` / `low`：识别的把握程度，只做标签，不决定能不能写回
    #[serde(default)]
    pub confidence: String,
    /// 控件来源：`native` / `aria` / `sibling` / `textarea` / `input` / `rich` / `code`
    #[serde(default)]
    pub source: String,
    /// 题目所在的框架：空 = 主文档；非空 = 跨域 iframe 的完整 URL。
    /// 写回与回读按它路由到对应框架执行（主控手眼 `frame_eval`，宿主特权
    /// 跨域）。主文档识别恒为空；深挖合并的题块由发现它的框架 URL 标记。
    #[serde(default)]
    pub frame: String,
}

impl PageQuestion {
    /// 能不能据此写回：只要有题块 ref 就能动手
    ///
    /// 把握等级（`low`）**不再**是写回的否决条件。理由：写回本身是一条
    /// 「点 → 回读页面选中态 → 不符就补点」的闭环（见 `write_choices`），
    /// 猜错的题块会在回读里现形，报成「回读不符」让人核对；而拿 low 当
    /// 否决条件，遇到「纯 div 选项 + 一屏一题」的页面就是整卷 0 题写回，
    /// 明明答案已经算出来了却只能让人手点——那是最差的一种保守。
    pub fn writable(&self) -> bool {
        !self.block_ref.is_empty() && self.kind != "unknown"
    }
}

/// 一次页面识别的结果
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DetectPage {
    pub url: String,
    pub title: String,
    /// 页面上的课程名（认不出为空，上层回退到标题）
    #[serde(default)]
    pub course: String,
    pub mode: PageMode,
    pub questions: Vec<PageQuestion>,
    /// 翻页动作的 ref（`Single` 才有；只认「下一题 / 继续」这类，永不认提交）
    #[serde(default)]
    pub next_ref: String,
    #[serde(default)]
    pub next_text: String,
    /// 结构指纹：只由块结构算出，不含文字，可做「翻页是否成功」的判据
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl Default for PageMode {
    fn default() -> Self {
        Self::Single
    }
}

impl DetectPage {
    /// 当前这一题（`Single` 模式用）
    pub fn current(&self) -> Option<&PageQuestion> {
        self.questions.first()
    }

    /// 一句话摘要：日志与用户提示都用它，避免各处自己拼
    pub fn summary(&self) -> String {
        let kinds: Vec<String> = self
            .questions
            .iter()
            .map(|q| format!("#{}:{}({})", q.index, q.kind, q.confidence))
            .collect();
        format!(
            "{} 模式，认出 {} 道题{}",
            self.mode.label(),
            self.questions.len(),
            if kinds.is_empty() {
                String::new()
            } else {
                format!("：{}", kinds.join(" "))
            }
        )
    }
}

/// 生成「识别这一页」的脚本
///
/// 与诊断面板用的是同一份探测器：生产与调试看到的东西必须一致，否则排查时会各说各话。
pub fn detect_js() -> String {
    crate::site_generic::probe_js()
}

/// 解析探测器输出并转成答题视图
pub fn parse(url: &str, raw: &str) -> std::result::Result<DetectPage, String> {
    let snapshot: crate::site_generic::GenericSnapshot = serde_json::from_str(raw)
        .map_err(|e| format!("页面识别结果解析失败: {e}；原文: {}", clip(raw, 240)))?;
    Ok(from_snapshot(url, &snapshot))
}

/// 去掉选项自带的编号字母
///
/// 页面上的选项文本通常是「A I want 3 pieces…」「B. 哈希表」这种形状，而题面上
/// 我们已经按位置补了 A/B/C 前缀，不摘掉就会出现「A. A I want …」，模型会跟着抄坏。
fn strip_letter(text: &str) -> String {
    let t = text.trim();
    let mut it = t.chars();
    match it.next() {
        Some(c) if c.is_ascii_uppercase() && c <= 'H' => {
            let rest = it.as_str();
            // 必须是「字母 + 分隔符/空白」，否则会把「C++」「A股」这类正文吃掉
            match rest.chars().next() {
                Some(n) if n.is_whitespace() || matches!(n, '.' | ':' | '：' | '、' | ')' | '）' | '．') => {}
                _ => return t.to_string(),
            }
            let body = rest.trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, '.' | ':' | '：' | '、' | ')' | '）' | '．')
            });
            if !body.is_empty() && body.len() < t.len() {
                body.to_string()
            } else {
                t.to_string()
            }
        }
        _ => t.to_string(),
    }
}

/// 题干里的「多选」语言线索
///
/// 有的页面（真机：博思认证页 `ims.rencaiya.vip`）既不写题型标签，也没有单选/多选
/// 的控件形状（清一色 `div`），**只有题干问法**能说明它要多选：`以下叙述正确的有`、
/// `正确的包括`、`不定项`。漏判的代价不是「答案差一点」，而是模型按多选答出 `ABC`
/// 后被「单选只能一个」判成歧义、整题跳过——比答错更难用。
///
/// 只认明确的多选问法：单选的「正确的是？」「以下哪个正确」一律不命中。
pub fn stem_says_multi(stem: &str) -> bool {
    let s: String = stem.chars().filter(|c| !c.is_whitespace()).collect();
    if s.is_empty() {
        return false;
    }
    const HARD: [&str; 6] = ["多选题", "多项选择", "不定项", "可多选", "可以多选", "选出所有"];
    if HARD.iter().any(|k| s.contains(k)) {
        return true;
    }
    // 「哪些 / 哪几」在中文题干里几乎只用于多选：「下列哪些选项是函数声明？」
    // 真机事故：页面顶部写着「多选题 (1/5)」，但标签在题块之外，探针拿不到；
    // 题干问「哪些」，模型答 AB，被「单选只能一个」判成歧义整题跳过。
    if s.contains("哪些") || s.contains("哪几") {
        return true;
    }
    // 「正确的有」「正确的包括」「正确的选项有」：单选几乎不这么问
    if [
        "正确的有",
        "正确的是有",
        "正确的包括",
        "正确的选项有",
        "正确的有哪些",
        "正确的有哪几项",
    ]
    .iter()
    .any(|k| s.contains(k))
    {
        return true;
    }
    // 以「有 / 有哪些」收尾且问的是对错：「以下关于 exit 函数的说法正确的有？」
    let tail = s.trim_end_matches(['？', '?', '。', '.', '：', ':', '；', ';']);
    if tail.ends_with("包括") {
        return true;
    }
    (tail.ends_with('有') || tail.ends_with("有哪些") || tail.ends_with("有哪几项"))
        && [
            "正确", "符合", "属于", "包括", "叙述", "说法", "描述", "选项",
        ]
        .iter()
        .any(|k| s.contains(k))
}

/// 快照 → 答题视图
pub fn from_snapshot(url: &str, snap: &crate::site_generic::GenericSnapshot) -> DetectPage {
    let questions: Vec<PageQuestion> = snap
        .blocks
        .iter()
        .map(|block| {
            let options: Vec<String> = block.options.iter().map(|o| strip_letter(&o.text)).collect();
            let option_refs: Vec<String> = block.options.iter().map(|o| o.node.clone()).collect();
            let option_values: Vec<String> = block
                .options
                .iter()
                .map(|o| {
                    if o.value.is_empty() {
                        String::new()
                    } else {
                        o.value.clone()
                    }
                })
                .collect();
            let option_input_refs: Vec<String> = block
                .options
                .iter()
                .map(|o| o.input_ref.clone())
                .collect();
            let answered: Vec<usize> = block
                .options
                .iter()
                .enumerate()
                .filter(|(_, o)| o.checked)
                .map(|(i, _)| i)
                .collect();
            let mut kind = normal_kind(&block.kind, &block.type_hint);
            // 页面没写题型标签时，题干问法是第二线索：把「以下叙述正确的有」
            // 当单选，模型答 ABC 会被判成歧义、整题跳过。
            // 判断题只有「对/错」两项，不参与这条改写。
            if matches!(kind.as_str(), "choice" | "judge")
                && options.len() >= 3
                && stem_says_multi(&block.stem)
            {
                kind = "multiple".to_string();
            }
            PageQuestion {
                index: block.index.to_string(),
                visible: block.visible,
                qid: block.qid.clone(),
                stem: block.stem.clone(),
                kind,
                options,
                option_values,
                answered,
                // 结构识别数不出一题几个空：按单空处理，避免多空严格校验误报歧义
                blanks: 1,
                editor: String::new(),
                attachments: Vec::new(),
                images: block.images.clone(),
                option_images: block.options.iter().map(|o| o.images.clone()).collect(),
                code: block.code.clone(),
                code_lang: block.lang.clone(),
                block_ref: block.node.clone(),
                option_refs,
                option_input_refs,
                control_ref: block.control_ref.clone(),
                upload_ref: block.upload_ref.clone(),
                upload_hint: block.upload_hint.clone(),
                confidence: if block.confidence.is_empty() {
                    "medium".to_string()
                } else {
                    block.confidence.clone()
                },
                source: block.source.clone(),
                // 主文档识别：题目不在任何子框架里
                frame: String::new(),
            }
        })
        .collect();

    let mode = if questions.len() > 1 {
        PageMode::Multi
    } else {
        PageMode::Single
    };
    let (next_ref, next_text) = pick_next(&snap.nodes);

    DetectPage {
        url: if url.is_empty() {
            snap.url.clone()
        } else {
            url.to_string()
        },
        title: snap.title.clone(),
        course: snap.course.clone(),
        mode,
        questions,
        next_ref,
        next_text,
        fingerprint: snap.fingerprint.clone(),
        warnings: snap.warnings.clone(),
    }
}

/// 题型归一：识别器给的名字直接就是答题链路用的名字，只兜住不认识的
///
/// 页面自己写的题型标签优先级最高：纯 div 选项长得都一样，靠控件形状分不出
/// 单选和多选。分错的代价不是「答案差一点」，而是多选按单选作答时模型给出
/// `ACD` 被判定成歧义、整题跳过。
fn normal_kind(kind: &str, hint: &str) -> String {
    let by_hint = match hint.trim() {
        h if h.contains("不定项") || h.contains("多选") => Some("multiple"),
        h if h.contains("判断") => Some("judge"),
        h if h.contains("填空") => Some("blank"),
        h if h.contains("简答") || h.contains("问答") || h.contains("论述") || h.contains("名词解释") => {
            Some("editor")
        }
        h if h.contains("编程") => Some("code"),
        h if h.contains("单选") => Some("choice"),
        _ => None,
    };
    // 只有「选择类」的覆盖是无条件可信的；标签说填空/简答但页面上确有一个
    // 选项组的，仍按选项组作答（有些站把「不定项」写错成「填空题」）
    match (by_hint, kind) {
        (Some(h), "choice" | "multiple" | "judge") => h.to_string(),
        (_, "choice" | "multiple" | "judge" | "input" | "editor" | "code") => kind.to_string(),
        (Some(h), _) => h.to_string(),
        _ => "unknown".to_string(),
    }
}

/// 翻页候选词：只认「往前走」，提交类一律不碰
const NEXT_HINTS: &[&str] = &[
    "下一题", "下一问", "下一个", "下一道", "后一题", "继续", "next", ">" , "»",
];

/// 从能力清单里挑翻页按钮
///
/// 宁可挑不到（`Single` 就只答当前这一题），也不能挑到提交：交卷不可回滚。
fn pick_next(nodes: &[crate::site_generic::GenericNode]) -> (String, String) {
    for node in nodes {
        if node.cap != "action" || node.submit_like {
            continue;
        }
        let text = node.text.trim().to_lowercase();
        if text.is_empty() {
            continue;
        }
        if NEXT_HINTS.iter().any(|hint| text.contains(hint)) {
            return (node.node.clone(), node.text.clone());
        }
    }
    (String::new(), String::new())
}

fn clip(text: &str, max: usize) -> String {
    let mut out = text.trim().to_string();
    if out.chars().count() > max {
        out = out.chars().take(max).collect::<String>() + "…";
    }
    out
}

fn js_str(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

/// 所有可写脚本共用的前缀：跨 iframe / shadow root 找元素
///
/// ref 是在识别时打在某个 document 里的，写回时必须把所有同源根都翻一遍——
/// 只查主文档会让「题在 iframe 里」的页面永远写不进去。
const PRELUDE: &str = r#"
  var REF_ATTR = "data-qq-ref";
  function norm(s) { return String(s == null ? "" : s).replace(/\u00a0/g, " ").replace(/\s+/g, " ").trim(); }
  function roots() {
    var list = [document], queue = [document];
    for (var q = 0; q < queue.length && q < 40; q++) {
      var doc = queue[q], all;
      try { all = doc.querySelectorAll("*"); } catch (e) { continue; }
      for (var i = 0; i < all.length && i < 20000; i++) {
        var el = all[i];
        if (el.shadowRoot) { list.push(el.shadowRoot); queue.push(el.shadowRoot); }
        if (el.tagName && String(el.tagName).toLowerCase() === "iframe") {
          var inner = null;
          try { inner = el.contentDocument; } catch (e) { inner = null; }
          if (inner) { list.push(inner); queue.push(inner); }
        }
      }
    }
    return list;
  }
  function byRef(ref) {
    if (!ref) return null;
    var rs = roots();
    for (var i = 0; i < rs.length; i++) {
      var el = null;
      try { el = rs[i].querySelector("[" + REF_ATTR + "=\"" + ref + "\"]"); } catch (e) { el = null; }
      if (el) return el;
    }
    return null;
  }
  // React / Vue 受控组件在元素上挂了 value tracker，直接改 value 会被判定「没变」，
  // onChange 不触发、提交时还是空。必须走原型上的原生 setter 绕过 tracker。
  function setField(box, value) {
    if (!box) return false;
    var proto = null;
    if (typeof HTMLTextAreaElement !== "undefined" && box instanceof HTMLTextAreaElement) proto = HTMLTextAreaElement.prototype;
    else if (typeof HTMLInputElement !== "undefined" && box instanceof HTMLInputElement) proto = HTMLInputElement.prototype;
    if (proto) {
      var desc = Object.getOwnPropertyDescriptor(proto, "value");
      if (desc && desc.set) { try { desc.set.call(box, value); } catch (e) {} }
      else { try { box.value = value; } catch (e) {} }
    } else {
      try { box.textContent = value; } catch (e) {}
    }
    try { box.dispatchEvent(new Event("input", { bubbles: true })); } catch (e) {}
    try { box.dispatchEvent(new Event("change", { bubbles: true })); } catch (e) {}
    try { box.dispatchEvent(new Event("blur", { bubbles: false })); } catch (e) {}
    return true;
  }
  function setRichText(box, value) {
    if (!box) return false;
    // 富文本可能在 iframe 子文档里（UEditor 的正文就是一个 javascript: 壳页面）：
    // Range/Selection/execCommand 必须用它自己那份 document 和 window，
    // 用主文档的会把插入位置算到父页面上，正文落进编辑器外面。
    var doc = box.ownerDocument || document;
    var win = doc.defaultView || window;
    try { box.focus(); } catch (e) {}
    try {
      var range = doc.createRange();
      range.selectNodeContents(box);
      var sel = win.getSelection ? win.getSelection() : null;
      if (sel) { sel.removeAllRanges(); sel.addRange(range); }
    } catch (e) {}
    var ok = false;
    try { ok = doc.execCommand("insertText", false, value); } catch (e) { ok = false; }
    if (!ok) { try { box.innerHTML = String(value).replace(/\n/g, "<br>"); } catch (e) {} }
    try { box.dispatchEvent(new Event("input", { bubbles: true })); } catch (e) {}
    try { box.dispatchEvent(new Event("change", { bubbles: true })); } catch (e) {}
    return true;
  }
  // 学习通系（exam-ans / mooc2 那一族）把「已选中」只写在选项的 `check_answer`
  // 类上，容器既不设 aria-checked 也没有原生 radio，真值同步写进隐藏域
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
    try { if (el.checked === true) return true; } catch (e) {}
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
      if (cls.trim() && /(^|[\s_-])(active|selected|checked|current|cur|chosen|on|highlight)([\s_-]|$)/i.test(cls)) return true;
    }
    var inner = [];
    try { inner = el.querySelectorAll("[class]"); } catch (e) { inner = []; }
    for (var i = 0; i < inner.length && i < 8; i++) {
      var c2 = "";
      try { c2 = " " + (inner[i].getAttribute("class") || "") + " "; } catch (e) {}
      if (c2.trim() && /(^|[\s_-])(active|selected|checked|current|cur|chosen|on|highlight)([\s_-]|$)/i.test(c2)) return true;
    }
    return false;
  }
"#;

/// 读取页面当前的代码运行结果（人才呀等在线编程页）
///
/// 页面把 `debugCode` 的结果放在 `.result-status`（「执行成功 / 编译错误 / 执行失败」）
/// 和它旁边的输出块里。重做同一题时先把这段带进题干，模型才知道上次错在哪；
/// 找不到结果面板就返回空，不干扰正常作答。
pub fn code_result_js() -> String {
    r#"(function () {
  function textOf(el) { return el ? String(el.innerText || el.textContent || "").trim() : ""; }
  function visible(el) {
    try {
      var s = getComputedStyle(el);
      if (!s || s.display === "none" || s.visibility === "hidden" || Number(s.opacity) === 0) return false;
      var r = el.getBoundingClientRect();
      return r.width > 0 && r.height > 0;
    } catch (e) { return false; }
  }
  var status = null;
  try { status = document.querySelector(".result-status"); } catch (e) {}
  if (status && visible(status)) {
    var box = status.parentElement || status;
    return { status: textOf(status).slice(0, 120), text: textOf(box).slice(0, 3000) };
  }
  // 通用兜底：结果 / 控制台 / 输出 / 错误面板
  var nodes = [];
  try {
    nodes = document.querySelectorAll("[class*='result' i],[class*='console' i],[class*='output' i],[class*='error' i],[class*='judge' i]");
  } catch (e) {}
  var best = "", bestLen = 0;
  for (var i = 0; i < nodes.length; i++) {
    var el = nodes[i];
    if (!visible(el)) continue;
    var t = textOf(el);
    if (t.length < 4 || t.length > 3000) continue;
    if (t === "暂无运行结果" || t === "运行中...") continue;
    if (t.length > bestLen) { best = t; bestLen = t.length; }
  }
  return { status: "", text: best.slice(0, 3000) };
})()"#
        .to_string()
}

/// 点一个选项（`ref` 是识别时给出的可选元素）
///
/// 三条路按顺序兜：原生控件 → 它外面的 label（很多站把 input 设成 `display:none`，
/// 直接 click 无效）→ 元素自己。
///
/// 只做**一次**激活，不补鼠标事件、不重试：`checked` 是点击后同步读到的，
/// 自定义组件（React 受控）在这一刻还没重渲染，读到 false 是常态，拿它当
/// 「没点上」的证据去补点，等于把选项点了两遍。真正的判据在
/// `cmd_rencaiya::write_choices` 里——停一帧后整页回读，按集合比对。
pub fn click_js(option_ref: &str) -> String {
    format!(
        r#"(function () {{
{PRELUDE}
  var el = byRef({ref_lit});
  if (!el) return {{ ok: false, error: "这个选项已经不在页面上了（页面可能重新渲染过）" }};
  // 可见但在视口外的选项先滚进来：虚拟滚动会把远处节点标记成 0 尺寸
  try {{ el.scrollIntoView({{ block: "center", inline: "nearest" }}); }} catch (e) {{}}
  var tag = el.tagName ? String(el.tagName).toLowerCase() : "";
  var native = null;
  if (tag === "input") {{
    var t = String(el.type || "").toLowerCase();
    if (t === "radio" || t === "checkbox") native = el;
  }}
  if (!native && el.querySelector) {{
    try {{ native = el.querySelector('input[type=radio],input[type=checkbox]'); }} catch (e) {{ native = null; }}
  }}
  var clicked = "node";
  if (native) {{
    try {{ native.click(); }} catch (e) {{}}
    clicked = "native";
    if (!native.checked) {{
      var label = null;
      try {{ label = native.closest ? native.closest("label") : null; }} catch (e) {{ label = null; }}
      if (!label && native.id) {{
        var doc = native.ownerDocument || document;
        try {{ label = doc.querySelector('label[for="' + native.id + '"]'); }} catch (e) {{ label = null; }}
      }}
      if (label) {{ try {{ label.click(); clicked = "label"; }} catch (e) {{}} }}
    }}
  }} else {{
    try {{ el.click(); }} catch (e) {{}}
    // 只发一次激活。再补一轮 mousedown/mouseup 会让组件把它当成第二次点击：
    // 多选题里表现为「后点的把先点的顶掉」，而且这类组件常在几百毫秒内防抖动，
    // 连续点击里只有第一下算数。选中与否交给调用方停一帧后回读。
  }}
  var checked = native ? !!native.checked : stateOf(el);
  var value = native ? String(native.value == null ? "" : native.value) : "";
  return {{ ok: true, clicked: clicked, checked: checked, value: value }};
}})()"#,
        ref_lit = js_str(option_ref)
    )
}

/// 往这一题的所有输入框里写答案
///
/// 多空题按换行拆段；单空整段写入（与旧模板一致，避免把正文按行拆散）。
pub fn set_fields_js(block_ref: &str, text: &str) -> String {
    format!(
        r#"(function () {{
{PRELUDE}
  var block = byRef({block_lit});
  if (!block) return {{ ok: false, error: "题块已不存在（页面可能重新渲染过）" }};
  var all = [];
  try {{ all = block.querySelectorAll('input,textarea,[contenteditable="true"],[contenteditable=""]'); }} catch (e) {{ all = []; }}
  var boxes = [];
  // 写进隐藏域/文件域等于没写：这些类型一律跳过
  var SKIP = {{ hidden: 1, radio: 1, checkbox: 1, file: 1, submit: 1, button: 1, image: 1, reset: 1, range: 1, color: 1 }};
  for (var i = 0; i < all.length; i++) {{
    var el = all[i];
    var tag = el.tagName ? String(el.tagName).toLowerCase() : "";
    var ce = null;
    try {{ ce = el.getAttribute("contenteditable"); }} catch (e) {{ ce = null; }}
    if (ce !== null && ce !== "false") {{ boxes.push({{ el: el, rich: true }}); continue; }}
    if (tag === "input") {{
      var type = String(el.type || "text").toLowerCase();
      if (SKIP[type]) continue;
      boxes.push({{ el: el, rich: false }});
      continue;
    }}
    if (tag === "textarea") boxes.push({{ el: el, rich: false }});
  }}
  if (boxes.length === 0) return {{ ok: false, error: "这一题没有可写的输入框" }};
  var parts = String({text_lit} == null ? "" : {text_lit}).split("\n");
  var count = boxes.length === 1 ? 1 : Math.min(boxes.length, parts.length);
  for (var q = 0; q < count; q++) {{
    var value = boxes.length === 1 ? String({text_lit}) : parts[q];
    if (boxes[q].rich) setRichText(boxes[q].el, value); else setField(boxes[q].el, value);
  }}
  return {{ ok: true, count: count }};
}})()"#,
        block_lit = js_str(block_ref),
        text_lit = js_str(text)
    )
}

/// 写简答正文：UEditor → textarea → contenteditable，逐级兜
///
/// UEditor 必须在 textarea 上取实例（`UE.getEditor(id)`）并 `sync()`，
/// 否则页面提交时读到的还是空的；text 在这里是 HTML（富文本）。
pub fn set_prose_js(block_ref: &str, text: &str) -> String {
    format!(
        r#"(function () {{
{PRELUDE}
  var block = byRef({block_lit});
  if (!block) return {{ ok: false, error: "题块已不存在（页面可能重新渲染过）" }};
  var area = null, list = [];
  try {{ list = block.querySelectorAll("textarea"); }} catch (e) {{ list = []; }}
  for (var i = 0; i < list.length; i++) {{ if (list[i].id) {{ area = list[i]; break; }} }}
  if (!area && list.length > 0) area = list[0];
  var ue = window.UE;
  if (area && area.id && ue && typeof ue.getEditor === "function") {{
    var ed = null;
    try {{ ed = ue.getEditor(area.id); }} catch (e) {{ ed = null; }}
    if (ed && typeof ed.setContent === "function") {{
      try {{ ed.setContent(String({text_lit} || "")); }} catch (e) {{}}
      try {{ if (typeof ed.sync === "function") ed.sync(); }} catch (e) {{}}
      return {{ ok: true, via: "ueditor", editor: area.id }};
    }}
  }}
  if (area) {{
    setField(area, String({text_lit} || ""));
    return {{ ok: true, via: "textarea", editor: area.id || "" }};
  }}
  var ce = null;
  try {{ ce = block.querySelector('[contenteditable="true"],[contenteditable=""]'); }} catch (e) {{ ce = null; }}
  if (ce) {{ setRichText(ce, String({text_lit} || "")); return {{ ok: true, via: "contenteditable" }}; }}
  // 学习通这类页面的正文在 iframe 子文档里（UEditor 的 javascript: 壳，body 可编辑）。
  // 拿不到 UE 实例时直接写 body：跨文档的 contenteditable 在父文档 querySelector 里找不到。
  var frames = [];
  try {{ frames = block.querySelectorAll("iframe"); }} catch (e) {{ frames = []; }}
  for (var fi = 0; fi < frames.length; fi++) {{
    var bd = null;
    try {{ bd = frames[fi].contentDocument ? frames[fi].contentDocument.body : null; }} catch (e) {{ bd = null; }}
    if (!bd) continue;
    var ed2 = null;
    try {{ ed2 = bd.getAttribute("contenteditable"); }} catch (e) {{ ed2 = null; }}
    if (ed2 === null || String(ed2).toLowerCase() === "false") continue;
    setRichText(bd, String({text_lit} || ""));
    return {{ ok: true, via: "iframe-contenteditable", frame: fi }};
  }}
  return {{ ok: false, error: "这一题没有可写的文本框" }};
}})()"#,
        block_lit = js_str(block_ref),
        text_lit = js_str(text)
    )
}

/// 写代码：CodeMirror / Monaco / Ace 按容器特征分派，都没有就退回可编辑区
///
/// 只写不跑：运行与交卷都留给用户。写失败必须报错——代码没进编辑器，
/// 用户看到的还是模板，交上去就是错的。
pub fn set_code_js(block_ref: &str, code: &str) -> String {
    format!(
        r#"(function () {{
{PRELUDE}
  var block = byRef({block_lit});
  if (!block) return {{ ok: false, error: "题块已不存在（页面可能重新渲染过）" }};
  var host = null;
  try {{ host = block.querySelector(".monaco-editor,.CodeMirror,.cm-editor,.ace_editor"); }} catch (e) {{ host = null; }}
  if (!host && block.classList) {{
    var cls = " " + (block.getAttribute("class") || "") + " ";
    if (/monaco-editor|CodeMirror|cm-editor|ace_editor/.test(cls)) host = block;
  }}
  var text = String({code_lit} || "");
  // CodeMirror 5：实例挂在容器节点上
  var cmHost = host;
  if (cmHost) {{
    var cm = cmHost.CodeMirror || (cmHost.querySelector ? (function () {{
      var inner = null;
      try {{ inner = cmHost.querySelector(".CodeMirror"); }} catch (e) {{ inner = null; }}
      return inner && inner.CodeMirror ? inner.CodeMirror : null;
    }})() : null);
    if (cm && typeof cm.setValue === "function") {{
      cm.setValue(text);
      try {{ if (typeof cm.save === "function") cm.save(); }} catch (e) {{}}
      try {{ if (typeof cm.refresh === "function") cm.refresh(); }} catch (e) {{}}
      return {{ ok: true, via: "codemirror", chars: text.length }};
    }}
  }}
  // Ace：ace.edit(容器) 拿实例
  if (host && window.ace && typeof window.ace.edit === "function") {{
    try {{
      var aceEditor = window.ace.edit(host);
      if (aceEditor && typeof aceEditor.setValue === "function") {{
        aceEditor.setValue(text);
        return {{ ok: true, via: "ace", chars: text.length }};
      }}
    }} catch (e) {{}}
  }}
  // Monaco：实例不在 DOM 上，只能经页面暴露的 window.monaco 拿编辑器；
  // 先挑「DOM 节点就是这一题」的那个（力扣的题面编辑器和测试用例框并存），
  // 匹配不到再退回「页面上最长的一个 model」
  var monaco = window.monaco;
  if (monaco && monaco.editor) {{
    var eds = [];
    try {{
      if (typeof monaco.editor.getEditors === "function") eds = monaco.editor.getEditors() || [];
    }} catch (e0) {{ eds = []; }}
    for (var ei = 0; ei < eds.length; ei++) {{
      var dom = null;
      try {{ dom = typeof eds[ei].getDomNode === "function" ? eds[ei].getDomNode() : null; }} catch (e1) {{ dom = null; }}
      if (!dom || !block) continue;
      if (dom !== block && !dom.contains(block) && !block.contains(dom)) continue;
      var mm = null;
      try {{ mm = eds[ei].getModel(); }} catch (e2) {{ mm = null; }}
      if (mm && typeof mm.setValue === "function") {{
        mm.setValue(text);
        return {{ ok: true, via: "monaco-editor", chars: text.length }};
      }}
    }}
    if (typeof monaco.editor.getModels === "function") {{
      var models = monaco.editor.getModels();
      if (models && models.length > 0) {{
        var target = models[0];
        for (var i = 1; i < models.length; i++) {{
          var cur = typeof models[i].getValue === "function" ? String(models[i].getValue() || "") : "";
          var keep = typeof target.getValue === "function" ? String(target.getValue() || "") : "";
          if (cur.length > keep.length) target = models[i];
        }}
        if (target && typeof target.setValue === "function") {{
          target.setValue(text);
          return {{ ok: true, via: "monaco", chars: text.length }};
        }}
      }}
    }}
  }}
  var ce = null;
  try {{ ce = block.querySelector('[contenteditable="true"],[contenteditable=""]'); }} catch (e) {{ ce = null; }}
  if (ce) {{ setRichText(ce, text); return {{ ok: true, via: "contenteditable", chars: text.length }}; }}
  return {{ ok: false, error: "这一题没有可写的代码编辑器" }};
}})()"#,
        block_lit = js_str(block_ref),
        code_lit = js_str(code)
    )
}

/// 上传状态机的前半段：在页面里建一个状态对象（文件元信息 + 分片容器）
///
/// 为什么要拆成「建状态 → 灌分片 → 启动 → 轮询」四步：
/// `page_eval` 是一次 `ExecuteScript`，同步返回、10 秒硬超时，一个 863 KB 的
/// Word 转成 base64 是 ~1.15 MB 的字符串，塞进单个脚本既慢又没有进度可看。
/// 分片灌进去之后，脚本本体只负责跑状态机、把结果写进状态对象，Rust 侧轮询。
pub fn upload_seed_js(token: &str, block_ref: &str, upload_ref: &str, files: &[(&str, &str)]) -> String {
    let items: Vec<String> = files
        .iter()
        .map(|(name, mime)| {
            format!(
                "{{ name: {}, mime: {}, chunks: [] }}",
                js_str(name),
                js_str(mime)
            )
        })
        .collect();
    format!(
        r#"(function () {{
  var ST = window.__qqUpload || (window.__qqUpload = {{}});
  var S = ST[{token_lit}] = {{
    token: {token_lit},
    block_ref: {block_lit},
    upload_ref: {upload_lit},
    names: {names_lit},
    files: [{items}],
    done: false, ok: false, error: "", running: false,
    uploaded: 0, assigned: 0, inputs: 0, hit: [],
    driver: [], trace: [], chunks: 0
  }};
  return {{ ok: true, files: S.files.length }};
}})()"#,
        token_lit = js_str(token),
        block_lit = js_str(block_ref),
        upload_lit = js_str(upload_ref),
        names_lit = js_str(
            &files
                .iter()
                .map(|(name, _)| *name)
                .collect::<Vec<_>>()
                .join("\u{1}")
        ),
        items = items.join(", ")
    )
}

/// 灌一片 base64（`index` 是第几个文件）
pub fn upload_chunk_js(token: &str, index: usize, b64: &str) -> String {
    format!(
        r#"(function () {{
  var S = (window.__qqUpload || {{}})[{token_lit}];
  if (!S) return {{ ok: false, error: "上传状态丢失" }};
  var f = S.files[{index}];
  if (!f) return {{ ok: false, error: "文件下标越界" }};
  f.chunks.push({chunk_lit});
  S.chunks++;
  return {{ ok: true, chunks: f.chunks.length }};
}})()"#,
        token_lit = js_str(token),
        index = index,
        chunk_lit = js_str(b64)
    )
}

/// 上传状态机的本体：点上传口 → 等 file input → 灌字节 → 点「开始上传 / 确认」→ 等卡片
///
/// 全程只认通用信号：`input[type=file]`、按钮上的「上传 / 确认」字样、题块里
/// 出现文件名。没有一处站点选择器，也没有一处「提交」。任何一步走不通都
/// 会把原因写进状态对象，由调用方如实报给用户——绝不静默当成功。
pub fn upload_start_js(token: &str) -> String {
    let body = UPLOAD_BODY.replace("@@TOKEN@@", &js_str(token));
    format!("(function () {{\n{PRELUDE}\n{body}\n}})()")
}

const UPLOAD_BODY: &str = r#"
  var S = (window.__qqUpload || {})[@@TOKEN@@];
  if (!S) return { ok: false, error: "上传状态没建起来" };
  if (S.running) return { ok: true, running: true };
  S.running = true;

  var TICK_MS = 250;
  var MAX_TICK = 480;          // 480 × 250ms ≈ 120s：一题交十几个附件、慢网传几 MB 的 Word 都要够
  var tick = 0;
  var phase = "anchor";
  var clicked = [];
  var timer = null;

  function attrOf(el, name) {
    try { return el && el.getAttribute ? (el.getAttribute(name) || "") : ""; } catch (e) { return ""; }
  }
  function textOf(el) {
    if (!el) return "";
    try { return norm(el.innerText == null ? el.textContent : el.innerText); } catch (e) { return ""; }
  }
  function clipOf(s, n) {
    s = norm(s);
    return s.length > n ? s.slice(0, n) : s;
  }
  function tagOf(el) { return el && el.tagName ? String(el.tagName).toLowerCase() : ""; }
  function typeOf(el) { return String((el && el.type) || "").toLowerCase(); }
  function note(t) {
    S.trace.push(clipOf(t, 40));
    if (S.trace.length > 16) S.trace.shift();
  }
  function finish(ok, err) {
    S.done = true;
    S.ok = !!ok;
    S.error = err || "";
    try { if (timer) clearInterval(timer); } catch (e) {}
  }
  function fileInputs(rs) {
    var out = [];
    for (var i = 0; i < rs.length; i++) {
      var list = null;
      try { list = rs[i].querySelectorAll("input[type=file]"); } catch (e) { list = null; }
      for (var j = 0; list && j < list.length; j++) out.push(list[j]);
    }
    return out;
  }
  // 只认「现在还开着的那个弹窗」里的文件框。
  // 同一个编辑器复用同一个上传弹窗、页面又不肯清队列（确认插入后 li 还留着），
  // 上一次传过的隐藏弹窗里照样有 input[type=file]；往那里塞文件会把旧文件
  // 一起带上（实测：传 1 个 111KB 的图，弹窗却显示「共2个，271.03K」= 旧的 159KB
  // docx + 这次的文件），随后确认插进去的就成了别人的附件。
  function liveFileInputs(rs) {
    var all = fileInputs(rs), live = [];
    for (var i = 0; i < all.length; i++) {
      if (openHost(all[i])) live.push(all[i]);
    }
    return live.length ? live : all;
  }
  function buildFiles() {
    var out = [];
    for (var i = 0; i < S.files.length; i++) {
      var f = S.files[i];
      var b64 = (f.chunks || []).join("");
      var bin = "";
      try { bin = atob(b64); } catch (e) { bin = ""; }
      var bytes = new Uint8Array(bin.length);
      for (var k = 0; k < bin.length; k++) bytes[k] = bin.charCodeAt(k);
      try {
        out.push(new File([bytes], f.name, { type: f.mime || "" }));
      } catch (e) {
        out.push(null);
      }
    }
    return out;
  }
  // 点击必须「只激活一次」：先补指针事件让组件自己的按下态生效，再走原生 click。
  // 连发两次 click 会把「点了才开」的弹窗又关上。
  function clickEl(el) {
    if (!el) return false;
    try { el.scrollIntoView({ block: "center" }); } catch (e) {}
    var doc = document;
    try { doc = el.ownerDocument || document; } catch (e) { doc = document; }
    var win = doc.defaultView || window;
    var types = ["pointerover", "pointerdown", "mousedown", "pointerup", "mouseup"];
    for (var i = 0; i < types.length; i++) {
      try {
        var ev;
        if (types[i].indexOf("pointer") === 0 && win.PointerEvent) {
          ev = new win.PointerEvent(types[i], { bubbles: true, cancelable: true, view: win });
        } else {
          ev = new win.MouseEvent(types[i], { bubbles: true, cancelable: true, view: win });
        }
        el.dispatchEvent(ev);
      } catch (e) {}
    }
    try { if (el.focus) el.focus(); } catch (e) {}
    try { el.click(); } catch (e) { return false; }
    return true;
  }
  // 合成事件点不动的情况：「组件把动作挂在登记表里的 UI 对象上，不挂在 DOM 监听器上」
  //
  // 实测 UEditor 的工具栏按钮就是这样：DOM 上只有 onmousedown/onmouseup 的内联状态
  // 代码，真正开弹窗的函数在 window.$EDITORUI["edui133"]._onClick 上；dispatchEvent
  // 一路打过去什么都开不出来（连 click 也是），必须调它登记的那个函数。
  // 这里只按「元素 id → 某个 $/_ 前缀的全局登记表 → 同名对象的点击函数」这一通用形状
  // 去找，不认任何具体站点、也不认具体库名。
  function registryClick(el) {
    var id = "";
    try { id = String(el.id || ""); } catch (e) { id = ""; }
    if (!id) return false;
    var fns = ["_onClick", "onclick", "click", "fireClick", "handleClick"];
    function callOn(obj) {
      if (!obj || typeof obj !== "object") return false;
      for (var i = 0; i < fns.length; i++) {
        var fn = null;
        try { fn = obj[fns[i]]; } catch (e) { fn = null; }
        if (typeof fn !== "function") continue;
        try {
          fn.call(obj, { type: "click", target: el, preventDefault: function () {}, stopPropagation: function () {} });
          return true;
        } catch (e) {}
      }
      return false;
    }
    var names = [];
    // 元素在 iframe 里时，它的登记表在那一层的 window 上，不是顶层
    var win = window;
    try { win = (el.ownerDocument && el.ownerDocument.defaultView) || window; } catch (e) { win = window; }
    try { for (var k in win) { if (/^[$_]/.test(k)) names.push(k); } } catch (e) {}
    for (var n = 0; n < names.length; n++) {
      var box = null;
      try { box = win[names[n]]; } catch (e) { box = null; }
      if (!box || typeof box !== "object") continue;
      var target = null;
      try { target = box[id]; } catch (e) { target = null; }
      if (!target) continue;
      if (callOn(target)) return true;
    }
    return false;
  }
  function put(input, files) {
    var dt = null;
    try { dt = new DataTransfer(); } catch (e) { dt = null; }
    if (!dt) { S.error = "页面不支持 DataTransfer"; return 0; }
    for (var i = 0; i < files.length; i++) {
      if (!files[i]) continue;
      try { dt.items.add(files[i]); } catch (e) {}
    }
    try { input.files = dt.files; } catch (e) {
      S.error = "文件框拒绝接收：" + String((e && e.message) || e);
      return 0;
    }
    try { input.dispatchEvent(new Event("input", { bubbles: true })); } catch (e) {}
    try { input.dispatchEvent(new Event("change", { bubbles: true })); } catch (e) {}
    var n = 0;
    try { n = input.files ? input.files.length : 0; } catch (e) { n = 0; }
    if (!n) S.error = "文件框里是空的（赋值被页面拦掉了）";
    return n;
  }
  // 一段 DOM 里的可见文字，连它自己那些同源 iframe 一起看（可指定往下钻几层）
  // 弹窗里的「共 1 个，1 个上传成功」就写在 iframe 里：只看外层 innerText，
  // 永远等不到成功信号，于是会抢在上传完成之前去点「确认」。
  function deepText(el, depth) {
    if (!el) return "";
    var out = "";
    try { out = textOf(el); } catch (e) { out = ""; }
    if (depth <= 0) return out;
    var ifs = null;
    try { ifs = el.querySelectorAll("iframe"); } catch (e) { ifs = null; }
    for (var i = 0; ifs && i < ifs.length && i < 8; i++) {
      var doc = null;
      try { doc = ifs[i].contentDocument; } catch (e) { doc = null; }
      if (!doc || !doc.body) continue;
      out += " " + deepText(doc.body, depth - 1);
    }
    return out;
  }
  function scopeText(el) { return deepText(el, 1); }
  // 在 root（连同它内部同源 iframe）里按选择器收元素
  function queryDeep(root, sel, depth, acc) {
    if (!root || depth < 0) return acc;
    var list = null;
    try { list = root.querySelectorAll(sel); } catch (e) { list = null; }
    for (var i = 0; list && i < list.length && i < 200; i++) acc.push(list[i]);
    if (depth <= 0) return acc;
    var ifs = null;
    try { ifs = root.querySelectorAll("iframe"); } catch (e) { ifs = null; }
    for (var j = 0; ifs && j < ifs.length && j < 8; j++) {
      var doc = null;
      try { doc = ifs[j].contentDocument; } catch (e) { doc = null; }
      if (!doc || !doc.body) continue;
      queryDeep(doc.body, sel, depth - 1, acc);
    }
    return acc;
  }
  // 这一批里到底有几个文件真的传完了
  //
  // 一题交多个附件时，页面是**一个一个**传的：「1 个上传成功」这种半程信号
  // 出现得比最后一个文件早得多，拿它当「可以点确认」的依据，就会在还有文件
  // 在飞的时点去点确认，弹窗关掉、编辑器里什么都没插进去——页面看着像成功，
  // 题块里却永远没有附件。所以这里按「成功标记数 >= 文件数」判定整批完成。
  function uploadProgress(box) {
    var doneN = 0;
    var seen = "";
    for (var b = 0; b < box.length && b < 8; b++) {
      var sc = box[b];
      var ok = [];
      try { ok = queryDeep(sc, ".success,.filelist .success,[class*=upload-success]", 2, []); } catch (e) { ok = []; }
      doneN = Math.max(doneN, ok.length);
      try { seen += " " + scopeText(sc); } catch (e) {}
      if (seen.length > 6000) break;
    }
    seen = norm(seen);
    var m = /(\d+)\s*个[^，,。;；]{0,8}上传成功/.exec(seen);
    if (m) doneN = Math.max(doneN, parseInt(m[1], 10) || 0);
    if (/全部上传成功|全部上传完毕|上传全部完成/.test(seen)) doneN = Math.max(doneN, S.names.length);
    S.progSeen = clipOf(seen.replace(/\s+/g, " "), 70);
    return doneN;
  }
  // 题块里的文字，连它自己那些同源 iframe 一起看
  // UEditor 的正文就在 iframe 里，插进去的附件卡片本身又是个 iframe：
  // 只读父文档 innerText 永远看不到，于是「附件其实传上去了」会被判成失败。
  function blockText(block) {
    if (!block) return "";
    return norm(deepText(block, 3));
  }
  // 附件卡片的痕迹：这类卡片往往是个空 iframe（文字全在属性里，innerText 是空串），
  // 所以除了读文字，还要把 filename / objectid / data 这类属性一起当证据捡起来。
  function marks(root, depth, acc) {
    if (!root || depth < 0) return acc;
    var sel = "[filename],[objectid],[data-objectid],[data],.attach,.attach-iframe,.dataName";
    var list = null;
    try { list = root.querySelectorAll(sel); } catch (e) { list = null; }
    for (var i = 0; list && i < list.length && i < 300; i++) {
      var n = list[i];
      acc.push(attrOf(n, "filename"), attrOf(n, "data"), attrOf(n, "objectid"), textOf(n));
    }
    if (depth <= 0) return acc;
    var ifs = null;
    try { ifs = root.querySelectorAll("iframe"); } catch (e) { ifs = null; }
    for (var j = 0; ifs && j < ifs.length && j < 8; j++) {
      var doc = null;
      try { doc = ifs[j].contentDocument; } catch (e) { doc = null; }
      if (!doc || !doc.body) continue;
      marks(doc.body, depth - 1, acc);
    }
    return acc;
  }
  // 题块里「像附件」的元素有多少个：卡片、附件 iframe、带文件名的链接、插图
  // 图片类的附件插进编辑器后是 `<img class="ans-ued-img" src=...>`——既没有文件名、
  // 也没有文字，只按文件名/文字判落地永远判不出来，所以还要数元素本身。
  function sig(block) {
    if (!block) return 0;
    var list = [];
    try {
      list = queryDeep(
        block,
        "iframe[filename],[filename],[objectid],[data-objectid],.attach,.attach-iframe,.dataName,img",
        3,
        [],
      );
    } catch (e) {
      list = [];
    }
    return list.length;
  }
  // 落地判据：题块里出现了我们传上去的文件名（编辑器插的卡片、或列表里的条目）
  // 只看题块，不看全页：上传弹窗自己也会显示文件名，全页匹配会把「没传上去」判成成功。
  function landed() {
    var block = null;
    try { block = byRef(S.block_ref); } catch (e) { block = null; }
    if (!block) { S.hit = []; return 0; }
    var txt = blockText(block);
    var ev = "";
    try { ev = norm(marks(block, 2, []).join(" ")); } catch (e) { ev = ""; }
    var strong = [], weak = [];
    for (var i = 0; i < S.names.length; i++) {
      var name = norm(S.names[i]);
      if (!name) continue;
      // 属性里的文件名（附件卡片、objectid 一类）算铁证
      if (ev.indexOf(name) >= 0) { strong.push(S.names[i]); continue; }
      var dec = "";
      try { dec = norm(decodeURIComponent(S.names[i])); } catch (e) { dec = ""; }
      if (dec && dec !== name && ev.indexOf(dec) >= 0) { strong.push(S.names[i]); continue; }
      // 只是文字里出现文件名：可能是「已选择 xxx.docx」这种还没传上去的提示，
      // 所以要等出现成功信号才认
      if (txt.indexOf(name) >= 0 || (dec && dec !== name && txt.indexOf(dec) >= 0)) weak.push(S.names[i]);
    }
    S.hit = strong.length ? strong : (S.sawSuccess ? weak : []);
    // 一个都对不上文件名时，再看题块里的附件元素是不是比开始前多——图片类附件
    // 插入后没有文件名可用，只能靠这个。基准是在点上传口之前量的，所以弹窗、
    // 队列这些页面自身的东西不会被算进来。
    if (!S.hit.length && typeof S.baseSig === "number") {
      var now = sig(block);
      if (now > S.baseSig) {
        S.sigHit = true;
        S.hit = S.names.slice();
        note("题块里多出 " + (now - S.baseSig) + " 个附件元素，按落地算");
      }
    }
    return S.hit.length;
  }
  // 候选容器：文件框往上十几层（弹窗本体）＋ 题块本身
  //
  // 不做全页扫描：一个页面一两万个元素，每 250ms 对每个元素取 innerText 会强制
  // 重排、直接把页面拖死；而且弹窗通常挂在 body 末尾，扫前 4000 个反而漏掉它。
  function containers(rs) {
    var out = [];
    function add(el) {
      if (!el || el.nodeType !== 1) return;
      if (out.indexOf(el) >= 0) return;
      out.push(el);
    }
    var ins = fileInputs(rs);
    for (var i = 0; i < ins.length; i++) {
      var up = ins[i];
      for (var d = 0; d < 12 && up; d++) { add(up); up = up.parentElement; }
      // 文件框常在弹窗的 iframe 里，「确认/取消」这类按钮却在外层文档的弹窗容器上：
      // 顺着 iframe 元素自己（window.frameElement）再往上走一遍，才能把弹窗按钮收进范围。
      var win = (ins[i] && ins[i].ownerDocument) ? ins[i].ownerDocument.defaultView : null;
      var host = null;
      try { host = win ? win.frameElement : null; } catch (e) { host = null; }
      for (var h = 0; h < 12 && host; h++) { add(host); host = host.parentElement; }
    }
    var block = null;
    try { block = byRef(S.block_ref); } catch (e) { block = null; }
    if (block) add(block);
    return out;
  }
  // 按钮所在的弹窗是不是正开着（跨 iframe 往上找宿主）
  // 上传弹窗里的按钮在弹窗自己的 iframe 里，模态打开时能点；弹窗关掉后同一批
  // 按钮还留在 DOM 里，只是整块 display:none。差别只在宿主那一层。
  function openHost(el) {
    var node = el, hops = 0;
    while (node && hops < 30) {
      hops++;
      var doc = node.ownerDocument || null;
      if (doc && node === doc.documentElement) {
        var f = null;
        try { f = doc.defaultView.frameElement; } catch (e) { f = null; }
        if (!f) return false;
        node = f;
        continue;
      }
      if (/\bdialog\b|edui-dialog/i.test(String(node.className || ""))) {
        var st = "";
        try { st = node.ownerDocument.defaultView.getComputedStyle(node).display; } catch (e) { st = ""; }
        return !!st && st !== "none";
      }
      node = node.parentElement;
    }
    return false;
  }
  // 按钮算不算「现在能点」：有 rects 就算；没 rects 但宿主弹窗开着也算
  // （里面可能被 state-* 类藏起来的小面板挡住，事件绑在元素自身上，照样能触发）。
  function shownBtn(el) {
    try { if (el.getClientRects().length) return true; } catch (e) {}
    return openHost(el);
  }
  // 从元素往上找「弹窗外壳」（跨 iframe）
  function nearestDialog(el) {
    var node = el, hops = 0;
    while (node && hops < 30) {
      hops++;
      var doc = node.ownerDocument || null;
      if (doc && node === doc.documentElement) {
        var f = null;
        try { f = doc.defaultView.frameElement; } catch (e) { f = null; }
        if (!f) return null;
        node = f;
        continue;
      }
      if (/\bdialog\b|edui-dialog/i.test(String(node.className || ""))) return node;
      node = node.parentElement;
    }
    return null;
  }
  // 弹窗队列里现在排着几个文件（WebUploader 每行一个 li，别的实现也多是列表行）。
  // 这个数是「交错文件」的唯一判据：队列里只要混着不是这一题的文件，
  // 点确认就会把它们一起插进编辑器——交到别的题上，或者重复。
  // 列表里的行只有「像排队中的文件」才算：文件名带扩展名、有进度/成功标记、或 id 是 WU_FILE_*。
  // 选文件用的占位行（里面裹着 file input / webuploader 选择按钮）不是排队文件，必须排除，
  // 否则「队列里有别人的文件」会天天误报，永远不敢点确认。
  function looksQueuedFile(li) {
    try {
      if (li.querySelector("input[type=file],.webuploader-pick,.webuploader-container")) return false;
    } catch (e) {}
    var txt = clipOf(textOf(li), 240);
    if (/\.(docx?|pdf|pptx?|xlsx?|png|jpe?g|gif|bmp|webp|zip|rar|7z|txt|csv|md|py|java|c|cpp|js|json|html|mp4|mp3|wav)\b/i.test(txt)) {
      return true;
    }
    try {
      if (li.querySelector("[class*=progress],.success,[class*=state-]")) return true;
    } catch (e) {}
    return /^WU_FILE/i.test(String(li.id || ""));
  }

  function queueRows(scope) {
    // 优先只看「文件列表」里的行；找不到这种列表才退回所有 li
    var rows = queryDeep(
      scope,
      "[class*=filelist] li,[class*=fileList] li,[id*=fileList] li,[class*=queue] li,li[id^=WU_FILE],li[class^=state-]",
      3,
      [],
    );
    if (!rows.length) rows = queryDeep(scope, "li", 3, []);
    var out = [];
    for (var i = 0; i < rows.length; i++) {
      var inner = false;
      for (var j = 0; j < rows.length; j++) {
        if (rows[j] !== rows[i] && rows[i].contains(rows[j])) { inner = true; break; }
      }
      if (inner) continue;
      if (!looksQueuedFile(rows[i])) continue;
      out.push(rows[i]);
    }
    return out;
  }
  // 关掉弹窗（点它自己的取消/关闭），用来清掉不属于这一次的残留
  function closeDialog(dlg) {
    if (!dlg) return false;
    var cands = queryDeep(dlg, "button,a,span,div,input[type=button]", 3, []);
    var want = /取消|关闭|cancel|close|^×$|^\s*x\s*$/i;
    for (var i = 0; i < cands.length; i++) {
      var el = cands[i];
      if (el.children && el.children.length > 1) continue;
      var label = clipOf(attrOf(el, "value") + " " + attrOf(el, "title") + " " + textOf(el), 16);
      if (!label || !want.test(label)) continue;
      clickEl(el);
      return true;
    }
    return false;
  }
  // 驱动按钮：「开始上传」优先，「确认/确定/插入」靠后（它们要等传完才有意义）
  function driverButtons(scope) {
    var rules = [
      { re: /开始上传|立即上传|上传文件|start\s*upload|begin\s*upload|^上传$|^\s*上传\s*$/i, score: 30 },
      { re: /确认|确定|confirm|^ok$|^\s*ok\s*$/i, score: 20 },
      { re: /插入|insert/i, score: 10 }
    ];
    var bad = /取消|关闭|删除|移除|cancel|close|remove|delete|清空|重置/i;
    var out = [];
    for (var i = 0; i < scope.length; i++) {
      var list = null;
      try {
        list = scope[i].querySelectorAll("button,a,span,div,input[type=button],input[type=submit],[role=button]");
      } catch (e) { list = null; }
      for (var j = 0; list && j < list.length && j < 1200; j++) {
        var el = list[j];
        if (el.children && el.children.length > 1) continue;
        // 只看真正看得见的按钮：页面上还躺着别的编辑器的隐藏弹窗，
        // 点它们的「确认」纯属添乱（有的还会把当前弹窗一起关掉）。
        if (!shownBtn(el)) continue;
        var label = clipOf(attrOf(el, "value") + " " + attrOf(el, "title") + " " + textOf(el), 24);
        if (!label || label.length > 24 || bad.test(label)) continue;
        var score = 0;
        for (var k = 0; k < rules.length; k++) {
          if (rules[k].re.test(label)) { score = rules[k].score; break; }
        }
        if (!score) continue;
        if (clicked.indexOf(el) >= 0) continue;
        out.push({ el: el, score: score, label: label });
      }
    }
    // 只留最内层：外层容器（按钮外壳）里含内层标签时，两个都会命中「确认」，
    // 连点外壳会把弹窗关掉、反而漏掉内层真正绑定事件的标签。
    var keep = [];
    for (var m = 0; m < out.length; m++) {
      var nested = false;
      for (var k2 = 0; k2 < out.length; k2++) {
        if (k2 === m) continue;
        if (out[k2].score <= out[m].score && out[m].el !== out[k2].el && out[m].el.contains(out[k2].el)) {
          nested = true;
          break;
        }
      }
      if (!nested) keep.push(out[m]);
    }
    out = keep;
    out.sort(function (a, b) { return b.score - a.score; });
    return out;
  }

  function step() {
    tick++;
    if (S.done) return;
    if (tick > MAX_TICK) { finish(false, S.error || "上传超时（" + Math.round(MAX_TICK * TICK_MS / 1000) + " 秒）"); return; }
    var rs = [];
    try { rs = roots(); } catch (e) { rs = [document]; }

    if (phase === "anchor") {
      var anchor = null;
      try { anchor = byRef(S.upload_ref); } catch (e) { anchor = null; }
      if (!anchor) { finish(false, "上传口已经不在页面上了"); return; }
      if (tagOf(anchor) === "input" && typeOf(anchor) === "file") {
        S.inputs = 1;
        phase = "put";
        return;
      }
      clickEl(anchor);
      note("点击上传口：" + clipOf(attrOf(anchor, "title") + " " + textOf(anchor), 12));
      phase = "wait";
      S.waited = tick;
      S.deepDone = false;
      // 每次开工都重新绑弹窗：不许沿用上一题（或上一次）的那个
      S.dlg = null;
      return;
    }

    if (phase === "wait") {
      var opened = liveFileInputs(rs);
      if (opened.length) {
        S.inputs = opened.length;
        // 认下这次要操作的那一个弹窗，后面所有查找都限制在它里面，
        // 免得摸到另一个题还开着的弹窗上（那就是把文件交到别的题去）。
        var host = null;
        try { host = nearestDialog(opened[0]); } catch (e) { host = null; }
        if (!host) {
          try { host = nearestDialog(byRef(S.upload_ref)); } catch (e) { host = null; }
        }
        S.dlg = host;
        phase = "put";
        return;
      }
      // 合成事件打不开的控件：等几拍没反应就改调页面登记的点击函数
      if (!S.deepDone && tick - S.waited >= 6) {
        S.deepDone = true;
        var again = null;
        try { again = byRef(S.upload_ref); } catch (e) { again = null; }
        if (again && registryClick(again)) note("合成点击无效，改用页面登记的点击函数");
      }
      if (tick - S.waited > 24) finish(false, "点了上传口，页面没有出现文件选择框");
      return;
    }

    if (phase === "put") {
      if (!S.built) S.built = buildFiles();
      // 只在本弹窗里找文件框（S.dlg 为空时才退回全页找裸输入框）
      var targets = S.dlg ? queryDeep(S.dlg, "input[type=file]", 3, []) : liveFileInputs(rs);
      var target = null;
      for (var t = 0; t < targets.length; t++) {
        if (typeOf(targets[t]) === "file") { target = targets[t]; break; }
      }
      if (!target) { finish(false, "页面上找不到文件选择框"); return; }
      // 队列里已经有别人的文件：先关掉重开一次，关不掉就如实收手。
      // 确认会把队列里**所有**文件一起插进编辑器，带着旧文件点下去就是交错。
      var rows = S.dlg ? queueRows(S.dlg) : [];
      var foreign = 0;
      for (var q = 0; q < rows.length; q++) {
        var qt = clipOf(textOf(rows[q]), 80);
        var mine = false;
        for (var nm = 0; nm < S.names.length; nm++) {
          if (qt.indexOf(S.names[nm]) >= 0) { mine = true; break; }
        }
        if (!mine) foreign++;
      }
      if (foreign > 0 && !S.reopened) {
        S.reopened = 1;
        note("上传弹窗里留着 " + foreign + " 个旧文件，先关掉重开");
        if (closeDialog(S.dlg)) { phase = "anchor"; return; }
      }
      if (foreign > 0) {
        S.foreign = foreign;
        note("队列里有 " + foreign + " 个不是这一次放进来的文件");
      }
      if (!put(target, S.built)) { finish(false, S.error || "文件没能放进选择框"); return; }
      S.assigned = S.names.length;
      note("文件已放进选择框：" + S.assigned + " 个" + (foreign > 0 ? "（队列另混着 " + foreign + " 个旧文件）" : ""));
      phase = "drive";
      S.driveAt = tick;
      return;
    }

    if (phase === "drive") {
      var gotNow = landed();
      if (gotNow > 0) { S.uploaded = gotNow; finish(true, ""); return; }
      // 队列里混着别人的文件 → 绝不点确认：点下去这些文件会一起被插进编辑器，
      // 于是「这一题」交上去的其实是别的题的文件。宁可这一题报失败。
      if ((S.foreign || 0) > 0) {
        finish(
          false,
          "上传弹窗里混着 " + S.foreign + " 个不是这一题的文件（清不掉），为避免把它们一起交到这一题，没有点确认",
        );
        return;
      }
      // 弹窗已经关掉（文件框都没了）却还是没落地：早点如实说，别让用户干等 40 秒
      if (!liveFileInputs(rs).length && (tick - S.driveAt) > 8) {
        finish(false, "上传弹窗关掉了，但题块里没有出现附件（确认没点进去）");
        return;
      }
      var box = S.dlg ? [S.dlg] : containers(rs);
      if (tick % 2 === 0) {
        S.okCount = uploadProgress(box);
        // 有的页面（同一个编辑器反复开弹窗）不会清空上一次的队列，
        // `.success` 里还留着上一轮传过的文件。所以按「开工前的成功数」算增量。
        S.okDone = Math.max(0, (S.okCount || 0) - (S.baseOk || 0));
        S.sawSuccess = S.names.length > 0 && S.okDone >= S.names.length;
      }
      // 「确认/插入」这类按钮必须等**整批**都传完再点：抢跑会把弹窗关掉、
      // 什么都没插进去。单文件时整批=一个，和多文件走同一条判据。
      var ready = S.names.length > 0 && (S.okDone || 0) >= S.names.length;
      var cands = driverButtons(box);
      for (var c = 0; c < cands.length; c++) {
        if (cands[c].score < 30 && !ready) continue;
        clicked.push(cands[c].el);
        S.driver.push(cands[c].label);
        if (cands[c].score >= 30) {
          // 记一次「开始上传」时的按钮状态：有的页面把按钮做成 state-* + disabled
          // 两套类名，状态机短路后 disabled 会一直留着，按钮点了等于没点。
          try {
            S.startCls = String(cands[c].el.className || "");
          } catch (e) {}
          S.startAt = tick;
          note("点开始上传，按钮 " + clipOf(S.startCls, 30));
        }
        clickEl(cands[c].el);
        return;
      }
      // 点过「开始上传」但进度一直不动：把按钮上的 disabled 类摘掉再点一次
      // （页面自己的 setState 有 `if (val != state)` 短路，状态早就是 ready 时
      // 那个 disabled 永远没人摘，按钮就成了死键）。只动这一个状态类，不动别的。
      if (S.startAt && S.driver.length <= 3 && tick - (S.startAt || 0) > 16) {
        var lastStart = clicked[clicked.length - 1];
        if (lastStart && /disabled/.test(String(lastStart.className || ""))) {
          try {
            lastStart.className = String(lastStart.className).replace(/\bdisabled\b/g, "").trim();
          } catch (e) {}
          note("按钮还是 disabled，摘掉状态类再点");
          S.startAt = tick;
          S.driver.push("重试开始上传");
          clickEl(lastStart);
          return;
        }
      }
      // 弹窗里的按钮同样可能只认登记表的点击函数（UEditor 的弹窗按钮就是），
      // 点过一轮还没进展就对这些按钮补一次深点击，每个按钮只补一次。
      if (tick - S.driveAt > 10) {
        if (!S.deepTried) S.deepTried = [];
        for (var d = 0; d < clicked.length; d++) {
          if (S.deepTried.indexOf(clicked[d]) >= 0) continue;
          S.deepTried.push(clicked[d]);
          if (registryClick(clicked[d])) note("合成点击无效，改用页面登记的点击函数");
          return;
        }
      }
      if (tick - S.driveAt > 200) {
        finish(
          false,
          "上传没有完成（" + S.names.length + " 个文件里页面只认下 " + (S.okDone || 0) + " 个，进度：" + (S.progSeen || "无") + "）",
        );
      }
      return;
    }
  }

  S.names = String(S.names || "").split("\u0001").filter(function (n) { return !!n; });
  // 量一次「开始前的样子」：这一题本来就有多少附件元素、页面上已经有几个成功标记
  try {
    var b0 = null;
    try { b0 = byRef(S.block_ref); } catch (e) { b0 = null; }
    S.baseSig = sig(b0);
  } catch (e) {
    S.baseSig = null;
  }
  try {
    S.baseOk = queryDeep(document, ".success", 3, []).length;
  } catch (e) {
    S.baseOk = 0;
  }
  timer = setInterval(step, TICK_MS);
  try { step(); } catch (e) { finish(false, "上传脚本异常：" + String((e && e.message) || e)); }
  return { ok: true, started: true };
"#;

/// 读上传状态（Rust 侧轮询用；幂等，不影响状态机）
pub fn upload_poll_js(token: &str) -> String {
    format!(
        r#"(function () {{
  var S = (window.__qqUpload || {{}})[{token_lit}];
  if (!S) return {{ ok: false, error: "上传状态丢失", done: true }};
  return {{
    ok: true,
    done: !!S.done,
    good: !!S.ok,
    error: S.error || "",
    uploaded: S.uploaded || 0,
    assigned: S.assigned || 0,
    inputs: S.inputs || 0,
    hit: S.hit || [],
    okDone: S.okDone || 0,
    okCount: S.okCount || 0,
    foreign: S.foreign || 0,
    prog: S.progSeen || "",
    driver: S.driver || [],
    trace: S.trace || []
  }};
}})()"#,
        token_lit = js_str(token)
    )
}

/// 清掉上传状态（成功/失败都调一次，页面不会越用越脏）
pub fn upload_cleanup_js(token: &str) -> String {
    format!(
        "try{{var ST=window.__qqUpload||{{}};if(ST[{token_lit}]){{try{{clearInterval(0)}}catch(e){{}}delete ST[{token_lit}];}}}}catch(e){{}}true",
        token_lit = js_str(token)
    )
}

/// 点翻页动作（`Single` 模式）
///
/// 返回点击前后的地址与结构指纹：调用方据此判断「到底翻页成功没有」，
/// 而不是像旧实现那样点完就当成功。
pub fn step_js(action_ref: &str) -> String {
    format!(
        r#"(function () {{
{PRELUDE}
  var el = byRef({ref_lit});
  if (!el) return {{ ok: false, error: "翻页按钮已经不在页面上了" }};
  var text = "";
  try {{ text = norm(el.innerText != null ? el.innerText : el.textContent); }} catch (e) {{}}
  var before = String(location.href || "");
  try {{ el.click(); }} catch (e) {{ return {{ ok: false, error: "点击翻页按钮失败：" + String(e && e.message || e) }}; }}
  return {{ ok: true, clicked: true, text: text, before: before, after: String(location.href || "") }};
}})()"#,
        ref_lit = js_str(action_ref)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::site_generic::{GenericBlock, GenericNode, GenericOption, GenericSnapshot};

    fn option(reference: &str, text: &str, value: &str, checked: bool) -> GenericOption {
        GenericOption {
            node: reference.to_string(),
            text: text.to_string(),
            value: value.to_string(),
            checked,
            input_ref: format!("{reference}-input"),
            images: Vec::new(),
        }
    }

    fn block(index: usize, kind: &str, options: Vec<GenericOption>) -> GenericBlock {
        GenericBlock {
            index,
            visible: true,
            qid: format!("q{index}"),
            node: format!("ref-block{index}"),
            stem: format!("第 {index} 题的题干"),
            stem_ref: format!("ref-stem{index}"),
            images: Vec::new(),
            code: String::new(),
            lang: String::new(),
            kind: kind.to_string(),
            source: "native".to_string(),
            options,
            control_ref: format!("ref-control{index}"),
            upload_ref: String::new(),
            upload_hint: String::new(),
            text_len: 40,
            stem_len: 8,
            type_hint: String::new(),
            confidence: "high".to_string(),
            depth: 2,
            frame: 0,
        }
    }

    fn snapshot(blocks: Vec<GenericBlock>, nodes: Vec<GenericNode>) -> GenericSnapshot {
        GenericSnapshot {
            url: "https://example.com/exam".to_string(),
            title: "测试卷".to_string(),
            blocks,
            nodes,
            fingerprint: "abcd1234".to_string(),
            ..Default::default()
        }
    }

    fn action(reference: &str, text: &str, submit_like: bool) -> GenericNode {
        GenericNode {
            node: reference.to_string(),
            cap: "action".to_string(),
            tag: "button".to_string(),
            text: text.to_string(),
            submit_like,
            frame: 0,
        }
    }

    /// 编程题的脚手架要跟着题块出来：题面之外还有一半要求写在起始代码里
    #[test]
    fn code_block_carries_starter_code() {
        let mut b = block(1, "code", Vec::new());
        b.code = "class Solution { public static int maxBoxes(int capacity, int[] boxes) { } }"
            .to_string();
        let page = from_snapshot("", &snapshot(vec![b], Vec::new()));
        assert_eq!(page.questions.len(), 1);
        assert!(
            page.questions[0].code.contains("maxBoxes"),
            "脚手架没有透传: {:?}",
            page.questions[0].code
        );
    }

    /// 运行结果脚本要能抓到人才呀的结果面板；写一份给 node --check 复核
    #[test]
    fn code_result_script_targets_result_panel() {
        let js = code_result_js();
        assert!(js.contains(".result-status"), "缺少结果状态面板选择器");
        assert!(js.contains("暂无运行结果"), "应排除空结果占位");
        let out = std::env::temp_dir().join("code_result.js");
        let _ = std::fs::write(&out, &js);
    }

    #[test]
    fn two_blocks_become_multi_mode_with_option_refs() {
        let snap = snapshot(
            vec![
                block(
                    1,
                    "choice",
                    vec![
                        option("ref-o1", "A. 甲", "", true),
                        option("ref-o2", "B. 乙", "true", false),
                    ],
                ),
                block(2, "editor", Vec::new()),
            ],
            Vec::new(),
        );
        let page = from_snapshot("", &snap);
        assert_eq!(page.mode, PageMode::Multi);
        assert_eq!(page.questions.len(), 2);
        assert_eq!(page.questions[0].kind, "choice");
        assert_eq!(page.questions[1].kind, "editor");
        assert_eq!(page.questions[0].option_refs, vec!["ref-o1", "ref-o2"]);
        // 已选中的选项要能读出来，回读校验靠它
        assert_eq!(page.questions[0].answered, vec![0]);
        assert_eq!(page.questions[0].option_values[1], "true");
        assert_eq!(page.url, "https://example.com/exam");
    }

    #[test]
    fn single_block_picks_next_action_but_never_submit() {
        let snap = snapshot(
            vec![block(1, "choice", vec![option("ref-a", "A", "", false)])],
            vec![
                action("ref-submit", "提交答案", true),
                action("ref-next", "下一题", false),
            ],
        );
        let page = from_snapshot("", &snap);
        assert_eq!(page.mode, PageMode::Single);
        assert_eq!(page.next_ref, "ref-next");
        assert_eq!(page.next_text, "下一题");
    }

    #[test]
    fn submit_only_page_has_no_next() {
        let snap = snapshot(
            vec![block(1, "input", Vec::new())],
            vec![action("ref-submit", "交卷", true)],
        );
        let page = from_snapshot("", &snap);
        assert!(page.next_ref.is_empty());
    }

    #[test]
    fn unknown_kind_is_kept_out_of_the_answer_path() {
        let snap = snapshot(vec![block(1, "mystery", Vec::new())], Vec::new());
        let page = from_snapshot("", &snap);
        assert_eq!(page.questions[0].kind, "unknown");
    }

    #[test]
    fn low_confidence_block_is_still_writable() {
        // 把握等级只是标签：写回后有「点 → 回读选中态」的闭环纠错，
        // 拿 low 当否决条件会让纯 div 选项的整卷 0 题写回。
        let mut loose = block(1, "choice", vec![option("ref-a", "A", "", false)]);
        loose.confidence = "low".to_string();
        let page = from_snapshot("", &snapshot(vec![loose], Vec::new()));
        assert!(page.questions[0].writable());
    }

    #[test]
    fn block_without_ref_is_not_writable() {
        // 没有题块 ref 就真的无从下手：点谁、写哪都不知道
        let mut ghost = block(1, "choice", vec![option("ref-a", "A", "", false)]);
        ghost.node = String::new();
        let page = from_snapshot("", &snapshot(vec![ghost], Vec::new()));
        assert!(!page.questions[0].writable());
    }

    #[test]
    fn stem_multi_cue_is_recognized() {
        // 真机：博思认证页「1 关于C语言函数参数，以下叙述正确的有」没有题型标签，
        // 被当单选后模型答 ABC 被判歧义、整题跳过
        assert!(stem_says_multi("1 关于C语言函数参数，以下叙述正确的有"));
        assert!(stem_says_multi("下列属于文件操作函数的包括："));
        assert!(stem_says_multi("（多选题）以下说法正确的是"));
        assert!(stem_says_multi("以下选项里正确的有？"));
        // 真机：页面顶部写着「多选题 (1/5)」但标签在题块之外，题干只剩「哪些」
        assert!(stem_says_multi("1 下列哪些选项是函数声明？"));
        assert!(stem_says_multi("以下哪些属于C语言的保留字"));
    }

    #[test]
    fn stem_single_cue_is_not_multi() {
        assert!(!stem_says_multi("以下关于exit函数的说法正确的是？"));
        assert!(!stem_says_multi("下列哪个不是C语言的关键字？"));
        assert!(!stem_says_multi("The function returns:"));
        assert!(!stem_says_multi(""));
    }

    #[test]
    fn multi_stem_upgrades_single_choice_kind() {
        let mut b = block(
            1,
            "choice",
            vec![
                option("ref-a", "A 甲", "", false),
                option("ref-b", "B 乙", "", false),
                option("ref-c", "C 丙", "", false),
            ],
        );
        b.stem = "关于C语言函数参数，以下叙述正确的有".to_string();
        let page = from_snapshot("", &snapshot(vec![b], Vec::new()));
        assert_eq!(page.questions[0].kind, "multiple");
    }

    #[test]
    fn judge_keeps_judge_even_with_multi_phrasing() {
        // 「下列说法正确的有」出现在判断题上不能改写成多选：它只有对/错两项
        let mut b = block(
            1,
            "judge",
            vec![
                option("ref-a", "对", "true", false),
                option("ref-b", "错", "false", false),
            ],
        );
        b.stem = "下列说法正确的有".to_string();
        let page = from_snapshot("", &snapshot(vec![b], Vec::new()));
        assert_eq!(page.questions[0].kind, "judge");
    }

    #[test]
    fn action_scripts_carry_refs_as_literals() {
        let js = click_js("ref-7");
        assert!(js.contains("\"ref-7\""));
        assert!(js.contains("data-qq-ref"));
        let js = set_fields_js("ref-9", "甲\n乙");
        assert!(js.contains("\"ref-9\""));
        assert!(js.contains("甲\\n乙"));
        let js = set_prose_js("ref-3", "<p>正文</p>");
        assert!(js.contains("\"ref-3\""));
        assert!(js.contains("UE"));
    }

    #[test]
    fn option_letter_prefix_is_stripped() {
        // 网页选项文本自带编号字母，题面又补了一层，必须摘掉
        assert_eq!(strip_letter("A I want 3 pieces"), "I want 3 pieces");
        assert_eq!(strip_letter("B. 哈希表"), "哈希表");
        assert_eq!(strip_letter("C、栈"), "栈");
        // 字母后面不是分隔符时属于正文，不能摘
        assert_eq!(strip_letter("C++ 编译器"), "C++ 编译器");
        assert_eq!(strip_letter("A"), "A");
        assert_eq!(strip_letter("对"), "对");
    }

    #[test]
    fn type_hint_beats_control_shape() {
        // 纯 div 选项分不出单多选，页面写的「多选题」必须覆盖识别器的 choice
        assert_eq!(normal_kind("choice", "多选题"), "multiple");
        assert_eq!(normal_kind("choice", "不定项选择题"), "multiple");
        assert_eq!(normal_kind("choice", "单选题"), "choice");
        assert_eq!(normal_kind("choice", "判断题"), "judge");
        assert_eq!(normal_kind("editor", "简答题"), "editor");
        assert_eq!(normal_kind("code", "编程题"), "code");
        // 没有标签时保持识别器的判断
        assert_eq!(normal_kind("choice", ""), "choice");
        assert_eq!(normal_kind("whatever", ""), "unknown");
    }

    #[test]
    fn summary_mentions_mode_and_counts() {
        let snap = snapshot(
            vec![
                block(1, "choice", vec![option("ref-a", "A", "", false)]),
                block(2, "input", Vec::new()),
            ],
            Vec::new(),
        );
        let text = from_snapshot("", &snap).summary();
        assert!(text.contains("Multi"));
        assert!(text.contains("2 道题"));
    }
}
