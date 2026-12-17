use crate::error::Result;
use crate::paths;
use crate::store;
use crate::tools;

/// 智能体工具：Markdown → Word
///
/// 产物落在 `<app_data>/tools/docx/`，返回绝对路径给上游提交环节使用。
/// 排版约束（宋体/小四/纯黑）由 `tools::document` 内部强制，调用方无法覆盖。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MarkdownDocxRequest {
    markdown: String,
    /// Markdown 里相对图片路径的基准目录（通常是一次任务的临时工作目录）
    #[serde(default)]
    base_dir: Option<String>,
    /// 不含目录的文件名；不传则按时间戳生成
    #[serde(default)]
    file_name: Option<String>,
}

#[tauri::command]
pub(crate) async fn tool_markdown_to_docx(
    app: tauri::AppHandle,
    req: MarkdownDocxRequest,
) -> Result<tools::document::DocxReport> {
    let dir = tools::output_dir(&app, "docx")?;
    let raw = req
        .file_name
        .unwrap_or_else(|| format!("doc-{}.docx", store::now_unix()));
    let name = tools::safe_file_name(&raw)?;
    let name = if name.to_ascii_lowercase().ends_with(".docx") {
        name
    } else {
        format!("{name}.docx")
    };
    let out = dir.join(name);
    let base = req.base_dir.as_deref().map(std::path::Path::new);
    tools::document::markdown_to_docx(&req.markdown, base, &out)
}

/// 智能体工具：保存前端渲染好的 PNG
///
/// HTML 在 WebView 里排版、用 canvas 导出成 data URL 后交给这里落盘。
/// 产物落在 `<app_data>/tools/png/`，返回路径与像素尺寸。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SavePngRequest {
    /// canvas 导出的 data URL，允许省略 `data:image/png;base64,` 前缀
    data: String,
    #[serde(default)]
    file_name: Option<String>,
}

#[tauri::command]
pub(crate) fn tool_save_png(
    app: tauri::AppHandle,
    req: SavePngRequest,
) -> Result<tools::image::PngReport> {
    let dir = tools::output_dir(&app, "png")?;
    let raw = req
        .file_name
        .unwrap_or_else(|| format!("img-{}.png", store::now_unix()));
    let name = tools::safe_file_name(&raw)?;
    let name = if name.to_ascii_lowercase().ends_with(".png") {
        name
    } else {
        format!("{name}.png")
    };
    tools::image::save_png(&req.data, &dir.join(name))
}

/// 题目工程当前占用
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TaskCacheUsage {
    /// 题目目录数量（一个目录 = 一道题的工程根）
    pub dirs: usize,
    pub bytes: u64,
}

/// 只统计，不删除：设置页打开时刷新数字
#[tauri::command]
pub(crate) fn task_cache_usage(_app: tauri::AppHandle) -> Result<TaskCacheUsage> {
    let (dirs, bytes) = crate::tasks_gc::measure(&paths::tools_base()?);
    Ok(TaskCacheUsage { dirs, bytes })
}

/// 清空全部题目工程：只在用户点「清理题目工程」时调用
///
/// 作答期间绝不调用——题目目录里正躺着未提交的产物。
#[tauri::command]
pub(crate) fn clear_task_cache(_app: tauri::AppHandle) -> Result<String> {
    let report = crate::tasks_gc::clear(&paths::tools_base()?);
    crate::diag::log("tasks_gc", &report.summary());
    Ok(report.summary())
}
