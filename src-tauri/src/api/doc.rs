//! 题干附件的下载与文本抽取
//!
//! 老师把题目做进 Word 时，作业页的题面只剩一个文件名。智能体看不到文件内容，
//! 等于拿到一道空题干，所以必须在这里把文件下载下来、抽成纯文本再交给模型。
//!
//! 下载链路和网页里点附件卡片完全一致：
//!     1. 先请求 `/ananas/status/<objectId>`，拿到服务端签发的下载地址（`download`）；
//!     2. 再按这个地址取文件。
//! `objectId` 来自题块里的附件元素，两个请求都要带账号 cookie。
//! 直接拼 `d0.ananas.chaoxing.com/download/<objectId>` 会 403——那个节点不认裸链接。
//! `/ueditorupload/read` 这类链接本身就是文件接口，直接按原链接取。

use crate::api::client::ChaoxingClient;
use crate::error::{AppError, Result};
use crate::models::WorkAttachment;
use base64::Engine as _;
use std::io::{Cursor, Read};

/// 附件接口所在域：`/ueditorupload/read`、`/ananas/status` 都是相对路径
const ANANAS_BASE: &str = "https://mooc1-api.chaoxing.com";
/// 附件状态接口的 Referer：网页里的下载按钮就在这个模块页发起请求
const ANANAS_REFERER: &str =
    "https://mooc1-api.chaoxing.com/ananas/common-modules/attachment/insertCloud.html";
/// 文件下载的来源页
const REFERER: &str = "https://mooc1.chaoxing.com/";
/// 单份附件交给模型的最大字符数：再长就是在烧 token，题目关键信息通常在前几页
const MAX_CHARS: usize = 15_000;

/// 一份附件抽取后的结果
///
/// 智能体是多模态的，附件不能只当纯文本处理：
/// - `text`：docx 正文，直接拼进题面；
/// - `images`：docx 内嵌图片（已转成 JPEG data URL），作为多模态图片交给模型；
/// - `data_path`：csv/json 这类数据文件的落盘路径，
///   不能把几万行塞进 prompt；
/// - `file_path`：原文档在任务目录里的落盘路径（数据文件与 `data_path`
///   相同；docx 是主控供给阶段留下的原始文件，供复查与追溯）。
pub struct ExtractedAttachment {
    pub name: String,
    pub text: String,
    pub images: Vec<String>,
    pub data_path: Option<std::path::PathBuf>,
    pub file_path: Option<std::path::PathBuf>,
}

/// 单份附件最多提取的内嵌图片数（再多的多半是版式装饰，白烧 token）
const MAX_DOCX_IMAGES: usize = 8;
/// 内嵌图片长边上限（与题面图片一致，超过会被模型侧再次压缩）
const IMAGE_MAX_SIDE: u32 = 1400;
/// 内嵌图片 JPEG 质量
const IMAGE_QUALITY: u8 = 70;

