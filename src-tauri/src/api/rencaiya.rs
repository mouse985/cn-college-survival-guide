//! 人才呀博思 2.0（ims.rencaiya.vip）接口客户端
//!
//! 鉴权方式是 `Authorization: Bearer <token>`，token 由 WebView 网页登录后
//! 由安卓侧从 CookieManager 抓取（服务端强制图形验证码，无法静默登录）。
//!
//! 已确认的接口：
//! - `GET /api/system/user/getInfo`：校验 token + 取 userId / realName
//! - `GET /api/ims/imsStartCourse/getAllCourse?flag=1`：我的课程
//! - `GET /api/ims/classEvent/getCourseActivity`：课堂活动（activityType=2 是签到）
//! - `GET /api/ims/imsCourseTask/getCourseTasksfromstudent`：旧的课程任务接口，
//!   2026-12-04 起带不带 `imsCourseId` 都回 HTTP 200 + 业务码 500「远程调用查询失败」；
//!   课程详情已改用 `imsKcrz/selectCurrentStudentKcrzList`
//! - `GET /api/ims/imsKcrz/selectCurrentStudentKcrzList?imsCourseId=`：课程认证列表
//! - `GET /api/system/dict/data/type/user_task_status`：认证状态字典
//! - `GET /api/ims/imsExam/getStudentActivity`：学生作业/实验报告/项目报告列表
//! - `GET /api/ims/homework/getStudentHomeworkDetailByActivityId`：作业详情（换 homeworkId）
//! - `GET /api/ims/homework/startObjHomework`：取客观作业试卷
//! - `POST /api/ims/homework/commitStudentHomework`：提交客观作业
//! - `POST /api/file/ims/download`：下载平台内文件（作业附件）
//! - `POST /api/file/ims/uploadWorkAttachment`：上传学生作业附件（主观作业）
//! - `POST /api/ims/homework/commitHomework`：提交主观作业（附件数组）
//! - `GET /api/ims/imsStartCourse/getUserCourseProgress`：某门课下已分配的
//!   旧版学院课程及整体进度（刷课扫描）
//! - `GET http://rencaiya.vip/api/sop/course/eduGetDetails`：旧版学院课程详情
//! - `GET http://rencaiya.vip/api/edu/course/getChapterInfoProgress`：章节进度树
//! - `POST http://rencaiya.vip/api/edu/course/updateMyCourse`：上报章节观看进度

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::error::{AppError, Result};
use crate::models::{
    Platform, RenCaiYaActivity, RenCaiYaCertCatalogItem, RenCaiYaCertification,
    RenCaiYaCertificationPage, RenCaiYaCourse, RenCaiYaCourseDetail, RenCaiYaHomework,
    RenCaiYaHomeworkAnnex, RenCaiYaHomeworkAnswer, RenCaiYaHomeworkMeta, RenCaiYaHomeworkOption,
    RenCaiYaHomeworkQuestion, RenCaiYaStatusOption, RenCaiYaTask, SignNotice,
};

use super::client::error_chain;

const BASE: &str = "https://ims.rencaiya.vip";
/// 旧版学院（视频播放/进度上报）接口基址；与博思 2.0 共用同一个 Bearer token
const LEGACY_BASE: &str = "http://rencaiya.vip/api";

/// 与网页端一致的浏览器 UA：服务端按 UA 做基础校验，用客户端 UA 会被拒
const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// 课堂活动并发拉取上限
///
/// 签到监控每轮都要遍历所有课程的活动列表。串行时一轮耗时 = 课程数 × RTT，
/// 十几门课就是好几秒——签到窗口只有几分钟时，这几秒直接决定能不能赶上。
/// 并发不增加请求总数，只是把同一批请求压进更短的时间；上限与学习通扫描一致，
/// 避免瞬间打出一片并发连接。
const COURSE_CONCURRENCY: usize = 5;

#[derive(Clone)]
pub struct RenCaiYaClient {
    http: reqwest::Client,
    token: String,
}

