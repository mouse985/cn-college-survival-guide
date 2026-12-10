use crate::agent::{AgentAnswer, AnswerAgent, Ask, QuestionKind};
use crate::ai_store::AiConfig;
use crate::api::client::ChaoxingClient;
use crate::api::work;
use crate::control::adapters::answer::{
    self as answer_adapter, AnswerBackend, AnswerContext, AnswerSink, SlotEmitter,
};
use crate::control::runner::{ControlAgent, ControlConfig};
use crate::diag;
use crate::error::AppError;
use crate::models::{AnswerPace, AnswerQueueItem, AnswerStatus, Course, WorkQuestion, WorkTask};
use crate::state::AnswerQueueState;
use crate::store::now_unix;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 作业之间的固定间隔（秒）
/// 同一份卷子刚交完立刻打开下一份，是最像脚本的行为；留 2 秒让请求节奏自然
const BETWEEN_WORKS: u64 = 2;

/// 快速模式：每题之间固定等待秒数
///
/// 与改造前的行为一致：答完一题等 2 秒再问下一题，不额外构造时间线。
pub(crate) const FAST_QUESTION_GAP_SECS: u64 = 2;

/// 单个任务点的最短作答时长（秒）
///
/// 超星对「非正常学习行为」会做数据回滚：当天任务点显示完成，次日复核后变回
/// 未完成。答题总时长是最直接的判据——一份十题的卷子半分钟交卷，答案再对
/// 也不像人做的。所以这里把下限钉死在一分钟，用户不可调。
const MIN_WORK_SECS: f64 = 60.0;

/// 每 1.0 题型权重对应多少秒
///
/// 取「正常人较快」的速度：单选题约 9 秒、判断题约 7 秒、多选题约 14 秒、
/// 论述题约 36 秒。比真实学生快，但不至于像机器。
const SEC_PER_WEIGHT: f64 = 9.0;

/// 题型权重：同一套节奏下，某类题相对单选要多花多少时间
fn question_weight(kind: &str) -> f64 {
    match kind {
        "single" => 1.0,
        "judge" => 0.8,
        "multiple" => 1.6,
        "blank" => 1.8,
        "matching" => 2.0,
        "short" | "term" => 3.0,
        "essay" => 4.0,
        _ => 1.5,
    }
}

/// 一个任务点的作答节奏计划
///
/// 只记录「第 i 题答完后应达到的累计秒数」，不记录每题固定间隔：
/// AI 请求本身耗时长短不一，按时间线对齐才能既不被模型拖慢、也不额外空等。
pub(crate) struct Rhythm {
    marks: Vec<f64>,
}

impl Rhythm {
    /// 按题型权重切分总时长，再给每题加抖动
    pub(crate) fn plan(questions: &[WorkQuestion]) -> Self {
        let weights: Vec<f64> = questions
            .iter()
            .map(|question| question_weight(&question.kind))
            .collect();
        let sum: f64 = weights.iter().sum();
        // 调用方保证题目非空；sum 兜底 1.0 只为避免除零
        let scale = (sum * SEC_PER_WEIGHT).max(MIN_WORK_SECS) / sum.max(1.0);
        let mut acc = 0.0;
        let mut marks = Vec::with_capacity(weights.len());
        for weight in weights {
            acc += weight * scale * jitter_ratio();
            marks.push(acc);
        }
        // 抖动可能把总量压到一分钟以下，补在最后一题上
        if let Some(last) = marks.last_mut() {
            if *last < MIN_WORK_SECS {
                *last = MIN_WORK_SECS;
            }
        }
        Self { marks }
    }

    /// 第 `position` 题（0 基）答完后应达到的累计秒数
    pub(crate) fn mark(&self, position: usize) -> Option<f64> {
        self.marks.get(position).copied()
    }

    /// 最后一题的累计秒数：交卷前必须达到它
    pub(crate) fn last(&self) -> Option<f64> {
        self.marks.last().copied()
    }
}

/// 0.88 ~ 1.12 的抖动系数
///
/// 每题耗时整齐相等本身就是机器特征，真实学生不会这样。
/// 用系统纳秒做种子，不额外引入随机数依赖。
fn jitter_ratio() -> f64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    0.88 + (nanos % 241) as f64 / 1000.0
}

/// 停止位的检查粒度：AI 请求可能几十秒，期间也要能立刻响应停止
pub(crate) const STOP_SLICE_MS: u64 = 500;