/// 下载一份题干附件并按类型抽取
pub async fn attachment_extract(
    client: &ChaoxingClient,
    attachment: &WorkAttachment,
    task_dir: &std::path::Path,
) -> Result<ExtractedAttachment> {
    let name = display_name(attachment);

    if is_data_file(&attachment.suffix) {
        // objectId 与文件一一对应：已经落过盘就不再下载一遍
        let cached = data_file_path(&name, &attachment.suffix, task_dir);
        if cached.is_file() {
            let size = cached.metadata().map(|m| m.len()).unwrap_or(0);
            if size > 0 {
                crate::diag::log(
                    "work",
                    &format!("题目附件「{name}」已存在，跳过下载：{}", cached.display()),
                );
                return Ok(ExtractedAttachment {
                    name,
                    text: String::new(),
                    images: Vec::new(),
                    data_path: Some(cached.clone()),
                    file_path: Some(cached),
                });
            }
        }
    } else if attachment.suffix != "docx" {
        // 未知格式提前拒绝：不白下载一个读不了的文件
        return Err(AppError::Api(format!(
            "题目附件「{name}」是 .{} 格式，当前只能读取 .docx 与 csv 类数据文件；\
             请让老师把题目另存为 docx 后重新下发",
            attachment.suffix
        )));
    }

    // docx：原文也落盘到任务目录。主控供给阶段会提前调用本函数下载，
    // 之后做题阶段的重复调用直接从磁盘抽取，不再走网络。
    if attachment.suffix == "docx" {
        let docx_path = data_file_path(&name, &attachment.suffix, task_dir);
        let cached = if docx_path.is_file() {
            let size = docx_path.metadata().map(|m| m.len()).unwrap_or(0);
            if size > 0 {
                Some(
                    std::fs::read(&docx_path)
                        .map_err(|e| AppError::Api(format!("题目附件「{name}」读取失败: {e}")))?,
                )
            } else {
                None
            }
        } else {
            None
        };
        let bytes = match cached {
            Some(bytes) => {
                crate::diag::log(
                    "work",
                    &format!("题目附件「{name}」已存在，跳过下载：{}", docx_path.display()),
                );
                bytes
            }
            None => {
                let url = resolve_download_url(client, attachment).await?;
                let bytes = client
                    .get_file(&url, REFERER)
                    .await
                    .map_err(|e| AppError::Api(format!("题目附件「{name}」下载失败（{url}）: {e}")))?;
                if bytes.is_empty() {
                    return Err(AppError::Api(format!(
                        "题目附件「{name}」下载到 0 字节（{url}）"
                    )));
                }
                if looks_like_html(&bytes) {
                    return Err(AppError::Api(format!(
                        "题目附件「{name}」下载到的是网页而不是文件（{url}），链接可能已失效"
                    )));
                }
                crate::diag::log(
                    "work",
                    &format!("题目附件「{name}」下载完成：{} 字节（{url}）", bytes.len()),
                );
                bytes
            }
        };

        let text = docx_text(&bytes)
            .map_err(|e| AppError::Api(format!("题目附件「{name}」读取失败: {e}")))?;
        let images = docx_images(&bytes).unwrap_or_else(|e| {
            // 图片抽取失败不能让整题失败：正文文字仍然可用
            crate::diag::log("work", &format!("题目附件「{name}」内嵌图片抽取失败: {e}"));
            Vec::new()
        });

        let text = trim_text(&text);
        if text.is_empty() && images.is_empty() {
            return Err(AppError::Api(format!(
                "题目附件「{name}」里既没有文字也没有可识别的图片"
            )));
        }
        let text = if text.chars().count() > MAX_CHARS {
            let truncated: String = text.chars().take(MAX_CHARS).collect();
            format!("{truncated}\n（附件过长，后面内容已截断）")
        } else {
            text
        };
        crate::diag::log(
            "work",
            &format!(
                "题目附件「{name}」抽取到 {} 字、{} 张图",
                text.chars().count(),
                images.len()
            ),
        );
        // 抽取成功才落盘：损坏的下载内容不缓存，下次重下还有恢复机会
        std::fs::write(&docx_path, &bytes).map_err(|e| {
            AppError::Api(format!("写入附件原文失败（{}）: {e}", docx_path.display()))
        })?;
        return Ok(ExtractedAttachment {
            name,
            text,
            images,
            data_path: None,
            file_path: Some(docx_path),
        });
    }

    let url = resolve_download_url(client, attachment).await?;
    let bytes = client
        .get_file(&url, REFERER)
        .await
        .map_err(|e| AppError::Api(format!("题目附件「{name}」下载失败（{url}）: {e}")))?;
    if bytes.is_empty() {
        return Err(AppError::Api(format!(
            "题目附件「{name}」下载到 0 字节（{url}）"
        )));
    }
    if looks_like_html(&bytes) {
        return Err(AppError::Api(format!(
            "题目附件「{name}」下载到的是网页而不是文件（{url}），链接可能已失效"
        )));
    }
    crate::diag::log(
        "work",
        &format!("题目附件「{name}」下载完成：{} 字节（{url}）", bytes.len()),
    );

    // 数据文件必须原样落盘：模型要写 pandas 代码真的读它，不能抽成文本
    let path = save_data_file(&name, &attachment.suffix, &bytes, task_dir)?;
    crate::diag::log(
        "work",
        &format!(
            "题目附件「{name}」作为数据文件落盘：{}（{} 字节）",
            path.display(),
            bytes.len()
        ),
    );
    Ok(ExtractedAttachment {
        name,
        text: String::new(),
        images: Vec::new(),
        data_path: Some(path.clone()),
        file_path: Some(path),
    })
}