impl RenCaiYaClient {
    pub fn new(token: String) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(WEB_UA)
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| AppError::Http(format!("构建博思 HTTP 客户端失败: {e}")))?;
        Ok(Self { http, token })
    }

    /// 统一 GET：校验响应码，非 200 把服务端 msg 原样抛给界面，不吞错
    async fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        let resp = self
            .http
            .get(format!("{BASE}{path}"))
            .header("Authorization", format!("Bearer {}", self.token))
            .query(query)
            .send()
            .await
            .map_err(|e| AppError::Http(format!("博思请求 {path} 失败: {}", error_chain(&e))))?;

        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| AppError::Http(format!("博思响应读取失败: {}", error_chain(&e))))?;

        let json: Value = serde_json::from_str(&body).map_err(|e| {
            AppError::Api(format!("博思接口 {path} 返回非 JSON（HTTP {status}）: {e}"))
        })?;

        if json.get("code").and_then(Value::as_i64) != Some(200) {
            let msg = json
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("未知错误");
            return Err(AppError::Api(format!(
                "博思接口 {path} 返回 HTTP {status}: {msg}"
            )));
        }
        Ok(json)
    }

    /// 统一 POST：校验口径与 `get` 一致，非 200 把服务端 msg 原样抛出
    async fn post(&self, path: &str, body: Value) -> Result<Value> {
        let resp = self
            .http
            .post(format!("{BASE}{path}"))
            .header("Authorization", format!("Bearer {}", self.token))
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::Http(format!("博思请求 {path} 失败: {}", error_chain(&e))))?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| AppError::Http(format!("博思响应读取失败: {}", error_chain(&e))))?;

        let json: Value = serde_json::from_str(&text).map_err(|e| {
            AppError::Api(format!("博思接口 {path} 返回非 JSON（HTTP {status}）: {e}"))
        })?;

        if json.get("code").and_then(Value::as_i64) != Some(200) {
            let msg = json
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("未知错误");
            return Err(AppError::Api(format!(
                "博思接口 {path} 返回 HTTP {status}: {msg}"
            )));
        }
        Ok(json)
    }

    /// 统一 POST 取二进制
    ///
    /// 平台的下载接口失败时回的仍是 JSON（`{"code":500,"msg":...}`），
    /// 所以不能只看 HTTP 状态：拿到 JSON 就按错误抛出，只有真正的二进制才返回。
    async fn post_raw(&self, path: &str, body: Value) -> Result<Vec<u8>> {
        let resp = self
            .http
            .post(format!("{BASE}{path}"))
            .header("Authorization", format!("Bearer {}", self.token))
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::Http(format!("博思请求 {path} 失败: {}", error_chain(&e))))?;

        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| AppError::Http(format!("博思响应读取失败: {}", error_chain(&e))))?
            .to_vec();

        if !status.is_success() {
            return Err(AppError::Api(format!(
                "博思接口 {path} 返回 HTTP {status}: {}",
                String::from_utf8_lossy(&bytes)
            )));
        }
        if looks_like_json(&bytes) {
            let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let msg = json
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("未知错误");
            return Err(AppError::Api(format!(
                "博思接口 {path} 返回错误: {msg}"
            )));
        }
        if bytes.is_empty() {
            return Err(AppError::Api(format!("博思接口 {path} 返回 0 字节")));
        }
        Ok(bytes)
    }

    /// 校验 token 并取账号标识：返回 (uid, 显示名)
    pub async fn user_info(&self) -> Result<(String, Option<String>)> {
        let json = self.get("/api/system/user/getInfo", &[]).await?;
        let dto = json
            .get("loginDto")
            .ok_or_else(|| AppError::Api("博思用户信息缺失 loginDto".into()))?;

        let uid = dto
            .get("userId")
            .and_then(|v| {
                v.as_str()
                    .map(str::to_string)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
            })
            .ok_or_else(|| AppError::Api("博思用户信息缺少 userId".into()))?;

        let name = dto
            .get("realName")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                dto.get("userName")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });

        Ok((uid, name))
    }

    /// 我的课程（学生视角）。flag=1 必须带，否则服务端返回空列表
    pub async fn courses(&self) -> Result<Vec<RenCaiYaCourse>> {
        let json = self
            .get(
                "/api/ims/imsStartCourse/getAllCourse",
                &[
                    ("endClass", "0".to_string()),
                    ("semester", String::new()),
                    ("name", String::new()),
                    ("flag", "1".to_string()),
                ],
            )
            .await?;

        let rows = json
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| AppError::Api("博思课程接口缺 data 数组".into()))?;

        rows.iter()
            .map(|r| {
                Ok(RenCaiYaCourse {
                    id: str_of(r.get("imsCourseId"))
                        .ok_or_else(|| AppError::Api("博思课程缺少 imsCourseId".into()))?,
                    name: str_of(r.get("name")).unwrap_or_default(),
                    teacher: str_of(r.get("teacherName")).unwrap_or_default(),
                    semester: str_of(r.get("semester")).unwrap_or_default(),
                    class_type: str_of(r.get("classType")).unwrap_or_default(),
                })
            })
            .collect()
    }

    /// 刷课扫描：某门 ims 课程下已分配的旧版学院课程及整体进度
    ///
    /// 返回 `(sopCourseId, sopCourseName, progress)`；只有 progress < 100 的
    /// 课程才会进入刷课卡片。
    pub async fn course_progress(&self, ims_course_id: &str) -> Result<Vec<(i64, String, i64)>> {
        let json = self
            .get(
                "/api/ims/imsStartCourse/getUserCourseProgress",
                &[
                    ("imsCourseId", ims_course_id.to_string()),
                    ("pageNum", "1".to_string()),
                    ("pageSize", "200".to_string()),
                ],
            )
            .await?;
        let rows = json
            .pointer("/data/rows")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::new();
        for row in rows {
            let Some(sop) = row.get("sopCourse") else {
                continue;
            };
            let Some(course_id) = sop.get("courseId").and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            }) else {
                continue;
            };
            let course_name = sop
                .get("courseName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let progress = row
                .get("progress")
                .and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.as_f64().map(|f| f.round() as i64))
                })
                .unwrap_or(0);
            out.push((course_id, course_name, progress));
        }
        Ok(out)
    }

    /// 旧版学院统一 GET：浏览器 UA + Bearer + token Cookie（与网页端同口径）
    async fn legacy_get(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        let resp = self
            .http
            .get(format!("{LEGACY_BASE}{path}"))
            .header("Authorization", format!("Bearer {}", self.token))
            .header("Cookie", format!("token={}", self.token))
            .header("User-Agent", WEB_UA)
            .query(query)
            .send()
            .await
            .map_err(|e| {
                AppError::Http(format!("人才呀学院请求 {path} 失败: {}", error_chain(&e)))
            })?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| AppError::Http(format!("人才呀学院响应读取失败: {}", error_chain(&e))))?;
        let json: Value = serde_json::from_str(&body).map_err(|e| {
            AppError::Api(format!("人才呀学院接口 {path} 返回非 JSON（HTTP {status}）: {e}"))
        })?;
        if json.get("code").and_then(Value::as_i64) != Some(200) {
            let msg = json
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("未知错误");
            return Err(AppError::Api(format!(
                "人才呀学院接口 {path} 返回 HTTP {status}: {msg}"
            )));
        }
        Ok(json)
    }

    /// 旧版学院统一 POST，校验口径与 `legacy_get` 一致
    async fn legacy_post(&self, path: &str, body: Value) -> Result<Value> {
        let resp = self
            .http
            .post(format!("{LEGACY_BASE}{path}"))
            .header("Authorization", format!("Bearer {}", self.token))
            .header("Cookie", format!("token={}", self.token))
            .header("User-Agent", WEB_UA)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                AppError::Http(format!("人才呀学院请求 {path} 失败: {}", error_chain(&e)))
            })?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| AppError::Http(format!("人才呀学院响应读取失败: {}", error_chain(&e))))?;
        let json: Value = serde_json::from_str(&body).map_err(|e| {
            AppError::Api(format!("人才呀学院接口 {path} 返回非 JSON（HTTP {status}）: {e}"))
        })?;
        if json.get("code").and_then(Value::as_i64) != Some(200) {
            let msg = json
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("未知错误");
            return Err(AppError::Api(format!(
                "人才呀学院接口 {path} 返回 HTTP {status}: {msg}"
            )));
        }
        Ok(json)
    }

    /// 旧版学院课程详情（课程名 + 章节树）
    pub async fn college_course(&self, course_id: i64, user_id: &str) -> Result<Value> {
        self.legacy_get(
            "/sop/course/eduGetDetails",
            &[
                ("courseId", course_id.to_string()),
                ("userId", user_id.to_string()),
            ],
        )
        .await
    }

    /// 旧版学院章节进度树：父章节下挂 `eduChildrenChapterVoList`
    pub async fn college_progress(&self, course_id: i64, user_id: &str) -> Result<Value> {
        self.legacy_get(
            "/edu/course/getChapterInfoProgress",
            &[
                ("userId", user_id.to_string()),
                ("courseId", course_id.to_string()),
            ],
        )
        .await
    }

    /// 上报一个章节的观看进度（progress 0~100，learnedTime 秒）
    pub async fn college_update_progress(
        &self,
        user_id: i64,
        course_id: i64,
        chapter_id: i64,
        progress: i64,
        learned_time: i64,
    ) -> Result<()> {
        let body = serde_json::json!({
            "userId": user_id,
            "chapterId": chapter_id,
            "progress": progress,
            "courseId": course_id,
            "learnedTime": learned_time,
            "lastChapterId": chapter_id,
            "noteNumber": 0,
            "codeLine": 0,
        });
        self.legacy_post("/edu/course/updateMyCourse", body).await?;
        Ok(())
    }

    /// 课程详情：签到活动 + 任务
    pub async fn course_detail(&self, course_id: &str) -> Result<RenCaiYaCourseDetail> {
        let activities = self.sign_activities(course_id).await?;
        let tasks = self.tasks(course_id).await?;
        Ok(RenCaiYaCourseDetail { activities, tasks })
    }

    /// 课堂活动里只保留签到类（activityType=2），别的类型不属于本页范围
    async fn sign_activities(&self, course_id: &str) -> Result<Vec<RenCaiYaActivity>> {
        let json = self
            .get(
                "/api/ims/classEvent/getCourseActivity",
                &[
                    ("imsCourseId", course_id.to_string()),
                    ("pageNum", "1".to_string()),
                    ("pageSize", "100".to_string()),
                ],
            )
            .await?;

        let rows = json
            .get("data")
            .and_then(|d| d.get("rows"))
            .and_then(Value::as_array)
            .ok_or_else(|| AppError::Api("博思课堂活动接口缺 data.rows".into()))?;

        let mut out = Vec::new();
        for r in rows {
            if str_of(r.get("activityType")).as_deref() != Some("2") {
                continue;
            }
            let params = r.get("params");
            let sign_in = params.and_then(|p| p.get("imsSignIn"));
            let id = num_of(r.get("activityId"))
                .ok_or_else(|| AppError::Api("博思签到活动缺少 activityId".into()))?;
            // 服务端时间用来判签到窗口，缺失就是协议变了：直接报错，不回退本机时钟
            let server_time = params
                .and_then(|p| p.get("systemTime"))
                .and_then(Value::as_str)
                .and_then(platform_time)
                .ok_or_else(|| {
                    AppError::Api(format!("博思签到活动 {id} 缺少可解析的 params.systemTime"))
                })?;
            out.push(RenCaiYaActivity {
                id,
                name: str_of(r.get("activityName")).unwrap_or_default(),
                status: str_of(r.get("activityStatus")).unwrap_or_default(),
                start_time: str_of(r.get("startTime")).unwrap_or_default(),
                end_time: str_of(r.get("endTime")).unwrap_or_default(),
                signed: sign_in.and_then(|s| str_of(s.get("status"))).as_deref() == Some("1"),
                sign_time: sign_in.and_then(|s| str_of(s.get("signintime"))),
                code: sign_code_of(r),
                server_time,
            });
        }
        Ok(out)
    }

    /// 签到活动的四位签到码
    ///
    /// 平台已把 `getCourseActivityDetail` 收成教师视角接口，学生 token 调用固定
    /// 返回「获取用户信息失败」；学生端页面本身也不调它——码就下发在课堂活动列表
    /// 每行的 `imsHomework.remark` 里，所以这里直接复用列表，不再打详情接口。
    pub async fn sign_code(&self, course_id: &str, activity_id: i64) -> Result<String> {
        let acts = self.sign_activities(course_id).await?;
        let act = acts.iter().find(|a| a.id == activity_id).ok_or_else(|| {
            AppError::Api(format!("博思课程 {course_id} 的签到活动里没有 {activity_id}"))
        })?;
        let code = act.code.clone().ok_or_else(|| {
            AppError::Api(format!("博思签到活动 {activity_id} 没有下发四位签到码"))
        })?;
        validate_sign_code(&code)?;
        Ok(code)
    }

    /// 学生签到：把四位签到码上报，完成这次签到
    ///
    /// 平台学生端「签到码签到」弹窗提交的就是这个接口（课程 + 四位码），
    /// 不要求 activityId。成功时 `msg` 为 null；码错误、已签到等失败场景
    /// 由服务端在 `msg` 里给出可读文案，原样抛给界面。
    pub async fn join_roll_call(&self, course_id: &str, command: &str) -> Result<()> {
        validate_sign_code(command)?;
        let json = self
            .get(
                "/api/ims/classEvent/joinRollCall",
                &[
                    ("imsCourseId", course_id.to_string()),
                    ("command", command.to_string()),
                ],
            )
            .await?;

        match json.get("msg") {
            None | Some(Value::Null) => Ok(()),
            Some(Value::String(s)) if s.is_empty() => Ok(()),
            Some(v) => Err(AppError::Api(
                v.as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| v.to_string()),
            )),
        }
    }

    /// 遍历给定课程，聚合「正在进行且未签到」的签到活动
    ///
    /// 博思没有「按状态全量拉签到」的接口（getRollCallsByStatus 必须带
    /// activityId），只能逐课程拉课堂活动。课程列表由调用方传入（监控侧做了
    /// 10 分钟缓存），活动列表按课程并发拉取。
    ///
    /// 单门课失败只跳过：一门课的接口抖动不应该让整个账号这一轮一条通知都没有；
    /// 全部课程都失败才向上报错（那通常才是 token 过期）。
    pub async fn in_progress_signs(
        &self,
        uid: &str,
        account_name: Option<String>,
        courses: &[RenCaiYaCourse],
    ) -> Result<Vec<SignNotice>> {
        // 是否在签到窗口内按活动行内下发的服务端时间判：设备时钟偏几分钟就会误判
        let semaphore = Arc::new(tokio::sync::Semaphore::new(COURSE_CONCURRENCY));
        let mut handles = Vec::with_capacity(courses.len());
        for course in courses {
            let course = course.clone();
            let client = self.clone();
            let semaphore = Arc::clone(&semaphore);
            handles.push(tokio::spawn(async move {
                let _permit = semaphore.acquire().await;
                let acts = client.sign_activities(&course.id).await;
                (course, acts)
            }));
        }

        let mut out = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        for h in handles {
            let Ok((course, acts)) = h.await else {
                continue;
            };
            let acts = match acts {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("[签到监控] 博思课程 {} 活动拉取失败: {e}", course.name);
                    errors.push(e.to_string());
                    continue;
                }
            };
            for a in acts {
                if a.signed || a.start_time.is_empty() || a.end_time.is_empty() {
                    continue;
                }
                // 只提醒「已经开窗且还没结束」的签到
                if a.server_time < a.start_time || a.server_time > a.end_time {
                    continue;
                }
                out.push(SignNotice {
                    key: format!("rencaiya:{uid}:{}", a.id),
                    platform: Platform::RenCaiYa,
                    uid: uid.to_string(),
                    account_name: account_name.clone(),
                    course_id: course.id.clone(),
                    activity_id: a.id.to_string(),
                    course_name: course.name.clone(),
                    title: a.name.clone(),
                    sort_ms: 0,
                    signed: a.signed,
                    url: None,
                });
            }
        }

        // 一门课都没拉成功才判定为账号级故障，交给调用方按凭证问题提示用户
        if !courses.is_empty() && errors.len() == courses.len() {
            return Err(AppError::Api(format!(
                "博思全部课程活动拉取失败: {}",
                errors[0]
            )));
        }
        Ok(out)
    }

    /// 课程认证（学生视角，课程详情「任务」分栏）
    ///
    /// 平台已下线旧的 `/ims/imsCourseTask/getCourseTasksfromstudent`：带不带
    /// `imsCourseId` 都返回 HTTP 200 + 业务码 500「远程调用查询失败」
    /// （2026-12-04 实测）。课程级认证列表改用
    /// `/ims/imsKcrz/selectCurrentStudentKcrzList`，只带 `imsCourseId`。
    async fn tasks(&self, course_id: &str) -> Result<Vec<RenCaiYaTask>> {
        let json = self
            .get(
                "/api/ims/imsKcrz/selectCurrentStudentKcrzList",
                &[("imsCourseId", course_id.to_string())],
            )
            .await?;

        let rows = json
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| AppError::Api("博思课程认证接口缺 data 数组".into()))?;

        Ok(rows.iter().filter_map(cert_task_from_row).collect())
    }

    /// 学生视角的课程认证列表（跨课程、分页）
    /// 跨课程「我的认证」列表
    ///
    /// 旧接口 `imsCourseTask/getCourseTasksfromstudent` 已下线（HTTP 200 + 业务码
    /// 500「远程调用查询失败」）。平台现在只提供按课程查询的
    /// `imsKcrz/selectCurrentStudentKcrzList`，所以这里逐门课拉取后在本机聚合：
    /// `keyword` 命中认证名称/课程名称，`status` 是 `user_task_status` 字典值。
    /// 单门课失败不会让整页失败；只有全部课程都失败才报错。
    pub async fn certifications(
        &self,
        keyword: &str,
        status: &str,
        page: u32,
        size: u32,
    ) -> Result<RenCaiYaCertificationPage> {
        let courses = self.courses().await?;
        let mut groups = Vec::with_capacity(courses.len());
        let mut failures = Vec::new();
        for (index, course) in courses.iter().enumerate() {
            if index > 0 {
                // 逐门课串行拉取，留一点间隔，避免看起来像脚本扫号
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            match self.tasks(&course.id).await {
                Ok(list) => groups.push((course.name.clone(), list)),
                Err(e) => failures.push(format!("{}: {e}", course.name)),
            }
        }
        if !courses.is_empty() && groups.is_empty() {
            return Err(AppError::Api(format!(
                "博思认证列表拉取失败: {}",
                failures.first().cloned().unwrap_or_default()
            )));
        }
        if !failures.is_empty() {
            crate::diag::log(
                "rencaiya",
                &format!(
                    "认证聚合有 {} 门课程失败: {}",
                    failures.len(),
                    failures.join("；")
                ),
            );
        }
        Ok(cert_page(groups, keyword, status, page, size))
    }

    /// 认证状态字典（`user_task_status`）
    ///
    /// 状态文案完全由服务端字典决定，不在客户端硬编码：
    /// 网页端自己也是查同一份字典，硬编码会在对方改文案后变成错的。
    pub async fn cert_status_options(&self) -> Result<Vec<RenCaiYaStatusOption>> {
        self.dict_options("user_task_status").await
    }

    /// 认证难度等级字典（`kcrz_difficulty_level`）
    pub async fn cert_level_options(&self) -> Result<Vec<RenCaiYaStatusOption>> {
        self.dict_options("kcrz_difficulty_level").await
    }

    /// 拉一份字典
    ///
    /// 两个筛选下拉用的是同一个接口，只有 `type` 不同；文案以服务端为准，
    /// 对方改字典后客户端不用发版。
    async fn dict_options(&self, kind: &str) -> Result<Vec<RenCaiYaStatusOption>> {
        let path = format!("/api/system/dict/data/type/{kind}");
        let json = self.get(&path, &[]).await?;

        let rows = json
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| AppError::Api(format!("博思字典 {kind} 格式异常")))?;

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let value = str_of(r.get("dictValue")).unwrap_or_default();
            if value.is_empty() {
                continue;
            }
            out.push(RenCaiYaStatusOption {
                value,
                label: str_of(r.get("dictLabel")).unwrap_or_default(),
            });
        }
        Ok(out)
    }

    /// 课程认证目录（平台登记的全部认证，不分页）
    ///
    /// `name` 与 `level` 交给服务端过滤，和 AI 广场右侧列表的请求方式一致。
    pub async fn cert_catalog(
        &self,
        name: &str,
        level: &str,
    ) -> Result<Vec<RenCaiYaCertCatalogItem>> {
        let mut params: Vec<(&str, String)> = Vec::new();
        if !name.is_empty() {
            params.push(("name", name.to_string()));
        }
        if !level.is_empty() {
            params.push(("level", level.to_string()));
        }

        let json = self.get("/api/ims/imsKcrz/listNoPage", &params).await?;
        let rows = json
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| AppError::Api("博思认证目录格式异常".into()))?;

        Ok(rows
            .iter()
            .map(|r| RenCaiYaCertCatalogItem {
                agent_id: num_of(r.get("agentId")).unwrap_or_default(),
                name: str_of(r.get("name")).unwrap_or_default(),
                introduction: str_of(r.get("introduction")).unwrap_or_default(),
                icon: str_of(r.get("agentIcon")).unwrap_or_default(),
            })
            .collect())
    }

    /// 学生视角的作业列表
    ///
    /// 与网页端「学习任务」页同一个接口。`type` 传空才是页面上的完整列表：
    /// 1=作业、4=实验报告、5=项目报告 都属于本场景要处理的任务，3 是测试（另有场景）。
    ///
    /// 网页端对 4/5 并没有 `homeworkStyle` 字段，而是直接当作 `homeworkStyle=1`
    /// （见列表页 `learningTasks/index.vue` 的 `openDetail`），这里按同一口径归一，
    /// 下游就只需要认识 1/2 两种形态。
    pub async fn homeworks(&self, course_id: &str) -> Result<Vec<RenCaiYaHomework>> {
        let json = self
            .get(
                "/api/ims/imsExam/getStudentActivity",
                &[
                    ("courseId", course_id.to_string()),
                    ("activityName", String::new()),
                    ("type", String::new()),
                    ("state", String::new()),
                    ("page", "1".to_string()),
                    ("size", "50".to_string()),
                ],
            )
            .await?;

        let rows = json
            .get("data")
            .and_then(|d| d.get("rows"))
            .and_then(Value::as_array)
            .ok_or_else(|| AppError::Api("博思作业列表缺 data.rows".into()))?;

        let mut out = Vec::new();
        for r in rows {
            if let Some(homework) = homework_from_row(r)? {
                out.push(homework);
            }
        }
        Ok(out)
    }

    /// 主动扫描：逐门课拉作业列表，只保留可作答的作业
    ///
    /// 除待完成 / 打回外，已完成的主观作业也要保留：平台在截止前允许覆盖重交，
    /// 用户需要从汇总页重新生成附件并提交。
    ///
    /// 博思没有「按账号拉全部作业」的接口，只能逐课程调用
    /// `/api/ims/imsExam/getStudentActivity`（见 [`Self::homeworks`]）。
    /// 因此这里**刻意不并发**：课程串行请求、每两次之间加 0.9~1.5 秒抖动，
    /// 让请求节奏接近真人逐门点开课程页，避免触发人机验证。
    ///
    /// 单门课失败写进 failures、不中断整轮；全部课程都失败才算账号级故障。
    pub async fn scan_pending_homeworks(
        &self,
        courses: &[RenCaiYaCourse],
    ) -> Result<(Vec<(RenCaiYaCourse, Vec<RenCaiYaHomework>)>, Vec<String>)> {
        let mut groups = Vec::with_capacity(courses.len());
        let mut failures = Vec::new();
        for (index, course) in courses.iter().enumerate() {
            if index > 0 {
                tokio::time::sleep(request_gap()).await;
            }
            match self.homeworks(&course.id).await {
                Ok(list) => {
                    let pending = list.into_iter().filter(is_pending_solvable).collect();
                    groups.push((course.clone(), pending));
                }
                Err(e) => failures.push(format!("{}: {e}", course.name)),
            }
        }
        if !courses.is_empty() && groups.is_empty() {
            return Err(AppError::Api(format!(
                "博思全部课程作业拉取失败: {}",
                failures.first().cloned().unwrap_or_default()
            )));
        }
        Ok((groups, failures))
    }

    /// 用学习活动 ID 换作业 ID / 学生作业 ID，并带出老师附件
    pub async fn homework_meta(&self, activity_id: i64) -> Result<RenCaiYaHomeworkMeta> {
        let json = self
            .get(
                "/api/ims/homework/getStudentHomeworkDetailByActivityId",
                &[("activityId", activity_id.to_string())],
            )
            .await?;

        let data = json
            .get("data")
            .ok_or_else(|| AppError::Api("博思作业详情缺 data".into()))?;
        let stu = data
            .get("imsStudentHomeworkList")
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .ok_or_else(|| AppError::Api("博思作业详情缺 imsStudentHomeworkList".into()))?;

        let annexes = data
            .get("imsHomeWorkAnnexList")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .map(|a| RenCaiYaHomeworkAnnex {
                        annex_id: str_of(a.get("annexId")).unwrap_or_default(),
                        file_name: str_of(a.get("fileName")).unwrap_or_default(),
                        file_size: str_of(a.get("fileSize")).unwrap_or_default(),
                        annex_url: str_of(a.get("annexUrl")).unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(RenCaiYaHomeworkMeta {
            homework_id: str_of(data.get("homeworkId"))
                .ok_or_else(|| AppError::Api("博思作业详情缺少 homeworkId".into()))?,
            stu_homework_id: str_of(stu.get("stuHomeworkId"))
                .ok_or_else(|| AppError::Api("博思作业详情缺少 stuHomeworkId".into()))?,
            name: str_of(data.get("homeworkName")).unwrap_or_default(),
            submit_time: str_of(data.get("submitTime")),
            // 实验报告/项目报告的详情可能不带 homeworkStyle，与列表页一致按主观作业处理：
            // 只有明确写了 2 才是逐题作答的客观卷
            homework_style: str_of(data.get("homeworkStyle")).unwrap_or_else(|| "1".to_string()),
            homework_type: str_of(data.get("homeworkType")).unwrap_or_default(),
            annexes,
        })
    }

    /// 取客观作业试卷
    ///
    /// 这是学生点「开始答题」时答题页自己调用的接口，只返回试卷结构、
    /// 不写答题内容；重复调用拿到的是同一份卷子。
    pub async fn start_homework(&self, homework_id: &str) -> Result<Vec<RenCaiYaHomeworkQuestion>> {
        let json = self
            .get(
                "/api/ims/homework/startObjHomework",
                &[("imsHomeworkId", homework_id.to_string())],
            )
            .await?;

        let parts = json
            .get("data")
            .and_then(|d| d.get("imsExamPaperVos"))
            .and_then(Value::as_array)
            .ok_or_else(|| AppError::Api("博思作业试卷缺 imsExamPaperVos".into()))?;

        let mut out = Vec::new();
        for part in parts {
            let Some(list) = part.get("extractQuestionList").and_then(Value::as_array) else {
                continue;
            };
            for q in list {
                let options = q
                    .get("questionOptions")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|o| {
                                Some(RenCaiYaHomeworkOption {
                                    order_num: num_of(o.get("orderNum"))? as i32,
                                    content: html_text(
                                        &str_of(o.get("content")).unwrap_or_default(),
                                    ),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                out.push(RenCaiYaHomeworkQuestion {
                    question_id: num_of(q.get("questionId"))
                        .ok_or_else(|| AppError::Api("博思作业题目缺少 questionId".into()))?,
                    style: num_of(q.get("questionStyle")).unwrap_or(0) as i32,
                    content: html_text(&str_of(q.get("content")).unwrap_or_default()),
                    options,
                });
            }
        }
        Ok(out)
    }

    /// 提交客观作业
    ///
    /// 请求体是学生答题页原样的扁平对象：`{"0": stuHomeworkId, "题目ID": 提交值}`。
    /// 多选的提交值是把各选项 orderNum 直接拼接，这是平台既有约定，不做排序或分隔。
    pub async fn commit_homework(
        &self,
        stu_homework_id: &str,
        answers: &[(i64, String)],
    ) -> Result<Value> {
        let mut body = serde_json::Map::new();
        body.insert("0".to_string(), Value::String(stu_homework_id.to_string()));
        for (qid, value) in answers {
            body.insert(qid.to_string(), Value::String(value.clone()));
        }
        self.post(
            "/api/ims/homework/commitStudentHomework",
            Value::Object(body),
        )
        .await
    }

    /// 下载平台内的一份文件（老师挂的作业附件）
    ///
    /// 网页端走 `POST /api/file/ims/download`，body 是 `{url, name}`，
    /// 其中 `url` 是附件里的 `annexUrl`（形如 `/ims/courses/...pdf`）。
    pub async fn download_annex(&self, annex: &RenCaiYaHomeworkAnnex) -> Result<Vec<u8>> {
        let body = serde_json::json!({
            "url": annex.annex_url,
            "name": annex.file_name,
        });
        self.post_raw("/api/file/ims/download", body).await
    }

    /// 上传学生作业附件
    ///
    /// 网页端：`POST /api/file/ims/uploadWorkAttachment?courseId=<imsCourseId>&flag=1`，
    /// multipart 表单字段名固定为 `file`，回执 `data` 是
    /// `{annexId, name, size, url}`——注意字段名和提交时用的
    /// `{fileName, fileSize, annexUrl}` 不一样，转换要在调用点显式做。
    pub async fn upload_attachment(
        &self,
        course_id: &str,
        file_name: &str,
        bytes: Vec<u8>,
    ) -> Result<RenCaiYaHomeworkAnnex> {
        // 分段必须带 Content-Type：平台按 MultipartFile 取类型，缺了直接回
        // 「content type must not be null」。reqwest 的 Part 默认不带这个头。
        let part = reqwest::multipart::Part::bytes(bytes)
            .file_name(file_name.to_string())
            .mime_str(annex_mime(file_name))
            .map_err(|e| AppError::Api(format!("设置附件类型失败: {e}")))?;
        let form = reqwest::multipart::Form::new().part("file", part);

        let resp = self
            .http
            .post(format!("{BASE}/api/file/ims/uploadWorkAttachment"))
            .header("Authorization", format!("Bearer {}", self.token))
            .query(&[("courseId", course_id), ("flag", "1")])
            .multipart(form)
            .send()
            .await
            .map_err(|e| {
                AppError::Http(format!("博思上传附件失败: {}", error_chain(&e)))
            })?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| AppError::Http(format!("博思上传响应读取失败: {}", error_chain(&e))))?;
        let json: Value = serde_json::from_str(&text).map_err(|e| {
            AppError::Api(format!("博思上传附件返回非 JSON（HTTP {status}）: {e}"))
        })?;
        if json.get("code").and_then(Value::as_i64) != Some(200) {
            let msg = json.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
            return Err(AppError::Api(format!(
                "博思上传附件「{file_name}」失败（HTTP {status}）: {msg}"
            )));
        }

        let data = json
            .get("data")
            .ok_or_else(|| AppError::Api("博思上传附件缺 data".into()))?;
        Ok(RenCaiYaHomeworkAnnex {
            // 上传回执里没有 annexId（实测只有 name/size/url），
            // 记录是提交时才建的；空串表示「还没有」，提交时不要带这个字段
            annex_id: str_of(data.get("annexId")).unwrap_or_default(),
            file_name: str_of(data.get("name")).unwrap_or_else(|| file_name.to_string()),
            file_size: str_of(data.get("size")).unwrap_or_default(),
            annex_url: str_of(data.get("url")).unwrap_or_default(),
        })
    }

    /// 提交主观作业
    ///
    /// 平台的 `commitHomework` 是「query 带活动 ID、body 是裸附件数组」：
    /// 前端 axios 封装的 `joinParamsToUrl=false`，`params` 永远是查询串，
    /// 所以这里既不能把 activityId 塞进 body，也不能把数组包一层对象。
    pub async fn commit_homework_files(
        &self,
        activity_id: i64,
        files: &[RenCaiYaHomeworkAnnex],
    ) -> Result<Value> {
        let body: Vec<Value> = files
            .iter()
            .map(|f| {
                let mut item = serde_json::Map::new();
                // 与网页端一致：annexId 为空时整个字段不出现（undefined 不进 JSON），
                // 新建的附件记录由服务端在提交时创建
                if !f.annex_id.is_empty() {
                    item.insert("annexId".to_string(), Value::String(f.annex_id.clone()));
                }
                item.insert("fileName".to_string(), Value::String(f.file_name.clone()));
                item.insert("fileSize".to_string(), Value::String(f.file_size.clone()));
                item.insert("annexUrl".to_string(), Value::String(f.annex_url.clone()));
                Value::Object(item)
            })
            .collect();

        let resp = self
            .http
            .post(format!("{BASE}/api/ims/homework/commitHomework"))
            .header("Authorization", format!("Bearer {}", self.token))
            .query(&[("activityId", activity_id.to_string())])
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                AppError::Http(format!("博思提交作业失败: {}", error_chain(&e)))
            })?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| AppError::Http(format!("博思提交响应读取失败: {}", error_chain(&e))))?;
        let json: Value = serde_json::from_str(&text).map_err(|e| {
            AppError::Api(format!("博思提交作业返回非 JSON（HTTP {status}）: {e}"))
        })?;
        if json.get("code").and_then(Value::as_i64) != Some(200) {
            let msg = json.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
            return Err(AppError::Api(format!(
                "博思提交作业失败（HTTP {status}）: {msg}"
            )));
        }
        Ok(json)
    }
}

