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
        state.ai_model = agent.answer_model().to_string();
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

    let mut parsed = match work::parse_work(&page.html) {
        Ok(parsed) => parsed,
        Err(e) => {
            finish_item(slot, index, AnswerStatus::Failed, Some(e.to_string()));
            return Err(false);
        }
    };
    // 场景事实：课程名 + 章节名，注入审题/做题题面/指挥官（中性事实，不作推断依据）
    {
        let scene = if item.chapter_name.trim().is_empty() {
            format!("课程：{}", course.name)
        } else {
            format!("课程：{}｜章节：{}", course.name, item.chapter_name.trim())
        };
        parsed
            .questions
            .iter_mut()
            .for_each(|q| q.course = Some(scene.clone()));
    }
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

    // 主控自持审题 + 主控备齐附件：判断与材料供给都不再经过做题智能体
    let judge = crate::control::judge::ControlJudge::new(agent.solver());
    let supervisor = crate::agent_next::supervisor::ControlSupervisor::new(agent.solver());
    let mut provision =
        crate::control::provision::ChaoxingProvisioner::new(&session.client, &parsed.questions);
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
    let mut control =
        ControlAgent::new(&backend, judge, &supervisor, &provision, &mut source, &sink, &emitter, config);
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
            crate::api::work::brief_chars(raw, 80)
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
    use super::{wait_submit_note, write_ambiguous_log};
    use crate::api::work::{brief_chars, recheck_reason, should_recheck};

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
