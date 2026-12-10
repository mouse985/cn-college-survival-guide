//! 智能体评测入口（回放 + 主考）
//!
//! 回放：不联网、不跑 Python，验证循环与验证逻辑是否可复现。
//! 主考：真实模型 + 真实工具 + 真实附件，验证交付是否达标——不注入假响应、不缩短超时。
//!
//! ```powershell
//! cd src-tauri
//! cargo run --example agent_eval                      # 回放全部用例
//! cargo run --example agent_eval -- --live            # 主考全部用例
//! cargo run --example agent_eval -- --live --fixture fixtures/agent_next_live/document_image.json
//! cargo run --example agent_eval -- --report %TEMP%\qingqian-live-<pid>   # 聚合一次运行的轨迹指标
//! ```
//!
//! 回放 fixture 字段：`qid` / `deliverable` / `judge` / `content` / `turns` / `tool_results` /
//! `expect`（ok|fail）/ `expect_exit`。
//! 主考 fixture 字段：`qid` / `deliverable` / `judge` / `content` / `files`（附件内容）/
//! `expect` / `expect_exit`。

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use qingqian_lib::agent::Deliverable;
use qingqian_lib::agent_next::{
    self, Platform, StudentProfile, ThinkingLevel, live::LiveAgent, prompt::system_prompt,
    solver::ReplaySolver, tooling::ReplayToolHost,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut fixtures: Vec<PathBuf> = Vec::new();
    let mut live = false;
    let mut report_root: Option<PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--live" => live = true,
            "--fixture" => {
                index += 1;
                let path = args.get(index).ok_or("--fixture 后面缺少路径")?;
                fixtures.push(PathBuf::from(path));
            }
            "--report" => {
                index += 1;
                let path = args.get(index).ok_or("--report 后面缺少轨迹目录")?;
                report_root = Some(PathBuf::from(path));
            }
            other => return Err(format!("未知参数: {other}").into()),
        }
        index += 1;
    }
    if let Some(root) = report_root {
        return report_mode(&root).map_err(Into::into);
    }
    if fixtures.is_empty() {
        fixtures = default_fixtures(if live {
            "agent_next_live"
        } else {
            "agent_next"
        })?;
    }
    if fixtures.is_empty() {
        println!("没有 fixture：把用例放到 src-tauri/fixtures/<集合>/*.json，或传 --fixture");
        return Ok(());
    }

    let total = fixtures.len();
    let mut failed = 0usize;

    if live {
        let agent = LiveAgent::new()?;
        println!("[主考] {} 共 {total} 题", agent.describe());
        let root = std::env::temp_dir().join(format!("qingqian-live-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
        for path in fixtures {
            match run_live_case(&agent, &root, &path).await {
                Ok(line) => println!("{line}"),
                Err(e) => {
                    failed += 1;
                    println!("FAIL {} {e}", path.display());
                }
            }
        }
    } else {
        for path in fixtures {
            match run_replay_case(&path).await {
                Ok(line) => println!("{line}"),
                Err(e) => {
                    failed += 1;
                    println!("FAIL {} {e}", path.display());
                }
            }
        }
    }

    println!("合计 {total} 个用例，失败 {failed}");
    if failed > 0 {
        std::process::exit(1);
    }
    Ok(())
}

fn default_fixtures(set: &str) -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(set);
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut list = Vec::new();
    for entry in std::fs::read_dir(&root)? {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("json") {
            list.push(path);
        }
    }
    list.sort();
    Ok(list)
}

