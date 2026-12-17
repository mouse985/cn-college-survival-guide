//! 人才呀作业 AI 答题队列 worker（跑在 `:core` 进程）
//!
//! 与刷课/刷题同构：worker 持有 `HomeworkQueueState`，主进程只轮询快照。
//! 放在 `:core` 的意义是——用户从最近任务划掉应用、主进程被回收后，
//! 取卷、逐题问模型、提交仍然继续，并且由同一个前台服务提供保活。
//!
//! 一次性语义：任何一步失败都停在当步，错误写进快照；只有全部题目都拿到答案、
//! 且用户没有点停止时，才会调用一次提交接口。
//!
//! 两条形态共用同一套 worker：
//! - 客观作业（homeworkStyle=2）：取卷 → 逐题 `Ask::objective` → `commitStudentHomework`；
//! - 主观作业/实验报告/项目报告（homeworkStyle=1）：读老师附件 → `Ask::subjective`
//!   以 `Deliverable::Project` 交付「代码工程 + 报告」：源码落盘、入口真跑、
//!   代码与运行结果截图插进 Word → 上传附件 → `commitHomework`。
//!   已完成的主观作业在截止前仍可覆盖重交，扫描口径见 `is_pending_solvable`。

use std::io::Write;
use std::sync::{Arc, Mutex};

use crate::agent::{AnswerAgent, ArtifactKind, Ask, Deliverable};
use crate::ai_store::AiConfig;
use crate::api::rencaiya::{
    annex_text, subjective_prompt, RenCaiYaClient,
};
use crate::control::adapters::homework::{
    gather, HomeworkBackend, HomeworkContext, HomeworkSink, SlotEmitter,
};
use crate::control::runner::{ControlAgent, ControlConfig};
use crate::error::{AppError, Result};
use crate::models::HomeworkStatus;
use crate::state::HomeworkQueueState;
use crate::store::now_unix;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// `artifact_dir` 是智能体产物目录。客观作业不会产生附件，主观作业会在这里
/// 生成源码与 Word；worker 再按作业 ID 开子目录，互不污染。
pub async fn run(
    client: RenCaiYaClient,
    ai: AiConfig,
    artifact_dir: PathBuf,
    slot: Arc<Mutex<HomeworkQueueState>>,
) {
    // 单智能体：与学习通三个队列、问卷、随堂练习共用同一个实例
    let agent = match crate::agent::shared(&ai) {
        Ok(agent) => agent,
        Err(e) => {
            finish(&slot, Err(e));
            return;
        }
    };

    let activity_id = {
        let mut state = slot.lock().unwrap();
        state.running = true;
        state.status = HomeworkStatus::Running;
        state.updated_at = now_unix();
        state.activity_id
    };
    let result = advance(&client, &agent, &artifact_dir, &slot, activity_id).await;
    finish(&slot, result);
}

fn finish(slot: &Arc<Mutex<HomeworkQueueState>>, result: Result<()>) {
    let mut state = slot.lock().unwrap();
    state.running = false;
    state.finished = true;
    state.updated_at = now_unix();
    match result {
        Ok(()) => {
            // 正常走完 advance 会自己置 Done；仍是 Running 说明中途被用户停止
            if state.status == HomeworkStatus::Running {
                state.status = HomeworkStatus::Stopped;
            }
        }
        Err(e) => {
            state.status = HomeworkStatus::Failed;
            state.error = Some(e.to_string());
        }
    }
    crate::diag::log(
        "homework",
        &format!(
            "作业队列结束：activity={} 状态={:?} 已答={}/{} 已提交={}",
            state.activity_id, state.status, state.answered, state.total, state.submitted
        ),
    );
}

async fn advance(
    client: &RenCaiYaClient,
    agent: &AnswerAgent,
    artifact_dir: &std::path::Path,
    slot: &Arc<Mutex<HomeworkQueueState>>,
    activity_id: i64,
) -> Result<()> {
    let meta = client.homework_meta(activity_id).await?;
    {
        let mut state = slot.lock().unwrap();
        state.homework_name = meta.name.clone();
        state.updated_at = now_unix();
    }

    // 主观作业（含实验报告/项目报告）没有题目，交的是老师要求的文件
    if meta.homework_style == "1" {
        return advance_files(client, agent, artifact_dir, slot, activity_id, meta).await;
    }

    let questions = client.start_homework(&meta.homework_id).await?;
    if questions.is_empty() {
        return Err(AppError::Api(format!(
            "作业「{}」没有可作答的客观题",
            meta.name
        )));
    }
    {
        let mut state = slot.lock().unwrap();
        state.total = questions.len();
        state.updated_at = now_unix();
    }

    // 主控自持审题 + 主控备齐附件（博思客观作业没有文件附件，供给为空）
    let judge = crate::control::judge::ControlJudge::new(agent.solver());
    let supervisor = crate::agent_next::supervisor::ControlSupervisor::new(agent.solver());
    let context = HomeworkContext {
        agent,
        client,
        slot: slot.clone(),
        stu_homework_id: meta.stu_homework_id.clone(),
    };
    let backend = HomeworkBackend::new(&context, &questions);
    let sink = HomeworkSink::new(&context, &questions);
    let mut source = gather(&questions);
    let emitter = SlotEmitter::new(slot.clone());
    let cancel = slot.lock().unwrap().stop.clone();
    let config = ControlConfig {
        entry: "homework".to_string(),
        task_base: artifact_dir.to_path_buf(),
        cancel,
    };
    let mut provision = crate::control::provision::NoopProvisioner;
    let mut control = ControlAgent::new(
        &backend,
        judge,
        &supervisor,
        &provision,
        &mut source,
        &sink,
        &emitter,
        config,
    );
    control.run().await?;

    // 停止位在提交前再确认一次：用户点停止后绝不交半份卷子
    if slot.lock().unwrap().should_stop() {
        return Ok(());
    }
    if sink.skipped() > 0 {
        return Err(AppError::Api(format!(
            "{} 题未完成，已放弃提交",
            sink.skipped()
        )));
    }
    Ok(())
}

