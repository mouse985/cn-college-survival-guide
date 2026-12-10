//! 验证入口：两表为空 → 输入文档（或已落盘的解析 bundle）→ 全文手写稿 PDF。
//!
//! 用法：
//!   cargo run --bin xiaoyuan-validate -- --doc <文档.docx> [--out <输出.pdf>]
//!        [--data <数据目录>] [--selection <selection.json>]
//!   cargo run --bin xiaoyuan-validate -- --bundle <解析产物目录> [--out <输出.pdf>]

use std::path::PathBuf;
use std::process::ExitCode;

use xiaoyuan::converter::{parse_selection, Converter};
use xiaoyuan::model::SelectionTables;
use xiaoyuan::parser;
use xiaoyuan::parser::ParsedBundle;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("[xiaoyuan] 失败: {error}");
            ExitCode::FAILURE
        }
    }
}

/// 0~1 的小数参数（整齐度/对比度/浸蚀/压力）
fn parse_unit(flag: &str, value: Option<String>) -> xiaoyuan::Result<f32> {
    value
        .ok_or_else(|| xiaoyuan::Error::Parse(format!("{flag} 缺少数值")))?
        .parse()
        .map_err(|_| xiaoyuan::Error::Parse(format!("{flag} 必须是 0~1 的小数")))
}

fn run() -> xiaoyuan::Result<()> {
    let mut doc: Option<PathBuf> = None;
    let mut bundle: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut data: Option<PathBuf> = None;
    let mut selection: Option<PathBuf> = None;
    let mut debug = false;
    let mut noise_frequency: u32 = 0;
    let mut neatness: f32 = 0.3;
    let mut contrast: f32 = 0.0;
    let mut bleed: f32 = 0.0;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut index = 0;
    while index < args.len() {
        let flag = args[index].as_str();
        if flag == "--debug" {
            debug = true;
            index += 1;
            continue;
        }
        let value = args.get(index + 1).cloned();
        match flag {
            "--doc" => doc = value.map(PathBuf::from),
            "--bundle" => bundle = value.map(PathBuf::from),
            "--out" => out = value.map(PathBuf::from),
            "--data" => data = value.map(PathBuf::from),
            "--selection" => selection = value.map(PathBuf::from),
            "--noise" => {
                noise_frequency = value
                    .ok_or_else(|| xiaoyuan::Error::Parse("--noise 缺少数值".to_owned()))?
                    .parse()
                    .map_err(|_| xiaoyuan::Error::Parse("--noise 必须是整数".to_owned()))?;
            }
            "--neatness" => {
                neatness = value
                    .ok_or_else(|| xiaoyuan::Error::Parse("--neatness 缺少数值".to_owned()))?
                    .parse()
                    .map_err(|_| xiaoyuan::Error::Parse("--neatness 必须是 0~1 的小数".to_owned()))?;
            }
            "--contrast" => contrast = parse_unit("--contrast", value)?,
            "--bleed" => bleed = parse_unit("--bleed", value)?,
            other => {
                return Err(xiaoyuan::Error::Parse(format!(
                    "未知参数 {other}，可用 --doc/--bundle/--out/--data/--selection/--noise/--neatness/--contrast/--bleed/--debug"
                )));
            }
        }
        index += 2;
    }

    let data = data.unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../data/xiaoyuan")
    });
    let out = out.unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/validation/手写稿.pdf")
    });
    let work = out
        .parent()
        .map(|parent| parent.join("work"))
        .unwrap_or_else(|| PathBuf::from("target/validation/work"));

    println!("[xiaoyuan] 数据目录: {}", data.display());
    let parsed = match bundle {
        Some(dir) => {
            println!("[xiaoyuan] 从解析产物载入: {}", dir.display());
            ParsedBundle::load(&dir)?.into_doc()
        }
        None => {
            let doc = doc.ok_or_else(|| {
                xiaoyuan::Error::Parse("缺少 --doc 或 --bundle".to_owned())
            })?;
            parser::parse(&doc, &work)?
        }
    };
    println!("[xiaoyuan] 解析完成: {}", parsed.pdf_path.display());
    for (index, page) in parsed.pages.iter().enumerate() {
        println!(
            "[xiaoyuan] 第 {} 页: {}×{}px，文本行 {}",
            index + 1,
            page.raster.width(),
            page.raster.height(),
            page.lines.len()
        );
    }
    if debug {
        for (index, page) in parsed.pages.iter().enumerate() {
            println!("[debug] === 第 {} 页 ===", index + 1);
            for line in &page.lines {
                println!(
                    "[debug] size={:.2}pt w={:.1}pt bbox=({:.1},{:.1})-({:.1},{:.1}) | {}",
                    line.size,
                    line.bbox.width(),
                    line.bbox.x0,
                    line.bbox.y0,
                    line.bbox.x1,
                    line.bbox.y1,
                    line.text
                );
            }
        }
    }

    let tables = match selection {
        Some(path) => parse_selection(&path)?,
        None => SelectionTables::default(),
    };
    if tables.rect_count() == 0 {
        println!("[xiaoyuan] 正/反选表都为空 → 正选全文（整篇手写）");
    }

    let mut converter = Converter::new(&data, 1, 0)?;
    // 默认不涂改、中等整齐度；其余观感参数由命令行控制，用于验证效果
    let noise = xiaoyuan::converter::noise::NoiseParams {
        frequency: noise_frequency,
        neatness: neatness.clamp(0.0, 1.0),
        contrast: contrast.clamp(0.0, 1.0),
        bleed: bleed.clamp(0.0, 1.0),
    };
    let stats = converter.convert(&parsed, &tables, &out, &noise)?;
    println!(
        "[xiaoyuan] 转换完成: {} 页，手写 {} 行，保留 {} 行，全文={}，涂改 {} 次",
        stats.pages, stats.handwritten_lines, stats.kept_lines, stats.full_document, stats.noise_marks
    );
    println!("[xiaoyuan] 输出: {}", out.display());
    Ok(())
}