/// 答题队列 worker
///
/// 一次只推进一个作业、一道题：串行是这里的硬约束。
/// 并发答题会让同一 userid 在极短时间内命中多个作业接口，属于典型风控特征。
///
/// `artifact_dir` 是智能体产物目录（主观题生成的文档等），由 `:core` 的 data 目录派生。
pub async fn run(
    session: Arc<crate::state::AccountSession>,
    course: Course,
    uid: String,
    ai: AiConfig,
    artifact_dir: std::path::PathBuf,
    slot: Arc<Mutex<AnswerQueueState>>,
) {
    let _guard = ActiveGuard { slot: slot.clone() };
    // 单智能体：所有输入口共用同一个实例；产物目录按任务传入
    let agent = match crate::agent::shared(&ai) {
        Ok(agent) => agent,
        Err(e) => {
            fail_queue(&slot, e.to_string());
            return;
        }
    };
    {
        let mut state = slot.lock().unwrap();
        state.running = true;
        state.ai_model = agent.solver().model.clone();
    }

    loop {
        if queue_stopped(&slot) {
            break;
        }
        let next = {
            let state = slot.lock().unwrap();
            state
                .items
                .iter()
                .position(|item| item.status == AnswerStatus::Pending)
        };
        let Some(index) = next else {
            break;
        };
        if let Err(stop) =
            process_one(&session, &course, &uid, &agent, &artifact_dir, &slot, index).await
        {
            if !stop {
                // 单个作业失败不终止队列：后面还有任务点，失败原因记在条目上
                continue;
            }
            break;
        }
        if !sleep_unless_stopped(&slot, Duration::from_secs(BETWEEN_WORKS)).await {
            break;
        }
    }

    rollback_running(&slot);
    let mut state = slot.lock().unwrap();
    state.running = false;
    state.current_index = None;
    state.finished = state
        .items
        .iter()
        .all(|item| item.status != AnswerStatus::Pending && item.status != AnswerStatus::Running);
}

