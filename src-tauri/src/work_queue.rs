//! 学习通「作业/考试」作答队列 worker（跑在 `:core` 进程）
//!
//! 与刷课/刷题/人才呀作业同构：worker 持有 `WorkQueueState`，主进程只轮询快照。
//! 放在 `:core` 的意义是——用户从最近任务划掉应用、主进程被回收后，
//! 取题、逐题问模型、提交仍然继续，并且由同一个前台服务保活、由悬浮窗显示进度。
//!
//! 逐题模板的顺序是硬约束：**先遍历完所有题目，再逐题作答，最后逐题落库**。
//! 页面上的「下一题」是「暂存当前题 → 打开 index+1」，一拿到题就 `tempSave=false`
//! 会把整卷当场判为已交，后面几题连题面都取不到。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::agent::AnswerAgent;
use crate::ai_store::AiConfig;
use crate::answer_queue;
use crate::api::client::ChaoxingClient;
use crate::api::work;
use crate::control::adapters::work::{
    backend as work_backend, gather, SlotEmitter, WorkContext, WorkSink,
};
use crate::control::runner::{ControlAgent, ControlConfig};
use crate::error::{AppError, Result};
use crate::models::WorkStatus;
use crate::state::{AccountSession, WorkQueueState};

/// 题目之间 / 作业之间的间隔：提交与翻页都是写请求，慢一点更像人
const BETWEEN_QUESTIONS: Duration = Duration::from_millis(800);

pub async fn run(
    session: Arc<AccountSession>,
    ai: AiConfig,
    artifact_dir: PathBuf,
    dump_dir: PathBuf,
    slot: Arc<Mutex<WorkQueueState>>,
) {
    // 单智能体：与章节答题/问卷/随堂练习共用同一个实例
    let agent = match crate::agent::shared(&ai) {
        Ok(agent) => agent,
        Err(e) => {
            finish(&slot, Err(e));
            return;
        }
    };

    {
        let mut state = lock(&slot);
        // 「交付即存活」：core 的 handle_start_work 已经先置真，
        // 这里再确认一次，worker 自己也算一个存活声明方
        state.running = true;
    }

    // 先把守卫挂上，再开始干活：正常路径由 `finish` 收尾，panic 只能靠 Drop
    let mut exit = ExitGuard {
        slot: slot.clone(),
        armed: true,
    };
    let result = advance(&session.client, &agent, &artifact_dir, &dump_dir, &slot).await;
    finish(&slot, result);
    exit.armed = false;
}

/// 取状态锁；worker panic 打断过一次时锁会被污染，这里必须仍能读到最后状态
fn lock(slot: &Arc<Mutex<WorkQueueState>>) -> std::sync::MutexGuard<'_, WorkQueueState> {
    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// worker 的退出守卫：只要任务不是「正常收尾」，就把队列状态改成已结束
///
/// 为什么必须有它：`:core` 里的 tokio 任务被 panic 打断后只是静默消失，`finish`
/// 根本不会执行；状态里 `running` 会永远是 true，界面就一直显示「作答中」。
/// 更糟的是此时用户点「停止」只会写一个没人读的停止位——快照依旧不变。
/// 收尾挂在 Drop 上，unwind（release 用 panic=unwind）时一定会走到。
struct ExitGuard {
    slot: Arc<Mutex<WorkQueueState>>,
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
        // 没答完的题只是「没开始」，不能算失败；正卡在手里那题退回已停止
        for item in &mut state.items {
            if item.status == WorkStatus::Running {
                item.status = WorkStatus::Stopped;
            }
        }
        if state.error.is_none() {
            state.error = Some("作答进程已退出（可能被系统回收），请重新发起".to_string());
        }
        let done = state
            .items
            .iter()
            .filter(|i| i.status == WorkStatus::Done)
            .count();
        crate::diag::log(
            "work",
            &format!(
                "作业队列 worker 异常退出：课程={} 完成={}/{}",
                state.course_name,
                done,
                state.items.len()
            ),
        );
    }
}

