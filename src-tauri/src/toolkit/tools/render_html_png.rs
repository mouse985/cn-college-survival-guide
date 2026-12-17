//! HTML 文本渲染成 PNG：通用出图入口，不接文件路径。

use std::future::Future;
use std::pin::Pin;

use crate::error::AppError;
use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;
use crate::toolkit::registry::Needs;
use crate::toolkit::registry::ToolDesc;

pub const NAME: &str = "render_html_png";

pub const DESC: ToolDesc = ToolDesc {
    name: NAME,
    group: "convert",
    definition,
    run: None,
    run_async: Some(run_async),
    needs: Needs::FILE,
};

pub fn definition() -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": NAME,
            "description": "把一整段 HTML 渲染成 PNG 图片（白底，宽 794px，返回图片绝对路径）。只接收 HTML 文本，不接文件路径；页面里相对路径的 css/js/图片以工作区为基准解析，异步脚本与 canvas 会等渲染完成再截图。用于表格、流程图、思维导图、对比图，不用于代码文本。",
            "parameters": {
                "type": "object",
                "properties": {
                    "html": { "type": "string", "description": "完整 HTML，样式写内联" },
                    "width": { "type": "integer", "description": "逻辑宽度，默认 794" }
                },
                "required": ["html"]
            }
        }
    })
}

pub fn run_async<'a, 'b>(
    host: &'a ToolHost<'b>,
    args: &'a serde_json::Value,
) -> Pin<Box<dyn Future<Output = crate::error::Result<Outcome>> + Send + 'a>> {
    Box::pin(async move {
        let dir = host.work_dir()?.clone();
        let html = args
            .get("html")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if html.trim().is_empty() {
            return Err(AppError::Api("render_html_png 缺少 html 参数".into()));
        }
        let width = args.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let out = dir.join(format!("img-{}.png", crate::store::now_unix()));
        let target = out.clone();
        let base = dir.clone();
        let html = html.to_string();
        let report = tauri::async_runtime::spawn_blocking(move || {
            crate::tools::image::render_html(&html, Some(&base), &target, width)
        })
        .await
        .map_err(|e| AppError::Io(format!("HTML 渲染任务失败: {e}")))??;
        let content = serde_json::json!({
            "ok": true,
            "file": report.path,
            "bytes": report.bytes,
            "width": report.width,
            "height": report.height,
        })
        .to_string();
        let mut outcome = Outcome::text(content);
        outcome.artifacts.push(std::path::PathBuf::from(&report.path));
        Ok(outcome)
    })
}
