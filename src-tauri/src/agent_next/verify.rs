//! M5：验证
//!
//! 只做两件事，且都在「交付边界」发生：
//! 1. 结构检查：确定性读磁盘（文件在不在、空不空、Word 里嵌了几张图）；
//! 2. 形态复核：合并进收口前的检查回合（一次模型调用，不给工具）。
//!
//! 旧实现是「结构 + 一次语义自检 + 一次检查回合」三段，语义自检那次请求一失败
//! 连累整题失败。这里按计划 D2 的合并方案落地：少一次调用，且验证失败绝不致命
//! （复核失败就按已有正文交，见 engine）。

use std::path::Path;

use crate::agent::{Artifact, ArtifactKind, Deliverable};

/// 本题最终交付物的种类；`None` 表示正文就是交付物
pub fn final_kind(deliverable: Deliverable) -> Option<ArtifactKind> {
    match deliverable {
        Deliverable::Text | Deliverable::Source => None,
        Deliverable::Document
        | Deliverable::DocumentWithImage
        | Deliverable::DocumentCode
        | Deliverable::Project => Some(ArtifactKind::Docx),
        Deliverable::Image | Deliverable::CodeRun => Some(ArtifactKind::Png),
    }
}

/// 最终 Word 里至少要嵌入几张图
pub fn required_media(deliverable: Deliverable) -> usize {
    match deliverable {
        Deliverable::DocumentCode | Deliverable::Project => 2,
        Deliverable::DocumentWithImage => 1,
        _ => 0,
    }
}

/// 结构检查：通过返回 `None`，不通过返回可读原因
pub fn structure(
    deliverable: Deliverable,
    artifacts: &[Artifact],
    task_dir: &Path,
) -> Option<String> {
    let Some(expected) = final_kind(deliverable) else {
        return None;
    };
    let finals: Vec<&Artifact> = artifacts
        .iter()
        .filter(|item| !item.provisional && item.kind == expected)
        .collect();
    let Some(last) = finals.last() else {
        return Some(format!(
            "本题要求提交{}，但没有产出文件",
            expected.label()
        ));
    };
    let size = std::fs::metadata(&last.path).map(|m| m.len()).unwrap_or(0);
    if size == 0 {
        return Some(format!("{}是空文件", expected.label()));
    }

    // 代码工程题的源码不是最终附件，只能单独确认
    let sources = artifacts
        .iter()
        .filter(|item| item.kind == ArtifactKind::Source)
        .count();
    if deliverable == Deliverable::Project && sources == 0 {
        return Some("本题要交代码工程 + 报告：还没有写过任何源码文件".to_string());
    }
    if deliverable == Deliverable::Project && !has_code_shots(task_dir) {
        return Some(
            "本题要交代码工程 + 报告：还没有生成代码截图和终端运行结果截图".to_string(),
        );
    }

    let needed = required_media(deliverable);
    if needed > 0 {
        let media = docx_media_count(&last.path);
        if media < needed {
            return Some(if matches!(
                deliverable,
                Deliverable::DocumentCode | Deliverable::Project
            ) {
                format!("{}里只嵌入了 {media} 张图：代码截图和终端运行结果截图必须都写进正文", expected.label())
            } else {
                format!("{}里没有嵌入任何图片：图表或截图没有写进正文", expected.label())
            });
        }
    }
    None
}

/// 产物目录里是否同时有「代码」与「终端运行结果」两组截图
fn has_code_shots(task_dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(task_dir) else {
        return false;
    };
    let mut code = false;
    let mut terminal = false;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with(".png") {
            continue;
        }
        if name.starts_with("code-shot-code") {
            code = true;
        } else if name.starts_with("code-shot-terminal") {
            terminal = true;
        }
    }
    code && terminal
}

/// docx 里实际嵌入的图片数量（`word/media/*`）
///
/// 数产物个数是错的：`run_python` 的图是中间产物，真正要确认的是它有没有被写进文档。
fn docx_media_count(path: &Path) -> usize {
    let Ok(file) = std::fs::File::open(path) else {
        return 0;
    };
    let Ok(mut archive) = zip::ZipArchive::new(file) else {
        return 0;
    };
    let mut count = 0;
    for index in 0..archive.len() {
        if let Ok(entry) = archive.by_index(index) {
            if entry.name().starts_with("word/media/") {
                count += 1;
            }
        }
    }
    count
}
