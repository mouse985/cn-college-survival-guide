use crate::api::client::ChaoxingClient;
use crate::error::{AppError, Result};
use crate::models::{Course, FaceOutcome};
use serde_json::Value;

/// 云盘上传 token（官方 App 拍完脸照片后先取它）
const FACE_TOKEN_URL: &str = "https://pan-yz.chaoxing.com/api/token/uservalid";
/// 官方人脸照片上传（uploadtype=face）
const FACE_UPLOAD_URL: &str = "https://pan-yz.chaoxing.com/upload";
/// 把刚拍的照片设为该账号的人脸基准（官方 App「先换基准再比对」）
const FACE_CHANGE_URL: &str = "https://passport2-api.chaoxing.com/api/changefaceid";
/// 官方手机端人脸比对接口（与 clientvideofacecollect 页面同一套参数）
const FACE_CHECK_URL: &str =
    "https://mooc1-api.chaoxing.com/mooc-ans/facephoto/clientfacecheckstatus";

/// 应用内拍照后，调用学习通官方流程完成一次人脸采集与比对。
///
/// 顺序严格对齐官方 App / 官方人脸页：
/// 1. 取云盘 token；
/// 2. 把 JPEG 以 `uploadtype=face` 上传，拿到 faceObjectId；
/// 3. `changefaceid` 把本次照片设为比对基准；
/// 4. `clientfacecheckstatus` 带 chapterId / type=1 / liveDetectionStatus=1 校验，
///    通过后该章节的人脸锁才会解除。
///
/// 上传/换基准属于基础设施失败，直接 Err；比对不通过属于用户人脸问题，
/// 返回 `passed=false` + 原因，让界面允许重拍。
pub async fn collect_face(
    client: &ChaoxingClient,
    course: &Course,
    chapter_id: i64,
    image_jpeg: Vec<u8>,
) -> Result<FaceOutcome> {
    if image_jpeg.is_empty() {
        return Err(AppError::Api("没有拿到人脸照片".into()));
    }
    let cookies = client.cookie_map();
    let puid = cookies
        .get("UID")
        .or_else(|| cookies.get("_uid"))
        .cloned()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| AppError::Api("当前账号登录信息缺少账号标识，无法上传人脸".into()))?;

    let token = fetch_upload_token(client).await?;

    let upload_body = client
        .post_multipart(
            FACE_UPLOAD_URL,
            &[
                ("uploadtype", "face"),
                ("_token", token.as_str()),
                ("puid", puid.as_str()),
            ],
            &format!("{}.jpg", now_ms()),
            image_jpeg,
            "image/jpeg",
        )
        .await?;
    let upload_json: Value = serde_json::from_str(&upload_body)
        .map_err(|e| AppError::Api(format!("人脸上传响应不是 JSON: {e}")))?;
    if upload_json.get("result").and_then(Value::as_bool) != Some(true) {
        return Err(AppError::Api(format!(
            "人脸上传被拒绝: {}",
            upload_json
                .get("msg")
                .or_else(|| upload_json.get("errorMsg"))
                .and_then(Value::as_str)
                .unwrap_or("服务端未返回原因")
        )));
    }
    let face_object_id = upload_json
        .get("objectId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::Api("人脸上传未返回 objectId".into()))?
        .to_string();

    // 换基准：官方 App 在拍完照后同样会调用它，否则历史基准照片可能直接比对失败。
    // 不覆盖 Host —— passport2-api 是独立网关，写别的域名会被路由到 404。
    let change_url = format!(
        "{FACE_CHANGE_URL}?objectid={}",
        urlencoding::encode(&face_object_id)
    );
    let change_body = client.get_accept_any(&change_url).await?;
    if !result_ok(&change_body) {
        return Err(AppError::Api(format!(
            "更换人脸基准失败: {}",
            summarize(&change_body)
        )));
    }

    // 比对：参数与官方手机端采集页保持一致
    let check_url = format!("{FACE_CHECK_URL}?courseId2={}", course.course_id);
    let class_id = course.class_id.to_string();
    let course_id = course.course_id.to_string();
    let cpi = course.cpi.to_string();
    let chapter_id_str = chapter_id.to_string();
    let check_body = client
        .post_form(
            &check_url,
            &[
                ("courseId", course_id.as_str()),
                ("clazzId", class_id.as_str()),
                ("cpi", cpi.as_str()),
                ("chapterId", chapter_id_str.as_str()),
                ("liveDetectionStatus", "1"),
                ("objectId", face_object_id.as_str()),
                ("signt", ""),
                ("signk", ""),
                ("cxtime", ""),
                ("cxcid", ""),
                ("type", "1"),
            ],
        )
        .await?;

    parse_check_result(&check_body)
}