/// 作业附件的 MIME 类型
///
/// 平台接收附件时要求每一段都声明类型（缺了报 `content type must not be null`）。
/// 只覆盖作业里真正会出现的几种，其余按二进制流处理——服务端只校验「非空」，
/// 不按类型拦截。
fn annex_mime(file_name: &str) -> &'static str {
    let ext = file_name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "doc" => "application/msword",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "txt" => "text/plain",
        "csv" => "text/csv",
        "py" => "text/x-python",
        "c" => "text/x-c",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        _ => "application/octet-stream",
    }
}

/// 列表里的一行 → 作业
///
/// 不属于本场景的活动（测试等）返回 `None`；实验报告/项目报告在接口里没有
/// `homeworkStyle`，按网页端口径当作主观作业（1）。
fn homework_from_row(row: &Value) -> Result<Option<RenCaiYaHomework>> {
    let activity_type = str_of(row.get("type")).unwrap_or_default();
    if !matches!(activity_type.as_str(), "1" | "4" | "5") {
        return Ok(None);
    }
    let style = match str_of(row.get("homeworkStyle")) {
        Some(style) => style,
        None if matches!(activity_type.as_str(), "4" | "5") => "1".to_string(),
        None => return Ok(None),
    };
    Ok(Some(RenCaiYaHomework {
        activity_id: num_of(row.get("id"))
            .ok_or_else(|| AppError::Api("博思作业缺少 id".into()))?,
        name: str_of(row.get("activityName")).unwrap_or_default(),
        activity_type,
        state: str_of(row.get("state")).unwrap_or_default(),
        work_status: str_of(row.get("workStatus")).unwrap_or_default(),
        homework_style: style,
        start_time: str_of(row.get("startTime")).unwrap_or_default(),
        end_time: str_of(row.get("endTime")).unwrap_or_default(),
        score: str_of(row.get("score")),
    }))
}