fn finish(slot: &Arc<Mutex<WorkQueueState>>, result: Result<()>) {
    let mut state = lock(slot);
    state.running = false;
    state.finished = true;
    state.current_index = None;
    if let Err(e) = result {
        state.error = Some(e.to_string());
        // 整个队列级失败（验证码 / 会话失效）：未开始的作业标 Failed
        for item in &mut state.items {
            if matches!(item.status, WorkStatus::Pending | WorkStatus::Running) {
                item.status = WorkStatus::Failed;
            }
        }
    } else {
        for item in &mut state.items {
            if item.status == WorkStatus::Running {
                item.status = WorkStatus::Stopped;
            }
        }
    }
    let done = state
        .items
        .iter()
        .filter(|i| i.status == WorkStatus::Done)
        .count();
    // 单份作业的失败原因记在 item 上，不写进队列级 error。
    // 只打队列 error 会得到「完成=0/1 错误=None」，等于什么都没说——
    // 2026-11-13 那次智能体轮数耗尽就是这么被吞掉的。
    let failures: Vec<&str> = state
        .items
        .iter()
        .filter(|i| i.status == WorkStatus::Failed)
        .filter_map(|i| i.error.as_deref())
        .collect();
    crate::diag::log(
        "work",
        &format!(
            "作业队列结束：课程={} 完成={}/{} 错误={:?}{}",
            state.course_name,
            done,
            state.items.len(),
            state.error,
            if failures.is_empty() {
                String::new()
            } else {
                format!(" 单份失败：{}", failures.join("；"))
            }
        ),
    );
}

async fn advance(
    client: &ChaoxingClient,
    agent: &AnswerAgent,
    artifact_dir: &std::path::Path,
    dump_dir: &std::path::Path,
    slot: &Arc<Mutex<WorkQueueState>>,
) -> Result<()> {
    let total = lock(slot).items.len();
    for index in 0..total {
        if lock(slot).should_stop() {
            return Ok(());
        }
        {
            let mut state = lock(slot);
            state.current_index = Some(index);
            state.items[index].status = WorkStatus::Running;
        }

        match answer_one(client, agent, artifact_dir, dump_dir, slot, index).await {
            Ok(()) => {
                let mut state = lock(slot);
                // 停止发起后 answer_one 以 Ok 提前返回（已暂存的题保留、当前题不写）：
                // 这是「已停止」，标成 Done 会把半份作业汇报成完成
                if state.should_stop() {
                    state.items[index].status = WorkStatus::Stopped;
                } else {
                    state.items[index].status = WorkStatus::Done;
                }
            }
            // 验证码 / 会话失效是账号级状态：继续下一份只会重复撞墙
            Err(e @ AppError::Captcha(_)) => return Err(e),
            Err(e @ AppError::Session(_)) => return Err(e),
            Err(e) => {
                // 单份作业失败不连坐其它作业，错误记在这份作业上
                let mut state = lock(slot);
                state.items[index].status = WorkStatus::Failed;
                state.items[index].error = Some(e.to_string());
            }
        }
        tokio::time::sleep(BETWEEN_QUESTIONS).await;
    }
    Ok(())
}

