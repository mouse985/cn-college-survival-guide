//! 代码截图：固定版式，模型只提供「代码 + 运行输出」
//!
//! 为什么不让模型自己写 HTML：实测它会把容器高度、行高、换行规则写崩，
//! 截出来的代码糊成一团（行与行叠在一起），完全不像编辑器截图。
//! 版面固定在 `src/templates/codeShot.html`，与前端 `src/codeShot.ts` 共用同一份模板：
//! 模板改一次，两条链路同时生效。
//!
//! 一次调用产出**两张图**：代码区一张、终端运行结果一张。
//! 合在一张图里会带来两个实际问题：
//! 1. 代码长到分页时，终端被挤到最后一页，模型只引用第一页，交上去就只剩代码；
//! 2. 页面提交口按图逐张上传，两张独立图片才能明确对应「代码」和「运行结果」。
//!
//! 终端输出不再依赖模型复制粘贴：`run_python` 每次执行都会把真实
//! stdout/stderr/figures 写进工作区 `.qq-run/`，这里在 `output` 缺省时自动读取。
//! 模型漏传 stdout 时，截图里仍然有真实运行结果。
//!
//! 模板在桌面前端里会被当成 XML 解析（`foreignObject`），所以只能用
//! `&amp; &lt; &gt;` 或数字实体，不能用 `&times;` 这类 HTML 命名实体。

use crate::error::{AppError, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::sync::OnceLock;

const TEMPLATE: &str = include_str!("../../../src/templates/codeShot.html");

/// 每次 `run_python` 的真实执行回执缓存目录（工作区内的隐藏目录）
const MEMO_DIR: &str = ".qq-run";

/// Dark+ 主题里语法着色用到的颜色，必须和模板的底色配套
const C_GUIDE: &str = "#404040";
const C_DIM: &str = "#858585";
const C_KW: &str = "#569CD6";
const C_KWC: &str = "#C586C0";
const C_FN: &str = "#DCDCAA";
const C_STR: &str = "#CE9178";
const C_NUM: &str = "#B5CEA8";
const C_IDENT: &str = "#9CDCFE";
const C_TYPE: &str = "#4EC9B0";
const C_COMMENT: &str = "#6A9955";
const C_TERM: &str = "#CCCCCC";
const C_TERM_ERROR: &str = "#F48771";

const LINE_HEIGHT: usize = 28;
const CODE_SIZE: usize = 17;
const GUTTER: usize = 70;

/// 控制流关键字：Dark+ 里是紫色
const KW_CONTROL: &[&str] = &[
    "if", "elif", "else", "for", "while", "return", "break", "continue", "try", "except",
    "finally", "raise", "with", "yield", "assert",
];

/// 普通关键字：Dark+ 里是蓝色
const KW: &[&str] = &[
    "def", "class", "import", "from", "as", "in", "is", "not", "and", "or", "lambda", "pass",
    "del", "global", "nonlocal", "async", "await", "None", "True", "False", "self", "cls",
];

/// 内置函数：Dark+ 里和函数调用同色
const BUILTINS: &[&str] = &[
    "print",
    "input",
    "len",
    "range",
    "sorted",
    "int",
    "str",
    "float",
    "list",
    "dict",
    "set",
    "tuple",
    "sum",
    "min",
    "max",
    "abs",
    "round",
    "enumerate",
    "zip",
    "map",
    "filter",
    "open",
    "type",
    "isinstance",
    "hasattr",
    "getattr",
    "setattr",
    "repr",
    "format",
    "any",
    "all",
    "reversed",
    "ord",
    "chr",
    "bool",
    "complex",
    "frozenset",
    "bytes",
    "divmod",
    "pow",
    "hash",
    "id",
    "iter",
    "next",
    "slice",
    "vars",
    "dir",
];

/// 一段被着色标记的源码区间（绝对字节偏移）
struct Token {
    start: usize,
    end: usize,
    color: &'static str,
}

/// 一次 `run_python` 的执行回执：真实 stdout/stderr 与图表路径
///
/// 存在的意义只有一个：**终端截图不再依赖模型转抄**。模型漏传 `output` 时，
/// 截图会退化成只有一行命令，老师看到的就是「代码截了、运行结果没截」。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunMemo {
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
    #[serde(default)]
    pub figures: Vec<String>,
}

/// 一次代码截图的版面：代码区与终端区是两张独立图片
#[derive(Debug)]
pub struct ShotHtml {
    pub code: String,
    pub terminal: String,
    /// 本轮脚本真实生成的图表（来自 `run_python` 回执）
    pub figures: Vec<String>,
}

