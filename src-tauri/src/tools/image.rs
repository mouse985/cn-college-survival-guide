//! 图片产物落盘
//!
//! HTML→PNG 需要浏览器引擎：Android 侧在 `:agent` 进程里用系统 WebView 渲染，
//! 桌面侧用本机的无头 Edge/Chrome 截图，再由本模块按内容裁掉底部空白。
//! Rust 侧没有内置排版引擎，纯 Rust 的 HTML 光栅化库既重又不完整。
//!
//! 校验只做两件必要的事：base64 能解开、文件头是 PNG。
//! 不做「像素级合法性」检查——那是给外部输入做防注入，这里的输入是自家 WebView。

use crate::error::{AppError, Result};
use base64::Engine as _;
use std::path::Path;
use std::time::{Duration, Instant};

/// 桌面端渲染的视口宽度（与 Android 侧一致的 794px 版面）
const RENDER_WIDTH: u32 = 794;

/// 桌面端渲染高度上限：794px 宽、6000px 高约等于 8 页 A4，
/// 超出说明模型写了异常长的页面，直接报错而不是悄悄裁掉内容
const RENDER_MAX_HEIGHT: u32 = 6000;

/// 底部留白裁剩的行数：紧贴内容会被误伤，多留一点像正常截图
const BOTTOM_PADDING: u32 = 24;

/// 无头浏览器单次渲染的超时
const RENDER_TIMEOUT: Duration = Duration::from_secs(60);

/// 无头浏览器渲染时给页面留的脚本执行/资源加载时间（毫秒）
const RENDER_SETTLE_MS: u32 = 3000;

#[derive(Debug, serde::Serialize)]
pub struct PngReport {
    /// 产物绝对路径，提交环节据此上传
    pub path: String,
    /// 文件字节数
    pub bytes: usize,
    pub width: u32,
    pub height: u32,
}

/// 把前端 `<canvas>.toDataURL("image/png")` 的结果写成文件
///
/// `data_url` 允许带 `data:image/png;base64,` 前缀。宽高直接从 PNG 的 IHDR
/// 块读（偏移 16..20 / 20..24），不引入解码器。
pub fn save_png(data_url: &str, out: &Path) -> Result<PngReport> {
    let payload = data_url
        .trim()
        .strip_prefix("data:image/png;base64,")
        .unwrap_or(data_url.trim());
    if payload.is_empty() {
        return Err(AppError::Io("PNG 数据为空".into()));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .map_err(|e| AppError::Io(format!("PNG 数据不是合法 base64: {e}")))?;
    // 24 字节是读到 IHDR 宽高的最小长度
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return Err(AppError::Io("PNG 数据缺少合法文件头".into()));
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().expect("切片长度已校验"));
    let height = u32::from_be_bytes(bytes[20..24].try_into().expect("切片长度已校验"));
    if width == 0 || height == 0 {
        return Err(AppError::Io("PNG 宽高为 0".into()));
    }

    std::fs::write(out, &bytes).map_err(|e| AppError::Io(format!("写 PNG 失败: {e}")))?;
    Ok(PngReport {
        path: out.display().to_string(),
        bytes: bytes.len(),
        width,
        height,
    })
}

/// 桌面端：无头浏览器渲染 HTML → PNG，并按内容裁掉底部空白
///
/// 不静默降级：找不到浏览器、渲染超时、内容超过高度上限，全部直接报错。
/// 裁切从底部往上找第一行非白像素，少裁会留下大片白边，多裁会切到正文。
#[cfg(not(target_os = "android"))]
pub fn render_html(
    html: &str,
    base_dir: Option<&Path>,
    out: &Path,
    width: u32,
) -> Result<PngReport> {
    let (image, work) = render_raw(PageSource::Html { html, base_dir }, out, width)?;
    let (w, h) = image.dimensions();
    // 从底部往上找第一行有内容的像素
    let mut last = 0u32;
    for y in (0..h).rev() {
        let has_content = (0..w).any(|x| {
            let p = image.get_pixel(x, y);
            !(p[0] > 250 && p[1] > 250 && p[2] > 250)
        });
        if has_content {
            last = y;
            break;
        }
    }
    if last + 1 >= h {
        let _ = std::fs::remove_dir_all(&work);
        return Err(AppError::Io(format!(
            "页面内容超过 {RENDER_MAX_HEIGHT}px，截图不完整"
        )));
    }
    let crop_h = (last + 1 + BOTTOM_PADDING).min(h);
    let cropped = image::imageops::crop_imm(&image, 0, 0, w, crop_h).to_image();
    let report = save_page(&cropped, out)?;
    let _ = std::fs::remove_dir_all(&work);
    Ok(report)
}

