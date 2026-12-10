use crate::api::client::ChaoxingClient;
use crate::error::{AppError, Result};
use crate::models::Course;

/// 课程列表接口（网页通道，频率敏感）
///
/// 响应结构要点（见 docs/api.md §2）：
/// - channelList[].content.id = classId（班级 ID）
/// - channelList[].content.course.data[0].id = courseId（course.data 是列表！）
const BACKCLAZZ_URL: &str =
    "https://mooc1-api.chaoxing.com/mycourse/backclazzdata?view=json&courseType=1&courseStatus=1";

pub async fn fetch_courses(client: &ChaoxingClient) -> Result<Vec<Course>> {
    let url = BACKCLAZZ_URL;
    // 这是网页通道，走限速版 GET，避免和签到页请求叠在一起触发风控
    let text = client.get_web(url).await?;

    let json: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Api(format!("课程列表响应不是 JSON: {e}")))?;

    let mut courses = Vec::new();
    let empty = Vec::new();
    let channel_list = json
        .get("channelList")
        .and_then(|v| v.as_array())
        .unwrap_or(&empty);

    for channel in channel_list {
        let content = match channel.get("content") {
            Some(c) => c,
            None => continue,
        };
        let class_id = content.get("id").and_then(|v| v.as_i64());
        // cpi 在 channel 根层级（与 content.cpi 同值），是章节/卡片接口的 personId
        let cpi = channel.get("cpi").and_then(|v| v.as_i64());
        // course.data 是列表，取第一个
        let course_data = content
            .pointer("/course/data")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .cloned();

        if let (Some(class_id), Some(course)) = (class_id, course_data) {
            let course_id = course.get("id").and_then(|v| v.as_i64());
            // cpi 缺失时后续章节接口必然失败，这里直接报错，
            // 不能默认 0 让请求带着错误参数去撞服务端
            if course_id.is_some() && cpi.is_none() {
                return Err(AppError::Api(format!(
                    "课程列表缺少 cpi 字段（课程 {course_id:?} classId {class_id}）"
                )));
            }
            if let (Some(course_id), Some(cpi)) = (course_id, cpi) {
                // state：0=进行中，1=已结课。服务端把两组分开返回（两组 norder
                // 各自排序、互不连续），所以这是分组标记而不是随机字段。
                let ended = content.get("state").and_then(|v| v.as_i64()).unwrap_or(0) == 1;
                courses.push(Course {
                    class_id,
                    course_id,
                    cpi,
                    name: course
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("(未命名课程)")
                        .to_string(),
                    teacher: course
                        .get("teacherfactor")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    image_url: course
                        .get("imageurl")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    ended,
                });
            }
        }
    }

    if courses.is_empty() {
        return Err(AppError::Api(
            "课程列表为空（登录状态可能已过期，或接口结构有变化）".into(),
        ));
    }
    Ok(courses)
}