/// 课程认证行 → 课程详情的「任务」卡片
///
/// `maxScore` 平台回的是字符串 `"80.00"`（不是数字），统一解析成 f64；
/// 缺 agentId 的行直接丢掉，前端列表不能出现点不开的空卡片。
fn cert_task_from_row(row: &Value) -> Option<RenCaiYaTask> {
    Some(RenCaiYaTask {
        id: num_of(row.get("agentId"))?,
        name: str_of(row.get("name")).unwrap_or_default(),
        introduction: str_of(row.get("introduction")).unwrap_or_default(),
        passed: row.get("isPassed").and_then(Value::as_bool).unwrap_or(false),
        joined: row.get("isJoined").and_then(Value::as_bool).unwrap_or(false),
        max_score: str_of(row.get("maxScore")).and_then(|value| value.parse::<f64>().ok()),
    })
}

/// 把「课程 → 认证」聚合、筛选、分页成页面
///
/// 新接口只有认证本身的信息：模板名、截止时间、发起人都不再下发，页面对应
/// 字段显示「—」；分数是平台标注的最高分，不是学生本次得分。
fn cert_page(
    groups: Vec<(String, Vec<RenCaiYaTask>)>,
    keyword: &str,
    status: &str,
    page: u32,
    size: u32,
) -> RenCaiYaCertificationPage {
    let needle = keyword.trim().to_lowercase();
    let mut rows: Vec<RenCaiYaCertification> = Vec::new();
    for (course_name, tasks) in groups {
        for task in tasks {
            // user_task_status 字典：1=已完成，0=未完成；认证只有通过/未通过两种终态
            let user_task_status = if task.passed { "1" } else { "0" };
            if !status.is_empty() && status != user_task_status {
                continue;
            }
            if !needle.is_empty()
                && !task.name.to_lowercase().contains(&needle)
                && !course_name.to_lowercase().contains(&needle)
            {
                continue;
            }
            rows.push(RenCaiYaCertification {
                task_id: task.id,
                task_name: task.name,
                course_name: course_name.clone(),
                template_name: String::new(),
                user_end_time: None,
                create_by: String::new(),
                user_task_status: user_task_status.to_string(),
                task_status: if task.passed {
                    "2"
                } else if task.joined {
                    "1"
                } else {
                    "0"
                }
                .to_string(),
                score: task.max_score,
            });
        }
    }
    rows.sort_by(|a, b| {
        a.course_name
            .cmp(&b.course_name)
            .then_with(|| a.task_name.cmp(&b.task_name))
    });
    let total = rows.len() as i64;
    let size = size.max(1) as usize;
    let skip = (page.max(1) as usize - 1) * size;
    let rows = rows.into_iter().skip(skip).take(size).collect();
    RenCaiYaCertificationPage { total, rows }
}