/// 附件是不是「要用 pandas 读」的数据文件（落盘不进 prompt）
///
/// 公开给输入口用：题目带了数据文件，就说明报告里的数字必须从数据里算，
/// 交付形态不能只判成纯 Word。
pub fn is_data_file(suffix: &str) -> bool {
    matches!(suffix, "csv" | "tsv" | "txt" | "json")
}

/// 把数据文件写进本次任务目录
///
/// 直接落在 `task_dir` 根目录：harness 执行前会 `chdir` 到这里，
/// 所以桌面和 Android 的真实 CPython 都能用
/// `pd.read_csv("文件名")` 直接读到。
fn save_data_file(
    name: &str,
    suffix: &str,
    bytes: &[u8],
    task_dir: &std::path::Path,
) -> Result<std::path::PathBuf> {
    std::fs::create_dir_all(task_dir)
        .map_err(|e| AppError::Api(format!("创建任务目录失败（{}）: {e}", task_dir.display())))?;
    let path = data_file_path(name, suffix, task_dir);
    std::fs::write(&path, bytes)
        .map_err(|e| AppError::Api(format!("写入数据文件失败（{}）: {e}", path.display())))?;
    Ok(path)
}

/// 数据文件在任务目录里的最终路径（补后缀 + 去掉路径分隔符）
fn data_file_path(name: &str, suffix: &str, task_dir: &std::path::Path) -> std::path::PathBuf {
    let mut file_name = name.trim().to_string();
    if !file_name
        .to_ascii_lowercase()
        .ends_with(&format!(".{suffix}"))
    {
        file_name = format!("{file_name}.{suffix}");
    }
    task_dir.join(sanitize_file_name(&file_name))
}

/// 文件名里不能出现路径分隔符，否则会写到任务目录外面
fn sanitize_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            other => other,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').to_string();
    if trimmed.is_empty() {
        "attachment.bin".to_string()
    } else {
        trimmed
    }
}

/// 抽取 docx 内嵌图片，转成 JPEG data URL
///
/// docx 的图片都在 `word/media/` 下。按文件名排序取前 `MAX_DOCX_IMAGES` 张：
/// 文档里的图片顺序与 media 序号基本一致（image1、image2…），
/// 这样模型能按「题目图 1、题目图 2」的顺序看到公式/表格截图。
pub(crate) fn docx_images(bytes: &[u8]) -> Result<Vec<String>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| AppError::Api(format!("不是有效的 docx（zip 解析失败）: {e}")))?;
    let mut names: Vec<String> = (0..archive.len())
        .filter_map(|index| archive.by_index(index).ok().map(|f| f.name().to_string()))
        .filter(|name| name.starts_with("word/media/"))
        .collect();
    names.sort();

    let mut images = Vec::new();
    for name in names {
        if images.len() >= MAX_DOCX_IMAGES {
            break;
        }
        let lower = name.to_ascii_lowercase();
        // emf/wmf 这类矢量图 image crate 解不了，直接跳过
        if !(lower.ends_with(".png")
            || lower.ends_with(".jpg")
            || lower.ends_with(".jpeg")
            || lower.ends_with(".gif")
            || lower.ends_with(".bmp")
            || lower.ends_with(".webp"))
        {
            continue;
        }
        let mut data = Vec::new();
        {
            let mut file = archive
                .by_name(&name)
                .map_err(|e| AppError::Api(format!("读取内嵌图片 {name} 失败: {e}")))?;
            file.read_to_end(&mut data)
                .map_err(|e| AppError::Api(format!("读取内嵌图片 {name} 失败: {e}")))?;
        }
        let image = match image::load_from_memory(&data) {
            Ok(image) => image,
            Err(e) => {
                crate::diag::log("work", &format!("跳过无法解码的内嵌图片 {name}: {e}"));
                continue;
            }
        };
        let thumbnail = image.thumbnail(IMAGE_MAX_SIDE, IMAGE_MAX_SIDE).to_rgb8();
        let mut jpeg = Vec::new();
        let mut encoder =
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, IMAGE_QUALITY);
        encoder
            .encode_image(&thumbnail)
            .map_err(|e| AppError::Api(format!("内嵌图片 {name} 转码失败: {e}")))?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(jpeg);
        images.push(format!("data:image/jpeg;base64,{encoded}"));
    }
    Ok(images)
}