/// 从工具参数造两张 HTML；参数不合法时直接报错，让模型看到原因后重写
///
/// `file` 优先：它指向工作区里真实跑过的 `.py`，读它就不存在
/// 「截图里的代码」和「实际执行的代码」是两份拷贝的问题。
pub fn build(args: &Value, task_dir: &Path) -> Result<ShotHtml> {
    let from_file = read_source_file(args, task_dir)?;
    let code = match from_file {
        Some(text) => text,
        None => args
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    };
    if code.trim().is_empty() {
        return Err(AppError::Api(
            "code_shot 需要 file（工作区里的 .py）或 code，两者都没有".into(),
        ));
    }
    let mut file_name = text_arg(args, "file_name", "main.py");
    if let Some(path) = args.get("file").and_then(Value::as_str) {
        // 标签页显示真实文件名，和截图里的 traceback 对得上
        if let Some(name) = Path::new(path.trim()).file_name() {
            file_name = name.to_string_lossy().to_string();
        }
    }
    // 模型显式给了 output/error 就以它为准；缺省时回读本轮真实回执。
    // 传了 file 就只认这个脚本的回执，不能拿「最近一次」顶替：
    // 那会把别的脚本的 stdout 贴到这份代码下面，比空终端更糟。
    let file_given = args
        .get("file")
        .and_then(Value::as_str)
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false);
    let memo = if file_given {
        memo_exact(task_dir, &file_name)
    } else {
        memo_for(task_dir, &file_name)
    };
    let mut output = args
        .get("output")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut error = args
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if output.trim().is_empty() {
        output = memo.as_ref().map(|m| m.stdout.clone()).unwrap_or_default();
    }
    if error.trim().is_empty() {
        error = memo.as_ref().map(|m| m.stderr.clone()).unwrap_or_default();
    }
    let figures = memo.map(|m| m.figures).unwrap_or_default();

    let command = text_arg(args, "command", &format!("python {file_name}"));
    let cwd = text_arg(args, "cwd", "D:\\code");
    // 缩进参考线按 4 空格一层算，混进 tab 会错位
    let code = code
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ");
    let output = output.trim_end_matches('\n');
    let error = error.trim_end_matches('\n');

    let code_area = format!(
        "<div style=\"padding:4px 22px 14px 0;\">{}</div>",
        render_rows(&code)
    );
    let terminal_area = terminal_area(output, error, &command, &cwd);
    Ok(ShotHtml {
        code: render_template(&file_name, &code_area, ""),
        terminal: render_template(&file_name, "", &terminal_area),
        figures,
    })
}

/// `run_python` 执行成功后，把真实回执写进工作区
///
/// 写失败不终止工具：脚本本身已经跑完，截图工具还有模型显式传入的 output 兜底。
/// 但必须在日志里留痕，否则「终端截图为什么是空的」会变成无解问题。
pub(crate) fn remember_run(task_dir: &Path, args: &Value, content: &str) {
    let Ok(value) = serde_json::from_str::<Value>(content) else {
        crate::diag::log("agent", "run_python 回执不是 JSON，未缓存 stdout");
        return;
    };
    let file = text_arg(args, "file_name", "main.py");
    let memo = RunMemo {
        file: file.clone(),
        stdout: value
            .get("stdout")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        stderr: value
            .get("stderr")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        figures: value
            .get("figures")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("file").and_then(Value::as_str))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
    };
    let dir = task_dir.join(MEMO_DIR);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        crate::diag::log("agent", &format!("创建执行缓存目录失败: {e}"));
        return;
    }
    let Ok(text) = serde_json::to_string(&memo) else {
        crate::diag::log("agent", "执行回执序列化失败，未缓存 stdout");
        return;
    };
    for name in [format!("{}.json", memo_key(&file)), "latest.json".to_string()] {
        if let Err(e) = std::fs::write(dir.join(&name), &text) {
            crate::diag::log("agent", &format!("写执行缓存 {name} 失败: {e}"));
        }
    }
}

/// 读某次执行的缓存：先按文件名找，找不到再用最近一次（内联代码时用）
fn memo_for(task_dir: &Path, file_name: &str) -> Option<RunMemo> {
    memo_exact(task_dir, file_name)
        .or_else(|| read_memo(&task_dir.join(MEMO_DIR).join("latest.json")))
}

/// 只按文件名找：传了 `file` 时必须用这个，避免串到别的脚本
fn memo_exact(task_dir: &Path, file_name: &str) -> Option<RunMemo> {
    read_memo(&task_dir.join(MEMO_DIR).join(format!("{}.json", memo_key(file_name))))
}