/// 「可作答」的判定，与前端 canSolveHomework 完全一致：
/// 进行中（state=1），且作业形态已知：
/// - 待完成 / 打回（work_status=1/4）：客观卷逐题作答，主观作业交附件；
/// - 已完成（work_status=2）的主观作业：平台在截止前允许覆盖重交，
///   也放进汇总，用户才能重新生成并提交。已完成的客观卷不重做。
pub fn is_pending_solvable(homework: &RenCaiYaHomework) -> bool {
    if !matches!(homework.homework_style.as_str(), "1" | "2") || homework.state != "1" {
        return false;
    }
    match homework.work_status.as_str() {
        "1" | "4" => true,
        "2" => homework.homework_style == "1",
        _ => false,
    }
}

/// 两次作业列表请求之间的等待（0.9~1.5 秒抖动）
///
/// 固定间隔本身就是一种机器特征：秒级抖动比固定 1 秒更接近
/// 「人逐门点开课程」的节奏，同时把单轮扫描控制在可接受的时长内。
fn request_gap() -> Duration {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    Duration::from_millis(900 + u64::from(nanos % 600))
}

/// 签到码固定四位数字：取码和上报共用同一套校验，不把脏数据当码用
fn validate_sign_code(code: &str) -> Result<()> {
    if code.len() != 4 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::Api(format!("博思签到码格式异常: {code}")));
    }
    Ok(())
}

