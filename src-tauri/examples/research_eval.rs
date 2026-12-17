//! 科研助手 R1~R2 工具链自动评测（用户授权的一次性入口，测完可删）
//!
//! 不进 UI、不跑智能体循环（那需要对话模型与 IPC 通道），直接驱动
//! R1/R2 的全部落盘与检索环节，走真实网络与真实配置：
//!
//! ```powershell
//! cd src-tauri
//! cargo run --example research_eval
//! ```
//!
//! 步骤：五源检索（验 OpenAlex cursor 修复）→ 选一篇有 OA 全文的文献 →
//! fetch_fulltext（下载/解析/落盘/向量化）→ read_paper（目录/章节/段落范围）→
//! search_fulltext（向量检索）→ 重复 fetch（指纹去重）→ remove_paper（剔除清理）。
//! 全部产物落在临时会话 `project_data/eval-r12-<时间戳>/`，跑完保留供人工回查。

use std::path::{Path, PathBuf};

use qingqian_lib::research::config::ResearchStore;
use qingqian_lib::research::fulltext;
use qingqian_lib::research::paper::Paper;
use qingqian_lib::research::sources;

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("[评测失败] {e}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let appdata = std::env::var("APPDATA").map_err(|_| "找不到 APPDATA 环境变量")?;
    let dir = PathBuf::from(appdata).join("com.qingqian.app");
    let store = ResearchStore::at(&dir);
    let cfg = store.load()?;
    let http = sources::http_client();
    let project_root = dir.join("project_data");
    let research_root = dir.join("research");
    let session = format!("eval-r12-{}", chrono_like_stamp());
    println!("== 科研助手 R1~R2 评测 ==");
    println!("数据目录: {}", dir.display());
    println!(
        "嵌入 key: {}；对话 key: {}",
        if !cfg.embedding.api_key.is_empty() { "已配置" } else { "未配置（向量化将如实失败）" },
        if !cfg.chat.api_key.is_empty() { "已配置" } else { "未配置" }
    );
    println!("临时会话: {session}");

    let mut pass = 0usize;
    let mut fail = 0usize;
    let mut check = |name: &str, ok: bool, detail: &str| {
        if ok {
            pass += 1;
        } else {
            fail += 1;
        }
        println!("[{}] {name} — {detail}", if ok { "PASS" } else { "FAIL" });
    };

    // ---- 1. 多源检索：OpenAlex 不得再报 400 ----
    // pubscholar 不参与评测：它的引导凭证要经内置浏览器（AppHandle + 进程内
    // webview）取，本示例是无 Tauri 的独立进程，没有这个前提，直接报错无意义。
    let query = "graph neural network drug discovery";
    let all_sources: Vec<String> = sources::SOURCE_IDS
        .iter()
        .filter(|s| **s != "pubscholar")
        .map(|s| s.to_string())
        .collect();
    let outcomes =
        sources::search_all(None, &http, query, 5, 1, Some(&research_root.join("raw")), &all_sources).await;
    for o in &outcomes {
        let brief = match (&o.error, o.papers.len()) {
            (Some(e), _) => format!("失败: {e}"),
            (None, n) => format!("成功 {n} 条"),
        };
        println!("  · {} {brief}", o.source);
    }
    let oa = outcomes.iter().find(|o| o.source == "openalex");
    let oa_detail = match oa {
        Some(o) if o.error.is_some() => o.error.clone().unwrap_or_default(),
        Some(o) => format!("{} 条", o.papers.len()),
        None => "无 openalex 结果".to_string(),
    };
    check(
        "1. 五源检索（OpenAlex cursor 修复）",
        oa.map(|o| o.error.is_none() && !o.papers.is_empty()).unwrap_or(false),
        &oa_detail,
    );

    // ---- 2. 挑一篇有开放全文地址的文献 ----
    let mut papers: Vec<Paper> = outcomes.iter().flat_map(|o| o.papers.clone()).collect();
    papers.retain(|p| !p.pdf_url.trim().is_empty() || maybe_arxiv(&p.pub_ref));
    let Some(paper) = papers.first().cloned() else {
        check("2. 候选中存在开放全文文献", false, "所有结果都没有 pdf_url/arXiv id，无法继续全文链路");
        return finish(pass, fail, &project_root, &session);
    };
    let sig = paper.pool_sig().or_else(|| paper.merge_key()).unwrap_or_default();
    println!(
        "  选中: {}（{}，{}）",
        paper.title.chars().take(60).collect::<String>(),
        paper.source,
        paper.year
    );
    check("2. 候选中存在开放全文文献", true, paper.pdf_url.trim());

    // ---- 3. fetch_fulltext：下载/解析/落盘/向量化 ----
    let v = fulltext::fetch(&http, &project_root, &session, &sig, &paper, None, &cfg).await?;
    println!(
        "  status={} chars={} paras={} vector_state={}",
        v["status"], v["chars"], v["paras"], v["vector_state"]
    );
    check(
        "3. fetch_fulltext 获取并解析",
        v["ok"] == serde_json::json!(true) && v["chars"].as_u64().unwrap_or(0) > 500,
        &format!(
            "{} 字 / {} 段 / 章节数 {}",
            v["chars"],
            v["paras"],
            v["sections"].as_array().map(|a| a.len()).unwrap_or(0)
        ),
    );
    let vector_ok = v["vector_state"] == serde_json::json!("ok");
    check(
        "3b. 向量化入库",
        vector_ok,
        &if vector_ok {
            format!("新增 {} 块", v["vector"]["added"])
        } else {
            v["vector_error"].as_str().unwrap_or("未知原因").to_string()
        },
    );

    // ---- 4. read_paper：目录 → 章节 → 段落范围 ----
    let toc = fulltext::read(&project_root, &session, &sig, None, None, 4000)?;
    let sec_count = toc["sections"].as_array().map(|a| a.len()).unwrap_or(0);
    check("4a. read_paper 章节目录", toc["ok"] == serde_json::json!(true) && sec_count > 0, &format!("{sec_count} 章"));
    let first_sec = toc["sections"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|s| s["section"].as_str())
        .unwrap_or("")
        .to_string();
    let sec = fulltext::read(&project_root, &session, &sig, Some(&first_sec), None, 4000)?;
    check(
        "4b. read_paper 按章节读",
        sec["ok"] == serde_json::json!(true) && sec["text"].as_str().map(|t| !t.is_empty()).unwrap_or(false),
        &format!("「{first_sec}」{} 字", sec["text"].as_str().map(|t| t.chars().count()).unwrap_or(0)),
    );
    let ranged = fulltext::read(&project_root, &session, &sig, Some(&first_sec), Some("1-2"), 4000)?;
    check(
        "4c. read_paper 按段落范围读",
        ranged["ok"] == serde_json::json!(true),
        &format!("paras=1-2 → {} 字", ranged["text"].as_str().map(|t| t.chars().count()).unwrap_or(0)),
    );

    // ---- 5. search_fulltext：向量检索 ----
    if vector_ok {
        let hits = fulltext::search(&http, &project_root, &session, "method used in this paper", 3, 300, false, &cfg).await?;
        check(
            "5. search_fulltext 向量检索",
            !hits.is_empty(),
            &format!(
                "top1 score={:.3} @ {} [{}-{}]",
                hits.first().map(|h| h.score).unwrap_or(0.0),
                hits.first().map(|h| h.section.as_str()).unwrap_or(""),
                hits.first().map(|h| h.paras[0]).unwrap_or(0),
                hits.first().map(|h| h.paras[1]).unwrap_or(0)
            ),
        );
    } else {
        println!("[SKIP] 5. search_fulltext（向量库未建，见 3b 失败原因）");
    }

    // ---- 6. 重复获取：指纹去重，不重复向量化 ----
    let v2 = fulltext::fetch(&http, &project_root, &session, &sig, &paper, None, &cfg).await?;
    check(
        "6. 重复获取去重",
        v2["status"] == serde_json::json!("unchanged"),
        &format!("status={}（未重新解析/向量化）", v2["status"]),
    );

    // ---- 7. 剔除联动：全文目录与向量一并移除 ----
    let removed = fulltext::remove_paper(&project_root, &session, &sig)?;
    let refs_dir = project_root.join(&session).join(".refs");
    let mut dir_gone = true;
    if let Ok(rd) = std::fs::read_dir(&refs_dir) {
        for e in rd.flatten() {
            if e.path().is_dir() && e.path().join("source.json").exists() {
                dir_gone = false;
            }
        }
    }
    check("7. remove_paper 剔除清理", removed && dir_gone, "全文目录与向量块已删除");

    finish(pass, fail, &project_root, &session)
}

fn finish(pass: usize, fail: usize, project_root: &Path, session: &str) -> Result<(), Box<dyn std::error::Error>> {
    println!("== 结果: {pass} 通过 / {fail} 失败 ==");
    if fail > 0 {
        std::process::exit(2);
    }
    println!("产物保留在 {} 供人工回查", project_root.join(session).display());
    Ok(())
}

/// arXiv id（fetch_fulltext 可自行构造 PDF 地址）
fn maybe_arxiv(pub_ref: &str) -> bool {
    let t = pub_ref.trim().strip_prefix("arXiv:").unwrap_or(pub_ref.trim());
    let core = t.split('v').next().unwrap_or(t);
    core.len() >= 9 && core.chars().take(4).all(|c| c.is_ascii_digit())
}

/// 唯一性时间戳（day-epoch 秒），保证会话 id 不撞
fn chrono_like_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = secs / 86400;
    let rem = secs % 86400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    format!("d{days:05}t{h:02}{m:02}{s:02}")
}