fn read_memo(path: &Path) -> Option<RunMemo> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// 缓存键：只留文件名里安全的字符，防止 `../` 之类写到目录外
fn memo_key(file_name: &str) -> String {
    let base = Path::new(file_name)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("main.py");
    base.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn text_arg(args: &Value, key: &str, fallback: &str) -> String {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

/// 读取工作区里的源码文件；没传 `file` 返回 None
///
/// 路径必须是工作区内的相对路径：绝对路径、`..`、盘符一律拒绝，
/// 否则模型可以借截图工具读走工作区外的文件。
fn read_source_file(args: &Value, task_dir: &Path) -> Result<Option<String>> {
    let Some(raw) = args
        .get("file")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    let relative = Path::new(raw);
    if relative.is_absolute()
        || relative
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return Err(AppError::Api(format!(
            "code_shot 的 file 必须是工作区内的相对路径: {raw}"
        )));
    }
    let path = task_dir.join(relative);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| AppError::Api(format!("code_shot 读取 {} 失败: {e}", path.display())))?;
    Ok(Some(text))
}

/// 把两块区域塞进固定模板；不需要的那块传空串
fn render_template(file_name: &str, code_area: &str, terminal_area: &str) -> String {
    TEMPLATE
        .replace("{{FILE_NAME}}", &esc(file_name))
        .replace("{{CODE_AREA}}", code_area)
        .replace("{{TERMINAL_AREA}}", terminal_area)
}

/// 终端面板：标签栏 + 命令行 + 真实输出
fn terminal_area(output: &str, error: &str, command: &str, cwd: &str) -> String {
    let has_output = !output.is_empty() || !error.is_empty();
    format!(
        "<div style=\"border-top:1px solid #3C3C3C;background:#1E1E1E;\">\
         <div style=\"display:flex;align-items:stretch;height:36px;font-size:15px;\
         color:#8C8C8C;border-bottom:1px solid #2B2B2B;\">\
         <div style=\"display:flex;align-items:center;padding:0 16px;\">问题</div>\
         <div style=\"display:flex;align-items:center;padding:0 16px;\">输出</div>\
         <div style=\"display:flex;align-items:center;padding:0 16px;color:{C_TERM};\
         border-bottom:1px solid {C_TERM};\">终端</div>\
         <div style=\"flex:1;\"></div>\
         <div style=\"display:flex;align-items:center;padding-right:18px;font-size:16px;\">\
         <span>+</span><span style=\"margin-left:18px;\">×</span></div></div>\
         <div style=\"padding:12px 18px 26px;font-family:Consolas, 'Courier New', monospace;\
         font-size:16px;line-height:27px;white-space:pre-wrap;word-break:break-all;\">\
         {}{}</div></div>",
        command_line(cwd, command, has_output),
        output_block(output, error)
    )
}

fn esc(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// 单词分类：内置函数 / 类型 / 调用 / 关键字 / 普通标识符
fn classify_word(code: &str, start: usize, word: &str) -> &'static str {
    if BUILTINS.contains(&word) {
        return C_FN;
    }
    if word
        .chars()
        .next()
        .map(|c| c.is_ascii_uppercase())
        .unwrap_or(false)
    {
        return C_TYPE;
    }
    let bytes = code.as_bytes();
    let mut i = start + word.len();
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'(' {
        return C_FN;
    }
    if KW_CONTROL.contains(&word) {
        return C_KWC;
    }
    if KW.contains(&word) {
        return C_KW;
    }
    C_IDENT
}

/// Python 词法着色
///
/// 必须扫全篇再按行切，不能逐行扫——三引号字符串（docstring）跨行，
/// 逐行处理会把后面几行当成普通代码。
const TOKEN_RE: &str = r#"(\#[^\n]*)|([rbfuRBFU]{0,3}(?:"""[\s\S]*?"""|'''[\s\S]*?'''|"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'))|(\b(?:0[xX][0-9a-fA-F_]+|0[bB][01_]+|0[oO][0-7_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d+)?j?))|([A-Za-z_]\w*)"#;

fn tokenize(code: &str) -> Vec<Token> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(TOKEN_RE).expect("代码着色正则不合法"));
    let mut tokens = Vec::new();
    for caps in re.captures_iter(code) {
        let Some(whole) = caps.get(0) else { continue };
        let color = if caps.get(1).is_some() {
            C_COMMENT
        } else if caps.get(2).is_some() {
            C_STR
        } else if caps.get(3).is_some() {
            C_NUM
        } else if let Some(word) = caps.get(4) {
            classify_word(code, whole.start(), word.as_str())
        } else {
            continue;
        };
        tokens.push(Token {
            start: whole.start(),
            end: whole.end(),
            color,
        });
    }
    tokens
}