/// 活动行里的四位签到码：平台放在 `imsHomework.remark`，
/// 非四位纯数字一律视为没有码（老师可能给该字段塞别的内容）
fn sign_code_of(row: &Value) -> Option<String> {
    let raw = row
        .get("imsHomework")
        .and_then(|h| h.get("remark"))
        .and_then(Value::as_str)?;
    let code = raw.trim();
    if code.len() == 4 && code.bytes().all(|b| b.is_ascii_digit()) {
        Some(code.to_string())
    } else {
        None
    }
}

/// 服务端时间归一化：行内 `params.systemTime` 是 RFC3339
/// （`2026-12-07T15:11:00.452+08:00`），活动起止是 `YYYY-MM-DD HH:MM:SS`，
/// 统一成后者才能直接比字符串
fn platform_time(raw: &str) -> Option<String> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.naive_local().format("%Y-%m-%d %H:%M:%S").to_string())
}

/// 字段经常以字符串/数字两种形态出现，统一成字符串
fn str_of(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn num_of(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// 题干/选项可能是富文本：先去标签、再把换行压成干净的多行文本
///
/// 保留 `<br>` 与 `</p>` 的换行语义，模型读到的题面才不会被粘成一行。
fn html_text(raw: &str) -> String {
    let normalized = raw
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("</p>", "\n");
    let text = if normalized.contains('<') {
        scraper::Html::parse_fragment(&normalized)
            .root_element()
            .text()
            .collect::<String>()
    } else {
        normalized
    };

    let mut lines = Vec::new();
    for line in text.split('\n') {
        let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            lines.push(collapsed);
        }
    }
    lines.join("\n")
}

/// 选项字母取数组下标：网页端提交时也是用 `questionOptions[字母下标]` 定位
fn letter_of(index: usize) -> char {
    (b'A' + index as u8) as char
}

/// 响应体是不是 JSON（下载接口失败时会回 JSON 而不是文件）
fn looks_like_json(bytes: &[u8]) -> bool {
    let head: &[u8] = &bytes[..bytes.len().min(16)];
    let head = head
        .iter()
        .copied()
        .skip_while(u8::is_ascii_whitespace)
        .collect::<Vec<u8>>();
    matches!(head.first(), Some(b'{') | Some(b'['))
}

/// 单份附件最多拼进题面的字符数：再多就是在拿附件挤掉题目本身
const ANNEX_TEXT_LIMIT: usize = 8000;
/// 全部附件合计上限
const ANNEX_TOTAL_LIMIT: usize = 24000;

/// 把老师附件抽成可读文本
///
/// 只支持真正读得出文字的格式。读不出就报错而不是留空——
/// 附件是这类作业唯一的题目来源，空着交给模型等于让它凭空编要求。
pub fn annex_text(file_name: &str, bytes: &[u8]) -> Result<String> {
    let lower = file_name.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or_default();
    match ext {
        "pdf" => crate::api::doc::pdf_text(bytes),
        "docx" => crate::api::doc::docx_text(bytes),
        "txt" | "md" | "csv" | "py" | "c" | "java" | "json" => {
            Ok(String::from_utf8_lossy(bytes).to_string())
        }
        other => Err(AppError::Api(format!(
            "作业附件「{file_name}」是 {other} 格式，读不出文字内容"
        ))),
    }
}

/// 作业类型的中文名，与网页端同一口径
fn homework_type_label(homework_type: &str) -> &'static str {
    match homework_type {
        "1" => "主观作业",
        "4" => "实验报告",
        _ => "项目报告",
    }
}

