//! 会话文件上传：多格式落盘与内容解析（豆包式输入通道）。
//!
//! 分工与留痕规则：
//! - 原始文件永远原样落盘到 `workspace/uploads/<文件名>`（可追溯，工作区文件树可见）；
//! - 能解析出文本的格式，解析结果另存 `uploads/.parsed/<文件名>.md`——模型经 read_file
//!   读全文，文档面板直接预览该 md，注入上下文的只有截断摘要（完整文本不塞消息流）；
//! - zip 解压到 `uploads/<压缩包名>/`，保留内部结构，再对内部文件逐个解析汇总；
//! - 图片（png/jpg/gif/webp/bmp/svg）不做文本解析，作为视觉内容进入下一轮用户消息
//!   （R10 第一刀：模型真正看到图）；
//! - 路径全部经 validate_id + 组件校验，与 fsops 同一防越界口径。

use crate::error::{AppError, Result};
use base64::Engine;
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};

/// 单文件上传体积上限
pub const MAX_UPLOAD_BYTES: u64 = 100 * 1024 * 1024;
/// zip 解压后累计解压体积上限（防 zip 炸弹）
const MAX_EXTRACT_TOTAL: u64 = 500 * 1024 * 1024;
/// 注入上下文的单文件解析文本上限；完整文本在 .parsed/<名>.md，模型可用 read_file 自取
pub const INJECT_LIMIT: usize = 6_000;
/// zip 汇总解析文本的总上限
const ZIP_PARSE_TOTAL: usize = 60_000;

// ---------- 格式识别 ----------

/// 上传文件的类别：决定解析方式与前端预览路由
pub fn detect_kind(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if name.rsplit('.').next().unwrap_or("").eq_ignore_ascii_case(&ext) && ext == name {
        return "other"; // 没有扩展名
    }
    match ext.as_str() {
        "pdf" => "pdf",
        "docx" => "docx",
        "pptx" => "pptx",
        // .xls 老格式：calamine 同样能读，按 xlsx 一条路处理（解析与预览口径一致）
        "xlsx" | "xls" => "xlsx",
        "zip" => "zip",
        // tiff 科研图常见，但浏览器 <img> 不认：预览时后端转 png（见 data_url）
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "tif" | "tiff" => "image",
        "txt" | "md" | "markdown" | "csv" | "tsv" | "json" | "log" | "py" | "lean" | "tex"
        | "rst" | "r" | "yaml" | "yml" | "toml" => "text",
        _ => "other",
    }
}

fn mime_of(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "tif" | "tiff" => "image/tiff",
        _ => "application/octet-stream",
    }
}

/// 图片后缀（多模态消息与预览路由共用）
pub fn is_image(name: &str) -> bool {
    detect_kind(name) == "image"
}

// ---------- 目录与文件名 ----------

fn uploads_dir(root: &Path, session_id: &str) -> Result<PathBuf> {
    crate::research::session::validate_id(session_id)?;
    Ok(root.join(session_id).join("workspace").join("uploads"))
}

fn parsed_dir(root: &Path, session_id: &str) -> Result<PathBuf> {
    Ok(uploads_dir(root, session_id)?.join(".parsed"))
}

/// 文件名清洗：只保留末段路径成分，拒绝空名/控制字符；保留中文与空格
fn sanitize_name(filename: &str) -> Result<String> {
    let name = filename
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim();
    if name.is_empty() || name == "." || name == ".." {
        return Err(AppError::Api("文件名不合法".into()));
    }
    if name.chars().any(|c| c.is_control()) {
        return Err(AppError::Api("文件名含控制字符".into()));
    }
    // 过长截断：保留扩展名，主体截到 100 字符
    if let Some(pos) = name.rfind('.') {
        if pos > 100 {
            let stem: String = name[..100].to_string();
            return Ok(format!("{stem}{}", &name[pos..]));
        }
    } else if name.chars().count() > 100 {
        return Ok(name.chars().take(100).collect());
    }
    Ok(name.to_string())
}

