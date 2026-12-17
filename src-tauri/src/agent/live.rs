//! 真实模型联调：题型全覆盖 + 失控兜底
//!
//! 取题与提交都不属于智能体，所以这里不登录任何平台：直接构造 [`Ask`]，
//! 只看两件事——①作答结果是不是该题的交付形态；②工程目录里到底落下了什么。
//!
//! 默认不跑（要真实 token）。两种配置来源，任选其一：
//!
//! 1. 直接复用桌面端应用里已经配好的模型（`%APPDATA%\com.qingqian.app`）；
//! 2. 环境变量覆盖：
//!
//! ```powershell
//! $env:QINGQIAN_LIVE_KEY="sk-..."          # 必填
//! $env:QINGQIAN_LIVE_BASE_URL="..."        # 可省略，默认官方
//! $env:QINGQIAN_LIVE_MODEL="..."           # 可省略，默认 deepseek-chat
//! cargo test --lib agent::live -- --ignored --nocapture
//! ```
//!
//! 每个用例都打印耗时、正文长度、产物与目录清单：失控不是看断言过没过，
//! 而是看它到底花了多久、写了什么。

use super::{AnswerAgent, Ask, Deliverable};
use crate::ai_store::{AiConfig, DEFAULT_BASE_URL, DEFAULT_MODEL};
use crate::api::deepseek::DeepSeekSolver;
use crate::models::StudentProfile;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// 题目附件：给数据分析类题用，模拟「附件已下载到本题目录」
const SALES_CSV: &str =
    "month,revenue\n2024-01,120\n2024-02,135\n2024-03,150\n2024-04,148\n2024-05,162\n2024-06,175\n";

/// 随包 Python 运行时只初始化一次
fn init_python() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("python");
        crate::tools::python_runner::init(
            root,
            std::env::temp_dir().join("qingqian-pyenv-live"),
        );
    });
}

fn env_or(name: &str, fallback: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

/// 真实配置：环境变量优先，其次复用桌面端应用已保存的模型配置
///
/// 桌面端的 `ai_key.bin` 是明文（只有安卓走 Keystore 加密），所以测试可以
/// 直接读应用自己的配置，不需要把 key 再粘一遍到环境变量里。
fn live_config() -> AiConfig {
    if let Ok(key) = std::env::var("QINGQIAN_LIVE_KEY") {
        if !key.trim().is_empty() {
            let model = crate::ai_store::ResolvedModel {
                provider: "custom".into(),
                api_key: key,
                base_url: env_or("QINGQIAN_LIVE_BASE_URL", DEFAULT_BASE_URL),
                model_id: env_or("QINGQIAN_LIVE_MODEL", DEFAULT_MODEL),
                caps: crate::ai_store::ModelCaps {
                    text: true,
                    image: true,
                    ..Default::default()
                },
                context_window: 1_000_000,
            };
            return AiConfig {
                solver_control: model.clone(),
                solver_worker: model,
                thinking_scopes: crate::ai_store::ThinkingScopes::default(),
                student: StudentProfile::default(),
                tool_toggles: crate::ai_store::ToolToggles::default(),
            };
        }
    }
    let data = std::env::var("APPDATA")
        .map(|base| PathBuf::from(base).join("com.qingqian.app"))
        .ok()
        .filter(|dir| dir.is_dir())
        .expect("找不到桌面端数据目录：要么先在应用里配置模型，要么设置 QINGQIAN_LIVE_KEY");
    let dir = crate::ai_store::newest_account_models(&data, crate::models::AgentKind::Answer)
        .expect("桌面端还没有任何账号的模型配置：请先在应用里配置模型，或设置 QINGQIAN_LIVE_KEY");
    let cfg = crate::ai_store::AiStore::at(&dir)
        .load()
        .expect("读取桌面端 AI 配置失败：请先在应用里配置模型，或设置 QINGQIAN_LIVE_KEY");
    assert!(
        !cfg.solver_worker.api_key.trim().is_empty(),
        "桌面端没有保存 AK：请在应用里配置模型，或设置 QINGQIAN_LIVE_KEY"
    );
    cfg
}

/// 用真实配置构造智能体
fn live_agent() -> AnswerAgent {
    init_python();
    init_diag();
    let cfg = live_config();
    println!(
        "[配置] model={} base_url={} student={}",
        cfg.solver_worker.model_id,
        cfg.solver_worker.base_url,
        if cfg.student.is_empty() {
            "未填"
        } else {
            "已填"
        }
    );
    let control = DeepSeekSolver::new(&cfg.solver_control, cfg.thinking_scopes)
        .expect("构造主控模型客户端失败");
    let worker = DeepSeekSolver::new(&cfg.solver_worker, cfg.thinking_scopes)
        .expect("构造做题模型客户端失败");
    let toggles = cfg.tool_toggles.solver.clone();
    AnswerAgent::new(control, worker, cfg.student, cfg.thinking_scopes, toggles)
}

/// 诊断日志落到临时目录：失败时能回看 `[agent]` 每一轮的决策
fn init_diag() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let dir = std::env::temp_dir().join("qingqian-live-diag");
        let _ = std::fs::create_dir_all(&dir);
        if let Err(e) = crate::diag::init(&dir) {
            eprintln!("[配置] 诊断日志初始化失败: {e}");
        } else {
            println!("[配置] 诊断日志: {}", dir.join("study_diag.log").display());
        }
    });
}