/// 处理一个作业；返回 Err(true) 表示队列必须整体停下（验证码/用户停止/致命错误）
async fn process_one(
    session: &Arc<crate::state::AccountSession>,
    course: &Course,
    _uid: &str,
    agent: &AnswerAgent,
    artifact_dir: &std::path::Path,
    slot: &Arc<Mutex<AnswerQueueState>>,
    index: usize,
) -> Result<(), bool> {
    let item = {
        let mut state = slot.lock().unwrap();
        state.current_index = Some(index);
        let item = &mut state.items[index];
        item.status = AnswerStatus::Running;
        item.error = None;
        item.updated_at = now_unix();
        item.clone()
    };

    let task = WorkTask {
        course_name: course.name.clone(),
        course_id: course.course_id,
        class_id: course.class_id,
        chapter_id: item.chapter_id,
        chapter_name: item.chapter_name.clone(),
        card_index: item.card_index,
        card_title: item.title.clone(),
        work_id: item.work_id.clone(),
        job_id: item.job_id.clone(),
        work_type: item.work_type.clone(),
    };

    let page = match work::fetch_work_html(&session.client, course, &task).await {
        Ok(page) => page,
        Err(AppError::Captcha(url)) => {
            let mut state = slot.lock().unwrap();
            state.captcha_url = Some(url);
            state.error = Some("答题触发验证码，队列已停止，请手动验证后重试".into());
            state.items[index].status = AnswerStatus::Failed;
            state.items[index].error = Some("触发验证码".into());
            state.items[index].updated_at = now_unix();
            return Err(true);
        }
        Err(e) => {
            finish_item(slot, index, AnswerStatus::Failed, Some(e.to_string()));
            return Err(false);
        }
    };

    // 已交过的作业直接跳过：重复提交会被服务端记成异常行为
    if page.final_url.contains("selectWorkQuestionYiPiYue") {
        finish_item(slot, index, AnswerStatus::Skipped, None);
        return Ok(());
    }
    if !page.html.contains("<form") || !page.html.contains("Py-mian1") {
        finish_item(
            slot,
            index,
            AnswerStatus::Skipped,
            Some("页面不可作答（可能已交卷或已被老师关闭）".into()),
        );
        return Ok(());
    }

    let parsed = match work::parse_work(&page.html) {
        Ok(parsed) => parsed,
        Err(e) => {
            finish_item(slot, index, AnswerStatus::Failed, Some(e.to_string()));
            return Err(false);
        }
    };
    if parsed.questions.is_empty() {
        finish_item(
            slot,
            index,
            AnswerStatus::Skipped,
            Some("页面里没有解析到题目".into()),
        );
        return Ok(());
    }

    let total = parsed.questions.len();
    {
        let mut state = slot.lock().unwrap();
        state.items[index].total = total;
        state.items[index].updated_at = now_unix();
    }

    // 作答计时从主控开始推进那一刻算起：这是服务端能观察到的节奏主体。
    let pace = { slot.lock().unwrap().pace };
    let started = Instant::now();

    // 作业级留痕：与 `q-<qid>/` 平级。先删上一轮的旧文件，避免本次没有
    // 歧义时还留着一份过期的清单误导人。
    let ambiguous_log = artifact_dir.join("answer-ambiguous.txt");
    let _ = std::fs::remove_file(&ambiguous_log);
    let ambiguous: Arc<Mutex<Vec<(usize, String, String)>>> = Arc::new(Mutex::new(Vec::new()));

    let context = AnswerContext {
        agent,
        client: &session.client,
        slot: slot.clone(),
        index,
        pace,
        cancel: slot.lock().unwrap().stop.clone(),
        started,
    };
    let backend = AnswerBackend::new(&context, &parsed.questions, ambiguous.clone());
    let sink = AnswerSink::new(&context, &parsed, &page);
    let mut source = answer_adapter::gather(&parsed);
    let emitter = SlotEmitter::new(slot.clone(), index);
    let config = ControlConfig {
        entry: "answer".to_string(),
        task_base: artifact_dir.to_path_buf(),
        cancel: slot.lock().unwrap().stop.clone(),
    };
    let mut control = ControlAgent::new(&backend, &mut source, &sink, &emitter, config);
    let result = control.run().await;

    // 歧义留痕先落盘：这些题没写回，是这一轮最值得人接手的东西，
    // 而且在「等待手动提交」那段阻塞里也该已经能看到。
    let rows = backend.ambiguous_rows();
    answer_adapter::write_ambiguous(&ambiguous_log, &rows);

    match result {
        Ok(_) => {}
        Err(AppError::Captcha(url)) => {
            let mut state = slot.lock().unwrap();
            state.captcha_url = Some(url);
            state.error = Some("交卷触发验证码，队列已停止".into());
            state.items[index].status = AnswerStatus::Failed;
            state.items[index].error = Some("交卷触发验证码".into());
            state.items[index].updated_at = now_unix();
            return Err(true);
        }
        Err(e) => {
            finish_item(slot, index, AnswerStatus::Failed, Some(e.to_string()));
            return Err(false);
        }
    }

    if queue_stopped(slot) {
        return Err(true);
    }
    let skipped_questions = sink.skipped();
    if skipped_questions == 0 {
        // 无跳过题：`AnswerSink::finish` 已在主控收口时交卷
        return Ok(());
    }

    // 本次有题跳过：不自动交卷。空白交上去等于把任务点做成「已完成」，
    // 最后一步留给用户在悬浮窗点提交。
    slot.lock().unwrap().skipped += skipped_questions;
    // 三分支文案：纯手机端做不了 / 纯解析歧义 / 两者都有。
    // 「歧义」「待人工」必须出现在 note 里 —— 前端 `AnswerPad.tsx` 的
    // `needsReview()` 就是按 `/歧义|待人工|ambiguous/i` 认这个状态。
    let note = answer_adapter::manual_note(skipped_questions, rows.len());
    set_note(slot, index, Some(note.as_str()));
    crate::study_overlay::activity("warn", &note);
    if !crate::study_overlay::wait_manual_submit(|| queue_stopped(slot)).await {
        let mut state = slot.lock().unwrap();
        state.skipped = state.skipped.saturating_sub(skipped_questions);
        state.items[index].note = Some("已停止，未提交".into());
        return Err(true);
    }
    {
        let mut state = slot.lock().unwrap();
        state.skipped = state.skipped.saturating_sub(skipped_questions);
    }
    set_note(slot, index, None);
    match sink.submit_now().await {
        Ok(()) => Ok(()),
        Err(AppError::Captcha(url)) => {
            let mut state = slot.lock().unwrap();
            state.captcha_url = Some(url);
            state.error = Some("交卷触发验证码，队列已停止".into());
            state.items[index].status = AnswerStatus::Failed;
            state.items[index].error = Some("交卷触发验证码".into());
            state.items[index].updated_at = now_unix();
            Err(true)
        }
        Err(e) => {
            finish_item(slot, index, AnswerStatus::Failed, Some(e.to_string()));
            Err(false)
        }
    }
}

/// 一次作答的结果
///
/// `Skipped` 不是错误：安卓上审题判定这题必须用手机端不具备的能力
/// （预置库之外的 C 扩展、联网、外部程序）时，整题不作答、留空，
/// 由队列把它计入「未完成」，最终提交交给用户手动点。
pub(crate) enum AskOutcome {
    Answered(crate::agent::AgentAnswer),
    Skipped { reason: String },
}