async fn answer_one(
    client: &ChaoxingClient,
    agent: &AnswerAgent,
    artifact_dir: &std::path::Path,
    dump_dir: &std::path::Path,
    slot: &Arc<Mutex<WorkQueueState>>,
    index: usize,
) -> Result<()> {
    let (work_id, url) = {
        let state = lock(slot);
        (
            state.items[index].work_id.clone(),
            state.items[index].url.clone(),
        )
    };
    let (html, final_url) = work::open_answer_page(client, &url, dump_dir).await?;
    if final_url.contains("passport") {
        return Err(AppError::Session(format!(
            "作业 {work_id} 被重定向到登录页，请重新登录"
        )));
    }
    if final_url.contains("selectWorkQuestionYiPiYue") {
        return Err(AppError::Api(format!(
            "作业 {work_id} 已提交，不能重复作答"
        )));
    }

    // 每次重新进入都把原文落盘：失败时看到的就是出问题的那一页。
    // 这是调试用的旁路，写不进去只记日志，绝不能因此中止作答。
    let dump = dump_dir.join(format!("work-{work_id}.html"));
    if let Err(e) = std::fs::write(&dump, &html) {
        crate::diag::log("work", &format!("写作业页原文失败: {e}"));
    }

    if let Some(mut first) = work::parse_question_page(&html)? {
        // 场景事实：课程名，注入审题/做题题面/指挥官（中性事实，不作推断依据）
        first.question.course = Some(format!("课程：{}", lock(slot).course_name));
        return answer_single_pages(
            client,
            agent,
            artifact_dir,
            dump_dir,
            slot,
            index,
            first,
            html,
            final_url,
        )
        .await;
    }

    // 整卷模板（章节测验那种一个 form 交全部）
    let mut parsed = work::parse_work(&html)?;
    if parsed.questions.is_empty() {
        return Err(AppError::Api(format!(
            "作业 {work_id} 的页面里没有解析到题目"
        )));
    }
    // 场景事实：课程名，注入审题/做题题面/指挥官（中性事实，不作推断依据）
    let scene = format!("课程：{}", lock(slot).course_name);
    parsed
        .questions
        .iter_mut()
        .for_each(|q| q.course = Some(scene.clone()));
    {
        let mut state = lock(slot);
        state.items[index].questions = parsed.questions.len();
    }
    let page = work::WorkPage {
        html,
        final_url,
        user_id: String::new(),
    };
    // 主控自持审题 + 主控备齐附件：判断与材料供给都不再经过做题智能体
    let judge = crate::control::judge::ControlJudge::new(agent.solver());
    let supervisor = crate::agent_next::supervisor::ControlSupervisor::new(agent.solver());
    let mut provision =
        crate::control::provision::ChaoxingProvisioner::new(client, &parsed.questions);
    let context = WorkContext {
        agent,
        client,
        slot: slot.clone(),
        index,
    };
    let backend = work_backend(&context, &parsed);
    let sink = WorkSink::new(&context, &parsed, &page);
    let mut source = gather(&parsed);
    let emitter = SlotEmitter::new(slot.clone(), index);
    let cancel = lock(slot).stop.clone();
    let config = ControlConfig {
        entry: "work".to_string(),
        task_base: artifact_dir.to_path_buf(),
        cancel,
    };
    let mut control =
        ControlAgent::new(&backend, judge, &supervisor, &provision, &mut source, &sink, &emitter, config);
    control.run().await?;

    // 停止位在提交前再确认：用户点了停止就绝不交半份卷子
    if lock(slot).should_stop() {
        return Ok(());
    }
    let skipped = sink.skipped();
    if skipped == 0 {
        // 无跳过题：`WorkSink::finish` 已在主控收口时提交
        return Ok(());
    }
    // 有跳过题就不自动交卷：空白交上去等于把这份作业做成「已完成」
    lock(slot).skipped += skipped;
    crate::study_overlay::activity("warn", "有题目未完成，等待手动提交");
    if !crate::study_overlay::wait_manual_submit(|| lock(slot).should_stop()).await {
        lock(slot).skipped = lock(slot).skipped.saturating_sub(skipped);
        return Ok(());
    }
    lock(slot).skipped = lock(slot).skipped.saturating_sub(skipped);
    sink.submit_now().await?;
    Ok(())
}

/// 把智能体产物落成能提交的正文
///
/// 图片：上传到作答页图片服务，拼 `<img>`；文件（Word/PDF）：上传到云盘，
/// 拼官方那个 `attach-iframe` 附件卡片。两者都直接写进答案 HTML——
/// 手机作答页没有 file input，也没有 `workExamUploadUrl` 可回填（抓包确认）。
async fn answer_body(client: &ChaoxingClient, answer: crate::agent::AgentAnswer) -> Result<String> {
    let mut images: Vec<String> = Vec::new();
    let mut blocks: Vec<String> = Vec::new();
    // 附件即答案：Word/图片/代码截图的题答题框留空。
    // 正文是给模型自己看的摘要，不是要提交的内容——填进去就是同一份内容交两遍。
    let attachment_answer = answer.submits_attachment();
    // 组合型会同时产出 PNG 和 DOCX：图已经在文档里，再单独贴一张就是重复
    let has_docx = answer
        .artifacts
        .iter()
        .any(|a| a.kind == crate::agent::ArtifactKind::Docx);
    for artifact in answer.artifacts {
        match artifact.kind {
            crate::agent::ArtifactKind::Png if has_docx => {}
            crate::agent::ArtifactKind::Png => {
                // 图片与文件走同一条云盘上传（作答页的 upload-ans 接口会返回 no permission）
                let file = match work::upload_answer_file(client, &artifact.path).await {
                    Ok(file) => file,
                    Err(e) => {
                        crate::diag::log(
                            "work",
                            &format!("答案图片上传失败（{}）：{e}", artifact.path.display()),
                        );
                        return Err(e);
                    }
                };
                images.push(work::image_url(&file.object_id, &file.file_type));
            }
            crate::agent::ArtifactKind::Docx => {
                let file = match work::upload_answer_file(client, &artifact.path).await {
                    Ok(file) => file,
                    Err(e) => {
                        crate::diag::log(
                            "work",
                            &format!("答案文档上传失败（{}）：{e}", artifact.path.display()),
                        );
                        return Err(e);
                    }
                };
                blocks.push(work::attachment_iframe(&file));
            }
            // 学习通作业没有「源码附件」通道：`Project` 交付形态只给博思主观作业用，
            // 走到这里说明调用方选错了交付形态，宁可丢文件也不要塞进答题框
            crate::agent::ArtifactKind::Source => {}
        }
    }

    if images.is_empty() && blocks.is_empty() {
        return Ok(answer.text);
    }
    // 附件即答案：Word/图片/代码截图的题答题框留空。
    // 正文是给模型自己看的摘要，不是要提交的内容——填进去就是同一份内容交两遍。
    let text = if attachment_answer { "" } else { &answer.text };
    Ok(work::answer_html(text, &images, &blocks))
}

