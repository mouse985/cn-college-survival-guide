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
//! 运行输出由模型显式传入 `output` / `error` 参数。
//!
//! 模板在桌面前端里会被当成 XML 解析（`foreignObject`），所以只能用
//! `&amp; &lt; &gt;` 或数字实体，不能用 `&times;` 这类 HTML 命名实体。

use regex::Regex;
use std::sync::OnceLock;

const TEMPLATE: &str = include_str!("../../../src/templates/codeShot.html");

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

/// 一次代码截图的版面：代码区与终端区是两张独立图片
#[derive(Debug)]
pub struct ShotHtml {
    pub code: String,
    pub terminal: String,
}

/// 组装模板需要的原始内容（文件读取与运行记录由工具箱提供）
pub struct ShotInput<'a> {
    pub file_name: &'a str,
    pub code: &'a str,
    pub output: &'a str,
    pub error: &'a str,
    pub command: &'a str,
    pub cwd: &'a str,
}

/// 用源码、真实运行输出与命令组装代码图与终端图两份 HTML
pub fn build(input: &ShotInput<'_>) -> ShotHtml {
    // 缩进参考线按 4 空格一层算，混进 tab 会错位
    let code = input
        .code
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ");
    let output = input.output.trim_end_matches('\n');
    let error = input.error.trim_end_matches('\n');

    let code_area = format!(
        "<div style=\"padding:4px 22px 14px 0;\">{}</div>",
        render_rows(&code)
    );
    let terminal_area = terminal_area(output, error, input.command, input.cwd);
    ShotHtml {
        code: render_template(input.file_name, &code_area, ""),
        terminal: render_template(input.file_name, "", &terminal_area),
    }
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

    fn make<'a>(code: &'a str, output: &'a str) -> ShotInput<'a> {
        ShotInput {
            file_name: "main.py",
            code,
            output,
            error: "",
            command: "python main.py",
            cwd: "D:\\code",
        }
    }

    /// 代码里的 HTML 标签必须转义，否则整张图会被解析成一堆元素
    #[test]
    fn escapes_code_and_fills_every_placeholder() {
        let shot = build(&make("print('<b>hi</b>')", "hi"));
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

    /// 行号与关键字着色：这是「像编辑器」的最低要求
    #[test]
    fn renders_line_numbers_and_keyword_colors() {
        let shot = build(&make("def add(a, b):\n    return a + b", ""));
        assert!(shot.code.contains(">1</div>"));
        assert!(shot.code.contains(">2</div>"));
        assert!(shot.code.contains(C_KW), "def 应该按关键字上色");
        assert!(shot.code.contains(C_KWC), "return 应该按控制流上色");
    }
}