/// 一次作答的三态结论（`ask_verdict` 的返回）
///
/// 与 [`AskOutcome`] 分开的原因：`Ambiguous` 是**本轮新增的第三种语义**，
/// 而 `AskOutcome` 被章节测验 / 随堂练习 / 问卷三个队列穷举匹配着
/// （`work_queue.rs`、`quiz_queue.rs`、`survey_queue.rs`，都不在本模块的改区）。
/// 在那个三入口里「歧义」的正确处理本来就和「跳过」一致：整题不写回、
/// 计入未完成、末尾交给人工。所以对外只保留两态，歧义在三入口里退化成
/// `Skipped`（由 [`ask`] 兼容壳负责翻译），队列本体的 `process_one` 走
/// [`ask_verdict`] 拿到真三态，才能把歧义与「手机端做不了」分开记账。
pub(crate) enum AskVerdict {
    Answered(crate::agent::AgentAnswer),
    Skipped { reason: String },
    /// 解析判不出来：不写回、**不重答**（同一题重答几乎必然重现同样的歧义）、
    /// 计入未完成，原因与模型原文一起留给人工。
    Ambiguous { reason: String, raw: String },
}

/// 该不该为这道题的歧义再复核一次（纯判定，便于单测）
///
/// 三个条件缺一不查：
/// - `already`：一次作答只复核一次，别让复核自己套娃；
/// - 主观题没有「判不出来」这回事，复核对它没有意义；
/// - `hint` 是复核的入口：原文里连候选都提不出来（空串、纯中文乱答）时，
///   复核只能瞎猜，比不复核更糟。
pub(crate) fn should_recheck(kind: &str, hint: Option<&str>, already: bool) -> bool {
    !already
        && !QuestionKind::from_kind_str(kind).is_subjective()
        && matches!(hint.map(str::trim), Some(h) if !h.is_empty())
}

/// 复核后仍然判不出来的原因文案（纯函数，便于把措辞钉在测试里）
///
/// 「歧义」两个字是契约：前端 `needsReview()` 按 `/歧义|待人工|ambiguous/i`
/// 认待人工，前缀丢了字就退化成「普通跳过」。
pub(crate) fn recheck_reason(detail: &str) -> String {
    format!("复核后仍歧义（{detail}）")
}

/// 复核一次：带着初答候选去查一轮资料，让模型自己决定改判还是维持
///
/// 返回 `Some((复核后的答案原文, 本次用的候选))`；`None` = 这一次没复核
/// （没有候选 / 主观题 / 已复核过）。复核请求本身失败也返回 `None`：
/// 复核是锦上添花，把它升级成「整题失败」是纯粹的倒退。
///
/// 提示词**不在这一层拼**：`Ask::ObjectiveChecked` 的 payload 由
/// `agent::answer_rechecked` 组装（题面 + `<web_content>` 资料 + 改判/维持指令），
/// 这里只负责把候选递进去、把结果捞回来。
pub(crate) async fn recheck(
    agent: &AnswerAgent,
    content: serde_json::Value,
    question: &WorkQuestion,
    raw: &str,
    task_dir: &std::path::Path,
) -> Option<(String, String)> {
    let hint = work::candidate_hint(question, raw)?;
    if !should_recheck(&question.kind, Some(&hint), false) {
        return None;
    }
    let second = match agent
        .answer(
            crate::agent::Ask::objective_checked(content, hint.clone()),
            task_dir,
        )
        .await
    {
        Ok(answer) => answer,
        Err(e) => {
            // 复核失败等于没复核：原来的歧义照样交给人工，不在这里升级成失败
            diag::log("answer", &format!("answer.rechecked 跳过：{e}"));
            return None;
        }
    };
    Some((crate::agent::sanitize_model_text(&second.text), hint))
}

/// 单独取一次题面（认证页那条链复核时要自己拼 `Ask::objective_checked`）
pub(crate) async fn question_content(
    agent: &AnswerAgent,
    client: &ChaoxingClient,
    question: &WorkQuestion,
    task_dir: &std::path::Path,
) -> std::result::Result<serde_json::Value, String> {
    agent
        .solver()
        .content_for(client, question, task_dir)
        .await
        .map_err(|e| e.to_string())
}