/// 桌面端：整页渲染后按屏幕高度切成多张图
///
/// 一张长图不符合真实屏幕：老师看到的应该是「一屏一张」。切点就近吸附到
/// **整行同色**的位置（代码行之间天然有空行），避免把一行字拦腰截断。
#[cfg(not(target_os = "android"))]
pub fn render_html_pages(
    html: &str,
    base_dir: Option<&Path>,
    out: &Path,
    width: u32,
    page_height: u32,
) -> Result<Vec<PngReport>> {
    if page_height == 0 {
        return Err(AppError::Io("分页截图的分页高度不能为 0".into()));
    }
    let (image, work) = render_raw(PageSource::Html { html, base_dir }, out, width)?;
    let reports = paginate(&image, out, page_height)?;
    let _ = std::fs::remove_dir_all(&work);
    Ok(reports)
}

/// 直接加载工作区里的真实页面文件渲染再分页，页面里的相对资源按该文件所在目录解析
#[cfg(not(target_os = "android"))]
pub fn render_file_pages(
    page: &Path,
    out: &Path,
    width: u32,
    page_height: u32,
) -> Result<Vec<PngReport>> {
    if page_height == 0 {
        return Err(AppError::Io("分页截图的分页高度不能为 0".into()));
    }
    if !page.is_file() {
        return Err(AppError::Io(format!("页面文件不存在：{}", page.display())));
    }
    let (image, work) = render_raw(PageSource::File(page), out, width)?;
    let reports = paginate(&image, out, page_height)?;
    let _ = std::fs::remove_dir_all(&work);
    Ok(reports)
}

#[cfg(not(target_os = "android"))]
fn paginate(image: &image::RgbaImage, out: &Path, page_height: u32) -> Result<Vec<PngReport>> {
    // 先按内容裁掉底部空白再分页，否则最后一页会带一大截空背景
    let h = content_bottom(image) + 1 + BOTTOM_PADDING;
    let h = h.min(image.height());
    let mut reports = Vec::new();
    let mut top = 0u32;
    while top < h {
        let mut end = (top + page_height).min(h);
        if end < h {
            end = snap_to_blank_row(image, end, top + page_height / 3);
        }
        let part = image::imageops::crop_imm(image, 0, top, image.width(), end - top).to_image();
        let path = page_path(out, reports.len() + 1);
        reports.push(save_page(&part, &path)?);
        top = end;
    }
    Ok(reports)
}

/// 内容底边：从下往上找第一行「不是整行同色」的位置
///
/// 不能沿用 `render_html` 的白像素判断：代码截图是深色底，白底判断会把
/// 整页都当成「有内容」。
#[cfg(not(target_os = "android"))]
fn content_bottom(image: &image::RgbaImage) -> u32 {
    let (w, h) = image.dimensions();
    for y in (0..h).rev() {
        let first = image.get_pixel(0, y);
        if (0..w).any(|x| image.get_pixel(x, y) != first) {
            return y;
        }
    }
    0
}

/// 第 n 页的文件名：`img-123.png` → `img-123-p1.png`
#[cfg(not(target_os = "android"))]
fn page_path(base: &Path, index: usize) -> std::path::PathBuf {
    let stem = base.file_stem().and_then(|s| s.to_str()).unwrap_or("img");
    base.with_file_name(format!("{stem}-p{index}.png"))
}