fn display_name(attachment: &WorkAttachment) -> String {
    if attachment.name.trim().is_empty() {
        format!("未命名.{}", attachment.suffix)
    } else {
        attachment.name.clone()
    }
}

/// 决定用哪个地址下载
///
/// 页面的 `/ueditorupload/read` 链接本身返回文件，优先原样请求；
/// 其余只有 objectId 的附件必须先问状态接口要签名地址——网页版点「下载」
/// 走的也是这一步（`/ananas/status/<objectId>` → `data.download`）。
async fn resolve_download_url(
    client: &ChaoxingClient,
    attachment: &WorkAttachment,
) -> Result<String> {
    let name = display_name(attachment);
    if let Some(href) = attachment.href.as_deref() {
        if href.starts_with("/ueditorupload/read") {
            return Ok(format!("{ANANAS_BASE}{href}"));
        }
        if href.starts_with("http") && href.contains("/ueditorupload/read") {
            return Ok(href.to_string());
        }
    }
    if attachment.object_id.is_empty() {
        return Err(AppError::Api(format!(
            "题目附件「{name}」既没有 objectId 也没有可直接下载的链接"
        )));
    }
    let status_url = format!("{ANANAS_BASE}/ananas/status/{}", attachment.object_id);
    let body = client
        .get_ajax_web(&status_url, ANANAS_REFERER)
        .await
        .map_err(|e| {
            AppError::Api(format!(
                "题目附件「{name}」获取下载地址失败（{status_url}）: {e}"
            ))
        })?;
    let url = download_from_status(&body).map_err(|e| {
        AppError::Api(format!(
            "题目附件「{name}」获取下载地址失败（{status_url}）: {e}"
        ))
    })?;
    crate::diag::log("work", &format!("题目附件「{name}」下载地址: {url}"));
    Ok(url)
}

/// 从 `/ananas/status` 的响应里取真实下载地址
///
/// 网页版的下载按钮读的就是 `data.download`（见 `insertCloud.html`）。
/// 协议统一成 https，避免预览页是 https 时跳到明文地址被系统拦截。
fn download_from_status(body: &str) -> std::result::Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("状态接口返回的不是 JSON: {e}"))?;
    let url = value
        .get("download")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "状态接口没有返回 download 字段".to_string())?;
    if let Some(rest) = url.strip_prefix("http://") {
        return Ok(format!("https://{rest}"));
    }
    Ok(url.to_string())
}

/// 服务端把错误页/登录页当 200 返回时，靠内容判断而不是状态码
fn looks_like_html(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(256)];
    let text = String::from_utf8_lossy(head);
    let lowered = text.trim_start().to_ascii_lowercase();
    lowered.starts_with("<!doctype") || lowered.starts_with("<html")
}

