/**
 * 智能体提交图：仿 VS Code Dark+ 窗口
 *
 * 版面固定在 [`templates/codeShot.html`](./templates/codeShot.html)，这里只做三件事：
 * 1. 把代码文本做 Python 语法着色、切成带行号的 HTML 行；
 * 2. 把终端提示符、stdout、stderr 拼好；
 * 3. 把上面几块塞进模板的占位符。
 *
 * 也就是说智能体每次只需要给「代码字符串 + 运行结果字符串」，不需要生成任何 HTML，
 * 版面改动只改模板文件，不碰逻辑。
 *
 * 模板最终会被当成 XML 解析（`foreignObject`），里面只能用 `&amp; &lt; &gt;` 或数字实体，
 * HTML 命名实体（`&times;` 之类）会让整张图解析失败。
 */

import template from "./templates/codeShot.html?raw";
import { htmlToPngDataUrl } from "./png";
import { toolSavePng } from "./api";
import type { PngReport } from "./types";

/** Dark+ 主题里语法着色用到的颜色，必须和模板的底色配套 */
const C = {
  bg: "#1E1E1E",
  guide: "#404040",
  dim: "#858585",
  kw: "#569CD6",
  kwc: "#C586C0",
  fn: "#DCDCAA",
  str: "#CE9178",
  num: "#B5CEA8",
  ident: "#9CDCFE",
  type: "#4EC9B0",
  comment: "#6A9955",
  term: "#CCCCCC",
  termError: "#F48771",
} as const;

const LINE_HEIGHT = 28;
const CODE_SIZE = 17;
const GUTTER = 70;

/** 控制流关键字：Dark+ 里是紫色 */
const KW_CONTROL = new Set([
  "if", "elif", "else", "for", "while", "return", "break", "continue",
  "try", "except", "finally", "raise", "with", "yield", "assert",
]);
/** 普通关键字：Dark+ 里是蓝色 */
const KW = new Set([
  "def", "class", "import", "from", "as", "in", "is", "not", "and", "or",
  "lambda", "pass", "del", "global", "nonlocal", "async", "await",
  "None", "True", "False", "self", "cls",
]);
/** 内置函数：Dark+ 里和函数调用同色 */
const BUILTINS = new Set([
  "print", "input", "len", "range", "sorted", "int", "str", "float", "list",
  "dict", "set", "tuple", "sum", "min", "max", "abs", "round", "enumerate",
  "zip", "map", "filter", "open", "type", "isinstance", "hasattr", "getattr",
  "setattr", "repr", "format", "any", "all", "reversed", "ord", "chr", "bool",
  "complex", "frozenset", "bytes", "divmod", "pow", "hash", "id", "iter",
  "next", "slice", "vars", "dir",
]);

interface Token {
  start: number;
  end: number;
  color: string;
}

export interface CodeShotOptions {
  /** 标签页里的文件名，默认 `main.py` */
  fileName?: string;
  /** 要展示的脚本原文 */
  code: string;
  /** 终端里执行的命令，默认 `python main.py` */
  command?: string;
  /** 终端提示符里的工作目录 */
  cwd?: string;
  /** 标准输出 */
  output?: string;
  /** 标准错误（红色显示） */
  error?: string;
  /** 宽度上限，默认 1080；实际宽度按内容收缩，最少 520 */
  width?: number;
  /** 导出倍率，默认 2 */
  scale?: number;
}