/// 把某一行（已去掉缩进）切成着色片段
fn paint(text: &str, tokens: &[Token], start: usize) -> String {
    let end = start + text.len();
    let mut out = String::new();
    let mut cursor = 0usize;
    for token in tokens {
        if token.end <= start || token.start >= end {
            continue;
        }
        let s = token.start.max(start) - start;
        let e = token.end.min(end) - start;
        if e <= cursor || s > text.len() || e > text.len() {
            continue;
        }
        out.push_str(&esc(&text[cursor..s]));
        out.push_str(&format!(
            "<span style=\"color:{}\">{}</span>",
            token.color,
            esc(&text[s..e])
        ));
        cursor = e;
    }
    out.push_str(&esc(&text[cursor..]));
    out
}

/// 逐行排版：行号 + 缩进参考线 + 着色后的正文
///
/// 代码单元**不能**用 `display:flex`：着色后 token 之间是纯空格文本节点，
/// 在 flex 容器里会各自变成「只含空白的匿名 flex 项」而不渲染，
/// 结果就是 `def key` 变成 `defkey`。
fn render_rows(code: &str) -> String {
    let tokens = tokenize(code);
    let mut rows = String::new();
    let mut offset = 0usize;
    for (index, line) in code.split('\n').enumerate() {
        let trimmed = line.trim();
        let indent = line.len() - line.trim_start().len();
        let levels = if trimmed.is_empty() { 0 } else { indent / 4 };
        let body_start = offset + levels * 4;
        let body = if levels * 4 <= line.len() {
            &line[levels * 4..]
        } else {
            ""
        };

        let mut guides = String::new();
        for _ in 0..levels {
            guides.push_str(&format!(
                "<span style=\"display:inline-block;width:4ch;height:{LINE_HEIGHT}px;\
                 border-left:1px solid {C_GUIDE};vertical-align:top;\"></span>"
            ));
        }
        let painted = paint(body, &tokens, body_start);
        let painted = if painted.is_empty() {
            "&#160;".to_string()
        } else {
            painted
        };

        rows.push_str(&format!(
            "<div style=\"display:flex;align-items:stretch;line-height:{LINE_HEIGHT}px;\">\
             <div style=\"flex:none;width:{GUTTER}px;padding-right:18px;text-align:right;\
             color:{C_DIM};font-size:{}px;\">{}</div>\
             <div style=\"white-space:pre-wrap;word-break:break-all;flex:1;min-width:0;\">\
             {guides}{painted}</div></div>",
            CODE_SIZE - 1,
            index + 1
        ));
        offset += line.len() + 1;
    }
    rows
}

/// 终端里的实心光标块
fn cursor() -> &'static str {
    "<span style=\"display:inline-block;width:9px;height:17px;background:#CCCCCC;\
     vertical-align:-3px;\"></span>"
}

fn command_line(cwd: &str, command: &str, has_output: bool) -> String {
    let tail = if has_output { "" } else { cursor() };
    format!(
        "<div><span style=\"color:{C_TERM};\">PS {}&gt;</span> \
         <span style=\"color:{C_TERM};\">{}</span>{tail}</div>",
        esc(cwd),
        esc(command)
    )
}