fn trim_text(text: &str) -> String {
    let normalized = text.replace('\r', "\n");
    let mut lines: Vec<&str> = Vec::new();
    let mut blank = 0;
    for line in normalized.split('\n') {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 || lines.is_empty() {
                continue;
            }
            lines.push("");
        } else {
            blank = 0;
            lines.push(line);
        }
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

/// 读取 docx 正文
///
/// docx 是 zip + OOXML：正文在 `word/document.xml`，文字都在 `<w:t>` 里，
/// 段落边界是 `<w:p>`。只做文本抽取，不解析样式，避免引入完整 XML 依赖。
pub fn docx_text(bytes: &[u8]) -> Result<String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| AppError::Api(format!("不是有效的 docx（zip 解析失败）: {e}")))?;
    let mut entry = archive
        .by_name("word/document.xml")
        .map_err(|_| AppError::Api("docx 里没有 word/document.xml".to_string()))?;
    let mut xml = String::new();
    entry
        .read_to_string(&mut xml)
        .map_err(|e| AppError::Api(format!("读取 document.xml 失败: {e}")))?;
    Ok(xml_text(&xml))
}

/// 读取 PDF 正文
///
/// 老师发的作业要求基本都是 PDF：不抽文本，模型只能看到文件名，
/// 交出来的报告就是凭空编的。`pdf-extract` 负责字体/编码映射（含中文 CMap），
/// 这里只做兜底：扫不出文字（纯扫描件）时明确报错，而不是返回空串当作已读。
pub fn pdf_text(bytes: &[u8]) -> Result<String> {
    let text = pdf_extract::extract_text_from_mem(bytes)
        .map_err(|e| AppError::Api(format!("PDF 文本抽取失败: {e}")))?;
    let text = text.trim();
    if text.is_empty() {
        return Err(AppError::Api(
            "PDF 里没有可抽取的文字（可能是扫描件或纯图片）".to_string(),
        ));
    }
    Ok(text.to_string())
}

/// 从 document.xml 里抽段落文本
fn xml_text(xml: &str) -> String {
    let mut out = String::new();
    let mut rest = xml;
    loop {
        let Some(pos) = rest.find('<') else { break };
        rest = &rest[pos..];

        // <w:t> 才是正文；<w:tbl>/<w:tab> 不能误判，必须看标签名的下一个字符
        if rest.starts_with("<w:t>") || rest.starts_with("<w:t ") {
            let Some(open_end) = rest.find('>') else {
                break;
            };
            let after_open = &rest[open_end + 1..];
            let close = after_open.find("</w:t>").unwrap_or(after_open.len());
            out.push_str(&unescape_xml(&after_open[..close]));
            rest = &after_open[close..];
            continue;
        }
        if rest.starts_with("<w:tab") || rest.starts_with("<w:ptab") {
            out.push('\t');
        } else if rest.starts_with("<w:br") || rest.starts_with("<w:cr") {
            out.push('\n');
        } else if rest.starts_with("</w:p>") {
            out.push('\n');
        } else if rest.starts_with("<w:p>") || rest.starts_with("<w:p ") {
            // 段落开始：保证和上一段分开（空段落不产生连续空行）
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
        }

        match rest.find('>') {
            Some(end) => rest = &rest[end + 1..],
            None => break,
        }
    }
    out
}

fn unescape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let Some(end) = after.find(';') else {
            out.push_str(after);
            return out;
        };
        let entity = &after[1..end];
        let decoded = match entity {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "amp" => Some('&'),
            _ => {
                if let Some(hex) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else if let Some(dec) = entity.strip_prefix('#') {
                    dec.parse::<u32>().ok().and_then(char::from_u32)
                } else {
                    None
                }
            }
        };
        match decoded {
            Some(ch) => out.push(ch),
            None => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    /// 构造一个最小 docx：只有正文 XML
    fn sample_docx(xml: &str) -> Vec<u8> {
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            writer
                .start_file("word/document.xml", SimpleFileOptions::default())
                .expect("写入 zip 失败");
            writer.write_all(xml.as_bytes()).expect("写入正文失败");
            writer.finish().expect("收尾失败");
        }
        buffer.into_inner()
    }

    #[test]
    fn extracts_docx_paragraphs() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>第一题：什么是人工智能？</w:t></w:r></w:p>
    <w:p><w:r><w:t xml:space="preserve">A. 让机器模拟智能 </w:t></w:r></w:p>
    <w:p><w:r><w:t>B. &lt;计算&gt;与&amp;存储</w:t></w:r></w:p>
    <w:tbl><w:tr><w:tc><w:p><w:r><w:t>表格里的字不能被当成标签</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
    <w:p><w:r><w:tab/><w:t>缩进文本</w:t></w:r></w:p>
  </w:body>