/// 主观作业：读老师附件 → 智能体交出「代码工程 + 报告」→ 上传 → 提交
///
/// 与客观作业的差别只在三处：题目来源是附件、交付物是文件、提交协议是
/// `commitHomework` 的附件数组。作答本身仍然走同一个 `AnswerAgent`。
async fn advance_files(
    client: &RenCaiYaClient,
    agent: &AnswerAgent,
    artifact_dir: &Path,
    slot: &Arc<Mutex<HomeworkQueueState>>,
    activity_id: i64,
    meta: crate::models::RenCaiYaHomeworkMeta,
) -> Result<()> {
    let course_id = slot.lock().unwrap().course_id.clone();
    // 每份作业一个干净目录：上一次生成的源码/文档不能混进这次的 zip
    let task_dir = crate::tools::reset_question_dir(artifact_dir, &format!("hw-{activity_id}"))?;
    {
        let mut state = slot.lock().unwrap();
        state.total = 1;
        state.updated_at = now_unix();
    }

    if meta.annexes.is_empty() {
        return Err(AppError::Api(format!(
            "作业「{}」是主观作业，但老师没挂附件，没有可依据的要求",
            meta.name
        )));
    }

    set_stage(slot, "读取老师附件");
    let mut materials = Vec::with_capacity(meta.annexes.len());
    for annex in &meta.annexes {
        if slot.lock().unwrap().should_stop() {
            return Ok(());
        }
        let bytes = client.download_annex(annex).await?;
        // 原件留在产物目录：抽取失败或被质疑时能直接看
        if let Ok(name) = crate::tools::safe_file_name(&annex.file_name) {
            let _ = std::fs::write(task_dir.join(name), &bytes);
        }
        materials.push((
            annex.file_name.clone(),
            annex_text(&annex.file_name, &bytes)?,
        ));
    }

    let prompt = subjective_prompt(&meta, &materials);
    let judge = "这份作业要在平台上传文件：老师附件是唯一的要求来源，\
                 交付物是完整代码工程 + 一份 Word 报告；\
                 报告里必须有真实运行代码后的代码截图和终端运行结果截图"
        .to_string();
    set_stage(slot, "AI 生成代码、运行截图与报告");
    let answer = agent
        .answer(
            Ask::subjective(Value::String(prompt), Deliverable::Project, judge),
            &task_dir,
        )
        .await?;

    let docx = answer
        .artifacts
        .iter()
        .rev()
        .find(|a| a.kind == ArtifactKind::Docx)
        .map(|a| a.path.clone())
        .ok_or_else(|| AppError::Api("AI 没有产出 Word 报告".into()))?;
    let sources: Vec<PathBuf> = answer
        .artifacts
        .iter()
        .filter(|a| a.kind == ArtifactKind::Source)
        .map(|a| a.path.clone())
        .collect();
    if sources.is_empty() {
        return Err(AppError::Api("AI 没有产出任何源码文件".into()));
    }

    let zip_path = zip_sources(&task_dir, &sources)?;
    {
        let mut state = slot.lock().unwrap();
        state.answered = 1;
        state.updated_at = now_unix();
    }

    // 停止位在上传前确认：用户点了停止就不再往平台写任何东西
    if slot.lock().unwrap().should_stop() {
        return Ok(());
    }
    set_stage(slot, "上传附件");
    // 批改页看到的是文件名：用「作业名-报告/代码」，不要 doc-1764…docx
    let report_name = upload_name(&meta.name, "报告.docx");
    let code_name = upload_name(&meta.name, "代码.zip");
    let mut uploaded = Vec::with_capacity(2);
    for (path, name) in [(&docx, report_name), (&zip_path, code_name)] {
        let bytes = std::fs::read(path)
            .map_err(|e| AppError::Io(format!("读取产物 {} 失败: {e}", path.display())))?;
        uploaded.push(
            client
                .upload_attachment(&course_id, &name, bytes)
                .await?,
        );
    }

    if slot.lock().unwrap().should_stop() {
        return Ok(());
    }
    set_stage(slot, "提交作业");
    client
        .commit_homework_files(activity_id, &uploaded)
        .await?;

    let mut state = slot.lock().unwrap();
    state.files = uploaded.iter().map(|a| a.file_name.clone()).collect();
    state.submitted = true;
    state.status = HomeworkStatus::Done;
    state.stage = "已提交".to_string();
    state.updated_at = now_unix();
    Ok(())
}

