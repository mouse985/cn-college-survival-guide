//! 读文本文件：按 dsh 的 read 算法，用 Rust 重写。

use std::io::Read;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

use crate::error::AppError;
use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;
use crate::toolkit::registry::Needs;
use crate::toolkit::registry::ToolDesc;

pub const NAME: &str = "read_file";

const READ_LIMIT: usize = 2000;
const READ_MAX_LINE_LENGTH: usize = 2000;
const READ_MAX_BYTES: usize = 50 * 1024;
/// UTF-8 最坏 4 字节/字符，行缓冲按字符上限的四倍封顶
const LINE_BUFFER_CAP: usize = READ_MAX_LINE_LENGTH * 4;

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
            "description": "读取工作区里的文本文件，按行返回并带行号；大文件用 offset 翻页。读文本一律用它，不要用 shell 的 cat/head/tail。",
            "parameters": {
                "type": "object",
                "properties": {
                    "file_path": {
                        "type": "string",
                        "description": "工作区内的相对路径"
                    },
                    "offset": {
                        "type": "integer",
                        "description": "从第几行开始，1 起，默认 1"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "最多返回多少行，默认与上限都是 2000"
                    }
                },
                "required": ["file_path"]
            }
        }
    })
}

pub fn run(host: &ToolHost, args: &serde_json::Value) -> crate::error::Result<Outcome> {
    let dir = host.work_dir()?;
    let rel = args
        .get("file_path")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if rel.trim().is_empty() {
        return Err(AppError::Api("read_file 需要 file_path".into()));
    }
    let path = resolve(dir, rel)?;
    let meta = std::fs::metadata(&path)
        .map_err(|e| AppError::Io(format!("读取 {} 失败：{e}", path.display())))?;
    if !meta.is_file() {
        return Err(AppError::Api(format!("{rel} 不是普通文件")));
    }
    let offset = args
        .get("offset")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .max(1) as usize;
    let limit = (args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(READ_LIMIT as u64) as usize)
        .clamp(1, READ_LIMIT);
    let file = std::fs::File::open(&path)
        .map_err(|e| AppError::Io(format!("打开 {} 失败：{e}", path.display())))?;

    let mut out = String::new();
    let mut used_bytes = 0usize;
    let mut collected = 0usize;
    let mut total = 0usize;
    let mut truncated_by_bytes = false;
    scan_lines(file, |no, bytes, overlong| {
        total = no;
        if no < offset || collected >= limit {
            return;
        }
        let mut text = String::from_utf8_lossy(bytes).into_owned();
        text = text.trim_end_matches('\r').to_string();
        if overlong || text.chars().count() > READ_MAX_LINE_LENGTH {
            let clipped: String = text.chars().take(READ_MAX_LINE_LENGTH).collect();
            text = format!("{clipped} ... (line truncated to {READ_MAX_LINE_LENGTH} chars)");
        }
        let row = format!("{no}\t{text}\n");
        if used_bytes + row.len() > READ_MAX_BYTES {
            truncated_by_bytes = true;
            return;
        }
        used_bytes += row.len();
        out.push_str(&row);
        collected += 1;
    })
    .map_err(|e| AppError::Io(format!("读取 {} 失败：{e}", rel)))?;

    if total < offset {
        return Err(AppError::Api(format!(
            "offset {offset} 超出范围，共 {total} 行"
        )));
    }
    let mut text = out;
    if truncated_by_bytes {
        text.push_str(&format!(
            "\n（已达单次 50KB 上限，用 offset={} 继续）",
            offset + collected
        ));
    }
    text.push_str(&format!(
        "\n（共 {total} 行，本次从第 {offset} 行起返回 {collected} 行）"
    ));
    Ok(Outcome::text(text))
}

fn resolve(dir: &Path, rel: &str) -> crate::error::Result<PathBuf> {
    let path = Path::new(rel);
    if path.is_absolute() {
        return Err(AppError::Api("file_path 必须是工作区内的相对路径".into()));
    }
    if path
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(AppError::Api("file_path 不允许包含 ..".into()));
    }
    Ok(dir.join(path))
}

/// 逐块扫描、按换行切行；超长行只标记、不把整行留在内存里
fn scan_lines<R: Read>(
    mut reader: R,
    mut on_line: impl FnMut(usize, &[u8], bool),
) -> std::io::Result<()> {
    let mut chunk = [0u8; 64 * 1024];
    let mut line: Vec<u8> = Vec::new();
    let mut line_no = 0usize;
    let mut overlong = false;
    loop {
        let read = reader.read(&mut chunk)?;
        if read == 0 {
            if !line.is_empty() || overlong {
                line_no += 1;
                on_line(line_no, &line, overlong);
            }
            return Ok(());
        }
        let mut rest = &chunk[..read];
        while let Some(pos) = rest.iter().position(|byte| *byte == b'\n') {
            let (head, tail) = rest.split_at(pos);
            push_segment(&mut line, head, &mut overlong);
            line_no += 1;
            on_line(line_no, &line, overlong);
            line.clear();
            overlong = false;
            rest = &tail[1..];
        }
        push_segment(&mut line, rest, &mut overlong);
    }
}

fn push_segment(line: &mut Vec<u8>, segment: &[u8], overlong: &mut bool) {
    if *overlong {
        return;
    }
    if line.len() + segment.len() > LINE_BUFFER_CAP {
        *overlong = true;
        line.clear();
        return;
    }
    line.extend_from_slice(segment);
}