</w:document>"#;
        let text = docx_text(&sample_docx(xml)).expect("解析失败");
        assert!(text.contains("第一题：什么是人工智能？"));
        assert!(text.contains("A. 让机器模拟智能"));
        assert!(text.contains("B. <计算>与&存储"));
        assert!(text.contains("表格里的字不能被当成标签"));
        assert!(text.contains("\t缩进文本"));
        assert!(!text.contains("w:p"));
    }

    #[test]
    fn rejects_plain_html() {
        assert!(looks_like_html(b"<!DOCTYPE html><html></html>"));
        assert!(looks_like_html(b"  <html><body>login</body></html>"));
        assert!(!looks_like_html(b"PK\x03\x04"));
    }

    /// 下载地址必须取状态接口的 download 字段，不能自己拼 d0 链接（会 403）
    #[test]
    fn resolves_download_url_from_status() {
        let http = r#"{"status":true,"download":"http://d0.ananas.chaoxing.com/download/abc","filename":"a.docx"}"#;
        assert_eq!(
            download_from_status(http).unwrap(),
            "https://d0.ananas.chaoxing.com/download/abc"
        );

        let https = r#"{"download":"https://d0.ananas.chaoxing.com/download/abc"}"#;
        assert_eq!(
            download_from_status(https).unwrap(),
            "https://d0.ananas.chaoxing.com/download/abc"
        );

        // 登录页 / 错误页 / 没有 download 字段都不能当成下载地址
        assert!(download_from_status("<html>login</html>").is_err());
        assert!(download_from_status(r#"{"status":false}"#).is_err());
    }

    /// docx 内嵌的图片必须能被抽出来交给多模态模型，
    /// 否则公式截图、表格截图这类内容模型完全看不到
    #[test]
    fn extracts_docx_images() {
        let mut png = Vec::new();
        {
            let image = image::RgbImage::from_pixel(4, 4, image::Rgb([200, 30, 30]));
            let mut cursor = Cursor::new(&mut png);
            image
                .write_to(&mut cursor, image::ImageFormat::Png)
                .expect("生成 PNG 失败");
        }

        let mut buffer = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            writer
                .start_file("word/media/image1.png", SimpleFileOptions::default())
                .expect("写入图片失败");
            writer.write_all(&png).expect("写入图片失败");
            writer
                .start_file("word/document.xml", SimpleFileOptions::default())
                .expect("写入正文失败");
            writer
                .write_all(
                    b"<w:document><w:body><w:p><w:r><w:t>hi</w:t></w:r></w:p></w:body></w:document>",
                )
                .expect("写入正文失败");
            writer.finish().expect("收尾失败");
        }

        let images = docx_images(&buffer.into_inner()).expect("抽图失败");
        assert_eq!(images.len(), 1);
        assert!(images[0].starts_with("data:image/jpeg;base64,"));
    }

    /// 数据文件必须落盘，且文件名不能带路径分隔符
    #[test]
    fn data_file_lands_in_task_dir() {
        assert!(is_data_file("csv"));
        assert!(is_data_file("json"));
        assert!(!is_data_file("docx"));
        assert!(!is_data_file("png"));

        let dir = std::env::temp_dir().join("qingqian-doc-test");
        let path = save_data_file("ab_test_data.csv", "csv", b"user_id,gmv\n1,2\n", &dir)
            .expect("落盘失败");
        assert_eq!(path.file_name().unwrap(), "ab_test_data.csv");
        assert_eq!(std::fs::read(&path).unwrap(), b"user_id,gmv\n1,2\n");

        let escaped = sanitize_file_name("../../etc/passwd");
        assert!(!escaped.contains('/'));
        assert!(!escaped.contains('\\'));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
