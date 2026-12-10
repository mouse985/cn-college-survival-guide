use crate::api;
use crate::error::Result;
use crate::models::Course;
use crate::state::AppState;

/// 某账号的课程列表（60s 缓存，风控敏感接口）
#[tauri::command]
pub(crate) async fn get_courses(
    state: tauri::State<'_, AppState>,
    uid: String,
) -> Result<Vec<Course>> {
    let session = state.session(&uid)?;
    if let Some(courses) = session.cached_courses() {
        return Ok(courses);
    }
    let courses = api::courses::fetch_courses(&session.client).await?;
    session.store_courses(courses.clone());
    Ok(courses)
}