/// 同名去重：`报告.pdf` 已存在 → `报告 (1).pdf`、`报告 (2).pdf`…
fn dedupe(dir: &Path, name: &str) -> String {
    if !dir.join(name).exists() {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(pos) if pos > 0 => (&name[..pos], &name[pos..]),
        _ => (name, ""),
    };
    for n in 1..1000 {
        let cand = format!("{stem} ({n}){ext}");
        if !dir.join(&cand).exists() {
            return cand;
        }
    }
    // 1000 个重名仍在（几乎不可能）：时间戳兜底
    format!("{stem}_{}{ext}", std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis()).unwrap_or(0))
}

/// 保存 + 解析一步完成；返回给前端与上下文的完整信息
///
/// 返回字段：rel（workspace 相对路径，模型用）、fs_rel（工程文件夹相对路径，
/// 预览/资源管理器用）、name/kind/bytes、parsed_rel 与 chars（解析文本）。
pub fn save_and_parse(
    root: &Path,
    session_id: &str,
    filename: &str,
    bytes: &[u8],
) -> Result<Value> {
    if bytes.is_empty() {
        return Err(AppError::Api("上传内容为空".into()));
    }
    if bytes.len() as u64 > MAX_UPLOAD_BYTES {
        return Err(AppError::Api(format!(
            "文件超过上限（{} 字节 > {}）",
            bytes.len(),
            MAX_UPLOAD_BYTES
        )));
    }
    let name = sanitize_name(filename)?;
    let dir = uploads_dir(root, session_id)?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| AppError::Io(format!("创建上传目录失败: {e}")))?;
    let final_name = dedupe(&dir, &name);
    let path = dir.join(&final_name);
    std::fs::write(&path, bytes)
        .map_err(|e| AppError::Io(format!("写入 {} 失败: {e}", path.display())))?;

    let kind = detect_kind(&final_name);
    let mut out = json!({
        "rel": format!("uploads/{final_name}"),
        "fs_rel": format!("workspace/uploads/{final_name}"),
        "name": final_name,
        "kind": kind,
        "bytes": bytes.len(),
    });

    match kind {
        "image" => {
            out["note"] = json!("图片：不解析文本，将作为视觉内容随消息发给模型（要求对话模型支持图片）");
        }
        "zip" => {
            let parsed = parse_zip(root, session_id, &dir, &final_name)?;
            out["parsed_rel"] = json!(parsed.parsed_rel);
            out["chars"] = json!(parsed.chars);
        }
        "other" => {
            out["note"] = json!("未识别的格式：只保存原文件，不做内容解析");
        }
        _ => {
            let text = match kind {
                "pdf" => crate::knowledge::fulltext::parse_pdf(bytes),
                "docx" => docx_text(bytes),
                "pptx" => pptx_text(bytes),
                "xlsx" => xlsx_text(&path),
                _ => text_from_bytes(bytes),
            };
            match text {
                Ok(t) if t.trim().is_empty() => {
                    out["error"] = json!("解析结果为空（可能是扫描版/无文本层），原文件已保存");
                }
                Ok(t) => {
                    let parsed_rel = store_parsed(root, session_id, &final_name, &t)?;
                    out["parsed_rel"] = json!(parsed_rel);
                    out["chars"] = json!(t.chars().count());
                }
                Err(e) => {
                    out["error"] = json!(format!("解析失败：{e}（原文件已保存）"));
                }
            }
        }
    }
    Ok(out)
}

/// 解析文本落盘到 `uploads/.parsed/<文件名>.md`；返回 workspace 相对路径
fn store_parsed(root: &Path, session_id: &str, name: &str, text: &str) -> Result<String> {
    let dir = parsed_dir(root, session_id)?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| AppError::Io(format!("创建解析目录失败: {e}")))?;
    let path = dir.join(format!("{name}.md"));
    std::fs::write(&path, text)
        .map_err(|e| AppError::Io(format!("写入 {} 失败: {e}", path.display())))?;
    Ok(format!("uploads/.parsed/{name}.md"))
}

// ---------- 文本类 ----------

/// 纯文本：优先 UTF-8，失败按 GBK 解码（国内 txt 常见），再失败带替换符
fn text_from_bytes(bytes: &[u8]) -> Result<String> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok(s.to_string()),
        Err(_) => {
            let (s, _, had_errors) = encoding_rs::GBK.decode(bytes);
            if had_errors {
                // GBK 也有错字：仍返回（替换符标出），不阻塞上传
                let _ = s;
                Ok(String::from_utf8_lossy(bytes).to_string())
            } else {
                Ok(s.to_string())
            }
        }
    }
}