/// 主考一题：真实模型、真实工具、真实附件
async fn run_live_case(agent: &LiveAgent, root: &Path, path: &Path) -> Result<String, String> {
    let data = read_case(path)?;
    let qid = text_field(&data, "qid")?;
    let deliverable = parse_deliverable(&text_field(&data, "deliverable")?)?;
    let judge = data.get("judge").and_then(Value::as_str).unwrap_or("");
    let content = data.get("content").cloned().unwrap_or_else(|| json!(""));
    let expect_fail = data.get("expect").and_then(Value::as_str) == Some("fail");
    let expect_exit = data.get("expect_exit").and_then(Value::as_str);

    let dir = agent_next::live::prepare_case_dir(root, &qid).map_err(|e| e.to_string())?;
    write_files(&dir, data.get("files"))?;

    println!("RUN  {qid} 形态={} 工作区={}", deliverable.label(), dir.display());
    let outcome = agent
        .answer(content, deliverable, judge, &dir, &qid)
        .await;
    let exit = summary_of(&dir);

    if let Some(expected) = expect_exit {
        let actual = exit
            .as_ref()
            .and_then(|summary| summary.get("exit"))
            .and_then(Value::as_str)
            .unwrap_or("无 summary");
        if actual != expected {
            return Err(format!("退出码不符：期望 {expected}，实际 {actual}"));
        }
    }

    match (expect_fail, outcome) {
        (false, Ok(answer)) => {
            // 产物必须落在本题工作区内：越界说明沙箱护栏失效
            for artifact in &answer.artifacts {
                if !artifact.path.starts_with(&dir) {
                    return Err(format!("产物越界: {}", artifact.path.display()));
                }
                if !artifact.path.is_file() {
                    return Err(format!("产物不存在: {}", artifact.path.display()));
                }
            }
            Ok(format!(
                "PASS {qid} 形态={} 正文={}字 附件={} {} 目录={}",
                answer.deliverable.label(),
                answer.text.chars().count(),
                answer.artifacts.len(),
                metrics(&exit),
                dir.display()
            ))
        }
        (false, Err(e)) => Err(e.to_string()),
        (true, Err(e)) => Ok(format!("PASS {qid} 按预期失败（{}）：{e}", metrics(&exit))),
        (true, Ok(answer)) => Err(format!(
            "预期失败但成功交付：形态={} 附件={}",
            answer.deliverable.label(),
            answer.artifacts.len()
        )),
    }
}

