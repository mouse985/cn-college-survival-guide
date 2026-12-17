import { useEffect, useState } from "react";
import ResearchMarkdown from "./ResearchMarkdown";
import { researchReadDataUrl, researchReadDocText, researchReadFile, researchReadSheet } from "../api";

interface Props {
  sessionId: string;
  /** 当前要预览的文件（工程文件夹相对路径，如 workspace/uploads/a.pdf） */
  rel: string | null;
  onOpenSource: (rel: string) => void;
  /** 文档里的链接：宿主切到工作台浏览器页签导航 */
  onOpenLink: (url: string) => void;
}

const IMAGE_EXTS = ["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "tif", "tiff"];
const PARSED_EXTS = ["docx", "pptx"];
const TABLE_EXTS = ["csv", "tsv"];
const SHEET_EXTS = ["xlsx", "xls"];
/** PDF 原版式渲染的页数上限：超出如实截断（完整文本模型可经 read_file 读 .parsed） */
const PDF_MAX_PAGES = 60;

function extOf(rel: string): string {
  const base = rel.split("/").pop() ?? rel;
  return base.includes(".") ? base.split(".").pop()!.toLowerCase() : "";
}

/** 最小 CSV/TSV 行解析：处理引号包裹与转义引号（split(',') 处理不了内嵌逗号） */
function parseDelimited(text: string, delim: string): string[][] {
  const rows: string[][] = [];
  let row: string[] = [];
  let cell = "";
  let inQuotes = false;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (inQuotes) {
      if (c === '"') {
        if (text[i + 1] === '"') {
          cell += '"';
          i++;
        } else {
          inQuotes = false;
        }
      } else {
        cell += c;
      }
    } else if (c === '"') {
      inQuotes = true;
    } else if (c === delim) {
      row.push(cell);
      cell = "";
    } else if (c === "\n") {
      row.push(cell);
      rows.push(row);
      row = [];
      cell = "";
    } else if (c !== "\r") {
      cell += c;
    }
  }
  if (cell !== "" || row.length > 0) {
    row.push(cell);
    rows.push(row);
  }
  return rows;
}

type Mode = "md" | "image" | "parsed" | "sheet" | "table" | "pdf";

/* eslint-disable @typescript-eslint/no-explicit-any */
/** 加载 pdf.js（public/pdfjs/ 的官方构建）。
 *
 * 不能用动态 import：Vite 会把 import 请求改写成 ?import 再做模块分析，
 * 而 public 目录的静态文件不参与模块分析，dev 下直接 Failed to fetch。
 * 改用注入 type="module" 的 script：浏览器原生加载，URL 原样直达静态文件，
 * dev 与打包两种形态行为一致。加载完成后库挂在 window.pdfjsLib。 */
async function loadPdfJs(): Promise<any> {
  const w = window as any;
  if (w.pdfjsLib) return w.pdfjsLib;
  await new Promise<void>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("pdf.js 加载超时（5s）")), 5000);
    const done = () => {
      clearTimeout(timer);
      resolve();
    };
    window.addEventListener("pdfjs-ready", done, { once: true });
    const s = document.createElement("script");
    s.type = "module";
    s.textContent = [
      'import * as pdfjsLib from "/pdfjs/pdf.min.mjs";',
      "window.pdfjsLib = pdfjsLib;",
      'window.dispatchEvent(new Event("pdfjs-ready"));',
    ].join("\n");
    s.addEventListener("error", () => {
      clearTimeout(timer);
      reject(new Error("pdf.js 脚本加载失败（public/pdfjs/pdf.min.mjs 不可达）"));
    });
    document.head.appendChild(s);
  });
  w.GlobalWorkerOptions = w.pdfjsLib.GlobalWorkerOptions;
  w.pdfjsLib.GlobalWorkerOptions.workerSrc = "/pdfjs/pdf.worker.min.mjs";
  return w.pdfjsLib;
}

/** PDF 原版式渲染：逐页画到 canvas 转图片（只读视图，页数超限如实截断） */
async function renderPdf(dataUrl: string, onProgress: (pages: string[]) => void): Promise<void> {
  const pdfjsLib = await loadPdfJs();
  const bytes = Uint8Array.from(atob(dataUrl.slice(dataUrl.indexOf("base64,") + 7)), (c) => c.charCodeAt(0));
  const doc = await pdfjsLib.getDocument({ data: bytes }).promise;
  const out: string[] = [];
  const total = Math.min(doc.numPages, PDF_MAX_PAGES);
  for (let i = 1; i <= total; i++) {
    const page = await doc.getPage(i);
    const base = page.getViewport({ scale: 1 });
    // 按 900px 宽度缩放：低 DPI 阅读清晰度与内存的折中
    const scale = Math.min(2, Math.max(1, 900 / base.width));
    const viewport = page.getViewport({ scale });
    const canvas = document.createElement("canvas");
    canvas.width = Math.floor(viewport.width);
    canvas.height = Math.floor(viewport.height);
    const ctx = canvas.getContext("2d")!;
    await page.render({ canvasContext: ctx, viewport, background: "#ffffff" }).promise;
    out.push(canvas.toDataURL("image/jpeg", 0.92));
    onProgress([...out]);
  }
}

/**
 * 文档预览：Markdown 直读；图片转 data URL（tiff 后端转 png）；PDF 用 pdf.js 原版式渲染；
 * docx/pptx 实时解析出文本；xlsx/xls 按需解析成表格；csv/tsv 读文本渲染表格；
 * 预览不出原文的格式如实提示。
 */