/// 一题作答：拼题面 → 交给智能体 → 规范化，返回三态
///
/// 客观题的 `content` 与改造前逐字节一致（同样走 `question_prompt` 与题面图片下载），
/// 只是把「发请求」这一步换成了 `agent.answer`；主观题才会启用工具循环。
///
/// 队列本体只调这个函数；需要两态老接口的其它模板走 [`ask`]。
///
/// `allow_recheck`：本题允不允许在判出歧义后复核一次。首遍作答传 `true`；
/// 补答循环传 `false`（那一遍是为了「模型这次没给答案」，同一题不该再查资料）。
pub(crate) async fn ask_verdict(
    agent: &AnswerAgent,
    client: &ChaoxingClient,
    question: &WorkQuestion,
    task_dir: &std::path::Path,
    allow_recheck: bool,
) -> std::result::Result<AskVerdict, String> {
    // 新题目：清掉上一题的对话流，让悬浮窗从模型这一题的真实输出重新开始
    crate::study_overlay::clear_activity();
    // 每道题一个独立工作区：附件、源码、产物都落在这里，跨题不串味。
    // 同一题重做时先清空它自己的目录，不继承上一轮的源码与附件。
    let task_dir =
        crate::tools::reset_question_dir(task_dir, &question.qid).map_err(|e| e.to_string())?;
    let task_dir = task_dir.as_path();
    let solver = agent.solver();
    let content = solver
        .content_for(client, question, task_dir)
        .await
        .map_err(|e| e.to_string())?;
    // 复核要用同一份题面：`content` 随后会被 `Ask::objective` 拿走。
    // 里面只有题干文本与图片 URL，克隆成本可忽略；主观题用不上，也不再单独判断。
    let recheck_content = content.clone();
    let ask = if QuestionKind::from_kind_str(&question.kind).is_subjective() {
        // 先审题：模型读同一份题面，判定该交文字、Word、图片还是图片+Word。
        // 判定用的就是作答时的 `content`，不再只喂题干字符串——选项里的
        // 「以附件形式提交」这类要求常在选项文本里。
        //
        // 在线编程题是例外：页面自带代码编辑器，提交物就是贴进去的源码，由用户
        // 自己运行。这是题面事实，不交给审题去判断——同类题被判成 code（交截图）
        // 时交付形态整个错掉，而页面根本没有上传截图的入口。
        let judge = if question.kind == "code" {
            crate::agent::Judge {
                deliverable: crate::agent::Deliverable::Source,
                reason: "在线编程题，代码直接填进页面编辑器".to_string(),
                needs_native: false,
            }
        } else {
            agent
                .judge(&content)
                .await
                .map_err(|e| e.to_string())?
        };
        // 安卓端能力边界：审题判定这题必须用预置库之外的 C 扩展、
        // 必须联网、或必须起外部程序时，整题跳过。
        // 硬凑一份纯标准库的答案只会交上去一份错的。
        if crate::runtime::is_android() && judge.needs_native {
            let reason = judge.reason.clone();
            diag::log(
                "answer",
                &format!(
                    "题目 {} 需要手机端不具备的能力，整题跳过：{reason}",
                    question.qid
                ),
            );
            crate::study_overlay::activity("warn", "本题超出手机端能力，已跳过");
            let _ = std::fs::write(
                task_dir.join("skipped.txt"),
                format!("需要手机端不具备的能力：{reason}\n"),
            );
            return Ok(AskVerdict::Skipped { reason });
        }
        // 题目带了数据文件时，报告里的数字和图表只能从数据里算出来。
        // 审题偶尔把这题判成纯 document（同一题四次运行给出过 document 与
        // document_image 两种结论），而 document 的工具表里没有 run_python——
        // 模型拿着 156 万字节的 csv 却读不了，只能编或交一份空文档。
        // 这是题目的事实，不该交给不稳定的判定去掷骰子。
        let deliverable = match judge.deliverable {
            crate::agent::Deliverable::Document
                if question
                    .attachments
                    .iter()
                    .any(|item| crate::api::doc::is_data_file(&item.suffix)) =>
            {
                diag::log(
                    "answer",
                    &format!(
                        "题目 {} 附带数据文件，交付形态 {} → document_image（保证 run_python 可用）",
                        question.qid,
                        judge.deliverable.label()
                    ),
                );
                crate::agent::Deliverable::DocumentWithImage
            }
            other => other,
        };
        diag::log(
            "answer",
            &format!(
                "题目 {} 交付形态: {} 依据: {}",
                question.qid,
                deliverable.label(),
                judge.reason
            ),
        );
        // 依据随题进入作答上下文：同一题内部共享，跨题时随 messages 丢弃
        Ask::subjective(content, deliverable, judge.reason)
    } else {
        Ask::objective(content)
    };

    let answer = agent
        .answer(ask, task_dir)
        .await
        .map_err(|e| e.to_string())?;
    // 信封缺失由 agent\mod.rs:485 统一记 answer.envelope.miss（必须在 strip
    // 之前判），此处不要再重复判：这里的 text 已经过 sanitize/strip，
    // 再判一次只会 100% 判成「缺失」，把「信封命中率」这个指标变成恒假的噪声。
    // 解析层三态（P4.1）：Certain 可以写回；Ambiguous 是「判不出来」，
    // 不写回也不重答（同一题重答几乎必然重现同一歧义），原因 + 原文交给上层留痕；
    // `Err` 只留给「这一轮什么都没给」那类**值得重答**的失败。
    match work::normalize_answer(question, &answer.text) {
        Ok(work::Normalized::Certain(text)) => Ok(AskVerdict::Answered(
            crate::agent::AgentAnswer {
                text,
                artifacts: answer.artifacts,
                deliverable: answer.deliverable,
            },
        )),
        Ok(work::Normalized::Ambiguous { reason, raw }) => {
            diag::log(
                "answer",
                &format!(
                    "answer.ambiguous qid={} kind={} reason={reason}",
                    question.qid, question.kind
                ),
            );
            // 歧义 = 有疑点，这是复核唯一的触发条件（先答后查，不是先查后答）。
            // 复核会把「带着候选 + 检索资料」的题面再问一次模型，自己决定改判或维持；
            // 失败/无候选时原样返回歧义，不会把可解释的歧义变成一次失败。
            if allow_recheck {
                if let Some((text, hint)) =
                    recheck(agent, recheck_content, question, &raw, task_dir).await
                {
                    match work::normalize_answer(question, &text) {
                        Ok(work::Normalized::Certain(final_text)) => {
                            diag::log(
                                "answer",
                                &format!(
                                    "answer.rechecked resolved qid={} kind={} hint={hint} final={final_text}",
                                    question.qid, question.kind
                                ),
                            );
                            return Ok(AskVerdict::Answered(crate::agent::AgentAnswer {
                                text: final_text,
                                artifacts: answer.artifacts,
                                deliverable: answer.deliverable,
                            }));
                        }
                        Ok(work::Normalized::Ambiguous {
                            reason: again,
                            raw: raw_again,
                        }) => {
                            diag::log(
                                "answer",
                                &format!(
                                    "answer.rechecked unresolved qid={} kind={} hint={hint} reason={again}",
                                    question.qid, question.kind
                                ),
                            );
                            return Ok(AskVerdict::Ambiguous {
                                reason: recheck_reason(&again),
                                raw: raw_again,
                            });
                        }
                        Err(e) => {
                            diag::log(
                                "answer",
                                &format!(
                                    "answer.rechecked unresolved qid={} kind={} hint={hint} reason={e}",
                                    question.qid, question.kind
                                ),
                            );
                            return Ok(AskVerdict::Ambiguous {
                                reason: recheck_reason(&e.to_string()),
                                raw: text,
                            });
                        }
                    }
                }
            }
            Ok(AskVerdict::Ambiguous { reason, raw })
        }
        Err(e) => Err(e.to_string()),
    }
}