/// 切点吸附：从目标行上下找最近的一行「整行同色」，找不到就用目标行
#[cfg(not(target_os = "android"))]
fn snap_to_blank_row(image: &image::RgbaImage, target: u32, floor: u32) -> u32 {
    const SNAP_RADIUS: u32 = 24;
    let (w, h) = image.dimensions();
    for d in 0..=SNAP_RADIUS {
        for y in [target.saturating_sub(d), target.saturating_add(d)] {
            if y >= h || y <= floor {
                continue;
            }
            let first = image.get_pixel(0, y);
            if (0..w).all(|x| image.get_pixel(x, y) == first) {
                return y;
            }
        }
    }
    target
}

/// 保存一页并统计体积
#[cfg(not(target_os = "android"))]
fn save_page(image: &image::RgbaImage, out: &Path) -> Result<PngReport> {
    image
        .save(out)
        .map_err(|e| AppError::Io(format!("写 PNG 失败: {e}")))?;
    let (width, height) = image.dimensions();
    Ok(PngReport {
        path: out.display().to_string(),
        bytes: std::fs::metadata(out)
            .map(|m| m.len() as usize)
            .unwrap_or(0),
        width,
        height,
    })
}

#[cfg(not(target_os = "android"))]
enum PageSource<'a> {
    Html {
        html: &'a str,
        base_dir: Option<&'a Path>,
    },
    File(&'a Path),
}

/// 起无头浏览器渲染整页，返回解码后的位图与临时目录（调用方负责清理）
#[cfg(not(target_os = "android"))]
fn render_raw(
    source: PageSource<'_>,
    out: &Path,
    width: u32,
) -> Result<(image::RgbaImage, std::path::PathBuf)> {
    use std::process::{Command, Stdio};

    let browser = find_browser()?;
    let width = if width == 0 { RENDER_WIDTH } else { width };
    let dir = out
        .parent()
        .ok_or_else(|| AppError::Io("渲染输出路径没有父目录".into()))?;
    std::fs::create_dir_all(dir)
        .map_err(|e| AppError::Io(format!("创建 {} 失败: {e}", dir.display())))?;

    // 每次渲染一个独立工作目录：临时 HTML、截图、浏览器 profile 都不复用
    let work = dir.join(format!("render-{}", crate::store::now_unix()));
    std::fs::create_dir_all(&work)
        .map_err(|e| AppError::Io(format!("创建 {} 失败: {e}", work.display())))?;
    let raw = work.join("raw.png");
    let url = match source {
        PageSource::Html { html, base_dir } => {
            let page = work.join("page.html");
            let base = match base_dir {
                Some(base_dir) => format!(
                    "<base href=\"{}\">",
                    file_url(base_dir, true).replace('&', "&amp;").replace('"', "&quot;")
                ),
                None => String::new(),
            };
            std::fs::write(
                &page,
                format!("<!doctype html><meta charset=\"utf-8\">{base}{html}"),
            )
            .map_err(|e| AppError::Io(format!("写临时 HTML 失败: {e}")))?;
            file_url(&page, false)
        }
        PageSource::File(page) => file_url(page, false),
    };
    let mut child = Command::new(&browser)
        .arg("--headless=new")
        .arg("--disable-gpu")
        .arg("--hide-scrollbars")
        .arg(format!(
            "--user-data-dir={}",
            work.join("profile").display()
        ))
        .arg(format!("--window-size={width},{RENDER_MAX_HEIGHT}"))
        .arg(format!("--virtual-time-budget={RENDER_SETTLE_MS}"))
        .arg(format!("--screenshot={}", raw.display()))
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| AppError::Io(format!("启动无头浏览器失败: {e}")))?;

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if started.elapsed() > RENDER_TIMEOUT {
                    let _ = child.kill();
                    // kill 之后必须回收句柄；否则 Windows 上子进程会残留，
                    // 下一次渲染还可能被同一个 profile 目录卡住
                    let _ = child.wait();
                    let _ = std::fs::remove_dir_all(&work);
                    return Err(AppError::Io(format!(
                        "无头浏览器渲染超时（{} 秒）",
                        RENDER_TIMEOUT.as_secs()
                    )));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                let _ = std::fs::remove_dir_all(&work);
                return Err(AppError::Io(format!("等待无头浏览器失败: {e}")));
            }
        }
    }

    if !raw.exists() {
        let err = child
            .stderr
            .take()
            .and_then(|mut s| {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut s, &mut text)
                    .ok()
                    .map(|_| text)
            })
            .unwrap_or_default();
        let _ = std::fs::remove_dir_all(&work);
        return Err(AppError::Io(format!(
            "无头浏览器没有产出截图: {}",
            err.trim()
        )));
    }

    let image = image::open(&raw)
        .map_err(|e| AppError::Io(format!("读取截图失败: {e}")))?
        .to_rgba8();
    Ok((image, work))
}