fn output_block(output: &str, error: &str) -> String {
    let mut block = String::new();
    if !output.is_empty() {
        block.push_str(&format!(
            "<div style=\"color:{C_TERM};\">{}</div>",
            esc(output)
        ));
    }
    if !error.is_empty() {
        block.push_str(&format!(
            "<div style=\"color:{C_TERM_ERROR};\">{}</div>",
            esc(error)
        ));
    }
    block
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 代码里的 HTML 标签必须转义，否则整张图会被解析成一堆元素
    #[test]
    fn escapes_code_and_fills_every_placeholder() {
        let shot = build(
            &json!({ "code": "print('<b>hi</b>')", "output": "hi" }),
            &std::env::temp_dir().join("qingqian-codeshot-none"),
        )
        .expect("应生成截图");
        // 着色后 `print` 会被包进 span，所以只能按片段断言
        assert!(shot.code.contains(">print</span>"), "print 没有被渲染出来");
        assert!(shot.code.contains("&lt;b&gt;"), "代码里的标签没有被转义");
        assert!(!shot.code.contains("<b>hi</b>"));
        assert!(!shot.code.contains("{{"), "还有占位符没被替换");
        // 两个区域必须分开：代码图里没有终端，终端图里没有代码行
        assert!(!shot.code.contains("PS D:\\code&gt;"), "代码图不该带终端");
        assert!(shot.terminal.contains("PS D:\\code&gt;"), "终端图缺少提示符");
        assert!(shot.terminal.contains("hi"), "终端图缺少 stdio");
        assert!(!shot.terminal.contains(">print</span>"), "终端图不该带代码");
    }

    /// 空代码要直接报错，不能渲染出一张空窗口
    #[test]
    fn rejects_empty_code() {
        let dir = std::env::temp_dir();
        let err = build(&json!({ "code": "   " }), &dir).expect_err("空代码不应通过");
        assert!(err.to_string().contains("两者都没有"), "{err}");
    }

    /// 传了 file 就以磁盘上的源码为准：截图与执行的必须是同一份
    #[test]
    fn prefers_real_source_file() {
        let dir = std::env::temp_dir().join("qingqian-codeshot-file");
        std::fs::create_dir_all(&dir).expect("建临时目录失败");
        std::fs::write(dir.join("analysis.py"), "print('from real file')").expect("写源码失败");
        let shot = build(
            &json!({
                "file": "analysis.py",
                "code": "print('stale copy')",
                "output": "from real file"
            }),
            &dir,
        )
        .expect("应读取真实文件");
        assert!(shot.code.contains("from real file"));
        assert!(!shot.code.contains("stale copy"), "file 优先，code 应被忽略");
        assert!(shot.code.contains("analysis.py"), "标签页要显示真实文件名");
    }

    /// 不允许用 ../ 或绝对路径读到工作区之外
    #[test]
    fn rejects_source_file_outside_workspace() {
        let dir = std::env::temp_dir().join("qingqian-codeshot-file");
        std::fs::create_dir_all(&dir).expect("建临时目录失败");
        for bad in ["../secret.txt", "C:\\Windows\\win.ini", "/etc/passwd"] {
            let err = build(&json!({ "file": bad, "output": "" }), &dir)
                .expect_err("越界路径必须被拒绝");
            assert!(err.to_string().contains("相对路径"), "{bad}: {err}");
        }
    }

    /// 行号与关键字着色：这是「像编辑器」的最低要求
    #[test]
    fn renders_line_numbers_and_keyword_colors() {
        let shot = build(
            &json!({ "code": "def add(a, b):\n    return a + b" }),
            &std::env::temp_dir().join("qingqian-codeshot-none"),
        )
        .expect("应生成截图");
        assert!(shot.code.contains(">1</div>"));
        assert!(shot.code.contains(">2</div>"));
        assert!(shot.code.contains(C_KW), "def 应该按关键字上色");
        assert!(shot.code.contains(C_KWC), "return 应该按控制流上色");
    }

    /// 截图里只有代码和终端，不出现任何浮窗图片
    #[test]
    fn never_embeds_figure_overlay() {
        let shot = build(
            &json!({ "code": "print(1)", "output": "1", "image": "fig.png" }),
            &std::env::temp_dir().join("qingqian-codeshot-none"),
        )
        .expect("多余参数不该让截图失败");
        for html in [&shot.code, &shot.terminal] {
            assert!(
                !html.contains("data:image/png;base64,"),
                "代码截图里不该再叠图表"
            );
        }
    }

    /// 模型漏传 output 时，终端内容必须来自 run_python 的真实回执
    #[test]
    fn terminal_uses_run_memo_when_output_is_missing() {
        let dir = std::env::temp_dir().join("qingqian-codeshot-memo");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录失败");
        std::fs::write(dir.join("analysis.py"), "print('ok')").expect("写源码失败");
        remember_run(
            &dir,
            &json!({ "file_name": "analysis.py" }),
            &json!({
                "ok": true,
                "stdout": "MAE=1.23",
                "stderr": "",
                "figures": [{ "file": "/tmp/fig-1.png" }]
            })
            .to_string(),
        );

        let shot = build(&json!({ "file": "analysis.py" }), &dir).expect("应读到真实回执");
        assert!(
            shot.terminal.contains("MAE=1.23"),
            "终端图没有自动读取真实 stdout: {}",
            shot.terminal
        );
        assert_eq!(shot.figures, vec!["/tmp/fig-1.png"]);

        // 模型显式给的 output 仍然优先
        let shot = build(
            &json!({ "file": "analysis.py", "output": "explicit-output" }),
            &dir,
        )
        .expect("显式 output 应可用");
        assert!(shot.terminal.contains("explicit-output"));
        assert!(!shot.terminal.contains("MAE=1.23"));
    }
}