/// 两态兼容壳：给章节测验 / 随堂练习 / 问卷三个队列用
///
/// 歧义在这三个入口的正确语义与「跳过」完全一致：整题不写回、计入未完成、
/// 末尾等用户手动提交。所以在这里翻译成 `Skipped`，理由里保留「歧义」二字
/// （前端按 `/歧义|待人工|ambiguous/i` 认待人工），也带上模型原文的头部，
/// 让人一眼看出模型到底说了什么。
pub(crate) async fn ask(
    agent: &AnswerAgent,
    client: &ChaoxingClient,
    question: &WorkQuestion,
    task_dir: &std::path::Path,
) -> std::result::Result<AskOutcome, String> {
    Ok(match ask_verdict(agent, client, question, task_dir, true).await? {
        AskVerdict::Answered(answer) => AskOutcome::Answered(answer),
        AskVerdict::Skipped { reason } => AskOutcome::Skipped { reason },
        AskVerdict::Ambiguous { reason, raw } => AskOutcome::Skipped {
            reason: format!(
                "解析有歧义，未写回（{reason}；原始输出：{}）",
                brief_chars(&raw, 80)
            ),
        },
    })
}

/// 写/清一条「在等」的提示（只影响展示，不参与任何判定）
fn set_note(slot: &Arc<Mutex<AnswerQueueState>>, index: usize, note: Option<&str>) {
    let mut state = slot.lock().unwrap();
    let item = &mut state.items[index];
    item.note = note.map(str::to_string);
    item.updated_at = now_unix();
}

/// 服务端回执只保留可读的第一段，避免把整页 HTML 塞进快照
pub(crate) fn summarize_response(body: &str) -> Option<String> {
    let text = body
        .replace("<script", "\n<script")
        .replace("<div", "\n<div");
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('<') {
            continue;
        }
        let cleaned: String = line.chars().take(120).collect();
        if !cleaned.is_empty() {
            return Some(cleaned);
        }
    }
    None
}

fn finish_item(
    slot: &Arc<Mutex<AnswerQueueState>>,
    index: usize,
    status: AnswerStatus,
    error: Option<String>,
) {
    let mut state = slot.lock().unwrap();
    let item = &mut state.items[index];
    item.status = status;
    item.error = error;
    item.note = None;
    item.updated_at = now_unix();
}