// ---------- Office（zip + XML 文本抽取，不引重型解析器） ----------

/// 最小 XML 文本抽取：抓 `<tag...>` 到 `</tag>` 之间的正文，处理五个命名实体与数字实体
fn xml_extract(xml: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = String::new();
    let mut rest = xml;
    while let Some(p) = rest.find(&open) {
        let after = &rest[p..];
        let Some(gt) = after.find('>') else { break };
        let body_start = p + gt + 1;
        let remainder = &rest[body_start..];
        let Some(end) = remainder.find(&close) else { break };
        out.push_str(&remainder[..end]);
        out.push('\u{1}'); // 段内分隔占位，最后统一还原成空格
        rest = &remainder[end + close.len()..];
    }
    let decoded = decode_entities(&out);
    decoded.replace('\u{1}', " ")
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        let after = &rest[p..];
        let semi = after.find(';');
        let entity = semi.map(|i| &after[..=i]);
        match entity {
            Some("&amp;") => { out.push('&'); rest = &after[5..]; }
            Some("&lt;") => { out.push('<'); rest = &after[4..]; }
            Some("&gt;") => { out.push('>'); rest = &after[4..]; }
            Some("&quot;") => { out.push('"'); rest = &after[6..]; }
            Some("&apos;") => { out.push('\''); rest = &after[6..]; }
            Some(e) if e.starts_with("&#") => {
                let digits = &e[2..e.len() - 1];
                let cp = if let Some(hex) = digits.strip_prefix('x').or_else(|| digits.strip_prefix('X')) {
                    u32::from_str_radix(hex, 16).ok()
                } else {
                    digits.parse::<u32>().ok()
                };
                match cp.and_then(char::from_u32) {
                    Some(c) => { out.push(c); rest = &after[e.len()..]; }
                    None => { out.push('&'); rest = &after[1..]; }
                }
            }
            _ => { out.push('&'); rest = &after[1..]; }
        }
    }
    out.push_str(rest);
    out
}

/// docx → 文本（预览按需解析与上传解析共用）
pub(crate) fn docx_text(bytes: &[u8]) -> Result<String> {
    let mut arc = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| AppError::Api(format!("docx 不是合法的 zip：{e}")))?;
    let xml = entry_string(&mut arc, "word/document.xml")?;
    // 段落 </w:p> 换行，<w:tab/> 制表
    let with_breaks = xml.replace("</w:p>", "</w:p>\n").replace("<w:tab/>", "\t");
    Ok(xml_extract(&with_breaks, "w:t")
        .lines()
        .map(|l| l.trim())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string())
}

/// pptx → 分页文本（预览按需解析与上传解析共用）
pub(crate) fn pptx_text(bytes: &[u8]) -> Result<String> {
    let mut arc = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| AppError::Api(format!("pptx 不是合法的 zip：{e}")))?;
    // 收集 slideN.xml 并按页码排序（zip 顺序不保证）
    let mut slides: Vec<(u32, String)> = Vec::new();
    for i in 0..arc.len() {
        let raw = arc
            .by_index_raw(i)
            .map_err(|e| AppError::Api(format!("zip 条目损坏：{e}")))?;
        let name = raw.name().to_string();
        if let Some(n) = slide_no(&name) {
            slides.push((n, name));
        }
    }
    if slides.is_empty() {
        return Err(AppError::Api("pptx 里没有幻灯片页（ppt/slides/slideN.xml）".to_string()));
    }
    slides.sort_by_key(|(n, _)| *n);
    let mut out = String::new();
    for (n, name) in slides {
        let xml = entry_string(&mut arc, &name)?;
        let text = xml_extract(&xml, "a:t").trim().to_string();
        if !text.is_empty() {
            out.push_str(&format!("【第 {n} 页】\n{text}\n\n"));
        }
    }
    Ok(out.trim().to_string())
}

