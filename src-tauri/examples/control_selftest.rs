//! 主控层 P1 自检：纯逻辑，不依赖模型、网络与浏览器
//!
//! 本机 `cargo test` 无法运行（STATUS_ENTRYPOINT_NOT_FOUND），按项目惯例用
//! examples 做真实运行验证：
//!
//! ```powershell
//! cargo run --quiet --example control_selftest
//! ```

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use qingqian_lib::agent::{AgentAnswer, Ask, BatchAnswer, BatchItem, Deliverable, QuestionKind};
use qingqian_lib::agent_next::progress::{AgentEvent, ProgressSink};
use qingqian_lib::control::{
    backend::SolveBackend,
    batch, emit::MemoryEmitter, gather::VecGather, ir, judge::FixedJudge, monitor, normalize,
    ratelimit, runner, schedule, sink::memory::MemorySink, Result,
};

use ir::{OptionIR, QuestionIR, QuestionMeta, SourceRef};

fn ir(qid: &str, no: usize, kind: QuestionKind) -> QuestionIR {
    let options = match kind {
        QuestionKind::Single | QuestionKind::Multiple => vec![
            OptionIR::new("A", "甲", "").unwrap(),
            OptionIR::new("B", "乙", "").unwrap(),
        ],
        _ => Vec::new(),
    };
    QuestionIR {
        qid: qid.to_string(),
        index: no,
        kind,
        deliverable: Deliverable::Text,
        stem: "题干".to_string(),
        stem_media: Vec::new(),
        options,
        blanks: if kind == QuestionKind::Blank { 1 } else { 0 },
        starter: None,
        attachments: Vec::new(),
        source: SourceRef::Api {
            entry: "quiz".to_string(),
            path: format!("quizList[{no}]"),
        },
        confidence: 0.9,
        batchable: true,
        meta: QuestionMeta::default(),
    }
}

/// 不接模型的做题后端：客观题取第一个选项，主观题回固定正文
struct FakeBackend;

impl SolveBackend for FakeBackend {
    async fn answer_batch(&self, items: &[BatchItem]) -> Result<Vec<BatchAnswer>> {
        Ok(items
            .iter()
            .map(|item| BatchAnswer {
                qid: item.qid.clone(),
                answer: item
                    .options
                    .first()
                    .map(|(id, _)| id.clone())
                    .unwrap_or_else(|| "对".to_string()),
            })
            .collect())
    }

    async fn answer(
        &self,
        _question: &QuestionIR,
        _ask: Ask,
        _task_dir: &std::path::Path,
    ) -> Result<AgentAnswer> {
        Ok(AgentAnswer {
            text: "客观题单题答案".to_string(),
            artifacts: Vec::new(),
            deliverable: Deliverable::Text,
        })
    }

    async fn answer_instrumented(
        &self,
        _question: &QuestionIR,
        _ask: Ask,
        _task_dir: &std::path::Path,
        sink: &dyn ProgressSink,
        _cancel: Option<&AtomicBool>,
        _supervisor: Option<&qingqian_lib::agent_next::supervisor::ControlSupervisor<'_>>,
    ) -> Result<AgentAnswer> {
        // 模拟一次工具调用，验证工具级事件能到达主控观测口
        sink.on(AgentEvent::ToolCall {
            step: 1,
            name: "run_python".to_string(),
            args: String::new(),
            ok: true,
            productive: true,
            elapsed_ms: 12,
            artifacts: 0,
            detail: String::new(),
        });
        Ok(AgentAnswer {
            text: "主观题答案".to_string(),
            artifacts: Vec::new(),
            deliverable: Deliverable::Text,
        })
    }

    async fn content_for(
        &self,
        question: &QuestionIR,
        _task_dir: &std::path::Path,
    ) -> Result<serde_json::Value> {
        Ok(serde_json::Value::String(question.stem.clone()))
    }
}

fn check(name: &str, condition: bool, detail: impl Into<String>) {
    if !condition {
        eprintln!("FAIL {name}: {}", detail.into());
        std::process::exit(1);
    }
    println!("PASS {name}");
}

