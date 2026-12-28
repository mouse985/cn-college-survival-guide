import { invoke } from "@tauri-apps/api/core";

/* ---------- 校园手写稿（与 src-tauri/src/cmd_xiaoyuan.rs 对应） ---------- */

/** 解析产物中的一页：尺寸（pt）与文本行数 */
export interface XiaoyuanPageInfo {
  page: number;
  width_pt: number;
  height_pt: number;
  lines: number;
}

/** 解析产物：bundle 目录 + 源 PDF + 每页信息 */
export interface XiaoyuanBundle {
  bundle_dir: string;
  pdf_path: string;
  source: string;
  pages: XiaoyuanPageInfo[];
}

/** 一页的框选表；rects 为 PDF 点坐标 [x0, y0, x1, y1] */
export interface XiaoyuanPageRects {
  page: number;
  rects: [number, number, number, number][];
}

/** 转换结果 */
export interface XiaoyuanConvertResult {
  output_pdf: string;
  pages: number;
  handwritten_lines: number;
  kept_lines: number;
  full_document: boolean;
  /** 无骨架/无匹配笔画而留白的字数（去重） */
  missing_chars: number;
  /** 实际叠加的涂改次数 */
  noise_marks: number;
}

/* ---------- 校园手写稿：解析 → 框选 → 转换 ---------- */

/** 导入文档并解析成转换器输入形态（docx 走 Word，pdf 直接解析） */
export function xiaoyuanParse(docPath: string): Promise<XiaoyuanBundle> {
  return invoke<XiaoyuanBundle>("xiaoyuan_parse", { docPath });
}

/** 取解析产物某一页的 PNG（data URL），左栏显示与框选用 */
export function xiaoyuanPageImage(bundleDir: string, page: number): Promise<string> {
  return invoke<string>("xiaoyuan_page_image", { bundleDir, page });
}

/** 提交正/反选表并转换；两表都为空时按「正选全文」处理。
 *  `exclude` 是错别字禁区，可与正/反选同时存在。 */
export function xiaoyuanConvert(
  bundleDir: string,
  positive: XiaoyuanPageRects[],
  negative: XiaoyuanPageRects[],
  exclude: XiaoyuanPageRects[],
  noiseFrequency: number,
  neatness: number,
  contrast: number,
  bleed: number,
  library: number,
): Promise<XiaoyuanConvertResult> {
  return invoke<XiaoyuanConvertResult>("xiaoyuan_convert", {
    bundleDir,
    positive,
    negative,
    exclude,
    noiseFrequency,
    neatness,
    contrast,
    bleed,
    library,
  });
}

/** 弹原生保存框，把生成的手写稿 PDF 保存到所选位置；取消返回 null */
export function xiaoyuanSavePdf(bundleDir: string): Promise<string | null> {
  return invoke<string | null>("xiaoyuan_save_pdf", { bundleDir });
}

/** 原生文件选择框：返回 docx / pdf 的绝对路径，取消时返回 null */
export function xiaoyuanPickDocument(): Promise<string | null> {
  return invoke<string | null>("xiaoyuan_pick_document");
}

/** 取转换后某页的预览图（PNG data URL） */
export function xiaoyuanPreviewImage(bundleDir: string, page: number): Promise<string> {
  return invoke<string>("xiaoyuan_preview_image", { bundleDir, page });
}

/** 校园撰写页窗口方向：安卓锁横屏 / 交还系统自动旋转，桌面端空操作 */
export function xiaoyuanSetOrientation(orientation: "landscape" | "portrait"): Promise<void> {
  return invoke("xiaoyuan_set_orientation", { orientation });
}