/// 主观作业的题面：老师附件原文 + 交付约定
///
/// `materials` 是 (附件名, 抽出的正文)。题面必须自包含——智能体看不到附件原件，
/// 只看到这段文字，所以附件里的表格、步骤、目录结构都要尽量留在正文里。
pub fn subjective_prompt(meta: &RenCaiYaHomeworkMeta, materials: &[(String, String)]) -> String {
    let mut lines = vec![
        format!(
            "【{}】这是一份需要上传文件完成的作业，不是选择题。",
            homework_type_label(&meta.homework_type)
        ),
        format!("作业名称：{}", meta.name),
    ];
    if let Some(deadline) = meta.submit_time.as_deref() {
        lines.push(format!("提交截止：{deadline}"));
    }
    lines.push(String::new());

    let mut budget = ANNEX_TOTAL_LIMIT;
    if materials.is_empty() {
        lines.push("老师没有挂附件，作业名称就是全部要求。".to_string());
    } else {
        for (name, text) in materials {
            if budget == 0 {
                lines.push(format!("（附件「{name}」因篇幅省略）"));
                continue;
            }
            let cap = ANNEX_TEXT_LIMIT.min(budget);
            let body: String = text.chars().take(cap).collect();
            budget -= body.chars().count();
            lines.push(format!("老师附件《{name}》原文："));
            lines.push(body);
            if text.chars().count() > cap {
                lines.push("（附件过长，以上为节选）".to_string());
            }
            lines.push(String::new());
        }
    }

    lines.push("交付要求：".to_string());
    lines.push(
        "1. 先用 write_file 逐个写出完整、可直接运行的代码文件，文件名保持题目要求的结构；\
         每个文件单独调用一次，不要把所有代码塞进一个 main.py。"
            .to_string(),
    );
    lines.push(
        "2. 再用 run_python 真实运行入口脚本：file_name 与入口文件同名、code 传该入口文件的\
         完整源码，保留真实 stdout；运行报错就修到能跑通。"
            .to_string(),
    );
    lines.push(
        "3. 再用 code_shot 生成代码截图和终端运行结果截图，两张都要用，不能只截代码。"
            .to_string(),
    );
    lines.push(
        "4. 再用 markdown_to_docx 写一份完整报告：需求理解、整体设计、关键实现、\
         运行步骤与结果分析，正文不少于 800 字；用 ![说明](图片绝对路径) 把两张截图插进正文。"
            .to_string(),
    );
    lines.push(
        "5. 附件里没有写到的细节按课程常规做法补全，但不要编造附件根本不存在的要求。"
            .to_string(),
    );
    lines.join("\n")
}

/// 作业题面拼装：与学习通题面同一套格式，模型不需要额外的题型说明
pub fn homework_prompt(q: &RenCaiYaHomeworkQuestion) -> String {
    let kind = match q.style {
        2 => "单选题",
        3 => "多选题",
        4 => "判断题",
        _ => "题目",
    };
    let mut lines = vec![format!("【{kind}】{}", q.content)];
    if !q.options.is_empty() {
        lines.push("选项：".to_string());
        for (i, o) in q.options.iter().enumerate() {
            lines.push(format!("{}. {}", letter_of(i), o.content));
        }
    }
    lines.join("\n")
}