#[tokio::main]
async fn main() {
    // 1. 批次：上限是天花板，不凑满
    let mut seq = 1;
    let three = batch::plan(
        &[
            ir("q1", 1, QuestionKind::Single),
            ir("q2", 2, QuestionKind::Single),
            ir("q3", 3, QuestionKind::Single),
        ],
        &mut seq,
    );
    check(
        "batch 不凑满",
        three.len() == 1 && three[0].size() == 3,
        format!("{:?}", three.iter().map(|b| b.size()).collect::<Vec<_>>()),
    );

    let mut seq = 1;
    let many: Vec<QuestionIR> = (1..=25)
        .map(|i| ir(&format!("q{i}"), i, QuestionKind::Single))
        .collect();
    let split = batch::plan(&many, &mut seq);
    check(
        "batch 超上限切分",
        split.len() == 2 && split[0].size() == 20 && split[1].size() == 5,
        format!("{:?}", split.iter().map(|b| b.size()).collect::<Vec<_>>()),
    );

    let mut seq = 1;
    let blanks: Vec<QuestionIR> = (1..=6)
        .map(|i| ir(&format!("q{i}"), i, QuestionKind::Blank))
        .collect();
    let blank_batches = batch::plan(&blanks, &mut seq);
    check(
        "填空 5 题一批",
        blank_batches.len() == 2
            && blank_batches[0].size() == 5
            && blank_batches[1].size() == 1,
        format!(
            "{:?}",
            blank_batches.iter().map(|b| b.size()).collect::<Vec<_>>()
        ),
    );

    let mut seq = 1;
    let subjective: Vec<QuestionIR> = (1..=4)
        .map(|i| ir(&format!("q{i}"), i, QuestionKind::Short))
        .collect();
    let subs = batch::plan(&subjective, &mut seq);
    check(
        "主观题逐题",
        subs.len() == 4 && subs.iter().all(|b| b.size() == 1),
        format!("{} 批", subs.len()),
    );

    // 2. 选项不可变：空 id 直接拒绝
    check(
        "选项 id 不能为空",
        OptionIR::new("  ", "甲", "").is_err(),
        "空 id 应构造失败",
    );

    // 3. 归一化：实体、标签、脚手架
    check(
        "题干实体还原",
        normalize::normalize_stem("<div>  n &lt;= 10  </div>") == "n <= 10",
        normalize::normalize_stem("<div>  n &lt;= 10  </div>"),
    );
    check(
        "双转义还原",
        normalize::decode_entities("n &amp;lt;= N").0 == "n <= N",
        normalize::decode_entities("n &amp;lt;= N").0,
    );
    let official =
        "class Solution {\npublic:\n    vector<vector<string>> groupAnagrams(vector<string>& strs) {\n    }\n};";
    check(
        "官方脚手架判定",
        normalize::starter_looks_official(official),
        "空实现的脚手架应判为官方",
    );
    let filled = "class Solution {\npublic:\n    vector<int> f(vector<int>& a) {\n        int s = 0;\n        for (int x : a) s += x;\n        return {s};\n    }\n};";
    check(
        "已实现代码不判官方",
        !normalize::starter_looks_official(filled),
        "有实现内容的代码不应判为官方脚手架",
    );

    // 4. 限频：最小间隔 + 请求上限熔断
    let policy = ratelimit::RateLimitPolicy {
        min_interval_ms: 300,
        max_retries: 2,
        max_requests: 3,
    };
    let mut limiter = ratelimit::RateLimiter::new(policy);
    let first = limiter.acquire(1_000).unwrap();
    let second = limiter.acquire(1_100).unwrap();
    check(
        "最小间隔生效",
        first == 0 && second == 200,
        format!("first={first} second={second}"),
    );
    limiter.acquire(2_000).unwrap();
    check(
        "请求上限熔断",
        limiter.acquire(3_000).is_err() && limiter.tripped().is_some(),
        "第 4 次请求应被熔断",
    );
    check(
        "退避序列",
        ratelimit::backoff_ms(1) == 1_000
            && ratelimit::backoff_ms(2) == 2_000
            && ratelimit::backoff_ms(3) == 4_000,
        "应为 1s/2s/4s",
    );

    // 5. 调度：单槽工作台 + 非法转移
    let mut scheduler = schedule::Scheduler::new();
    check(
        "非法状态转移报错",
        scheduler.advance(schedule::Phase::SolvingBatch).is_err(),
        "Idle 不能直接进入 SolvingBatch",
    );
    scheduler.advance(schedule::Phase::Gathering).unwrap();
    scheduler.advance(schedule::Phase::Normalizing).unwrap();
    scheduler.advance(schedule::Phase::Batching).unwrap();
    scheduler.stage("q1").unwrap();
    check(
        "单槽工作台占用",
        scheduler.stage("q2").is_err(),
        "未释放时不允许装入第二题",
    );
    // 走完一题：Staged → Solving → Verifying → Writing，释放后回 Batching
    scheduler.advance(schedule::Phase::Solving).unwrap();
    scheduler.advance(schedule::Phase::Verifying).unwrap();
    scheduler.advance(schedule::Phase::Writing).unwrap();
    scheduler.release().unwrap();
    scheduler.advance(schedule::Phase::Batching).unwrap();
    scheduler.stage("q2").unwrap();
    check(
        "释放后可继续",
        scheduler.workbench().current() == Some("q2"),
        "释放后应能装入下一题",
    );

    // 6. 监控：计数、原因、节流
    let mut mon = monitor::Monitor::new("paper-1", "quiz", None);
    mon.apply(monitor::ControlEvent::GatherStart {
        entry: "quiz".to_string(),
        mode: "full".to_string(),
    });
    mon.apply(monitor::ControlEvent::GatherEnd {
        count: 3,
        elapsed_ms: 400,
    });
    mon.apply(monitor::ControlEvent::WriteEnd {
        qid: "q1".to_string(),
        ok: true,
        readback_ok: true,
        elapsed_ms: 20,
    });
    mon.apply(monitor::ControlEvent::Skip {
        qid: "q2".to_string(),
        reason: "选项缺失".to_string(),
    });
    let progress = mon.progress();
    check(
        "进度计数",
        progress.total == Some(3)
            && progress.ok == 1
            && progress.skipped == 1
            && progress.done == 2,
        format!("{progress:?}"),
    );
    check(
        "跳过原因保留",
        progress.last_reason == "选项缺失",
        progress.last_reason.clone(),
    );
    check(
        "进度节流",
        mon.emit_due(1_000).is_some()
            && mon.emit_due(1_100).is_none()
            && mon.emit_due(1_200).is_some(),
        "变化立推、同状态 200ms 合并",
    );

    // 7. 主控全流程：批量客观 + 逐题主观 + 回填 + 进度
    let questions = vec![
        ir("s1", 1, QuestionKind::Single),
        ir("s2", 2, QuestionKind::Single),
        ir("s3", 3, QuestionKind::Single),
        ir("w1", 4, QuestionKind::Short),
    ];
    let backend = FakeBackend;
    let mut gather = VecGather::new(questions);
    let sink = MemorySink::new();
    let emitter = MemoryEmitter::new();
    let config = runner::ControlConfig {
        entry: "selftest".to_string(),
        task_base: std::env::temp_dir().join("qingqian-control-selftest"),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let judge = FixedJudge {
        deliverable: Deliverable::Text,
        reason: "自检固定判为文字".to_string(),
        needs_native: false,
    };
    let supervisor = qingqian_lib::agent_next::supervisor::ControlSupervisor::silent();
    let mut provision = qingqian_lib::control::provision::NoopProvisioner;
    let mut control = runner::ControlAgent::new(
        &backend,
        judge,
        &supervisor,
        &provision,
        &mut gather,
        &sink,
        &emitter,
        config,
    );
    let summary = control.run().await.unwrap();
    check(
        "主控全流程",
        summary.total == 4 && summary.ok == 4 && summary.skipped == 0,
        format!("{summary:?}"),
    );
    let writes = sink.take();
    check(
        "回填覆盖全题",
        writes.len() == 4,
        format!("实际回填 {} 题", writes.len()),
    );
    let payloads = emitter.take();
    check(
        "进度推送完成",
        payloads
            .last()
            .map(|payload| payload.done == 4 && payload.phase == "done")
            .unwrap_or(false),
        format!("推送 {} 次", payloads.len()),
    );

    println!("合计 7 组自检全部通过");
}
