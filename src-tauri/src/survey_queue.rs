//! 问卷作答队列 worker（跑在 `:core` 进程）
//!
//! 与刷课/答题/作业同构：worker 持有 `SurveyQueueState`，主进程只轮询快照。
//! 问卷题量少，但提交不可撤销；放进 `:core` 是为了主进程被划掉后仍能跑完并提交，
//! 不会停在「答了一半」。
//!
//! 作答交给主控层：这里只取卷、初始化状态、驱动一次主控任务、处理跳过题。

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use crate::agent::AnswerAgent;
use crate::ai_store::AiConfig;
use crate::api::survey;
use crate::control::adapters::survey::{
    backend as survey_backend, gather, SlotEmitter, SurveyContext, SurveySink,
};
use crate::control::runner::{ControlAgent, ControlConfig};
use crate::error::{AppError, Result};
use crate::state::{AccountSession, SurveyQueueState};

pub async fn run(
    session: Arc<AccountSession>,
    ai: AiConfig,
    task_dir: PathBuf,
    slot: Arc<Mutex<SurveyQueueState>>,
) {
    // 单智能体：与章节答题/作业/随堂练习共用同一个实例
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

fn lock(slot: &Arc<Mutex<SurveyQueueState>>) -> std::sync::MutexGuard<'_, SurveyQueueState> {
    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// worker 异常退出（panic / 任务被丢弃）时也要把「运行中」收掉，
/// 否则界面会永远停在作答中，用户点停止也只会写一个没人读的标志位。
struct ExitGuard {
    slot: Arc<Mutex<SurveyQueueState>>,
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
        if state.error.is_none() {
            state.error = Some("作答进程已退出（可能被系统回收），请重新发起".to_string());
        }
        crate::diag::log(
            "survey",
            &format!(
                "问卷队列 worker 异常退出：课程={} 已答={}/{}",
                state.course_name, state.answered, state.total
            ),
        );
    }
}

fn finish(slot: &Arc<Mutex<SurveyQueueState>>, result: Result<()>) {
    let mut state = lock(slot);
    state.running = false;
    state.finished = true;
    state.current_index = None;
    if let Err(e) = result {
        state.error = Some(e.to_string());
    }
    crate::diag::log(
        "survey",
        &format!(
            "问卷队列收尾：课程={} 已答={}/{} 已提交={} 停止={}",
            state.course_name, state.answered, state.total, state.submitted, state.stopped
        ),
    );
}

async fn advance(
    session: &AccountSession,
    agent: &AnswerAgent,
    task_dir: &std::path::Path,
    slot: &Arc<Mutex<SurveyQueueState>>,
) -> Result<()> {
    let (url, course_name) = {
        let state = lock(slot);
        (state.url.clone(), state.course_name.clone())
    };

    let mut paper = survey::fetch_paper(&session.client, &url).await?;
    if paper.ended {
        return Err(AppError::Api(format!("「{course_name}」的问卷已结束")));
    }
    if paper.answered {
        let mut state = lock(slot);
        state.already = true;
        state.submitted = true;
        state.total = paper.questions.len();
        state.answered = paper.questions.len();
        return Ok(());
    }
    if paper.questions.is_empty() {
        return Err(AppError::Api("问卷页里没有解析到题目".into()));
    }

    // 场景事实：课程名，注入审题/做题题面/指挥官（中性事实，不作推断依据）
    let scene = format!("课程：{course_name}");
    paper
        .questions
        .iter_mut()
        .for_each(|q| q.course = Some(scene.clone()));

    // 先确认活动还开着：已结束时直接放弃，不要白跑一遍模型调用
    survey::check_active(&session.client, &paper).await?;
    {
        let mut state = lock(slot);
        state.total = paper.questions.len();
    }

    // 主控自持审题 + 主控备齐附件：判断与材料供给都不再经过做题智能体
    let judge = crate::control::judge::ControlJudge::new(agent.solver());
    let supervisor = crate::agent_next::supervisor::ControlSupervisor::new(agent.solver());
    let mut provision =
        crate::control::provision::ChaoxingProvisioner::new(&session.client, &paper.questions);
    let context = SurveyContext {
        agent,
        client: &session.client,
        slot: slot.clone(),
    };
    let backend = survey_backend(&context, &paper);
    let sink = SurveySink::new(&context, &paper);
    let mut source = gather(&paper);
    let emitter = SlotEmitter::new(slot.clone());
    let cancel = lock(slot).stop.clone();
    let config = ControlConfig {
        entry: "survey".to_string(),
        task_base: task_dir.to_path_buf(),
        cancel,
    };
    let mut control =
        ControlAgent::new(&backend, judge, &supervisor, &provision, &mut source, &sink, &emitter, config);
    control.run().await?;

    // 用户中途停止：本轮不提交
    if lock(slot).stop.load(Ordering::Relaxed) {
        let mut state = lock(slot);
        state.stopped = true;
        return Ok(());
    }

    let skipped = sink.skipped();
    if skipped == 0 {
        // 无跳过题：`SurveySink::finish` 已在主控收口时整份提交
        return Ok(());
    }

    lock(slot).skipped += skipped;
    crate::study_overlay::activity("warn", "有题目未完成，等待手动提交");
    if !crate::study_overlay::wait_manual_submit(|| lock(slot).stop.load(Ordering::Relaxed)).await {
        let mut state = lock(slot);
        state.skipped = state.skipped.saturating_sub(skipped);
        state.stopped = true;
        return Ok(());
    }
    lock(slot).skipped = lock(slot).skipped.saturating_sub(skipped);
    sink.submit_now().await?;
    Ok(())
}