/// worker 退出时把「进行中」的条目退回「待答」
///
/// 停止位不只有用户点停止会置真：开始刷课/作业/签到时，互斥逻辑也会给答题队列
/// 置停止位让它让路。不退回的话这条会永远停在 `Running`——主循环只挑 `Pending`，
/// 它再也不会被处理，界面显示「答题中」且完成数永远不涨，看起来就是卡死不提交；
/// 同时 `finished` 判定把 `Running` 当作未完成，于是状态卡在「已暂停」。
///
/// 已答题数一并清零：那一轮的答案没有提交，本来就必须重新作答。
fn rollback_running(slot: &Arc<Mutex<AnswerQueueState>>) {
    let mut state = slot.lock().unwrap();
    for item in state.items.iter_mut() {
        if item.status == AnswerStatus::Running {
            item.status = AnswerStatus::Pending;
            item.total = 0;
            item.answered = 0;
            item.error = None;
            item.note = None;
            item.updated_at = now_unix();
        }
    }
}

fn fail_queue(slot: &Arc<Mutex<AnswerQueueState>>, error: String) {
    rollback_running(slot);
    let mut state = slot.lock().unwrap();
    state.running = false;
    state.finished = true;
    state.error = Some(error);
    state.current_index = None;
}

fn queue_stopped(slot: &Arc<Mutex<AnswerQueueState>>) -> bool {
    slot.lock().unwrap().should_stop()
}

/// 可被停止位打断的等待；返回 false 表示等待期间收到了停止请求
async fn sleep_unless_stopped(slot: &Arc<Mutex<AnswerQueueState>>, total: Duration) -> bool {
    let mut left = total;
    let slice = Duration::from_millis(STOP_SLICE_MS);
    while !left.is_zero() {
        if queue_stopped(slot) {
            return false;
        }
        let step = left.min(slice);
        tokio::time::sleep(step).await;
        left -= step;
    }
    !queue_stopped(slot)
}

/// panic / 提前返回时兜底把 running 置回 false
struct ActiveGuard {
    slot: Arc<Mutex<AnswerQueueState>>,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let mut state = match self.slot.lock() {
            Ok(guard) => guard,
            // panic 时锁可能已中毒，必须把状态捞出来，否则悬浮窗永远停在「答题中」
            Err(poisoned) => poisoned.into_inner(),
        };
        if state.running {
            state.running = false;
            state.current_index = None;
            if state.error.is_none() {
                state.error = Some("答题线程异常退出（已停止推进）".into());
            }
            // 不能只把 running 置回：条目若停在 Running，主循环以后永远不会再挑它。
            // 这里已经持有锁，不能调用 rollback_running（会二次加锁）。
            for item in state.items.iter_mut() {
                if item.status == AnswerStatus::Running {
                    item.status = AnswerStatus::Pending;
                    item.total = 0;
                    item.answered = 0;
                    item.note = None;
                    item.updated_at = now_unix();
                }
            }
        }
    }
}

/// 队列条目构造（供 lib.rs 扫描后直接建队列）
pub fn build_items(tasks: &[WorkTask]) -> Vec<AnswerQueueItem> {
    tasks
        .iter()
        .map(|task| AnswerQueueItem {
            work_id: task.work_id.clone(),
            job_id: task.job_id.clone(),
            title: task.card_title.clone(),
            chapter_id: task.chapter_id,
            chapter_name: task.chapter_name.clone(),
            card_index: task.card_index,
            work_type: task.work_type.clone(),
            status: AnswerStatus::Pending,
            total: 0,
            answered: 0,
            score: None,
            error: None,
            note: None,
            updated_at: now_unix(),
        })
        .collect()
}

/// 「等待手动提交」时给用户看的那句话（纯逻辑，便于测试三种组合）
///
/// 三分支：纯手机端做不了 / 纯解析歧义 / 两者都有。
/// `ambiguous > 0` 的两种分支都必须出现「歧义」和「待人工」——
/// 前端 `AnswerPad.tsx` 的 `needsReview()` 按 `/歧义|待人工|ambiguous/i` 认状态，
/// 文案里没这两个词，界面就不会把这题标成待确认。
pub(crate) fn wait_submit_note(skipped_questions: usize, ambiguous: usize) -> String {
    if ambiguous == 0 {
        "有题目手机端无法完成，等待手动提交".to_string()
    } else if ambiguous == skipped_questions {
        format!("有 {ambiguous} 题解析有歧义待人工确认，等待手动提交")
    } else {
        format!(
            "有 {skipped_questions} 题未完成（其中 {ambiguous} 题解析有歧义待人工确认），等待手动提交"
        )
    }
}

/// 把模型原文压成一行并截断：留痕只需要「它到底说了什么」的前几十个字
///
/// 歧义原因里带原文是给人看的，换行会把表格状的留痕撑乱，超长的
/// 思考残留也没有信息量。
fn brief_chars(text: &str, max: usize) -> String {
    let one_line = text.replace(['\n', '\r'], " ");
    let trimmed = one_line.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let head: String = trimmed.chars().take(max).collect();
    format!("{head}…")
}