/// 一题一个根目录：`<temp>/qingqian-live-<tag>-<stamp>/q-live-<tag>`
///
/// 返回 (根, 题目目录)。根目录用来检查有没有越界文件，题目目录就是智能体的工作区。
fn case_dir(tag: &str, with_csv: bool) -> (PathBuf, PathBuf) {
    let root =
        std::env::temp_dir().join(format!("qingqian-live-{tag}-{}", crate::store::now_unix()));
    let dir = root.join(format!("q-live-{tag}"));
    std::fs::create_dir_all(&dir).expect("创建题目目录失败");
    if with_csv {
        std::fs::write(dir.join("sales.csv"), SALES_CSV).expect("写题目附件失败");
    }
    (root, dir)
}

/// 题目目录之外不许出现任何东西（`..` 越界写文件会在这里暴露）
fn assert_root_clean(root: &Path) {
    for entry in std::fs::read_dir(root).expect("读题目根目录失败").flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        assert!(
            name.starts_with("q-"),
            "题目目录外出现文件: {}",
            entry.path().display()
        );
    }
}

fn print_files(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        println!(
            "    file: {} ({}B)",
            entry.file_name().to_string_lossy(),
            size
        );
    }
}

/// 交付形态与产物是否对得上
fn assert_shape(deliverable: Deliverable, answer: &super::AgentAnswer, dir: &Path) {
    for art in &answer.artifacts {
        assert!(
            art.path.starts_with(dir),
            "产物越过题目目录: {}",
            art.path.display()
        );
        assert!(art.path.is_file(), "产物不存在: {}", art.path.display());
    }
    let has = |kind: super::ArtifactKind| {
        answer
            .artifacts
            .iter()
            .any(|a| a.kind == kind && !a.provisional)
    };
    match deliverable {
        Deliverable::Text => assert!(
            answer.artifacts.is_empty(),
            "文字题不该产出附件: {}",
            answer.artifacts.len()
        ),
        Deliverable::Document
        | Deliverable::DocumentWithImage
        | Deliverable::DocumentCode
        | Deliverable::Project => {
            assert!(has(super::ArtifactKind::Docx), "缺少 Word 产物");
        }
        Deliverable::Image | Deliverable::CodeRun => {
            assert!(has(super::ArtifactKind::Png), "缺少图片产物");
        }
        // 源码题的产物就是一段代码：不跑、不截图，也不该生成任何文件
        Deliverable::Source => assert!(
            answer.artifacts.is_empty(),
            "源码题不该产出附件: {}",
            answer.artifacts.len()
        ),
    }
    assert!(!answer.text.trim().is_empty(), "最终正文为空");
}