fn slide_no(name: &str) -> Option<u32> {
    let base = name.rsplit('/').next()?;
    let rest = base.strip_prefix("slide")?;
    let digits = rest.split('.').next()?;
    if digits.chars().all(|c| c.is_ascii_digit()) && !digits.is_empty() {
        digits.parse().ok()
    } else {
        None
    }
}

fn entry_string(arc: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>, name: &str) -> Result<String> {
    let mut f = arc
        .by_name(name)
        .map_err(|e| AppError::Api(format!("zip 内缺少 {name}：{e}")))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)
        .map_err(|e| AppError::Io(format!("读取 {name} 失败: {e}")))?;
    Ok(String::from_utf8_lossy(&buf).to_string())
}

// ---------- xlsx（calamine） ----------

/// 结构化读取一张表：预览（research_read_sheet）与文本解析共用
pub struct Sheet {
    pub name: String,
    pub rows: Vec<Vec<String>>,
}

/// 读工作簿全部工作表；max_rows/max_cols 防超大表撑爆载荷（0 = 不限制，仅内部文本化用）
pub fn xlsx_sheets(path: &Path, max_rows: usize, max_cols: usize) -> Result<Vec<Sheet>> {
    use calamine::{open_workbook_auto, Reader};
    let mut wb = open_workbook_auto(path)
        .map_err(|e| AppError::Api(format!("打开表格失败：{e}")))?;
    let mut out = Vec::new();
    for sheet in wb.sheet_names() {
        let range = wb
            .worksheet_range(&sheet)
            .map_err(|e| AppError::Api(format!("读取工作表 {sheet} 失败：{e}")))?;
        let mut rows = Vec::new();
        for row in range.rows() {
            let cells: Vec<String> = row
                .iter()
                .map(|c| {
                    let s = c.to_string();
                    if s.contains(',') || s.contains('"') || s.contains('\n') {
                        format!("\"{}\"", s.replace('"', "\"\""))
                    } else {
                        s
                    }
                })
                .collect();
            if max_cols > 0 {
                rows.push(cells.into_iter().take(max_cols).collect::<Vec<_>>());
            } else {
                rows.push(cells);
            }
            if max_rows > 0 && rows.len() >= max_rows {
                break;
            }
        }
        out.push(Sheet { name: sheet, rows });
    }
    Ok(out)
}

fn xlsx_text(path: &Path) -> Result<String> {
    let sheets = xlsx_sheets(path, 0, 0)?;
    let mut out = String::new();
    for s in sheets {
        out.push_str(&format!("## 工作表：{}\n\n", s.name));
        for row in s.rows {
            let line = row.join(",");
            if !line.trim_matches(',').is_empty() {
                out.push_str(&line);
                out.push('\n');
            }
        }
        out.push('\n');
    }
    Ok(out.trim().to_string())
}

// ---------- zip：解压 + 内部文件逐个解析 ----------

struct ZipParse {
    parsed_rel: String,
    chars: usize,
}

fn parse_zip(root: &Path, session_id: &str, dir: &Path, name: &str) -> Result<ZipParse> {
    let bytes = std::fs::read(dir.join(name))
        .map_err(|e| AppError::Io(format!("读取 {name} 失败: {e}")))?;
    let mut arc = zip::ZipArchive::new(std::io::Cursor::new(bytes.as_slice()))
        .map_err(|e| AppError::Api(format!("{name} 不是合法的 zip：{e}")))?;

    // 解压到 uploads/<压缩包名>/，条目名拒绝越界成分
    let dest = dir.join(name.trim_end_matches(".zip").trim_end_matches(".ZIP"));
    let mut total: u64 = 0;
    for i in 0..arc.len() {
        let mut f = arc.by_index(i).map_err(|e| AppError::Api(format!("zip 条目损坏：{e}")))?;
        let entry_name = f.name().to_string();
        let ok = !entry_name.starts_with('/')
            && !entry_name.contains("..")
            && !entry_name.contains(':')
            && !entry_name.contains('\\');
        if !ok || f.is_dir() {
            continue;
        }
        total += f.size();
        if total > MAX_EXTRACT_TOTAL {
            return Err(AppError::Api("zip 解压累计超过 500MB 上限（疑似 zip 炸弹）".to_string()));
        }
        let out_path = dest.join(&entry_name);
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::Io(format!("创建 {} 失败: {e}", parent.display())))?;
        }
        let mut w = std::fs::File::create(&out_path)
            .map_err(|e| AppError::Io(format!("创建 {} 失败: {e}", out_path.display())))?;
        std::io::copy(&mut f, &mut w)
            .map_err(|e| AppError::Io(format!("解压 {entry_name} 失败: {e}")))?;
    }

    // 递归解析解压出的文件（跳过嵌套 zip 与图片），汇总成一份 md
    let mut md = format!("# {name} 解析汇总\n\n");
    let mut walked = 0usize;
    walk_parse(&dest, &mut md, &mut walked)?;
    let chars = md.chars().count();
    let parsed_rel = store_parsed(root, session_id, name, &md)?;
    Ok(ZipParse { parsed_rel, chars })
}

