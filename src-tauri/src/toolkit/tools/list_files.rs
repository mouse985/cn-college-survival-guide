//! 列目录：工作区内按层列出文件与子目录。

use std::path::Path;
use std::path::PathBuf;

use crate::error::AppError;
use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;
use crate::toolkit::registry::Needs;
use crate::toolkit::registry::ToolDesc;

pub const NAME: &str = "list_files";

const MAX_DEPTH: usize = 4;
const MAX_ENTRIES: usize = 500;
const IGNORED: [&str; 5] = [".git", "node_modules", "target", "__pycache__", ".venv"];

pub const DESC: ToolDesc = ToolDesc {
    name: NAME,
    group: "file",
    definition,
    run: Some(run),
    run_async: None,
    needs: Needs::FILE,
};

pub fn definition() -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": NAME,
            "description": "列出工作区里的文件与子目录。不知道材料放在哪时先用它看一遍，再用 read_file 读具体文件。",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "工作区内的相对目录，默认工作区根"
                    },
                    "depth": {
                        "type": "integer",
                        "description": "向下展开几层，默认 2，上限 4"
                    }
                }
            }
        }
    })
}

pub fn run(host: &ToolHost, args: &serde_json::Value) -> crate::error::Result<Outcome> {
    let base = host.work_dir()?.clone();
    let rel = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
    let root = if rel.trim().is_empty() {
        base.clone()
    } else {
        let path = Path::new(rel);
        if path.is_absolute() || path.components().any(|p| matches!(p, std::path::Component::ParentDir)) {
            return Err(AppError::Api("path 必须是工作区内的相对路径".into()));
        }
        base.join(path)
    };
    if !root.is_dir() {
        return Err(AppError::Api(format!("{} 不是目录", rel)));
    }
    let depth = (args
        .get("depth")
        .and_then(|v| v.as_u64())
        .unwrap_or(2) as usize)
        .clamp(1, MAX_DEPTH);
    let mut lines: Vec<String> = Vec::new();
    let mut truncated = false;
    walk(&root, &base, 0, depth, &mut lines, &mut truncated)?;
    let mut text = lines.join("\n");
    if truncated {
        text.push_str(&format!("\n（已达到 {MAX_ENTRIES} 条上限，其余未列出）"));
    }
    if text.is_empty() {
        text.push_str("（空目录）");
    }
    Ok(Outcome::text(text))
}

fn walk(
    dir: &Path,
    base: &Path,
    level: usize,
    max_depth: usize,
    lines: &mut Vec<String>,
    truncated: &mut bool,
) -> crate::error::Result<()> {
    if level >= max_depth || *truncated {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| AppError::Io(format!("读取目录 {} 失败：{e}", dir.display())))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(|name| !IGNORED.contains(&name))
                .unwrap_or(true)
        })
        .collect();
    entries.sort();
    for path in entries {
        let shown = path
            .strip_prefix(base)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if path.is_dir() {
            lines.push(format!("{shown}/"));
            if lines.len() >= MAX_ENTRIES {
                *truncated = true;
                return Ok(());
            }
            walk(&path, base, level + 1, max_depth, lines, truncated)?;
        } else {
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            lines.push(format!("{shown}  {size}B"));
        }
        if lines.len() >= MAX_ENTRIES {
            *truncated = true;
            return Ok(());
        }
    }
    Ok(())
}
