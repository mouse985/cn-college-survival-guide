//! 解析器入口：文档 → 转换器输入形态（PDF + 页面栅格 + 行位 JSON）。
//!
//! 用法：
//!   cargo run --bin xiaoyuan-parse -- --doc <文档.docx|doc|rtf|odt|txt|wps|pdf> [--out <bundle 目录>]

use std::path::PathBuf;
use std::process::ExitCode;

use xiaoyuan::parser;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("[xiaoyuan] 解析失败: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> xiaoyuan::Result<()> {
    let mut doc: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    // docx 默认走桌面 Word COM；--rust 强制走安卓同款的纯 Rust 解析，
    // 用来在桌面上验证 docx → 栅格/行位的产物。
    let mut rust = false;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut index = 0;
    while index < args.len() {
        let value = args.get(index + 1).cloned();
        match args[index].as_str() {
            "--doc" => doc = value.map(PathBuf::from),
            "--out" => out = value.map(PathBuf::from),
            "--rust" => {
                rust = true;
                index += 1;
                continue;
            }
            other => {
                return Err(xiaoyuan::Error::Parse(format!(
                    "未知参数 {other}，可用 --doc/--out/--rust"
                )));
            }
        }
        index += 2;
    }

    let doc = doc.ok_or_else(|| {
        xiaoyuan::Error::Parse("缺少 --doc（docx 或 pdf）".to_owned())
    })?;
    let out = out.unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/parse-bundle")
    });

    if rust {
        let parsed = parser::docx::parse_docx(&doc, &out)?;
        let source_name = doc
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let bundle = parser::ParsedBundle::from_document(parsed, &out, &source_name)?;
        println!("[parse] PDF: {}", bundle.pdf.display());
        for (index, page) in bundle.pages.iter().enumerate() {
            let number = index + 1;
            println!(
                "[parse] 第 {} 页: {}×{}px（{:.1}×{:.1}pt），文本行 {}",
                number,
                page.raster.width(),
                page.raster.height(),
                page.width_pt,
                page.height_pt,
                page.lines.len()
            );
            for (line_index, line) in page.lines.iter().enumerate() {
                println!(
                    "[line {:>3}] size={:.1} bbox=({:.1},{:.1})-({:.1},{:.1}) chars={} text={:?}",
                    line_index + 1,
                    line.size,
                    line.bbox.x0,
                    line.bbox.y0,
                    line.bbox.x1,
                    line.bbox.y1,
                    line.chars.len(),
                    line.text
                );
            }
        }
        return Ok(());
    }

    let bundle = parser::parse_document(&doc, &out)?;
    println!("[parse] PDF: {}", bundle.pdf.display());
    println!("[parse] bundle: {}", bundle.dir.display());
    let mut total = 0;
    for (index, page) in bundle.pages.iter().enumerate() {
        total += page.lines.len();
        println!(
            "[parse] 第 {} 页: {}×{}px（{:.1}×{:.1}pt），文本行 {}",
            index + 1,
            page.raster.width(),
            page.raster.height(),
            page.width_pt,
            page.height_pt,
            page.lines.len()
        );
    }
    println!("[parse] 合计 {} 页 / {} 行", bundle.pages.len(), total);
    println!(
        "[parse] 产物: source.pdf · pages/page-N.png · pages/lines.json · meta.json"
    );
    Ok(())
}