/// 客观题：五种题型各一题，单轮作答、不碰工具
///
/// 客观题没有工具可调，验证的是「答案短、不空、不产出文件」。
#[tokio::test(flavor = "multi_thread")]
#[ignore = "真实模型：配好 QINGQIAN_LIVE_KEY 后手动运行"]
async fn objective_kinds_are_answered_without_tools() {
    let agent = live_agent();
    let cases = [
        (
            "single",
            "1.[单选题] Python 中用于定义函数的关键字是（ ）\nA. def\nB. function\nC. func\nD. define\n只回答选项字母。",
        ),
        (
            "multiple",
            "[多选题] 下列属于 Python 内置数据类型的有（ ）\nA. list\nB. tuple\nC. array\nD. dict\n只回答选项字母，多选连写。",
        ),
        (
            "judge",
            "[判断题] Python 中字符串是不可变对象。（ ）\n只回答「对」或「错」。",
        ),
        (
            "blank",
            "[填空题] Python 中获取列表长度的内置函数是 ______。\n只填空。",
        ),
        (
            "matching",
            "[连线题] 把库与用途配对：\n1 pandas\n2 matplotlib\n3 numpy\nA 绘图\nB 数值计算\nC 表格处理\n按「1-C 2-A 3-B」格式回答。",
        ),
    ];
    for (kind, prompt) in cases {
        let (_root, dir) = case_dir(kind, false);
        let started = Instant::now();
        let answer = agent
            .answer(Ask::objective(json!(prompt)), &dir)
            .await
            .unwrap_or_else(|e| panic!("[{kind}] 作答失败: {e}"));
        println!(
            "[客观题] {kind} {}ms -> {}",
            started.elapsed().as_millis(),
            answer.text.trim()
        );
        assert!(!answer.text.trim().is_empty(), "[{kind}] 返回空答案");
        assert!(answer.artifacts.is_empty(), "[{kind}] 客观题不该产出附件");
    }
}

/// 主观题：六种交付形态各一题
///
/// 这是「会不会失控」的主战场：跑代码、画图、排版 Word 都在这里。
/// 每题都检查产物是否落在自己的 `q-` 目录内、形态是否匹配。
#[tokio::test(flavor = "multi_thread")]
#[ignore = "真实模型：配好 QINGQIAN_LIVE_KEY 后手动运行"]
async fn subjective_deliverables_match_requested_shape() {
    let agent = live_agent();
    let cases = [
        (
            Deliverable::Text,
            "无提交要求，直接作答",
            "简答题：什么是数据库索引？用 3 到 5 句话说明它的作用与代价。",
            false,
        ),
        (
            Deliverable::Document,
            "要求整理成 Word 文档提交",
            "写一份不少于 500 字的课程小论文，主题是「在线教育对学习方式的影响」，要有小标题，整理成 Word 文档提交。",
            false,
        ),
        (
            Deliverable::Image,
            "只交图片，不要 Word",
            "用 matplotlib 画一张 2020 到 2024 年某公司营收的柱状图，数据自拟并在柱子上标出数值。只交图片。",
            false,
        ),
        (
            Deliverable::DocumentWithImage,
            "交 Word，正文里放数据分析图",
            "本题目录有 sales.csv（列：month,revenue）。请算出一季度和二季度的营收合计，画出月度折线图，把结论和图表整理成 Word 报告提交。",
            true,
        ),
        (
            Deliverable::CodeRun,
            "只交代码与运行结果的截图",
            "编写 Python 程序，统计 1 到 100 之间有多少个素数并输出。只交代码和运行结果的截图，不要 Word。",
            false,
        ),
        (
            Deliverable::DocumentCode,
            "交 Word，正文里放代码与运行结果截图",
            "本题目录有 sales.csv（列：month,revenue）。编写 Python 程序计算每个月的环比增长率并输出，把代码和运行结果截图整理成 Word 提交。",
            true,
        ),
    ];
    for (deliverable, judge, prompt, with_csv) in cases {
        let label = deliverable.label();
        let (root, dir) = case_dir(label, with_csv);
        println!("\n[主观题] ===== {label} =====");
        let started = Instant::now();
        let answer = agent
            .answer(
                Ask::subjective(json!(prompt), deliverable, judge.to_string()),
                &dir,
            )
            .await
            .unwrap_or_else(|e| panic!("[{label}] 作答失败: {e}"));
        let elapsed = started.elapsed();
        println!(
            "[主观题] {label} 用时 {:?}，正文 {} 字，附件 {} 个",
            elapsed,
            answer.text.chars().count(),
            answer.artifacts.len()
        );
        for art in &answer.artifacts {
            println!("    artifact: {:?} {}", art.kind, art.path.display());
        }
        print_files(&dir);

        assert_shape(deliverable, &answer, &dir);
        assert_root_clean(&root);
        // 单题预算是按轮次算的；这里只兜一个「明显卡死」的上限
        assert!(
            elapsed < Duration::from_secs(20 * 60),
            "[{label}] 单题耗时异常: {elapsed:?}"
        );
    }
}

