//! 编辑工具：调用 vendored 的 codex apply-patch 原版实现，工具层只做路径护栏、
//! 写前备份与写后回读。

use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

use codex_apply_patch::AppliedPatchFileChange;
use codex_apply_patch::Hunk;

use crate::error::AppError;
use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;
use crate::toolkit::registry::Needs;
use crate::toolkit::registry::ToolDesc;

pub const NAME: &str = "apply_patch";

pub const DESC: ToolDesc = ToolDesc {
    name: NAME,
    group: "file",
    definition,
    run: None,
    run_async: Some(run_async),
    needs: Needs::FILE,
};

pub fn definition() -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": NAME,
            "description": "用补丁编辑工作区文件，格式固定：以 *** Begin Patch 开头、*** End Patch 结尾。新增用 *** Add File: 相对路径（每行以 + 开头）；修改用 *** Update File: 相对路径，带 @@ 上下文与行首符号（+ 新增、- 删除、空格保留）；删除用 *** Delete File: 相对路径。改已有文件必须用 Update File，不要用 Add File 整篇重写。路径必须是工作区内的相对路径，一次写全、不留占位。",
            "parameters": {
                "type": "object",
                "properties": {
                    "input": {
                        "type": "string",
                        "description": "完整补丁文本"
                    }
                },
                "required": ["input"]
            }
        }
    })
}

pub fn run_async<'a, 'b>(
    host: &'a ToolHost<'b>,
    args: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = crate::error::Result<Outcome>> + Send + 'a>,
> {
    Box::pin(async move { run_inner(host, args).await })
}

async fn run_inner(
    host: &ToolHost<'_>,
    args: &serde_json::Value,
) -> crate::error::Result<Outcome> {
    let dir = host.work_dir()?.clone();
    let input = args
        .get("input")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if input.trim().is_empty() {
        return Err(AppError::Api("apply_patch 需要 input".into()));
    }

    let parsed = codex_apply_patch::parse_patch(input)
        .map_err(|err| AppError::Api(format!("补丁格式错误：{err}")))?;
    let hunks = parsed.hunks;
    if hunks.is_empty() {
        return Err(AppError::Api("补丁里没有任何文件改动".into()));
    }

    let mut touched: Vec<PathBuf> = Vec::new();
    for hunk in &hunks {
        let (source, dest) = hunk_paths(hunk);
        check_relative(&source)?;
        if let Some(dest) = dest {
            check_relative(&dest)?;
        }
        touched.push(source);
    }
    touched.sort();
    touched.dedup();

    let backup_dir = backup_existing(&dir, &touched)?;

    let abs = codex_utils_absolute_path::AbsolutePathBuf::from_absolute_path(&dir)
        .map_err(|err| AppError::Api(format!("工作区路径非法：{err}")))?;
    let cwd = codex_utils_path_uri::PathUri::from_abs_path(&abs);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let delta = codex_apply_patch::apply_patch(
        input,
        &cwd,
        &mut stdout,
        &mut stderr,
        codex_file_system::LOCAL_FS.as_ref(),
        None,
    )
    .await
    .map_err(|failure| {
        let detail = String::from_utf8_lossy(&stderr).trim().to_string();
        AppError::Api(format!("补丁未应用：{detail}（磁盘未改动）"))
    })?;

    verify_delta(&delta, &backup_dir)?;

    let files: Vec<String> = touched
        .iter()
        .map(|rel| dir.join(rel).display().to_string())
        .collect();
    let list = touched
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join("、");
    let mut outcome = Outcome::text(
        serde_json::json!({
            "ok": true,
            "files": files,
            "message": format!("补丁已应用：{list}"),
        })
        .to_string(),
    );
    outcome.artifacts = touched.iter().map(|rel| dir.join(rel)).collect();
    Ok(outcome)
}

fn hunk_paths(hunk: &Hunk) -> (PathBuf, Option<PathBuf>) {
    match hunk {
        Hunk::AddFile { path, .. } | Hunk::DeleteFile { path } => (path.clone(), None),
        Hunk::UpdateFile { path, move_path, .. } => (path.clone(), move_path.clone()),
    }
}

fn check_relative(rel: &Path) -> crate::error::Result<()> {
    if rel.is_absolute() {
        return Err(AppError::Api(format!(
            "{} 不是工作区内的相对路径",
            rel.display()
        )));
    }
    if rel
        .components()
        .any(|part| matches!(part, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
    {
        return Err(AppError::Api(format!(
            "{} 必须留在工作区内（不允许 .. 或根路径）",
            rel.display()
        )));
    }
    Ok(())
}

fn backup_existing(dir: &Path, touched: &[PathBuf]) -> crate::error::Result<Option<PathBuf>> {
    let stamp = crate::diag::now_ms();
    let mut backup_dir: Option<PathBuf> = None;
    for rel in touched {
        let full = dir.join(rel);
        if !full.is_file() {
            continue;
        }
        let target = backup_dir
            .get_or_insert_with(|| dir.join(".patch-backup").join(stamp.to_string()))
            .join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| AppError::Api(format!("创建备份目录失败：{err}")))?;
        }
        std::fs::copy(&full, &target)
            .map_err(|err| AppError::Api(format!("备份 {} 失败：{err}", rel.display())))?;
    }
    Ok(backup_dir)
}

fn verify_delta(
    delta: &codex_apply_patch::AppliedPatchDelta,
    backup_dir: &Option<PathBuf>,
) -> crate::error::Result<()> {
    for change in delta.changes() {
        let full = change
            .path
            .to_abs_path()
            .map_err(|err| AppError::Api(format!("回读路径失败：{err}")))?;
        let full = full.as_path().to_path_buf();
        let ok = match &change.change {
            AppliedPatchFileChange::Add { content, .. } => {
                std::fs::read_to_string(&full).is_ok_and(|text| text == *content)
            }
            AppliedPatchFileChange::Delete { .. } => !full.exists(),
            AppliedPatchFileChange::Update {
                new_content,
                move_path,
                ..
            } => {
                let target = match move_path {
                    Some(path) => path
                        .to_abs_path()
                        .map(|p| p.as_path().to_path_buf())
                        .unwrap_or_else(|_| full.clone()),
                    None => full.clone(),
                };
                std::fs::read_to_string(&target).is_ok_and(|text| text == *new_content)
            }
        };
        if !ok {
            let hint = match backup_dir {
                Some(dir) => format!("；原文件备份在 {}", dir.display()),
                None => String::new(),
            };
            return Err(AppError::Api(format!(
                "回读校验未通过：{}{hint}",
                full.display()
            )));
        }
    }
    Ok(())
}