/// 逐题模板：取一题 → 作答 → 暂存 → 取下一题 … → 最后一题正式交卷
///
/// 不能"先把所有题都取下来"：服务端只有在上一题**暂存成功**后才会下发下一题，
/// 直接拿 index=1 去请求，回来的还是第 1 题（实测）。所以这条链路必然是
/// 边取边存——暂存只是草稿，作业在最后一次 `tempSave=false` 之前一直算未交。
///
/// 每次暂存回执会带新的 `answerId`，翻页必须用它，不能沿用第一页里的旧值。
#[allow(clippy::too_many_arguments)]
async fn answer_single_pages(
    client: &ChaoxingClient,
    agent: &AnswerAgent,
    artifact_dir: &std::path::Path,
    dump_dir: &std::path::Path,
    slot: &Arc<Mutex<WorkQueueState>>,
    index: usize,
    first: work::QuestionPage,
    first_html: String,
    first_url: String,
) -> Result<()> {
    let total = match work::total_questions(&first_html) {
        Ok(total) => total,
        Err(err) => {
            // 遍历缺了终止条件会一直翻页，所以这里必须失败；
            // 但先把首题页尾部打进诊断日志，下一次直接按真实结构补解析。
            crate::diag::log(
                "work",
                &format!("{err}；首题页尾部: {}", page_tail(&first_html, 2000)),
            );
            return Err(err);
        }
    };
    if total > 100 {
        return Err(AppError::Api(format!(
            "页面上的总题数异常（{total} 题），已停止以免反复请求"
        )));
    }
    {
        let mut state = lock(slot);
        state.items[index].questions = total;
    }

    let mut page = first;
    let mut page_url = first_url;
    let mut answer_id: Option<i64> = None;
    // 跳过的题数：大于 0 时最后一题的交卷动作要等用户确认
    let mut skipped = 0usize;

    // 主控驱动的逐题流水线：判断、作答、归一化、复核都走 ControlAgent，
    // 本函数只负责翻页、暂存与最后一题交卷。
    let judge = crate::control::judge::ControlJudge::new(agent.solver());
    let supervisor = crate::agent_next::supervisor::ControlSupervisor::new(agent.solver());
    let mut backend = crate::control::adapters::work_backend::WorkBackend::new(agent, client, &[]);
    let mut provision = crate::control::provision::ChaoxingProvisioner::new(client, &[]);
    let mut gather = crate::control::gather::VecGather::new(Vec::new());
    let sink = crate::control::sink::memory::MemorySink::new();
    let emitter = crate::control::monitor::NoopEmitter;
    let config = ControlConfig {
        entry: "work-pages".to_string(),
        task_base: artifact_dir.to_path_buf(),
        cancel: lock(slot).stop.clone(),
    };
    let mut control = ControlAgent::new(
        &backend,
        judge,
        &supervisor,
        &provision,
        &mut gather,
        &sink,
        &emitter,
        config,
    );

    for i in 0..total {
        // 停止位放在「回答之前」：已经暂存的题保留，当前题不写进去
        if lock(slot).should_stop() {
            return Ok(());
        }

        // 产物落成交付形态：图片上传后内嵌，Word 走附件通道
        // 跳过的题交空字符串，提交拦截在整单收口处统一判断
        backend.add_question(&page.question);
        provision.add_question(&page.question);
        let value = match control.solve_driven(&page.question).await {
            Ok(crate::control::runner::DrivenVerdict::Answered(answer)) => {
                match answer_body(client, answer).await {
                    Ok(body) => body,
                    Err(e) => {
                        skipped += 1;
                        crate::diag::log(
                            "work",
                            &format!("题目 {} 答案附件上传失败，已跳过：{e}", page.question.qid),
                        );
                        String::new()
                    }
                }
            }
            Ok(crate::control::runner::DrivenVerdict::Skipped { reason }) => {
                skipped += 1;
                crate::diag::log(
                    "work",
                    &format!("题目 {} 跳过：{reason}", page.question.qid),
                );
                String::new()
            }
            // 同上：单题失败留空跳过，不拖垮整份作业（最后一步交卷会等用户确认）
            Err(e) => {
                skipped += 1;
                crate::diag::log(
                    "work",
                    &format!("题目 {} 作答失败，已跳过：{e}", page.question.qid),
                );
                String::new()
            }
        };

        let last = i + 1 == total;
        // 逐题模板里前面的页面必须逐题暂存才能翻页，唯一能拦住的是最后那步交卷。
        // 有跳过题时把它停在这里，等用户点悬浮窗的提交按钮。
        if last && skipped > 0 {
            lock(slot).skipped += skipped;
            crate::study_overlay::activity("warn", "有题目未完成，已保留暂存，请在网页手动提交");
            if !crate::study_overlay::wait_manual_submit(|| lock(slot).should_stop()).await {
                lock(slot).skipped = lock(slot).skipped.saturating_sub(skipped);
                return Ok(());
            }
            lock(slot).skipped = lock(slot).skipped.saturating_sub(skipped);
        }
        let receipt = match work::submit_question(client, &page, &value, &page_url, last).await {
            Ok(receipt) => receipt,
            Err(e) => {
                crate::diag::log(
                    "work",
                    &format!("题目 {} 提交失败（last={last}）：{e}", page.question.qid),
                );
                return Err(e);
            }
        };
        {
            let mut state = lock(slot);
            state.items[index].answered = i + 1;
            if last {
                state.items[index].submitted = receipt.done;
            }
        }

        if last {
            if !receipt.done {
                return Err(AppError::Api(
                    "整卷已提交，但服务端仍显示未完成（可能有题目没交上去）".into(),
                ));
            }
            break;
        }

        // 暂存成功后打开下一题；answerId 用服务端最新下发的那个
        if receipt.answer_id.is_some() {
            answer_id = receipt.answer_id;
        }
        let next_url = work::question_url(&page, &page_url, i + 1, answer_id)?;
        crate::diag::log("work", &format!("取第 {} 题: {next_url}", i + 2));
        // 必须走「页面跳转」通道：官方 APP 翻页带 X-Requested-With 与上一页 Referer，
        // 裸 GET 会被服务端当成重新打开作业，index 直接失效
        let (html, final_url) = client.get_page_app(&next_url, &page_url).await?;
        // 先落盘再判定：翻页失败时最需要看的就是服务端到底回了哪一页
        let dump = dump_dir.join(format!("work-{}-q{}.html", page.question.qid, i + 2));
        if let Err(e) = std::fs::write(&dump, &html) {
            crate::diag::log("work", &format!("写作业页原文失败: {e}"));
        }
        let next = work::parse_question_page(&html)?
            .ok_or_else(|| AppError::Api(format!("第 {} 题的页面不是单题模板，已停止", i + 2)))?;
        // 暂存成功却还是同一题，说明服务端没接受这次暂存，继续只会重复提交
        if next.question.qid == page.question.qid {
            // 把服务端自己认的 index 一起报出来：如果是 0，说明它根本没接受翻页，
            // 要查的是提交内容/作业状态，而不是 index 拼得不对
            let served = next.hidden.get("index").map(String::as_str).unwrap_or("?");
            return Err(AppError::Api(format!(
                "暂存后服务端仍下发同一题（{}，服务端 index={served}，请求 index={}），已停止以免重复提交",
                page.question.qid,
                i + 1
            )));
        }

        page = next;
        page_url = final_url;
        tokio::time::sleep(BETWEEN_QUESTIONS).await;
    }
    Ok(())
}

/// 取页面尾部的一段文本，用于诊断日志
///
/// 答题卡在 `<body>` 末尾，日志只留尾部就能看到真实结构；
/// 按字符截断，避免多字节中文被切坏。
fn page_tail(html: &str, max: usize) -> String {
    let flat = html.replace(['\r', '\n'], " ");
    let chars: Vec<char> = flat.chars().collect();
    let start = chars.len().saturating_sub(max);
    chars[start..].iter().collect()
}