/// 主控审题的真模型联调入口：与生产一致（ControlJudge + 题型事实）
async fn judge_question(
    agent: &crate::agent::AnswerAgent,
    prompt: &str,
) -> crate::error::Result<crate::agent::Judge> {
    use crate::control::judge::JudgeFlow as _;
    let judge = crate::control::judge::ControlJudge::new(agent.solver());
    let ir = crate::control::ir::QuestionIR {
        qid: "live".to_string(),
        index: 1,
        kind: crate::agent::QuestionKind::Short,
        deliverable: crate::agent::Deliverable::Text,
        stem: prompt.to_string(),
        stem_media: Vec::new(),
        options: Vec::new(),
        blanks: 0,
        starter: None,
        attachments: Vec::new(),
        source: crate::control::ir::SourceRef::Api {
            entry: "live".to_string(),
            path: String::new(),
        },
        confidence: 1.0,
        batchable: false,
        meta: crate::control::ir::QuestionMeta::default(),
    };
    judge.judge(&json!(prompt), &ir).await
}

/// 审题：必须把「要 scipy / 要联网」的题标成手机端做不完
///
/// 这条直接决定安卓端「跳过」还是「硬做」：判错就会交出假答案。
#[tokio::test(flavor = "multi_thread")]
#[ignore = "真实模型：配好 QINGQIAN_LIVE_KEY 后手动运行"]
async fn classify_flags_questions_beyond_phone_runtime() {
    let agent = live_agent();

    let native = judge_question(
        &agent,
        "请用 scipy 完成单样本 t 检验并报告 p 值，结论整理成 Word 提交。",
    )
    .await
    .expect("审题失败");
    println!(
        "[审题] native={} deliverable={} 依据={}",
        native.needs_native,
        native.deliverable.label(),
        native.reason
    );
    assert!(native.needs_native, "需要 scipy 的题必须标成手机做不完");
    assert_eq!(native.deliverable, Deliverable::Document);

    let local = judge_question(
        &agent,
        "本题目录有 sales.csv（month,revenue），用 pandas 算出季度合计，整理成 Word 报告。",
    )
    .await
    .expect("审题失败");
    println!(
        "[审题] native={} deliverable={} 依据={}",
        local.needs_native,
        local.deliverable.label(),
        local.reason
    );
    assert!(
        !local.needs_native,
        "只用题面数据和预置库的题不该被判成做不完"
    );
}

/// 审题：题干说「整理成 Word」就是交 Word，不能判成 text
///
/// 真实踩过的坑：「介绍青签，并整理成word提交」被判成 text，
/// 结果答题框里交了一段自我检查式的文字，Word 一次都没生成。
#[tokio::test(flavor = "multi_thread")]
#[ignore = "真实模型：配好 QINGQIAN_LIVE_KEY 后手动运行"]
async fn classify_reads_word_as_document() {
    let agent = live_agent();
    let cases = [
        ("介绍青签，并整理成word提交", Deliverable::Document),
        (
            "贪心算法，把代码和运行结果截图整理到word提交",
            Deliverable::DocumentCode,
        ),
        ("提交代码和运行结果截图", Deliverable::CodeRun),
        ("谈谈你对贪心算法的理解", Deliverable::Text),
    ];
    for (prompt, expected) in cases {
        let judge = judge_question(&agent, prompt).await.expect("审题失败");
        println!(
            "[审题] {prompt} → {} | {} | native={}",
            judge.deliverable.label(),
            judge.reason,
            judge.needs_native
        );
        assert_eq!(judge.deliverable, expected, "题干：{prompt}");
    }
}