export default function ResearchDocs({ sessionId, rel, onOpenSource, onOpenLink }: Props) {
  const [content, setContent] = useState("");
  const [dataUrl, setDataUrl] = useState("");
  const [sheets, setSheets] = useState<{ name: string; rows: string[][] }[]>([]);
  const [pdfPages, setPdfPages] = useState<string[]>([]);
  const [mode, setMode] = useState<Mode>("md");
  const [error, setError] = useState("");

  useEffect(() => {
    if (!rel) {
      setContent("");
      setDataUrl("");
      setSheets([]);
      setPdfPages([]);
      setMode("md");
      setError("");
      return;
    }
    let alive = true;
    setContent("");
    setDataUrl("");
    setSheets([]);
    setPdfPages([]);
    setError("");
    const ext = extOf(rel);
    if (IMAGE_EXTS.includes(ext)) {
      setMode("image");
      void researchReadDataUrl(sessionId, rel)
        .then((v) => {
          if (alive) setDataUrl(v.dataUrl);
        })
        .catch((e) => alive && setError(String(e)));
      return () => {
        alive = false;
      };
    }
    if (ext === "pdf") {
      // PDF 原版式（原版只读）：pdf.js 逐页渲染；失败时如实报错，不落解析文本
      setMode("pdf");
      void researchReadDataUrl(sessionId, rel)
        .then((v) => renderPdf(v.dataUrl, (pages) => alive && setPdfPages(pages)))
        .catch((e) => {
          if (alive) setError(`PDF 原版式渲染失败：${String(e)}`);
        });
      return () => {
        alive = false;
      };
    }
    if (SHEET_EXTS.includes(ext)) {
      // xlsx/xls：后端 calamine 按需解析（上传的与代码产出的都支持）
      setMode("sheet");
      void researchReadSheet(sessionId, rel)
        .then((v) => {
          if (alive) setSheets(v.sheets ?? []);
        })
        .catch((e) => alive && setError(String(e)));
      return () => {
        alive = false;
      };
    }
    if (TABLE_EXTS.includes(ext)) {
      setMode("table");
      void researchReadFile(sessionId, rel)
        .then((v) => {
          if (alive) setSheets([{ name: rel.split("/").pop() ?? rel, rows: parseDelimited(v.content, ext === "tsv" ? "\t" : ",") }]);
        })
        .catch((e) => alive && setError(String(e)));
      return () => {
        alive = false;
      };
    }
    if (PARSED_EXTS.includes(ext)) {
      // docx/pptx：实时解析（智能体自己产出的文档没有 .parsed，统一走按需解析）
      setMode("parsed");
      void researchReadDocText(sessionId, rel)
        .then((v) => {
          if (alive) setContent(v.content);
        })
        .catch((e) => alive && setError(String(e)));
      return () => {
        alive = false;
      };
    }
    setMode("md");
    void researchReadFile(sessionId, rel)
      .then((v) => {
        if (alive) {
          setContent(v.content);
          setError("");
        }
      })
      .catch((e) => alive && setError(String(e)));
    return () => {
      alive = false;
    };
  }, [sessionId, rel]);

  if (!rel) {
    return <div className="ra-docs-empty">从右侧「文件」树双击一个文件预览（Markdown、上传的 PDF/Office/图片、表格）。</div>;
  }
  const title = rel.split("/").pop() ?? rel;
  return (
    <div className="ra-docs">
      <div className="ra-docs-bar">
        <span title={rel}>{title}</span>
        {mode === "md" && (
          <button type="button" onClick={() => onOpenSource(rel)}>
            源码
          </button>
        )}
        {mode === "table" && (
          <button type="button" onClick={() => onOpenSource(rel)}>
            源码
          </button>
        )}
      </div>
      {error ? (
        <div className="ra-f-error">{error}</div>
      ) : mode === "image" ? (
        <div className="ra-docs-body ra-docs-imgwrap">
          {dataUrl ? <img className="ra-docs-img" src={dataUrl} alt={title} /> : <div className="ra-f-loading">读取中…</div>}
        </div>
      ) : mode === "pdf" ? (
        <div className="ra-docs-body ra-docs-pdfwrap">
          {pdfPages.length === 0 ? <div className="ra-f-loading">PDF 渲染中…</div> : null}
          {pdfPages.map((src, i) => (
            <img key={i} className="ra-docs-pdfpage" src={src} alt={`第 ${i + 1} 页`} />
          ))}
          {pdfPages.length > 0 && <div className="ra-docs-note">原版式只读预览（图片由页面渲染而来，文献全文与图表数字以模型解析为准）</div>}
        </div>
      ) : mode === "sheet" || mode === "table" ? (
        <div className="ra-docs-body">
          {sheets.length === 0 ? <div className="ra-f-loading">解析中…</div> : null}
          {sheets.map((s) => (
            <div key={s.name} className="ra-docs-sheet">
              {sheets.length > 1 && <div className="ra-docs-note">工作表：{s.name}</div>}
              <table className="ra-docs-table">
                <tbody>
                  {s.rows.map((row, i) => (
                    <tr key={i}>
                      {row.map((cell, j) => (
                        <td key={j}>{cell}</td>
                      ))}
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          ))}
          {mode === "sheet" && sheets.length > 0 && <div className="ra-docs-note">超过 500 行或 60 列的工作表已截断</div>}
        </div>
      ) : (
        <div className="ra-docs-body">
          {mode === "parsed" && <div className="ra-docs-note">文档解析文本预览（版式与图片不保留）</div>}
          <ResearchMarkdown text={content} onOpenLink={onOpenLink} />
        </div>
      )}
    </div>
  );
}