/// 取云盘上传 token
///
/// 官方接口既可能返回纯文本 token，也可能返回 `{"_token": "..."}`，
/// 两种形态都按原值使用，不做任何伪造。
async fn fetch_upload_token(client: &ChaoxingClient) -> Result<String> {
    let body = client.get_accept_any(FACE_TOKEN_URL).await?;
    let text = body.trim();
    let token = match serde_json::from_str::<Value>(text) {
        Ok(v) => v
            .get("_token")
            .and_then(Value::as_str)
            .or_else(|| v.as_str())
            .unwrap_or("")
            .to_string(),
        Err(_) => text.to_string(),
    };
    if token.is_empty() {
        return Err(AppError::Api(format!(
            "获取人脸上传 token 失败: {}",
            summarize(&body)
        )));
    }
    Ok(token)
}

/// 解析 `clientfacecheckstatus` 响应
///
/// 官方页面的成功条件：`status` 为真，且 `dataJson.isSync == 0`
/// 或 `dataJson.compareResult == 0`。只看 status 会把「比对不通过」误判为成功。
fn parse_check_result(body: &str) -> Result<FaceOutcome> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(AppError::Api("人脸比对接口返回空响应".into()));
    }

    let json_text = match (trimmed.find('{'), trimmed.rfind('}')) {
        (Some(start), Some(end)) if end > start => &trimmed[start..=end],
        _ => trimmed,
    };
    let payload: Value = serde_json::from_str(json_text).map_err(|e| {
        AppError::Api(format!(
            "人脸比对响应不是 JSON（可能有登录/风控页）: {e}；{}",
            summarize(trimmed)
        ))
    })?;

    if payload.get("status").map(truthy) != Some(true) {
        let msg = payload
            .get("msg")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("官方人脸校验未通过");
        return Ok(FaceOutcome {
            passed: false,
            message: msg.to_string(),
        });
    }

    let data = payload
        .get("dataJson")
        .ok_or_else(|| AppError::Api("人脸比对响应缺少 dataJson".into()))?;
    let sync = data.get("isSync").and_then(int_value);
    let compare = data.get("compareResult").and_then(int_value);
    let passed = sync == Some(0) || compare == Some(0);
    if passed {
        return Ok(FaceOutcome {
            passed: true,
            message: "官方人脸校验通过".into(),
        });
    }

    let msg = data
        .get("msg")
        .and_then(Value::as_str)
        .or_else(|| payload.get("msg").and_then(Value::as_str))
        .unwrap_or("人脸比对未通过");
    Ok(FaceOutcome {
        passed: false,
        message: format!(
            "{msg}（isSync={}, compareResult={}）",
            sync.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
            compare.map(|v| v.to_string()).unwrap_or_else(|| "-".into())
        ),
    })
}

/// `{"result":1}` / `{"result":"1"}` / `{"result":true}` 都算成功
fn result_ok(body: &str) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    v.get("result").map(truthy) == Some(true)
}

/// 接口里的布尔字段有时是 true，有时是 1 / "1"
fn truthy(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_i64().map(|x| x != 0).unwrap_or(false),
        Value::String(s) => s == "1" || s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// 数值字段可能是数字，也可能是字符串形式的数字
fn int_value(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.parse::<i64>().ok(),
        _ => None,
    }
}

fn summarize(s: &str) -> String {
    s.chars().take(200).collect()
}

fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