/// 把本轮歧义题写进**作业级** `answer-ambiguous.txt`（与 `q-<qid>/` 平级）
///
/// 每行一题：时间 / 题号 / 原因 / 模型原始输出（`brief_chars` 压成一行截 80 字）。
/// 没有歧义就不建文件 —— 空文件会让人以为扫描出问题了。
/// 写失败只记日志：留痕是辅助产物，不能因为它把整卷作答判失败。
/// （作业级目录里同名的旧文件在 `process_one` 开头已经删掉，这里只写新内容。）
pub(crate) fn write_ambiguous_log(path: &std::path::Path, rows: &[(usize, String, String)]) {
    if rows.is_empty() {
        return;
    }
    let mut body = format!(
        "== {} 解析歧义 {} 题（未写回，需人工确认）==\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        rows.len()
    );
    for (index, reason, raw) in rows {
        body.push_str(&format!(
            "[{}] 第 {} 题 解析歧义：{}\n  原始输出: {}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            index + 1,
            reason,
            brief_chars(raw, 80)
        ));
    }
    match std::fs::write(path, body) {
        Ok(()) => diag::log(
            "answer",
            &format!("歧义留痕 {} 题 → {}", rows.len(), path.display()),
        ),
        Err(e) => diag::log("answer", &format!("歧义留痕写入失败：{e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        brief_chars, recheck_reason, should_recheck, wait_submit_note, write_ambiguous_log,
    };

    #[test]
    fn note_mentions_ambiguity_for_frontend() {
        // 纯手机端做不了：文案里不该出现「歧义」
        let plain = wait_submit_note(2, 0);
        assert!(!plain.contains("歧义"));
        assert!(plain.contains("手机端"));
        // 全是解析歧义
        let all = wait_submit_note(2, 2);
        assert!(all.contains("歧义") && all.contains("待人工") && all.contains('2'));
        // 两者都有：两个计数都要出现，否则用户不知道还剩几题
        let mixed = wait_submit_note(3, 1);
        assert!(mixed.contains("歧义") && mixed.contains("待人工"));
        assert!(mixed.contains('3') && mixed.contains('1'));
    }

    #[test]
    fn ambiguous_log_lists_every_row() {
        let dir = std::env::temp_dir().join("qingqian-queue-ambiguous-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("answer-ambiguous.txt");
        // 没有歧义就不建文件：空文件会让人以为扫描出问题了
        // （先清掉上一轮可能留下的样本，断言的是「不新建」而不是「目录为空」）
        let _ = std::fs::remove_file(&path);
        write_ambiguous_log(&path, &[]);
        assert!(!path.exists());

        write_ambiguous_log(
            &path,
            &[
                (
                    0,
                    "多选题只给了 1 个选项（A），可能漏选".to_string(),
                    "<answer>A</answer>\n补充：因为…".to_string(),
                ),
                (
                    4,
                    "解析输出清洗后为空".to_string(),
                    "<think>犹豫</think>".to_string(),
                ),
            ],
        );
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("解析歧义 2 题"));
        assert!(body.contains("第 1 题 解析歧义：多选题只给了 1 个选项"));
        assert!(body.contains("第 5 题 解析歧义：解析输出清洗后为空"));
        // 原始输出压成一行：留痕是给人扫的，换行会把列表撑乱
        assert!(body.contains("原始输出: <answer>A</answer> 补充：因为…"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn brief_chars_flattens_and_truncates() {
        assert_eq!(brief_chars("a\nb\rc", 80), "a b c");
        assert_eq!(brief_chars("一二三四五", 3), "一二三…");
    }

    #[test]
    fn recheck_triggers_only_with_a_candidate() {
        // 有候选、客观题、还没查过 → 查（这是唯一该花第二笔请求的组合）
        assert!(should_recheck("single", Some("AB"), false));
        assert!(should_recheck("multiple", Some("AC"), false));
        assert!(should_recheck("blank", Some("后进先出"), false));
        // 提不出候选：复核只能瞎猜，白白多花一次请求
        assert!(!should_recheck("single", None, false));
        assert!(!should_recheck("single", Some("   "), false));
        // 一道题只复核一次，不能套娃
        assert!(!should_recheck("single", Some("AB"), true));
        // 主观题没有「判不出来」这回事
        assert!(!should_recheck("short", Some("甲"), false));
        assert!(!should_recheck("code", Some("fn main(){}"), false));
    }

    #[test]
    fn recheck_reason_keeps_ambiguity_word() {
        // 前端 needsReview() 认 /歧义|待人工|ambiguous/i：前缀必须留字
        let reason = recheck_reason("多选题只给了 1 个选项（A）");
        assert!(reason.contains("复核后仍歧义"));
        assert!(reason.contains("多选题只给了 1 个选项（A）"));
    }
}
