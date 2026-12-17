//! 随堂练习作答队列 worker（跑在 `:core` 进程）
//!
//! 与刷课/答题/作业同构：worker 持有 `QuizQueueState`，主进程只轮询快照。
//! 随堂练习是限时活动，单题仍有硬超时；用户停止后只丢弃本轮，不提交半份答案。
//!
//! 作答本身已交给主控层（`control`）：这里只负责取卷、初始化状态、
//! 驱动一次主控任务，以及「有跳过题时等用户手动确认提交」。

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use crate::agent::AnswerAgent;
use crate::ai_store::AiConfig;
use crate::api::quiz;
use crate::control::adapters::quiz::{
    gather, QuizBackend, QuizContext, QuizSink, SlotEmitter,
};
use crate::control::runner::{ControlAgent, ControlConfig};
use crate::error::Result;
use crate::state::{AccountSession, QuizQueueState};

pub async fn run(
    session: Arc<AccountSession>,
    ai: AiConfig,
    task_dir: PathBuf,
    slot: Arc<Mutex<QuizQueueState>>,
) {
    // 单智能体：与章节答题/作业/问卷共用同一个实例
    let agent = match crate::agent::shared(&ai) {
        Ok(agent) => agent,
        Err(e) => {
            finish(&slot, Err(e));
            return;
        }
    };

    {
        let mut state = lock(&slot);
        state.running = true;
    }

    let mut exit = ExitGuard {
        slot: slot.clone(),
        armed: true,
    };
    let result = advance(&session, &agent, &task_dir, &slot).await;
    finish(&slot, result);
    exit.armed = false;
}

fn lock(slot: &Arc<Mutex<QuizQueueState>>) -> std::sync::MutexGuard<'_, QuizQueueState> {
    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// worker 异常退出（panic / 任务被丢弃）时也要把「运行中」收掉
struct ExitGuard {
    slot: Arc<Mutex<QuizQueueState>>,
    armed: bool,
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut state = lock(&self.slot);
        state.running = false;
        state.finished = true;
        state.current_index = None;
        state.stage = "done".to_string();
        state.message = "作答进程已退出，本轮未提交".to_string();
        if state.error.is_none() {
            state.error = Some("作答进程已退出（可能被系统回收），请重新发起".to_string());
        }
        crate::diag::log(
            "quiz",
            &format!(
                "随堂练习 worker 异常退出：课程={} 已答={}/{}",
                state.course_name, state.answered, state.total
            ),
        );
    }
}

fn finish(slot: &Arc<Mutex<QuizQueueState>>, result: Result<()>) {
    let mut state = lock(slot);
    state.running = false;
    state.finished = true;
    state.current_index = None;
    if let Err(e) = result {
        state.stage = "done".to_string();
        state.message = e.to_string();
        state.error = Some(e.to_string());
    }
    crate::diag::log(
        "quiz",
        &format!(
            "随堂练习收尾：课程={} 已答={}/{} 已提交={}",
            state.course_name, state.answered, state.total, state.submitted
        ),
    );
}

async fn advance(
    session: &AccountSession,
    agent: &AnswerAgent,
    task_dir: &std::path::Path,
    slot: &Arc<Mutex<QuizQueueState>>,
) -> Result<()> {
    let (url, course_id, class_id, active_id) = {
        let state = lock(slot);
        (
            state.url.clone(),
            state.course_id,
            state.class_id,
            state.active_id,
        )
    };

    let mut paper = quiz::fetch_quiz(&session.client, &url).await?;
    if paper.answered {
        let mut state = lock(slot);
        state.already = true;
        state.submitted = true;
        state.total = paper.raw.len();
        state.stage = "done".to_string();
        state.message = "本人已经提交过这份随堂练习".to_string();
        return Ok(());
    }

    // 场景事实：课程名，注入审题/做题题面/指挥官（中性事实，不作推断依据）
    let scene = format!("课程：{}", lock(slot).course_name);
    paper
        .questions
        .iter_mut()
        .for_each(|q| q.course = Some(scene.clone()));

    let total = paper.questions.len();
    quiz::check_active(&session.client, class_id, active_id).await?;
    {
        let mut state = lock(slot);
        state.total = total;
        state.stage = "status".to_string();
        state.message = format!("共 {total} 题，活动进行中");
    }

    // 主控自持审题 + 主控备齐附件：判断与材料供给都不再经过做题智能体
    let judge = crate::control::judge::ControlJudge::new(agent.solver());
    let supervisor = crate::agent_next::supervisor::ControlSupervisor::new(agent.solver());
    let mut provision =
        crate::control::provision::ChaoxingProvisioner::new(&session.client, &paper.questions);
    let context = QuizContext {
        agent,
        client: &session.client,
        slot: slot.clone(),
        course_id,
        class_id,
        active_id,
    };
    let backend = QuizBackend::new(&context, &paper);
    let sink = QuizSink::new(&context, &paper);
    let mut source = gather(&paper);
    let emitter = SlotEmitter::new(slot.clone());
    let cancel = lock(slot).stop.clone();
    let config = ControlConfig {
        entry: "quiz".to_string(),
        task_base: task_dir.to_path_buf(),
        cancel,
    };
    let mut control =
        ControlAgent::new(&backend, judge, &supervisor, &provision, &mut source, &sink, &emitter, config);
    control.run().await?;

    // 用户中途停止：本轮不提交
    if lock(slot).stop.load(Ordering::Relaxed) {
        let mut state = lock(slot);
        state.stage = "done".to_string();
        state.message = "已停止，未提交".to_string();
        return Ok(());
    }

    let skipped = sink.skipped();
    if skipped == 0 {
        // 无跳过题：`QuizSink::finish` 已在主控收口时整份提交
        return Ok(());
    }

    {
        let mut state = lock(slot);
        state.skipped += skipped;
        state.stage = "awaiting".to_string();
        state.message = format!("{skipped} 题手机端无法完成，点悬浮窗的「交」提交");
    }
    crate::study_overlay::activity("warn", "有题目未完成，等待手动提交");
    if !crate::study_overlay::wait_manual_submit(|| lock(slot).stop.load(Ordering::Relaxed)).await {
        let mut state = lock(slot);
        state.skipped = state.skipped.saturating_sub(skipped);
        state.stage = "done".to_string();
        state.message = "已停止，未提交".to_string();
        return Ok(());
    }
    {
        let mut state = lock(slot);
        state.skipped = state.skipped.saturating_sub(skipped);
        state.stage = "submitting".to_string();
        state.message = "正在提交…".to_string();
    }
    sink.submit_now().await?;
    Ok(())
}