/// 回放一题：不联网、不执行工具
async fn run_replay_case(path: &Path) -> Result<String, String> {
    let data = read_case(path)?;
    let qid = text_field(&data, "qid")?;
    let deliverable = parse_deliverable(&text_field(&data, "deliverable")?)?;
    let judge = data.get("judge").and_then(Value::as_str).unwrap_or("");
    let content = data.get("content").cloned().unwrap_or_else(|| json!(""));
    let expect_fail = data.get("expect").and_then(Value::as_str) == Some("fail");
    let expect_exit = data.get("expect_exit").and_then(Value::as_str);

    let turns = data.get("turns").ok_or("fixture 缺少 turns 数组")?;
    let solver = ReplaySolver::from_turns(turns, ThinkingLevel::Off).map_err(|e| e.to_string())?;
    let host = ReplayToolHost::from_json(data.get("tool_results")).map_err(|e| e.to_string())?;

    let dir = std::env::temp_dir().join(format!("qingqian-agent-eval-{qid}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let outcome = agent_next::run(
        &solver,
        &host,
        content,
        deliverable,
        judge,
        &StudentProfile::default(),
        &dir,
        &qid,
    )
    .await;
    let exit = summary_of(&dir);

    if let Some(expected) = expect_exit {
        let actual = exit
            .as_ref()
            .and_then(|summary| summary.get("exit"))
            .and_then(Value::as_str)
            .unwrap_or("无 summary");
        if actual != expected {
            return Err(format!("退出码不符：期望 {expected}，实际 {actual}"));
        }
    }

    match (expect_fail, outcome) {
        (false, Ok(answer)) => Ok(format!(
            "PASS {qid} 形态={} 正文={}字 附件={} {} 轨迹={}",
            answer.deliverable.label(),
            answer.text.chars().count(),
            answer.artifacts.len(),
            metrics(&exit),
            dir.join("trajectory.jsonl").display()
        )),
        (false, Err(e)) => Err(e.to_string()),
        (true, Err(e)) => Ok(format!("PASS {qid} 按预期失败（{}）：{e}", metrics(&exit))),
        (true, Ok(answer)) => Err(format!(
            "预期失败但成功交付：形态={} 附件={}",
            answer.deliverable.label(),
            answer.artifacts.len()
        )),
    }
}

fn read_case(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

fn text_field(data: &Value, key: &str) -> Result<String, String> {
    data.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("fixture 缺少 {key}"))
}

fn write_files(dir: &Path, files: Option<&Value>) -> Result<(), String> {
    let Some(map) = files.and_then(Value::as_object) else {
        return Ok(());
    };
    for (name, content) in map {
        let target = dir.join(name);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let body = content.as_str().ok_or_else(|| format!("附件 {name} 必须是字符串"))?;
        std::fs::write(&target, body).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 读轨迹最后一行 summary
fn summary_of(dir: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(dir.join("trajectory.jsonl")).ok()?;
    let last = text.lines().rev().find(|line| !line.trim().is_empty())?;
    let value: Value = serde_json::from_str(last).ok()?;
    if value.get("kind")?.as_str()? == "summary" {
        Some(value)
    } else {
        None
    }
}

/// 打印关键指标：轮数、工具次数、失败次数、耗时、退出码
fn metrics(summary: &Option<Value>) -> String {
    let Some(summary) = summary else {
        return "无 summary".to_string();
    };
    let number = |key: &str| summary.get(key).and_then(Value::as_u64).unwrap_or(0);
    format!(
        "轮数={} 工具={} 失败={} 耗时={}s 退出={}",
        number("steps"),
        number("tool_calls"),
        number("failures"),
        number("wall_ms") / 1000,
        summary
            .get("exit")
            .and_then(Value::as_str)
            .unwrap_or("-")
    )
}

fn parse_deliverable(raw: &str) -> Result<Deliverable, String> {
    match raw {
        "text" => Ok(Deliverable::Text),
        "document" => Ok(Deliverable::Document),
        "image" => Ok(Deliverable::Image),
        "document_image" => Ok(Deliverable::DocumentWithImage),
        "code" => Ok(Deliverable::CodeRun),
        "document_code" => Ok(Deliverable::DocumentCode),
        "project" => Ok(Deliverable::Project),
        "source" => Ok(Deliverable::Source),
        other => Err(format!("未知交付形态: {other}")),
    }
}

/// 一道题聚合后的指标行
struct QuestionRow {
    qid: String,
    deliverable: String,
    steps: usize,
    tool_calls: usize,
    idle: usize,
    failures: usize,
    wall_ms: u64,
    exit: String,
    /// 空转嫌疑：同一工具连续 2 次无增量（计划 M4 的「死循环样本」粗判）
    loop_suspect: bool,
}

/// 聚合一次评测运行的全部轨迹：把 JSONL 算成计划文档里的模块指标
fn report_mode(root: &Path) -> Result<(), String> {
    if !root.is_dir() {
        return Err(format!("轨迹目录不存在: {}", root.display()));
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(root).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.join("trajectory.jsonl").is_file() {
            dirs.push(path);
        }
    }
    dirs.sort();

    let mut rows: Vec<QuestionRow> = Vec::new();
    for dir in dirs {
        let text = std::fs::read_to_string(dir.join("trajectory.jsonl")).map_err(|e| e.to_string())?;
        let mut qid = String::new();
        let mut deliverable = String::new();
        let mut tools = 0usize;
        let mut idle = 0usize;
        let mut failures = 0usize;
        let mut consecutive_idle = 0usize;
        let mut loop_suspect = false;
        let mut last_tool = String::new();
        let mut summary: Option<Value> = None;

        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            match event.get("kind").and_then(Value::as_str).unwrap_or("") {
                "model" => {
                    if qid.is_empty() {
                        qid = text_field(&event, "qid").unwrap_or_default();
                        deliverable = text_field(&event, "deliverable").unwrap_or_default();
                    }
                    consecutive_idle = 0;
                    last_tool.clear();
                }
                "tool" => {
                    tools += 1;
                    let name = text_field(&event, "tool").unwrap_or_default();
                    let productive = event.get("productive").and_then(Value::as_bool) != Some(false);
                    if event.get("ok").and_then(Value::as_bool) == Some(false) {
                        failures += 1;
                    }
                    if !productive {
                        idle += 1;
                        // 同一工具连续空转是死循环的前兆；换工具或跑了一轮模型就不算
                        consecutive_idle = if name == last_tool { consecutive_idle + 1 } else { 1 };
                        if consecutive_idle >= 2 {
                            loop_suspect = true;
                        }
                    } else {
                        consecutive_idle = 0;
                    }
                    last_tool = name;
                }
                "tool_error" => failures += 1,
                "summary" => summary = Some(event),
                _ => {}
            }
        }

        // summary 是权威数字；事件推算只作 summary 缺失时的兜底
        let has_summary = summary.is_some();
        let (steps, summary_tools, summary_failures, wall_ms, exit) = summary
            .map(|s| {
                (
                    s.get("steps").and_then(Value::as_u64).unwrap_or(0) as usize,
                    s.get("tool_calls").and_then(Value::as_u64).unwrap_or(0) as usize,
                    s.get("failures").and_then(Value::as_u64).unwrap_or(0) as usize,
                    s.get("wall_ms").and_then(Value::as_u64).unwrap_or(0),
                    s.get("exit").and_then(Value::as_str).unwrap_or("-").to_string(),
                )
            })
            .unwrap_or((0, tools, failures, 0, "无 summary".to_string()));

        rows.push(QuestionRow {
            qid: if qid.is_empty() { dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default() } else { qid },
            deliverable,
            steps,
            tool_calls: if summary_tools > 0 { summary_tools } else { tools },
            idle,
            failures: if has_summary { summary_failures } else { failures },
            wall_ms,
            exit,
            loop_suspect,
        });
    }

    if rows.is_empty() {
        return Err("目录下没有 trajectory.jsonl".into());
    }

    println!("=== 轨迹报告（{} 题，来源 {}）===", rows.len(), root.display());
    println!("{:<22} {:<16} {:>4} {:>4} {:>4} {:>4} {:>7} {}", "qid", "形态", "轮数", "工具", "空转", "失败", "耗时s", "退出");
    for row in &rows {
        println!(
            "{:<22} {:<16} {:>4} {:>4} {:>4} {:>4} {:>7} {}{}",
            row.qid,
            row.deliverable,
            row.steps,
            row.tool_calls,
            row.idle,
            row.failures,
            row.wall_ms / 1000,
            row.exit,
            if row.loop_suspect { "  [死循环嫌疑]" } else { "" }
        );
    }

    // 计划文档 M4/M7 的汇总指标
    let total = rows.len();
    let passed = rows.iter().filter(|r| r.exit == "ok").count();
    let total_tools: usize = rows.iter().map(|r| r.tool_calls).sum();
    let total_idle: usize = rows.iter().map(|r| r.idle).sum();
    let total_failures: usize = rows.iter().map(|r| r.failures).sum();
    let mut times: Vec<u64> = rows.iter().map(|r| r.wall_ms).collect();
    times.sort_unstable();
    let percentile = |p: f64| -> u64 {
        times
            .get(((times.len() as f64) * p).ceil() as usize - 1)
            .copied()
            .unwrap_or(0)
    };
    println!("\n--- 汇总指标 ---");
    println!("收口命中率（exit=ok）: {passed}/{total} = {:.1}%", passed as f64 * 100.0 / total as f64);
    if total_tools > 0 {
        println!("空转轮占比（空转工具 / 工具调用）: {total_idle}/{total_tools} = {:.1}%", total_idle as f64 * 100.0 / total_tools as f64);
        println!("工具失败率: {total_failures}/{total_tools} = {:.1}%", total_failures as f64 * 100.0 / total_tools as f64);
    }
    println!("死循环样本数: {}", rows.iter().filter(|r| r.loop_suspect).count());
    println!(
        "耗时 P50={:.1}s P95={:.1}s 总={:.1}s",
        percentile(0.5) as f64 / 1000.0,
        percentile(0.95) as f64 / 1000.0,
        times.iter().sum::<u64>() as f64 / 1000.0
    );
    print!("按形态平均轮数:");
    let mut shapes: Vec<(String, Vec<usize>)> = Vec::new();
    for row in &rows {
        match shapes.iter_mut().find(|(name, _)| name == &row.deliverable) {
            Some((_, list)) => list.push(row.steps),
            None => shapes.push((row.deliverable.clone(), vec![row.steps])),
        }
    }
    for (name, list) in &shapes {
        let avg = list.iter().sum::<usize>() as f64 / list.len() as f64;
        print!(" {name}={avg:.1}({})", list.len());
    }
    println!();

    // M1 的系统提示规模快照：8 形态、judge 为空、桌面、预算与循环同源
    println!("\n--- M1 系统提示字符数（judge=空，桌面）---");
    for deliverable in [
        Deliverable::Text,
        Deliverable::Source,
        Deliverable::Document,
        Deliverable::Image,
        Deliverable::CodeRun,
        Deliverable::DocumentWithImage,
        Deliverable::DocumentCode,
        Deliverable::Project,
    ] {
        let chars = system_prompt(
            deliverable,
            "",
            &StudentProfile::default(),
            Platform::Desktop,
            agent_next::budget(deliverable),
        )
        .map(|text| text.chars().count())
        .unwrap_or(0);
        println!("{:<16} {}", deliverable.label(), chars);
    }
    Ok(())
}
