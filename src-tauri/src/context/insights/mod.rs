pub mod commands;
pub mod events;
pub mod file_activity;
pub mod overview;
pub mod projection;
pub mod snapshot;
pub mod timeline;

use serde_json::Value;

use crate::error::Result;

use crate::context::insights::projection::{
    build_session_payload, load_session, project_root, validate_session_id,
};

#[tauri::command]
pub fn context_insights_overview(range: Option<String>) -> Result<Value> {
    let root = project_root()?;
    overview::overview(&root, range.as_deref())
}

#[tauri::command]
pub fn context_insights_session(session_id: String) -> Result<Value> {
    validate_session_id(&session_id)?;
    let root = project_root()?;
    let art = load_session(&root, &session_id)?;
    Ok(build_session_payload(&art))
}

#[tauri::command]
pub fn context_insights_timeline(
    session_id: String,
    granularity: Option<String>,
    mode: Option<String>,
) -> Result<Value> {
    validate_session_id(&session_id)?;
    let root = project_root()?;
    timeline::timeline(&root, &session_id, granularity.as_deref(), mode.as_deref())
}

#[tauri::command]
pub fn context_insights_browser(session_id: String, step: Option<u64>) -> Result<Value> {
    validate_session_id(&session_id)?;
    let root = project_root()?;
    timeline::browser(&root, &session_id, step)
}

#[tauri::command]
pub fn context_insights_step_detail(
    session_id: String,
    step: Option<u64>,
    category: Option<String>,
) -> Result<Value> {
    validate_session_id(&session_id)?;
    let root = project_root()?;
    timeline::step_detail(&root, &session_id, step, category.as_deref())
}

#[tauri::command]
pub fn context_insights_events(session_id: String, filter: Option<String>) -> Result<Value> {
    validate_session_id(&session_id)?;
    let root = project_root()?;
    timeline::events(&root, &session_id, filter.as_deref())
}

#[tauri::command]
pub fn context_insights_file_activity(session_id: String) -> Result<Value> {
    validate_session_id(&session_id)?;
    let root = project_root()?;
    let art = load_session(&root, &session_id)?;
    Ok(file_activity::build_file_ops(&art.tools, &session_id))
}

#[tauri::command]
pub fn context_insights_commands(session_id: String) -> Result<Value> {
    validate_session_id(&session_id)?;
    let root = project_root()?;
    let art = load_session(&root, &session_id)?;
    Ok(commands::build_commands(&art.tools, &session_id))
}
