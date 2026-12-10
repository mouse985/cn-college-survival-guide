//! 校园手写稿：解析（Word 文档 / PDF → PDF + 行位）与转换（PDF + 正/反选表 → 手写稿 PDF）。
//!
//! 流程：
//!   1. `xiaoyuan_parse`   导入文档 → 解析产物目录（source.pdf / page-N.png / lines.json）
//!   2. `xiaoyuan_page_image` 取某页栅格（data URL，前端左栏显示与框选）
//!   3. `xiaoyuan_convert` 提交正/反选表 → 生成手写稿 PDF
//!   4. `xiaoyuan_save_pdf`  弹保存框，把输出 PDF 存到用户选择的位置
//!
//! 安卓上 Word COM 不可用，这组命令直接返回「仅桌面端可用」。

use std::path::PathBuf;

use base64::Engine;
use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use crate::error::{AppError, Result};

/// 校园撰写页的窗口方向：安卓锁横屏（页面是左右两栏），桌面端空操作
#[tauri::command]
pub(crate) async fn xiaoyuan_set_orientation(orientation: String) -> Result<()> {
    crate::xiaoyuan_android::set_orientation(&orientation)
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ParsedPageView {
    pub page: usize,
    pub width_pt: f32,
    pub height_pt: f32,
    pub lines: usize,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ParsedBundleView {
    pub bundle_dir: String,
    pub pdf_path: String,
    pub source: String,
    pub pages: Vec<ParsedPageView>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PageRectsView {
    pub page: usize,
    pub rects: Vec<[f32; 4]>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ConvertView {
    pub output_pdf: String,
    pub pages: usize,
    pub handwritten_lines: usize,
    pub kept_lines: usize,
    pub full_document: bool,
    /// 无骨架/无匹配笔画而留白的字数（去重）
    pub missing_chars: usize,
    /// 实际叠加的涂改次数
    pub noise_marks: u32,
}

/// 导入文档并解析成转换器的输入形态；返回 bundle 目录与页面尺寸。
#[tauri::command]
pub(crate) async fn xiaoyuan_parse(app: AppHandle, doc_path: String) -> Result<ParsedBundleView> {
    let input = PathBuf::from(&doc_path);
    if !input.is_file() {
        return Err(AppError::Api(format!("文件不存在: {doc_path}")));
    }
    let bundle_dir = task_dir(&app)?;
    let bundle = tauri::async_runtime::spawn_blocking(move || {
        xiaoyuan::parser::parse_document(&input, &bundle_dir)
    })
    .await
    .map_err(|error| AppError::Api(format!("解析线程异常: {error}")))?
    .map_err(|error| AppError::Api(format!("解析失败: {error}")))?;

    let source = input_name(&bundle.dir);
    Ok(ParsedBundleView {
        bundle_dir: bundle.dir.display().to_string(),
        pdf_path: bundle.pdf.display().to_string(),
        source,
        pages: bundle
            .pages
            .iter()
            .enumerate()
            .map(|(index, page)| ParsedPageView {
                page: index + 1,
                width_pt: page.width_pt,
                height_pt: page.height_pt,
                lines: page.lines.len(),
            })
            .collect(),
    })
}

/// 取解析产物的某一页栅格（PNG data URL）。
#[tauri::command]
pub(crate) fn xiaoyuan_page_image(
    app: AppHandle,
    bundle_dir: String,
    page: usize,
) -> Result<String> {
    let dir = checked_bundle(&app, &bundle_dir)?;
    let path = dir.join("pages").join(format!("page-{page}.png"));
    read_data_url(&path, "image/png")
}

/// 选择要手写化的文档：桌面端用 rfd 原生框；安卓端用 FileBridgePlugin 的系统选择器
/// （Kotlin 已把选中文件复制到应用缓存，Rust 直接读路径）。
#[tauri::command]
pub(crate) async fn xiaoyuan_pick_document() -> Result<Option<String>> {
    #[cfg(desktop)]
    {
        let file = rfd::FileDialog::new()
            .set_title("选择要手写化的文档")
            .add_filter("文档", &["docx", "doc", "rtf", "odt", "txt", "wps", "pdf"])
            .pick_file();
        Ok(file.map(|path| path.display().to_string()))
    }
    #[cfg(target_os = "android")]
    {
        let files = tauri::async_runtime::spawn_blocking(crate::android_files::pick_files)
            .await
            .map_err(|error| AppError::Api(format!("文件选择线程异常: {error}")))?
            .map_err(|error| AppError::Api(format!("选择文件失败: {error}")))?;
        let Some(file) = files.into_iter().next() else {
            return Ok(None);
        };
        let lower = file.name.to_ascii_lowercase();
        if !lower.ends_with(".docx") {
            return Err(AppError::Api(
                "安卓端只支持 docx：请先用 Word 把文档另存为 .docx".into(),
            ));
        }
        Ok(Some(file.path))
    }
    #[cfg(all(not(desktop), not(target_os = "android")))]
    {
        Ok(None)
    }
}

/// 取转换后某页的预览图（PNG data URL）。
#[tauri::command]
pub(crate) fn xiaoyuan_preview_image(
    app: AppHandle,
    bundle_dir: String,
    page: usize,
) -> Result<String> {
    let dir = checked_bundle(&app, &bundle_dir)?;
    read_data_url(
        &dir.join("preview").join(format!("page-{page}.png")),
        "image/png",
    )
}

/// 提交正/反选表并转换。两表都为空时按「正选全文」处理。
/// `exclude` 是错别字禁区，可与正/反选同时存在，框内不插入脏字涂改。
/// `noise_frequency` 整篇涂改次数；`neatness/contrast/bleed` 均为 0~1。
#[tauri::command]
pub(crate) async fn xiaoyuan_convert(
    app: AppHandle,
    bundle_dir: String,
    positive: Vec<PageRectsView>,
    negative: Vec<PageRectsView>,
    exclude: Vec<PageRectsView>,
    noise_frequency: u32,
    neatness: f32,
    contrast: f32,
    bleed: f32,
    library: u8,
) -> Result<ConvertView> {
    crate::user_auth::ensure_feature_access(&app, crate::entitlement::Feature::XiaoyuanWrite)
        .await?;
    let dir = checked_bundle(&app, &bundle_dir)?;
    let data_dir = data_dir(&app).await?;
    let output = dir.join("手写稿.pdf");

        let tables = xiaoyuan::model::SelectionTables {
            positive: positive
                .into_iter()
                .map(|entry| xiaoyuan::model::PageRects {
                    page: entry.page,
                    rects: entry.rects,
                })
                .collect(),
            negative: negative
                .into_iter()
                .map(|entry| xiaoyuan::model::PageRects {
                    page: entry.page,
                    rects: entry.rects,
                })
                .collect(),
            exclude: exclude
                .into_iter()
                .map(|entry| xiaoyuan::model::PageRects {
                    page: entry.page,
                    rects: entry.rects,
                })
                .collect(),
        };

        let result = tauri::async_runtime::spawn_blocking(move || {
            let parsed = xiaoyuan::parser::ParsedBundle::load(&dir)?.into_doc();
            let mut converter = xiaoyuan::converter::Converter::new(&data_dir, library, watermark_seed())?;
            let noise = xiaoyuan::converter::noise::NoiseParams {
                frequency: noise_frequency,
                neatness: neatness.clamp(0.0, 1.0),
                contrast: contrast.clamp(0.0, 1.0),
                bleed: bleed.clamp(0.0, 1.0),
            };
            let stats = converter.convert(&parsed, &tables, &output, &noise)?;
            Ok::<_, xiaoyuan::Error>((output, stats))
        })
        .await
        .map_err(|error| AppError::Api(format!("转换线程异常: {error}")))?
        .map_err(|error| AppError::Api(format!("转换失败: {error}")))?;

    Ok(ConvertView {
        output_pdf: result.0.display().to_string(),
        pages: result.1.pages,
        handwritten_lines: result.1.handwritten_lines,
        kept_lines: result.1.kept_lines,
        full_document: result.1.full_document,
        missing_chars: result.1.missing_chars,
        noise_marks: result.1.noise_marks,
    })
}

/// 导出：弹原生保存框选位置，把生成的 PDF 直接拷过去（不经过 data URL）。
#[tauri::command]
pub(crate) async fn xiaoyuan_save_pdf(
    app: AppHandle,
    bundle_dir: String,
) -> Result<Option<String>> {
    let dir = checked_bundle(&app, &bundle_dir)?;
    let pdf = dir.join("手写稿.pdf");
    if !pdf.is_file() {
        return Err(AppError::Api("还没有生成手写稿，请先执行转写".into()));
    }

    #[cfg(desktop)]
    {
        let picked = rfd::FileDialog::new()
            .set_title("保存手写稿")
            .set_file_name("手写稿.pdf")
            .add_filter("PDF", &["pdf"])
            .save_file();
        let Some(target) = picked else {
            return Ok(None);
        };
        std::fs::copy(&pdf, &target)
            .map_err(|error| AppError::Api(format!("保存失败: {error}")))?;
        Ok(Some(target.display().to_string()))
    }
    #[cfg(target_os = "android")]
    {
        let saved = tauri::async_runtime::spawn_blocking(move || {
            crate::android_files::save_to_downloads(&pdf, "手写稿.pdf")
        })
        .await
        .map_err(|error| AppError::Api(format!("保存线程异常: {error}")))?
        .map_err(|error| AppError::Api(format!("保存失败: {error}")))?;
        Ok(Some(format!("{saved}/手写稿.pdf")))
    }
    #[cfg(all(not(desktop), not(target_os = "android")))]
    {
        Err(AppError::Platform("当前平台不支持保存手写稿".into()))
    }
}

fn task_dir(app: &AppHandle) -> Result<PathBuf> {
    use std::time::{SystemTime, UNIX_EPOCH};
    use tauri::Manager;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| AppError::Api(format!("系统时间异常: {error}")))?
        .as_nanos();
    let root = app
        .path()
        .app_cache_dir()
        .map_err(|error| AppError::Api(format!("缓存目录不可用: {error}")))?
        .join("xiaoyuan");
    let dir = root.join(format!("task-{stamp}"));
    std::fs::create_dir_all(&dir)
        .map_err(|error| AppError::Api(format!("创建任务目录失败: {error}")))?;
    Ok(dir)
}

fn checked_bundle(app: &AppHandle, raw: &str) -> Result<PathBuf> {
    use tauri::Manager;

    let root = app
        .path()
        .app_cache_dir()
        .map_err(|error| AppError::Api(format!("缓存目录不可用: {error}")))?
        .join("xiaoyuan");
    let root = std::fs::canonicalize(&root)
        .map_err(|error| AppError::Api(format!("缓存目录不可用: {error}")))?;
    let dir = std::fs::canonicalize(raw)
        .map_err(|error| AppError::Api(format!("解析目录不存在: {error}")))?;
    if !dir.starts_with(&root) {
        return Err(AppError::Api("解析目录不在缓存目录内".into()));
    }
    Ok(dir)
}

/// 逐设备水印种子：device_id 的 FNV-1a 哈希；取不到身份时返回 0（关闭水印）。
fn watermark_seed() -> u64 {
    let Ok(identity) = crate::identity::get() else {
        return 0;
    };
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in identity.device_id.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

async fn data_dir(app: &AppHandle) -> Result<PathBuf> {
    #[cfg(target_os = "android")]
    {
        let _ = app;
        let root = tauri::async_runtime::spawn_blocking(crate::xiaoyuan_android::data_dir)
            .await
            .map_err(|error| AppError::Api(format!("手写数据线程异常: {error}")))?
            .map_err(|error| AppError::Api(format!("手写数据不可用: {error}")))?;
        // 运行期只认 bin 字库；缺字由转换器直接留白并用纸色覆盖，
        // 不再依赖 strokes/、skeleton/、ai-strokes.json 这些明文源数据。
        return Ok(root);
    }

    #[cfg(not(target_os = "android"))]
    {
        use tauri::Manager;
        let mut root = app
            .path()
            .resource_dir()
            .map_err(|error| AppError::Api(format!("资源目录不可用: {error}")))?
            .join("data")
            .join("xiaoyuan");
        // 开发模式下 Tauri 可能还没把 resources 复制到 target，退回源码目录；
        // 与 resources/python 的处理保持一致，只影响 debug 构建。
        // 运行期只认 bin 字库，所以用 bin 判断资源是否就位。
        #[cfg(debug_assertions)]
        if !root.join("synth2.bin").is_file() {
            root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("data")
                .join("xiaoyuan");
        }
        if !root.join("synth2.bin").is_file() {
            return Err(AppError::Api(format!(
                "缺少手写数据目录: {}（需随包分发 data/xiaoyuan 的 bin 字库）",
                root.display()
            )));
        }
        Ok(root)
    }
}

fn read_data_url(path: &std::path::Path, mime: &str) -> Result<String> {
    let bytes = std::fs::read(path)
        .map_err(|error| AppError::Api(format!("读取 {} 失败: {error}", path.display())))?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:{mime};base64,{encoded}"))
}

fn input_name(bundle_dir: &std::path::Path) -> String {
    let meta = bundle_dir.join("meta.json");
    let Ok(text) = std::fs::read_to_string(meta) else {
        return String::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return String::new();
    };
    value
        .get("source")
        .and_then(|item| item.as_str())
        .unwrap_or_default()
        .to_owned()
}