/// 把模型输出映射成平台提交值
///
/// 值是选项的 `orderNum`（不是字母）：平台的选项数组并不是按 orderNum 排序的，
/// 字母必须先在数组里定位，再取该选项自己的 orderNum。
pub fn map_homework_answer(
    q: &RenCaiYaHomeworkQuestion,
    raw: &str,
) -> Result<RenCaiYaHomeworkAnswer> {
    if q.style != 2 && q.style != 3 && q.style != 4 {
        return Err(AppError::Api(format!(
            "作业题目 {} 的题型 {} 暂不支持自动作答",
            q.question_id, q.style
        )));
    }

    let mut letters: Vec<char> = raw
        .to_uppercase()
        .chars()
        .filter(|c| ('A'..='Z').contains(c))
        .collect();
    letters.sort_unstable();
    letters.dedup();

    let Some(first) = letters.first() else {
        return Err(AppError::Api(format!(
            "AI 对题目 {} 未输出选项字母: {raw:?}",
            q.question_id
        )));
    };
    // 单选/判断只取第一个字母：模型偶尔会多回一句解释，取首字母比报错更稳
    if q.style == 2 || q.style == 4 {
        letters = vec![*first];
    }

    let mut picked = Vec::with_capacity(letters.len());
    let mut values = Vec::with_capacity(letters.len());
    for letter in &letters {
        let index = (*letter as u8 - b'A') as usize;
        let option = q.options.get(index).ok_or_else(|| {
            AppError::Api(format!(
                "题目 {} 的答案 {letter} 超出选项数量 {}",
                q.question_id,
                q.options.len()
            ))
        })?;
        picked.push(option.content.clone());
        values.push(option.order_num.to_string());
    }

    Ok(RenCaiYaHomeworkAnswer {
        question_id: q.question_id,
        style: q.style,
        content: q.content.clone(),
        options: q.options.clone(),
        letters: letters.iter().collect(),
        value: values.join(""),
        picked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 签到码边界：取码与上报都只接受四位纯数字
    #[test]
    fn sign_code_must_be_four_digits() {
        assert!(validate_sign_code("1234").is_ok());
        assert!(validate_sign_code("123").is_err());
        assert!(validate_sign_code("12a4").is_err());
        assert!(validate_sign_code("").is_err());
    }

    /// 活动列表行是唯一取码来源：码在 `imsHomework.remark`，
    /// 服务端时间要和 `YYYY-MM-DD HH:MM:SS` 归一化后才能和起止时间比
    #[test]
    fn activity_row_yields_code_and_server_time() {
        let row = serde_json::json!({
            "activityId": 87733,
            "activityName": "点名_26-12-07_14:50",
            "activityStatus": "1",
            "activityType": "2",
            "startTime": "2026-12-07 14:50:42",
            "endTime": "2026-12-07 14:53:42",
            "imsHomework": { "remark": "7598" },
            "params": {
                "systemTime": "2026-12-07T14:51:00.452+08:00",
                "imsSignIn": { "status": "4" }
            }
        });

        assert_eq!(sign_code_of(&row).as_deref(), Some("7598"));
        assert_eq!(
            platform_time("2026-12-07T14:51:00.452+08:00").as_deref(),
            Some("2026-12-07 14:51:00")
        );

        let dirty = serde_json::json!({ "imsHomework": { "remark": "12a4" } });
        assert_eq!(sign_code_of(&dirty), None);
        assert_eq!(platform_time(""), None);
    }

    /// 人才呀题面 prompt 的锚点：改造后仍由队列拼装、逐字不变
    #[test]
    fn homework_prompt_stable() {
        let question = RenCaiYaHomeworkQuestion {
            question_id: 1,
            style: 2,
            content: "1+1=?".into(),
            options: vec![
                RenCaiYaHomeworkOption {
                    order_num: 1,
                    content: "2".into(),
                },
                RenCaiYaHomeworkOption {
                    order_num: 2,
                    content: "3".into(),
                },
            ],
        };
        assert_eq!(
            homework_prompt(&question),
            "【单选题】1+1=?\n选项：\nA. 2\nB. 3"
        );
    }

    /// 学习任务列表的三种类型：作业按 homeworkStyle 分形态，
    /// 实验报告/项目报告没有该字段，但同样属于本场景
    #[test]
    fn homework_rows_normalize_report_types() {
        let objective = homework_from_row(&serde_json::json!({
            "id": "80326", "type": "1", "activityName": "第2次作业",
            "state": "1", "workStatus": "1", "homeworkStyle": "2"
        }))
        .unwrap()
        .expect("客观作业应保留");
        assert_eq!(objective.homework_style, "2");
        assert_eq!(objective.activity_type, "1");

        let subjective = homework_from_row(&serde_json::json!({
            "id": "85540", "type": "1", "activityName": "阶段作业",
            "state": "1", "workStatus": "1", "homeworkStyle": "1"
        }))
        .unwrap()
        .expect("主观作业应保留");
        assert_eq!(subjective.homework_style, "1");

        let report = homework_from_row(&serde_json::json!({
            "id": "90001", "type": "4", "activityName": "实验报告",
            "state": "1", "workStatus": "1"
        }))
        .unwrap()
        .expect("实验报告应保留");
        assert_eq!(
            report.homework_style, "1",
            "实验报告没有 homeworkStyle，按主观作业处理"
        );

        let project = homework_from_row(&serde_json::json!({
            "id": "90002", "type": "5", "activityName": "项目报告",
            "state": "1", "workStatus": "1"
        }))
        .unwrap()
        .expect("项目报告应保留");
        assert_eq!(project.homework_style, "1");

        // 测试属于别的场景，不进作业汇总
        assert!(
            homework_from_row(&serde_json::json!({
                "id": "70001", "type": "3", "activityName": "单元测试",
                "state": "1", "workStatus": "1", "homeworkStyle": "2"
            }))
            .unwrap()
            .is_none()
        );
    }

    /// 主观作业与客观作业共用同一套「可提交」口径
    #[test]
    fn pending_solvable_covers_subjective() {
        let make = |style: &str, state: &str, work: &str| RenCaiYaHomework {
            activity_id: 1,
            name: "x".into(),
            activity_type: "1".into(),
            state: state.into(),
            work_status: work.into(),
            homework_style: style.into(),
            start_time: String::new(),
            end_time: String::new(),
            score: None,
        };
        assert!(is_pending_solvable(&make("1", "1", "1")));
        assert!(is_pending_solvable(&make("2", "1", "4")));
        // 已完成的主观作业允许在截止前覆盖重交，要进汇总
        assert!(
            is_pending_solvable(&make("1", "1", "2")),
            "已完成的主观作业应可重新提交"
        );
        // 已完成的客观卷不重做
        assert!(
            !is_pending_solvable(&make("2", "1", "2")),
            "客观卷交过就算完成，不自动重做"
        );
        assert!(
            !is_pending_solvable(&make("1", "2", "1")),
            "已结束的作业不能再交"
        );
        assert!(
            !is_pending_solvable(&make("3", "1", "1")),
            "未知形态不能硬作答"
        );
    }

    /// 课程认证行要能正确映射「通过/参加/最高分」，maxScore 是字符串
    #[test]
    fn cert_task_from_row_parses_flags_and_score() {
        let task = cert_task_from_row(&serde_json::json!({
            "agentId": 222,
            "name": "Python Web应用开发课程认证-中",
            "introduction": "考查 Flask/Django",
            "isJoined": true,
            "isPassed": true,
            "maxScore": "80.00"
        }))
        .expect("正常行应能解析");
        assert_eq!(task.id, 222);
        assert!(task.passed && task.joined);
        assert_eq!(task.max_score, Some(80.0));

        let joined_only = cert_task_from_row(&serde_json::json!({
            "agentId": 223,
            "name": "未通过",
            "isJoined": true,
            "isPassed": false
        }))
        .unwrap();
        assert!(!joined_only.passed && joined_only.joined);

        // 缺 agentId 的行不能变成点不开的空卡片
        assert!(cert_task_from_row(&serde_json::json!({ "name": "坏数据" })).is_none());
    }

    /// 跨课程聚合：关键词/状态筛选与分页都在本机做完
    #[test]
    fn cert_page_filters_and_paginates() {
        let groups = vec![
            (
                "Python Web应用开发".to_string(),
                vec![
                    RenCaiYaTask {
                        id: 1,
                        name: "Python Web认证-中".into(),
                        introduction: String::new(),
                        passed: true,
                        joined: true,
                        max_score: Some(80.0),
                    },
                    RenCaiYaTask {
                        id: 2,
                        name: "Python Web认证-高".into(),
                        introduction: String::new(),
                        passed: false,
                        joined: true,
                        max_score: Some(90.0),
                    },
                ],
            ),
            (
                "神经网络与深度学习".to_string(),
                vec![RenCaiYaTask {
                    id: 3,
                    name: "深度学习认证".into(),
                    introduction: String::new(),
                    passed: false,
                    joined: false,
                    max_score: Some(100.0),
                }],
            ),
        ];

        // 不带筛选：按课程名、认证名排序（ASCII 课程名排在中文前面）
        let all = cert_page(groups.clone(), "", "", 1, 20);
        assert_eq!(all.total, 3);
        assert_eq!(all.rows[0].course_name, "Python Web应用开发");
        assert_eq!(all.rows[0].task_name, "Python Web认证-中");

        // 关键词命中课程名
        let web = cert_page(groups.clone(), "python web", "", 1, 20);
        assert_eq!(web.total, 2);

        // 状态筛选：1=已完成（通过）
        let passed = cert_page(groups.clone(), "", "1", 1, 20);
        assert_eq!(passed.total, 1);
        assert_eq!(passed.rows[0].task_id, 1);

        // 分页
        let page2 = cert_page(groups, "", "", 2, 1);
        assert_eq!(page2.total, 3);
        assert_eq!(page2.rows.len(), 1);
    }

    /// 题面必须带上附件原文和两件套要求，模型才知道要交什么
    #[test]
    fn subjective_prompt_carries_annex_and_requirements() {
        let meta = RenCaiYaHomeworkMeta {
            homework_id: "17205".into(),
            stu_homework_id: "850393".into(),
            name: "阶段作业：基于知识图谱的古诗词问答系统".into(),
            submit_time: Some("2026-12-02 16:23:09".into()),
            homework_style: "1".into(),
            homework_type: "4".into(),
            annexes: Vec::new(),
        };
        let prompt = subjective_prompt(&meta, &[("要求.pdf".into(), "构建知识图谱".into())]);
        assert!(prompt.contains("实验报告"), "{prompt}");
        assert!(prompt.contains("构建知识图谱"), "附件原文必须进题面");
        assert!(prompt.contains("write_file"), "要说明怎么产出代码");
        assert!(prompt.contains("run_python"), "要说明运行结果从哪来");
        assert!(prompt.contains("code_shot"), "要说明怎么出运行截图");
        assert!(prompt.contains("运行结果"), "报告必须包含运行结果截图");
        assert!(prompt.contains("markdown_to_docx"), "要说明怎么产出报告");
    }

    /// 读不出文字的格式直接报错，不能当成「没有要求」继续编
    #[test]
    fn annex_text_rejects_unknown_format() {
        let err = annex_text("课件.pptx", b"PK").unwrap_err().to_string();
        assert!(err.contains("pptx"), "{err}");
    }

    /// 上传分段必须带 Content-Type，否则平台回「content type must not be null」
    #[test]
    fn annex_mime_covers_report_and_code() {
        assert!(
            annex_mime("阶段作业-报告.docx").starts_with("application/vnd.openxml"),
            "docx 要有 OOXML 类型"
        );
        assert_eq!(annex_mime("阶段作业-代码.zip"), "application/zip");
        assert_eq!(annex_mime("main.PY"), "text/x-python", "扩展名大小写不影响");
        assert_eq!(
            annex_mime("noext"),
            "application/octet-stream",
            "未知类型也要给一个非空类型"
        );
    }
}