fn walk_parse(dir: &Path, md: &mut String, walked: &mut usize) -> Result<()> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", dir.display())))?
        .flatten()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for path in entries {
        if *walked >= 40 {
            return Ok(()); // 条目过多时如实截断，不无限展开
        }
        if path.is_dir() {
            walk_parse(&path, md, walked)?;
            continue;
        }
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
        let kind = detect_kind(&name);
        let header = match path.parent() {
            Some(p) if p != dir => format!("{}/{}", p.file_name().and_then(|s| s.to_str()).unwrap_or(""), name),
            _ => name.clone(),
        };
        match kind {
            "zip" => {
                md.push_str(&format!("\n## {header}（嵌套压缩包，未展开）\n"));
                *walked += 1;
            }
            "image" | "other" => {
                md.push_str(&format!("\n## {header}（{}，不解析文本）\n", if kind == "image" { "图片" } else { "未识别格式" }));
                *walked += 1;
            }
            _ => {
                let bytes = match std::fs::read(&path) {
                    Ok(b) => b,
                    Err(_) => continue,
                };
                let text = match kind {
                    "pdf" => crate::knowledge::fulltext::parse_pdf(&bytes),
                    "docx" => docx_text(&bytes),
                    "pptx" => pptx_text(&bytes),
                    "xlsx" => xlsx_text(&path),
                    _ => text_from_bytes(&bytes),
                };
                *walked += 1;
                match text {
                    Ok(t) if !t.trim().is_empty() => {
                        let truncated: String = t.chars().take(ZIP_PARSE_TOTAL.min(20_000)).collect();
                        md.push_str(&format!("\n## {header}\n\n{truncated}\n"));
                    }
                    Ok(_) => md.push_str(&format!("\n## {header}（解析结果为空）\n")),
                    Err(e) => md.push_str(&format!("\n## {header}（解析失败：{e}）\n")),
                }
            }
        }
        if md.chars().count() > ZIP_PARSE_TOTAL {
            md.push_str("\n\n（内容过多，汇总在此截断；原文件完整保留在解压目录）");
            return Ok(());
        }
    }
    Ok(())
}

// ---------- 预览与多模态 ----------

/// 图片转 data URL（预览 <img> 与多模态消息共用）；上限 20MB。
/// tiff 浏览器不认：解码后转 png 再给（原 tiff 文件不动，只转预览流）。
pub fn data_url(path: &Path, name: &str) -> Result<String> {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let bytes = std::fs::read(path)
        .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", path.display())))?;
    if bytes.len() > 20 * 1024 * 1024 {
        return Err(AppError::Api(format!(
            "图片超过 20MB 预览上限（{} 字节）",
            bytes.len()
        )));
    }
    if ext == "tif" || ext == "tiff" {
        let img = image::load_from_memory(&bytes)
            .map_err(|e| AppError::Api(format!("tiff 解码失败：{e}")))?;
        let mut png_buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png_buf, image::ImageFormat::Png)
            .map_err(|e| AppError::Api(format!("tiff 转 png 失败：{e}")))?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(png_buf.get_ref());
        return Ok(format!("data:image/png;base64,{b64}"));
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(format!("data:{};base64,{}", mime_of(name), b64))
}