#[cfg(not(target_os = "android"))]
fn file_url(path: &Path, dir_url: bool) -> String {
    let mut text = path.display().to_string().replace('\\', "/");
    if dir_url && !text.ends_with('/') {
        text.push('/');
    }
    format!("file:///{text}")
}

/// 找本机可用的无头浏览器
///
/// 允许用 `QINGQIAN_BROWSER` 显式指定；找不到就报错，不退化成「把 HTML 当图片交」。
#[cfg(not(target_os = "android"))]
fn find_browser() -> Result<std::path::PathBuf> {
    if let Some(raw) = std::env::var_os("QINGQIAN_BROWSER") {
        let path = std::path::PathBuf::from(raw);
        return if path.exists() {
            Ok(path)
        } else {
            Err(AppError::Io(format!(
                "QINGQIAN_BROWSER 指向的文件不存在: {}",
                path.display()
            )))
        };
    }
    const CANDIDATES: [&str; 4] = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ];
    for candidate in CANDIDATES {
        let path = std::path::PathBuf::from(candidate);
        if path.exists() {
            return Ok(path);
        }
    }
    Err(AppError::Io(
        "找不到无头浏览器：请安装 Edge 或 Chrome，或用 QINGQIAN_BROWSER 指定路径".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 1x1 透明 PNG，用来验证文件头解析
    const TINY_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    #[test]
    fn writes_file_and_reads_size() {
        let dir = std::env::temp_dir().join("qingqian-png-test");
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let out = dir.join("tiny.png");

        let report = save_png(&format!("data:image/png;base64,{TINY_PNG}"), &out).unwrap();
        assert_eq!((report.width, report.height), (1, 1));
        assert_eq!(
            report.bytes,
            std::fs::metadata(&out).unwrap().len() as usize
        );

        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn rejects_non_png() {
        let dir = std::env::temp_dir().join("qingqian-png-test");
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let out = dir.join("bad.png");

        let err = save_png("aGVsbG8=", &out).unwrap_err();
        assert!(err.to_string().contains("文件头"), "{err}");
        assert!(!out.exists());
    }

    /// 切点必须落在整行同色的位置，不能把一行字拦腰截断
    #[cfg(not(target_os = "android"))]
    #[test]
    fn snaps_cut_to_uniform_row() {
        use image::{Rgba, RgbaImage};
        let mut img = RgbaImage::from_pixel(20, 200, Rgba([255, 255, 255, 255]));
        // 100..112 行是“文字”，切点 110 落在文字里，必须被吸附出去
        for y in 100..112 {
            for x in 2..18 {
                img.put_pixel(x, y, Rgba([0, 0, 0, 255]));
            }
        }
        let cut = snap_to_blank_row(&img, 110, 50);
        assert!(cut < 100 || cut >= 112, "切点 {cut} 落在文字行内");
        assert_eq!(content_bottom(&img), 111);
    }

    /// 文件名后缀按页递增，且不破坏原扩展名
    #[cfg(not(target_os = "android"))]
    #[test]
    fn page_path_appends_index() {
        let base = std::path::Path::new("/tmp/q-1/img-1700000000.png");
        // 只比文件名：Windows 用反斜杠拼路径，比全路径会把分隔符差异当成失败
        let name = |index| {
            page_path(base, index)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        };
        assert_eq!(name(1), "img-1700000000-p1.png");
        assert_eq!(name(12), "img-1700000000-p12.png");
    }
}
