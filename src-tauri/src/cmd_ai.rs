use crate::ai_store;
use crate::api;
use crate::error::Result;
use crate::models::{AiConfigView, StudentProfile};
use crate::state::AppState;

/// 读取 AI 配置（Key 只回脱敏串）
#[tauri::command]
pub(crate) fn get_ai_config(state: tauri::State<'_, AppState>) -> Result<AiConfigView> {
    state.ai_store.view()
}

/// 保存 AI 配置
#[tauri::command]
pub(crate) fn save_ai_config(
    state: tauri::State<'_, AppState>,
    api_key: String,
    base_url: String,
    model: String,
) -> Result<AiConfigView> {
    let cfg = ai_store::AiConfig {
        api_key: api_key.trim().to_string(),
        base_url: if base_url.trim().is_empty() {
            ai_store::DEFAULT_BASE_URL.to_string()
        } else {
            base_url.trim().to_string()
        },
        model: if model.trim().is_empty() {
            ai_store::DEFAULT_MODEL.to_string()
        } else {
            model.trim().to_string()
        },
        // 档位与学生信息由独立入口维护；`save` 不会用这两个字段覆盖盘上现值
        thinking_scopes: ai_store::ThinkingScopes::default(),
        student: StudentProfile::default(),
    };
    state.ai_store.save(&cfg)?;
    state.ai_store.view()
}

/// 保存六个作用域的深度思考档位
///
/// 单独一个入口：改档位不该逼用户重填 API Key。
#[tauri::command]
pub(crate) fn save_ai_thinking_scopes(
    state: tauri::State<'_, AppState>,
    scopes: ai_store::ThinkingScopes,
) -> Result<AiConfigView> {
    state.ai_store.save_thinking_scopes(scopes)?;
    state.ai_store.view()
}

/// 保存学生基本信息
///
/// 这些字段作为全局规则注入每次主观题作答，模型因此不会编学号姓名。
/// 与模型配置分开保存：改学生信息不需要重填 API Key。
#[tauri::command]
pub(crate) fn save_student_profile(
    state: tauri::State<'_, AppState>,
    name: String,
    student_id: String,
    class_name: String,
) -> Result<AiConfigView> {
    let student = StudentProfile {
        name: name.trim().to_string(),
        student_id: student_id.trim().to_string(),
        class_name: class_name.trim().to_string(),
    };
    state.ai_store.save_student(&student)?;
    state.ai_store.view()
}

/// 查询 DeepSeek 余额：用来验证 Key 是否有效
#[tauri::command]
pub(crate) async fn check_ai_balance(state: tauri::State<'_, AppState>) -> Result<String> {
    let cfg = state.ai_store.load()?;
    let solver = api::deepseek::DeepSeekSolver::new(&cfg)?;
    solver.balance().await
}