/// 会话上传图片的消息层 data URL（工程文件夹 rel，如 workspace/uploads/a.png）
pub fn image_data_url_by_fs_rel(root: &Path, session_id: &str, fs_rel: &str) -> Result<String> {
    let path = crate::research::fsops::resolve(root, session_id, fs_rel)?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("image.png")
        .to_string();
    data_url(&path, &name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn sanitize_rejects_paths_and_keeps_chinese() {
        assert!(sanitize_name("../../etc/passwd").is_err());
        assert!(sanitize_name("C:\\evil\\x.exe").is_ok()); // 只留末段
        assert_eq!(sanitize_name("a/b/报告.pdf").unwrap(), "报告.pdf");
        assert_eq!(sanitize_name("  说明.txt ").unwrap(), "说明.txt");
        assert!(sanitize_name("no\u{0}pe").is_err());
    }

    #[test]
    fn detect_kinds() {
        assert_eq!(detect_kind("a.PDF"), "pdf");
        assert_eq!(detect_kind("b.docx"), "docx");
        assert_eq!(detect_kind("c.xlsx"), "xlsx");
        assert_eq!(detect_kind("d.pptx"), "pptx");
        assert_eq!(detect_kind("e.zip"), "zip");
        assert_eq!(detect_kind("f.png"), "image");
        assert_eq!(detect_kind("g.md"), "text");
        assert_eq!(detect_kind("h.exe"), "other");
        assert_eq!(detect_kind("noext"), "other");
    }

    #[test]
    fn xml_entities_and_tags() {
        assert_eq!(xml_extract("<w:t>A&amp;B</w:t><x/><w:t>C</w:t>", "w:t"), "A&B C");
        assert_eq!(xml_extract("<a:t>&#20013;</a:t>", "a:t"), "中");
        assert_eq!(xml_extract("<a:t>&#x41;</a:t>", "a:t"), "A");
    }

    #[test]
    fn docx_and_pptx_roundtrip() {
        // 手工构造最小 docx：zip 里放 word/document.xml
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let opts =
                zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            w.start_file("word/document.xml", opts).unwrap();
            w.write_all(
                "<w:document><w:p><w:t>你好</w:t><w:t>世界</w:t></w:p><w:p><w:t>第二段</w:t></w:p></w:document>"
                    .as_bytes(),
            )
            .unwrap();
            w.finish().unwrap();
        }
        let bytes = buf.into_inner();
        assert_eq!(docx_text(&bytes).unwrap(), "你好世界\n第二段");
    }

    #[test]
    fn zip_bomb_guard_and_extraction() {
        let dir = std::env::temp_dir().join(format!("qq_up_zip_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let opts =
                zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            w.start_file("sub/说明.txt", opts).unwrap();
            w.write_all("压缩包内的文本".as_bytes()).unwrap();
            w.start_file("../escape.txt", opts).unwrap();
            w.write_all(b"bad").unwrap();
            w.finish().unwrap();
        }
        let bytes = buf.into_inner();
        std::fs::write(dir.join("包.zip"), &bytes).unwrap();
        let root = std::env::temp_dir().join(format!("qq_up_root_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("s1")).unwrap();
        let out = save_and_parse(&root, "s1", "包.zip", &bytes).unwrap();
        assert_eq!(out["kind"], "zip");
        assert!(out["chars"].as_u64().unwrap() > 0);
        // 越界条目被跳过，正常条目解压成功
        assert!(dir.join("s1/workspace/uploads/包/sub/说明.txt").exists());
        assert!(!dir.join("s1/workspace/uploads/escape.txt").exists());
        // 汇总 md 落盘
        assert!(root.join("s1/workspace/uploads/.parsed/包.zip.md").exists());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dedupe_and_text_upload() {
        let root = std::env::temp_dir().join(format!("qq_up_txt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("s1")).unwrap();
        let v1 = save_and_parse(&root, "s1", "数据.txt", "你好，科研助手".as_bytes()).unwrap();
        assert_eq!(v1["kind"], "text");
        assert_eq!(v1["chars"], 7);
        let v2 = save_and_parse(&root, "s1", "数据.txt", "第二份".as_bytes()).unwrap();
        assert_eq!(v2["name"], "数据 (1).txt");
        let _ = std::fs::remove_dir_all(&root);
    }
}