function esc(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

/**
 * Python 词法着色
 *
 * 用一条带分支的正则扫全篇，分支顺序就是优先级：注释 → 字符串 → 数字 → 标识符。
 * 必须扫全篇再按行切，不能逐行扫——三引号字符串（docstring）跨行，
 * 逐行处理会把后面几行当成普通代码。
 */
const TOKEN_RE =
  /(#[^\n]*)|([rbfuRBFU]{0,3}(?:"""[\s\S]*?"""|'''[\s\S]*?'''|"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'))|(\b(?:0[xX][0-9a-fA-F_]+|0[bB][01_]+|0[oO][0-7_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d+)?j?))|([A-Za-z_]\w*)/g;

function classifyWord(code: string, start: number, word: string): string {
  if (BUILTINS.has(word)) return C.fn;
  // 首字母大写按类型/类名上色；实例化（`Path(...)`）在 VS Code 里也是青色
  if (/^[A-Z]/.test(word)) return C.type;
  let i = start + word.length;
  while (i < code.length && (code[i] === " " || code[i] === "\t")) i++;
  if (code[i] === "(") return C.fn;
  if (KW_CONTROL.has(word)) return C.kwc;
  if (KW.has(word)) return C.kw;
  return C.ident;
}

function tokenize(code: string): Token[] {
  const tokens: Token[] = [];
  TOKEN_RE.lastIndex = 0;
  let m: RegExpExecArray | null;
  while ((m = TOKEN_RE.exec(code)) !== null) {
    const text = m[0];
    if (text.length === 0) {
      TOKEN_RE.lastIndex += 1;
      continue;
    }
    let color: string | null = null;
    if (m[1]) color = C.comment;
    else if (m[2]) color = C.str;
    else if (m[3]) color = C.num;
    else if (m[4]) color = classifyWord(code, m.index, m[4]);
    if (color) tokens.push({ start: m.index, end: m.index + text.length, color });
  }
  return tokens;
}

/** 把某一行（已去掉缩进）切成着色片段 */
function paint(text: string, tokens: Token[], start: number): string {
  let out = "";
  let cursor = 0;
  const end = start + text.length;
  for (const token of tokens) {
    if (token.end <= start || token.start >= end) continue;
    const s = Math.max(token.start, start) - start;
    const e = Math.min(token.end, end) - start;
    if (e <= cursor) continue;
    out += esc(text.slice(cursor, s));
    out += `<span style="color:${token.color}">${esc(text.slice(s, e))}</span>`;
    cursor = e;
  }
  out += esc(text.slice(cursor));
  return out;
}

/**
 * 逐行排版
 *
 * 缩进渲染成 `4ch` 宽的 `inline-block`，给它显式高度 + `vertical-align:top`，
 * 左边框正好是一整条行高的竖向参考线。
 *
 * 注意：代码单元**不能**用 `display:flex`。着色后 token 之间是纯空格文本节点，
 * 在 flex 容器里会各自变成“只含空白的匿名 flex 项”，按规范不渲染，
 * 结果就是 `def key` 变成 `defkey`。所以这里保持普通块级文本流。
 */
function renderRows(code: string): string {
  const tokens = tokenize(code);
  const lines = code.split("\n");
  const rows: string[] = [];
  let offset = 0;

  lines.forEach((line, index) => {
    const trimmed = line.trim();
    const indent = line.length - line.trimStart().length;
    const levels = trimmed === "" ? 0 : Math.floor(indent / 4);
    const bodyStart = offset + levels * 4;
    const body = line.slice(levels * 4);

    const guides = Array.from(
      { length: levels },
      () =>
        `<span style="display:inline-block;width:4ch;height:${LINE_HEIGHT}px;` +
        `border-left:1px solid ${C.guide};vertical-align:top;"></span>`,
    ).join("");

    rows.push(
      `<div style="display:flex;align-items:stretch;line-height:${LINE_HEIGHT}px;">` +
        `<div style="flex:none;width:${GUTTER}px;padding-right:18px;text-align:right;` +
        `color:${C.dim};font-size:${CODE_SIZE - 1}px;">${index + 1}</div>` +
        `<div style="white-space:pre-wrap;word-break:break-all;flex:1;min-width:0;">` +
        `${guides}${paint(body, tokens, bodyStart) || "&#160;"}</div>` +
        `</div>`,
    );
    offset += line.length + 1;
  });

  return rows.join("");
}

/** 终端里的实心光标块 */
function cursor(): string {
  return (
    `<span style="display:inline-block;width:9px;height:17px;background:${C.term};` +
    `vertical-align:-3px;"></span>`
  );
}

function renderCommandLine(opts: CodeShotOptions, hasOutput: boolean): string {
  const cwd = opts.cwd ?? "D:\\porject\\qingqian";
  const command = opts.command ?? "python main.py";
  return (
    `<div><span style="color:${C.term};">PS ${esc(cwd)}&gt;</span> ` +
    `<span style="color:${C.term};">${esc(command)}</span>` +
    `${hasOutput ? "" : cursor()}</div>`
  );
}

function renderOutput(opts: CodeShotOptions): string {
  const output = (opts.output ?? "").replace(/\n+$/, "");
  const error = (opts.error ?? "").replace(/\n+$/, "");
  let block = "";
  if (output) block += `<div style="color:${C.term};">${esc(output)}</div>`;
  if (error) block += `<div style="color:${C.termError};">${esc(error)}</div>`;
  return block;
}

/** 代码区：行号 + 缩进参考线 + 着色正文 */
function renderCodeArea(code: string): string {
  return `<div style="padding:4px 22px 14px 0;">${renderRows(code)}</div>`;
}

/** 终端区：标签栏 + 命令行 + stdout/stderr */
function renderTerminalArea(opts: CodeShotOptions, hasOutput: boolean): string {
  return (
    `<div style="border-top:1px solid #3C3C3C;background:${C.bg};">` +
    `<div style="display:flex;align-items:stretch;height:36px;font-size:15px;color:#8C8C8C;border-bottom:1px solid #2B2B2B;">` +
    `<div style="display:flex;align-items:center;padding:0 16px;">问题</div>` +
    `<div style="display:flex;align-items:center;padding:0 16px;">输出</div>` +
    `<div style="display:flex;align-items:center;padding:0 16px;color:${C.term};border-bottom:1px solid ${C.term};">终端</div>` +
    `<div style="flex:1;"></div>` +
    `<div style="display:flex;align-items:center;padding-right:18px;font-size:16px;">` +
    `<span>+</span><span style="margin-left:18px;">×</span>` +
    `</div></div>` +
    `<div style="padding:12px 18px 26px;font-family:Consolas, 'Courier New', monospace;font-size:16px;line-height:27px;white-space:pre-wrap;word-break:break-all;">` +
    `${renderCommandLine(opts, hasOutput)}${renderOutput(opts)}` +
    `</div></div>`
  );
}

/** 生成整张截图的 HTML：固定模板 + 代码着色 + 终端内容 */
export function codeShotHtml(opts: CodeShotOptions): string {
  const fileName = opts.fileName ?? "main.py";
  const output = (opts.output ?? "").replace(/\n+$/, "");
  const error = (opts.error ?? "").replace(/\n+$/, "");
  const code = (opts.code ?? "")
    .replace(/\r\n/g, "\n")
    .replace(/\r/g, "\n")
    // 缩进参考线按 4 空格一层算，混进 tab 会错位
    .replace(/\t/g, "    ");

  const codeArea = renderCodeArea(code);
  const terminalArea = renderTerminalArea(opts, Boolean(output || error));

  // 用函数形式替换：代码/输出里出现的 `$&`、`$1` 不会被当成替换模式
  return template
    .replace(/\{\{FILE_NAME\}\}/g, () => esc(fileName))
    .replace(/\{\{CODE_AREA\}\}/g, () => codeArea)
    .replace(/\{\{TERMINAL_AREA\}\}/g, () => terminalArea);
}

/** 渲染并落盘，返回 PNG 的路径与尺寸 */
export async function saveCodeShot(opts: CodeShotOptions): Promise<PngReport> {
  const html = codeShotHtml(opts);
  const data = await htmlToPngDataUrl(html, {
    // 宽度跟着最长一行走：固定宽度会在右侧留一大片空白，看着不像截图
    width: "auto",
    minWidth: 400,
    maxWidth: opts.width ?? 1080,
    scale: opts.scale ?? 2,
    background: C.bg,
  });
  return toolSavePng({ data });
}