/// 阶段位只影响展示，失败也无所谓；但必须和状态一起更新，否则界面停在旧阶段
fn set_stage(slot: &Arc<Mutex<HomeworkQueueState>>, stage: &str) {
    let mut state = slot.lock().unwrap();
    state.stage = stage.to_string();
    state.updated_at = now_unix();
}

/// 上传用的文件名：作业名里去掉路径与平台不接受的字符，过长截断
///
/// 批改页直接展示这个名字，`doc-1764034850.docx` 一眼就是脚本产物；
/// 用作业名能让提交看起来和学生自己交的一致。
fn upload_name(homework_name: &str, suffix: &str) -> String {
    // 半角符号是 Windows 的禁字，全角冒号/问号虽合法但进文件名很难看，
    // 一并换掉：作业名里最常见的就是「阶段作业：…」
    const ILLEGAL: &str = "/\\:*?\"<>|：？＊＂";
    let cleaned: String = homework_name
        .chars()
        .map(|c| if c.is_control() || ILLEGAL.contains(c) { '-' } else { c })
        .collect();
    let cleaned = cleaned.trim().trim_matches('-');
    let head: String = cleaned.chars().take(60).collect();
    if head.is_empty() {
        format!("作业-{suffix}")
    } else {
        format!("{head}-{suffix}")
    }
}

/// 把源码打成一个 zip
///
/// 平台允许一次提交多个附件，但零散的源码在批改页要逐个下载；
/// 打成一个包更接近学生实际交法，也让提交只剩「报告 + 代码」两件。
fn zip_sources(dir: &Path, sources: &[PathBuf]) -> Result<PathBuf> {
    let out = dir.join(format!("code-{}.zip", now_unix()));
    let file = std::fs::File::create(&out)
        .map_err(|e| AppError::Io(format!("创建 {} 失败: {e}", out.display())))?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for path in sources {
        // 保留题目要求的目录结构：data/poem.txt 不能压成 poem.txt，
        // 否则学生解压后与附件里的路径对不上。
        let name = path
            .strip_prefix(dir)
            .map_err(|_| AppError::Io(format!("源码不在产物目录内: {}", path.display())))?
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = std::fs::read(path)
            .map_err(|e| AppError::Io(format!("读取源码 {} 失败: {e}", path.display())))?;
        zip.start_file(&name, options)
            .map_err(|e| AppError::Io(format!("写入 zip 条目 {name} 失败: {e}")))?;
        zip.write_all(&bytes)
            .map_err(|e| AppError::Io(format!("写入 zip 条目 {name} 失败: {e}")))?;
    }
    zip.finish()
        .map_err(|e| AppError::Io(format!("打包 zip 失败: {e}")))?;
    crate::diag::log(
        "homework",
        &format!(
            "代码打包完成：{} 个文件 → {}",
            sources.len(),
            out.display()
        ),
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 作业名里常带「：」「/」，直接当文件名会写坏或截断
    #[test]
    fn upload_name_cleans_illegal_chars() {
        assert_eq!(
            upload_name("阶段作业：基于知识图谱的诗词问答系统", "报告.docx"),
            "阶段作业-基于知识图谱的诗词问答系统-报告.docx"
        );
        // 首尾的非法字符不能留成前导/尾随横线
        assert_eq!(upload_name("/实验报告/", "代码.zip"), "实验报告-代码.zip");
        // 空名字要有兜底，不能交出一个只有后缀的文件
        assert_eq!(upload_name("   ", "报告.docx"), "作业-报告.docx");
    }

    /// 打包要真的把每个源码都写进 zip，重复文件名不能互相覆盖
    #[test]
    fn zip_sources_packs_every_file() {
        let dir = std::env::temp_dir().join("qingqian-homework-zip");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data")).unwrap();
        let a = dir.join("main.py");
        let b = dir.join("questionSearch.py");
        let c = dir.join("data").join("poem.txt");
        std::fs::write(&a, "print(1)").unwrap();
        std::fs::write(&b, "print(2)").unwrap();
        std::fs::write(&c, "静夜思").unwrap();

        let zip_path = zip_sources(&dir, &[a, b, c]).unwrap();
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&zip_path).unwrap()).unwrap();
        assert_eq!(archive.len(), 3);
        let mut names = Vec::new();
        for i in 0..archive.len() {
            names.push(archive.by_index(i).unwrap().name().to_string());
        }
        names.sort();
        // 子目录必须保留：解压后要和老师附件里的 data/poem.txt 对得上
        assert_eq!(
            names,
            vec!["data/poem.txt", "main.py", "questionSearch.py"]
        );
    }
}
