use crate::api::client::{ChaoxingClient, origin_of, retry_transient};
use crate::api::study;
use crate::diag;
use crate::error::{AppError, Result};
use crate::models::{CompleteVideoOutcome, Course, ReportChannel, StudyLimit};
use serde_json::Value;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 官方默认上报心跳间隔（秒）。卡片 `defaults.reportTimeInterval` 缺失时用它。
///
/// 这是**墙钟**节奏：实测（2026-11-04）服务端只接受「进度增量 ≤ 距上次上报的真实流逝时间」
/// 的写入，快于真实时间一律 200 但不落库。
const DEFAULT_REPORT_INTERVAL_SECS: i64 = 60;

/// 心跳余量的下限（毫秒）
///
/// 固定 1 秒余量会让 `gap` 呈现「60 秒 + 恒定 1 秒」的机械节拍；
/// 官方播放器的间隔是浮动的，这里改成 1~4 秒伪随机。
const TICK_MARGIN_MIN_MS: u64 = 1_000;

/// 心跳余量的上限（毫秒）
const TICK_MARGIN_MAX_MS: u64 = 4_000;

/// 单条心跳的最大尝试次数
///
/// 挂后台切网、息屏解冻时，已经建立的 TCP 连接会被本地协议栈直接中止
/// （Windows WSAECONNABORTED 10053 / Android ECONNABORTED 103）。
/// 这类失败与参数、身份无关，换一条新连接重发就能成功。
/// 业务错误（403、风控页、参数错误）不在此重发。
/// 每次重发前的等待由错误类型决定（连接作废立即重发、连不上等 2/5/10 秒）。
const TICK_SEND_ATTEMPTS: u32 = 4;

/// 一条心跳从开始到放弃的总时间预算
///
/// 只限次数是不够的：后台唤醒窗口通常只有 10~30 秒，若单次心跳最长 10 秒、
/// 还重试 4 次，链尾几次必然在窗口外（半冻结状态）白跑。整条链 12 秒收敛，
/// 超了就交回队列——队列会保留进度、等下一轮继续，代价只是晚一分钟。
const TICK_RETRY_BUDGET: Duration = Duration::from_secs(12);

/// 本次心跳的额外等待毫秒数（1~4 秒）
///
/// 项目没有随机数依赖，用系统时钟的纳秒位做抖源：对「间隔别太整齐」这个
/// 目的足够，且不引入新 crate。
fn tick_margin_ms() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    TICK_MARGIN_MIN_MS + nanos % (TICK_MARGIN_MAX_MS - TICK_MARGIN_MIN_MS)
}

/// 上报完毕后回拉卡片的轮数。`/knowledge/cards` 存在跨节点读抖动
/// （实测同一 Cookie 连读得到 169000 / 109000 / 109000 / 169000），单次读数不可信。
const VERIFY_ROUNDS: usize = 5;

/// 相邻两次校验读数的间隔
const VERIFY_GAP_MS: u64 = 6_000;

/// 卡片 playTime 与片尾的允许误差（秒）
///
/// 卡片读数会在节点间抖动几十秒，但「满时长」这个判断只需要近似，
/// 5 秒足够严：真正的软风控是时长早就堆满、`isPassed` 一直不置位。
const SOFT_BLOCK_TOLERANCE_SECS: i64 = 5;

/// 人脸抽检不再直接报错：只要卡片是人脸页，或上报被带人脸特征的 403 拦下，
/// 就把「需要人脸」带回前端，由应用内拍照 + 官方接口完成后再重新上报。
///
/// `resume_from`：断点续传的起始秒数（来自本地队列缓存），与卡片里的 `playTime` 取较大值。
/// `restart_from_zero`：软风控重看——忽略卡片 `playTime` 与本地断点，从 0 秒重新播放。
/// `speed`：播放倍速（1.0 / 1.5 / 2.0），只作用于进度增量，不改心跳间隔。
/// `on_tick`：每次上报成功后回调 `(已上报秒数, 总时长, 心跳间隔)`，
/// 除刷新内存状态与落盘外，还要把间隔带回去——悬浮窗的「信任窗口」按它算。
/// `should_stop`：每次心跳间隙检查一次，命中就收尾并返回当前进度（停止按钮用）。
#[allow(clippy::too_many_arguments)]
pub async fn complete_one(
    client: &ChaoxingClient,
    fid: &str,
    user_id: &str,
    course: &Course,
    chapter_id: i64,
    card_index: usize,
    object_id: &str,
    resume_from: i64,
    restart_from_zero: bool,
    speed: f64,
    channel: ReportChannel,
    on_tick: impl Fn(i64, i64, i64),
    should_stop: impl Fn() -> bool,
) -> Result<CompleteVideoOutcome> {
    let html = match study::fetch_card_html(client, course, chapter_id, card_index).await {
        Ok(v) => v,
        Err(AppError::Captcha(url)) => {
            return Ok(CompleteVideoOutcome {
                object_id: object_id.to_string(),
                ticks: 0,
                duration: 0,
                is_passed: false,
                captcha_url: Some(url),
                face_required: false,
                face_reason: None,
                limit: None,
                rest_seconds: None,
                soft_blocked: false,
                last_response: None,
            });
        }
        Err(e) => return Err(e),
    };
    // 官方在需要人脸时直接返回人脸采集页，里面没有 AttachmentSetting
    if study::card_requires_face(&html) {
        return Ok(face_outcome(
            object_id,
            0,
            0,
            "该卡片要求人脸识别，请先在应用内完成官方人脸采集",
        ));
    }
    let setting = study::extract_attachment_setting(&html)?;
    let attachment = find_attachment(&setting, object_id)
        .ok_or_else(|| AppError::Api(format!("卡片里找不到 objectid={object_id} 的附件")))?;

    // 已经通过就不重复上报（覆盖已有完成记录是多余且危险的）
    if is_passed(attachment) {
        return Ok(CompleteVideoOutcome {
            object_id: object_id.to_string(),
            ticks: 0,
            duration: attachment
                .get("attDuration")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            is_passed: true,
            captcha_url: None,
            face_required: false,
            face_reason: None,
            limit: None,
            rest_seconds: None,
            soft_blocked: false,
            last_response: None,
        });
    }

    // 弹题不拦截：本实验就是要验证「弹题未作答是否会影响 isPassed」，
    // 服务端若只按学时判定，这里无需任何作答即可通过。

    let job_id = attachment_job_id(attachment)
        .ok_or_else(|| AppError::Api(format!("视频 {object_id} 缺少 jobid，无法上报")))?;
    let other_info = attachment
        .get("otherInfo")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::Api(format!("视频 {object_id} 缺少 otherInfo，无法上报")))?;
    // 观看比例必须两位小数（0.9 要发 "0.90"），传 0 或缺省会 203「参数校验失败」
    let rt = attachment
        .pointer("/property/rt")
        .and_then(value_as_f64)
        .filter(|v| *v > 0.0)
        .unwrap_or(0.90);
    let att_duration_enc = attachment
        .get("attDurationEnc")
        .and_then(Value::as_str)
        .unwrap_or("");
    // 抓拍签名随卡片下发，官方播放器原样回传；传空串会被当作「没做抓拍」
    let face_enc = attachment
        .get("videoFaceCaptureEnc")
        .and_then(Value::as_str)
        .unwrap_or("");

    // 上报主机与心跳节奏都取卡片 defaults：官方播放器用的就是这两个字段
    let report_base = setting
        .pointer("/defaults/reportUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::Api("卡片缺少 defaults.reportUrl，无法上报".into()))?
        .trim_end_matches('/')
        .to_string();
    let interval = setting
        .pointer("/defaults/reportTimeInterval")
        .and_then(value_as_i64)
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_REPORT_INTERVAL_SECS);

    // dtoken 与时长必须来自 status，SSR 里的 attDuration 只是展示值
    let status = fetch_status(client, fid, object_id).await?;
    let dtoken = status
        .get("dtoken")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::Api(format!("status 未返回 dtoken（视频 {object_id}）")))?
        .to_string();
    let duration = status
        .get("duration")
        .and_then(Value::as_i64)
        .filter(|d| *d > 0)
        .ok_or_else(|| AppError::Api(format!("status 未返回有效 duration（视频 {object_id}）")))?;

    // 卡片里记录的进度（秒），服务端口径
    let recorded_secs = attachment
        .get("playTime")
        .and_then(value_as_i64)
        .unwrap_or(0)
        / 1000;

    // 断点：卡片记录的进度与本地缓存取较大值，避免重复从旧位置重走。
    // 软风控重看是例外：此时卡片与本地都是满进度，必须显式从 0 起。
    let start = if restart_from_zero {
        0
    } else {
        recorded_secs.max(resume_from).clamp(0, duration)
    };

    // 诊断：卡片进度（服务端口径）与本地断点谁更大，从这里能直接看出来
    diag::log(
        "video",
        &format!(
            "开始 object={object_id} 通道={channel:?} 卡片={recorded_secs}s 本地={resume_from}s 起点={start}s 时长={duration}s 间隔={interval}s 重看={restart_from_zero} 倍速={speed} report={report_base}"
        ),
    );

    // 真实节奏：每 interval 秒发一条心跳，进度在该条心跳里前进。
    // 实测服务端只接受「进度增量 ≤ 距上次上报的真实流逝时间」的写入，
    // 所以 1.0 倍速时等待时长必须 >= 进度增量；倍速则是把增量本身放大，
    // 间隔仍按服务端下发的 reportTimeInterval，不制造「心跳过密」的特征。
    let mut ticks = 0usize;
    // 两值都由循环内首次上报赋值，循环至少执行一次
    let mut last_body: String;
    let mut passed_by_response = false;
    // 平台下发的上限：一旦置位就不再继续上报，交给队列决定停课还是换视频
    let mut limit: Option<StudyLimit> = None;
    // 服务端拒绝 playingTime=0（传 0 返回 9011），第一个点至少从 1 秒起
    let mut position = start.max(1).min(duration);
    // 诊断：上一次上报发出的墙钟时间。被系统冻结时这个差值会突然变成几十分钟，
    // 是判断「进程被挂起」还是「正常心跳」的唯一可靠依据。
    let mut last_report_ms = diag::now_ms();

    loop {
        let isdrag = if ticks == 0 { 3 } else { 0 };
        let sent_at = diag::now_ms();
        let gap_ms = sent_at - last_report_ms;
        // 传输层中断（切网、冻结解冻）只丢这一条心跳：原地换新连接重发。
        // 重发会重新拼 URL，`_t` 取当次发送的真实毫秒，不会带旧时间戳。
        let result = retry_transient(TICK_SEND_ATTEMPTS, TICK_RETRY_BUDGET, || {
            report_tick(
                client,
                &report_base,
                &dtoken,
                course.class_id,
                course.course_id,
                user_id,
                &job_id,
                object_id,
                other_info,
                rt,
                face_enc,
                att_duration_enc,
                duration,
                position,
                isdrag,
                channel,
            )
        })
        .await;
        match result {
            Ok(body) => {
                diag::log(
                    "tick",
                    &format!(
                        "object={object_id} ch={channel:?} pos={position}s drag={isdrag} gap={gap_ms}ms resp={}",
                        truncate(&body)
                    ),
                );
                match parse_verdict(&body) {
                    ReportVerdict::Passed => passed_by_response = true,
                    ReportVerdict::Limit(kind) => limit = Some(kind),
                    ReportVerdict::Continue => {}
                    // 200 不等于成功：回执不是心跳格式，说明服务端根本没接受这次上报
                    // （被踢登录拿到登录页、被风控返回 {"status":false} 等）。
                    // 直接失败并保留原文，交回用户处理；绝不原地继续堆进度。
                    ReportVerdict::Rejected(raw) => {
                        diag::log(
                            "tick-reject",
                            &format!("object={object_id} pos={position}s resp={raw}"),
                        );
                        return Err(AppError::Api(format!(
                            "服务端拒绝心跳（回执不含 isPassed）：{raw}"
                        )));
                    }
                }
                last_body = body;
            }
            // 403 有两种完全不同的含义，必须先分清，不能一律当失败：
            // 1. code=20 + [restTime:N]：平台强制休息，休息期间不计学时，到点后原视频继续；
            // 2. 正文带人脸特征：必须走官方人脸采集。
            // 其他 403（参数错误等）原样抛出，不做任何降级。
            Err(AppError::Http(msg)) if msg.contains("HTTP 403") => {
                diag::log(
                    "tick-403",
                    &format!(
                        "object={object_id} pos={position}s gap={gap_ms}ms err={}",
                        truncate(&msg)
                    ),
                );
                if let Some(secs) = rest_seconds(&msg) {
                    return Ok(CompleteVideoOutcome {
                        object_id: object_id.to_string(),
                        ticks: ticks + 1,
                        duration,
                        is_passed: false,
                        captcha_url: None,
                        face_required: false,
                        face_reason: None,
                        limit: None,
                        rest_seconds: Some(secs),
                        soft_blocked: false,
                        last_response: Some(truncate(&msg)),
                    });
                }
                if face_in_body(&msg) {
                    return Ok(face_outcome(
                        object_id,
                        ticks + 1,
                        duration,
                        "上报被学习通要求人脸识别（403），请先在应用内完成官方人脸采集",
                    ));
                }
                return Err(AppError::Http(msg));
            }
            Err(e) => {
                diag::log(
                    "tick-err",
                    &format!("object={object_id} pos={position}s gap={gap_ms}ms err={e}"),
                );
                return Err(e);
            }
        }
        last_report_ms = sent_at;
        ticks += 1;
        on_tick(position, duration, interval);

        // 回执说通过、平台说触顶、或已到片尾，都不应再发心跳
        if passed_by_response || limit.is_some() || position >= duration {
            break;
        }
        // 心跳等待按墙钟记账：进程被厂商 freezer 冻结时 tokio 的单调时钟会停走，
        // 用「睡够多少秒」推进会白白丢掉冻结期间的真实时间。这里改成盯墙钟，
        // 解冻后一次就把被冻住的这段补回来，进度与服务端认可的上界保持一致。
        let due_ms = (interval as u64) * 1000 + tick_margin_ms();
        loop {
            if should_stop() {
                break;
            }
            if (diag::now_ms() - last_report_ms) as u64 >= due_ms {
                break;
            }
            // 1 秒粒度切片：停止按钮最迟 1 秒生效；解冻后第一片就能发现已超时
            tokio::time::sleep(std::time::Duration::from_millis(1_000)).await;
        }
        if should_stop() {
            // 停止前补一次 isdrag=2（暂停）事件：官方播放器按暂停就会发这一条。
            // 失败只记日志——已上报的学时不会因为一个暂停事件丢失，
            // 不能为了这个可选事件把整段进度当失败抛出去。
            let pause = report_tick(
                client,
                &report_base,
                &dtoken,
                course.class_id,
                course.course_id,
                user_id,
                &job_id,
                object_id,
                other_info,
                rt,
                face_enc,
                att_duration_enc,
                duration,
                position,
                2,
                channel,
            )
            .await;
            match pause {
                Ok(_) => diag::log(
                    "pause",
                    &format!("object={object_id} pos={position}s 用户停止，已发送暂停事件"),
                ),
                Err(e) => diag::log(
                    "pause",
                    &format!("object={object_id} pos={position}s 暂停事件发送失败 err={e}"),
                ),
            }
            break;
        }
        // 进度增量以真实流逝秒数为基准；倍速只放大这个增量，不改心跳间隔。
        // 1.0 时与改造前完全一致；1.5/2.0 靠「同样的墙钟间隔、更快的 pos 增长」实现。
        let elapsed_secs = ((diag::now_ms() - last_report_ms) / 1000).max(1);
        let step = ((elapsed_secs as f64) * speed).floor() as i64;
        let step = step.clamp(1, duration - position);
        position = (position + step).min(duration);
        // 只有真实流逝超过间隔才算「解冻补齐」；倍速放大属于正常节奏，不在此列
        if elapsed_secs > interval {
            diag::log(
                "catchup",
                &format!(
                    "object={object_id} 解冻补齐 step={step}s 流逝={elapsed_secs}s pos={position}s"
                ),
            );
        }
    }

    // 唯一可信的完成判定：重新拉 SSR 看 isPassed。
    // 卡片读数会在节点间抖动（返回旧快照），所以连读多轮，任一轮读到 true 即判定通过。
    let mut passed = false;
    // 服务端读到的最大进度：软风控判定要用「时长是否已经堆满」
    let mut card_secs_max = 0i64;
    for round in 0..VERIFY_ROUNDS {
        // 用户点了停止：不再等校验轮次，直接按「未确认通过」返回，由队列保留进度
        if should_stop() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(VERIFY_GAP_MS)).await;
        let html = match study::fetch_card_html(client, course, chapter_id, card_index).await {
            Ok(v) => v,
            Err(AppError::Captcha(url)) => {
                return Ok(CompleteVideoOutcome {
                    object_id: object_id.to_string(),
                    ticks,
                    duration,
                    is_passed: false,
                    captcha_url: Some(url),
                    face_required: false,
                    face_reason: None,
                    limit,
                    rest_seconds: None,
                    soft_blocked: false,
                    last_response: Some(truncate(&last_body)),
                });
            }
            Err(e) => return Err(e),
        };
        // 上报完后卡片仍未解锁：说明服务端还挂着人脸，交给前端去拍照
        if study::card_requires_face(&html) {
            return Ok(face_outcome(
                object_id,
                ticks,
                duration,
                "上报后卡片仍要求人脸识别，请先在应用内完成官方人脸采集",
            ));
        }
        let setting = study::extract_attachment_setting(&html)?;
        let attachment = find_attachment(&setting, object_id);
        let card_secs = attachment
            .and_then(|a| a.get("playTime"))
            .and_then(value_as_i64)
            .unwrap_or(0)
            / 1000;
        let card_passed = attachment.map(is_passed).unwrap_or(false);
        card_secs_max = card_secs_max.max(card_secs);
        // 诊断：每一轮读到的服务端进度都记下来，用来区分「真回退」和「旧快照抖动」
        diag::log(
            "verify",
            &format!("object={object_id} round={round} 卡片={card_secs}s passed={card_passed}"),
        );
        if card_passed {
            passed = true;
            break;
        }
    }

    // 软风控判定：时长已经堆满、但仍未通过，且没有任何可解释的原因。
    // 限流 / 强制休息 / 人脸 / 验证码在 complete_one 里都是提前 return，走不到这里；
    // 所以这里只需要排除 limit，剩下的就只能是「系统认时长但不给任务点」。
    let soft_blocked =
        !passed && limit.is_none() && card_secs_max >= duration - SOFT_BLOCK_TOLERANCE_SECS;
    if soft_blocked {
        diag::log(
            "soft-block",
            &format!(
                "object={object_id} 卡片={card_secs_max}s/时长={duration}s 未通过，判定系统软风控"
            ),
        );
    }

    diag::log(
        "video",
        &format!(
            "结束 object={object_id} ticks={ticks} passed={passed} soft_blocked={soft_blocked} last={}",
            truncate(&last_body)
        ),
    );

    Ok(CompleteVideoOutcome {
        object_id: object_id.to_string(),
        ticks,
        duration,
        is_passed: passed,
        captcha_url: None,
        face_required: false,
        face_reason: None,
        limit,
        rest_seconds: None,
        soft_blocked,
        last_response: if passed {
            None
        } else {
            Some(truncate(&last_body))
        },
    })
}

/// 构造「需要人脸」的完成结果
fn face_outcome(
    object_id: &str,
    ticks: usize,
    duration: i64,
    reason: &str,
) -> CompleteVideoOutcome {
    CompleteVideoOutcome {
        object_id: object_id.to_string(),
        ticks,
        duration,
        is_passed: false,
        captcha_url: None,
        face_required: true,
        face_reason: Some(reason.to_string()),
        limit: None,
        rest_seconds: None,
        soft_blocked: false,
        last_response: None,
    }
}

/// 403 正文是否表示「需要人脸」
///
/// 不能用裸的 "face"：之前那次参数错误 403 的图片文件名里就有 "face" 子串。
/// 只认中文「人脸」或官方人脸页/上报字段的完整标记。
fn face_in_body(body: &str) -> bool {
    body.contains("人脸")
        || body.contains("clientvideofacecollect")
        || body.contains("videoFaceCapture")
}

/// 诊断用：截断服务端返回，避免把整页配置塞进界面
fn truncate(s: &str) -> String {
    s.chars().take(400).collect()
}

/// /ananas/status 取播放票据与时长
async fn fetch_status(client: &ChaoxingClient, fid: &str, object_id: &str) -> Result<Value> {
    let url = format!(
        "https://mooc1-api.chaoxing.com/ananas/status/{object_id}?k={fid}&flag=normal&_dc={}",
        now_ms()
    );
    let text = client.get(&url).await?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Api(format!("status 响应不是 JSON: {e}")))?;
    if let Some(status) = json.get("status").and_then(Value::as_str) {
        if status != "success" {
            return Err(AppError::Api(format!(
                "视频资源不可播放（status={status}），已停止"
            )));
        }
    }
    Ok(json)
}

/// 发一次学时上报
///
/// 参数顺序与取值完全对齐官方播放器 `videojs-ext` 的 `sendLog`：
/// `reportUrl + '/' + dtoken + '?' + ...`。
/// 三个曾经踩过的坑，任何一个不对都会 203 或「200 但不落库」：
/// 1. `otherInfo` 里有 `&`，必须**原样**拼接；做 URL 编码会 203
/// 2. `&courseId=` 必须显式拼接：官方网页播放器实测会带该参数，
///    而 `otherInfo` 里只有 nodeId/cpi/rt/ds/ff/be/vt/v/enc，不含课程 id
/// 3. `_t` 必须是当前真实毫秒时间
///
/// 身份链：`ReportChannel::Web` 走桌面 UA + 播放页 Referer（官方网页 HAR 实测）；
/// `ReportChannel::App` 走 APP UA、不带 Referer，用于对照排查。两条通道互不兜底。
#[allow(clippy::too_many_arguments)]
async fn report_tick(
    client: &ChaoxingClient,
    report_base: &str,
    dtoken: &str,
    class_id: i64,
    course_id: i64,
    user_id: &str,
    job_id: &str,
    object_id: &str,
    other_info: &str,
    rt: f64,
    face_enc: &str,
    att_duration_enc: &str,
    duration: i64,
    playing_time: i64,
    isdrag: i32,
    channel: ReportChannel,
) -> Result<String> {
    let enc = study_enc(class_id, user_id, job_id, object_id, playing_time, duration);
    // view 必须是 pc：实测同参数下 view=json 会被网关返回 9011，只有 view=pc 才 200
    let url = format!(
        "{report_base}/{dtoken}\
?clazzId={class_id}&playingTime={playing_time}&duration={duration}&clipTime=0_{duration}\
&objectId={object_id}&otherInfo={other_info}&courseId={course_id}&jobid={job_id}&userid={user_id}\
&isdrag={isdrag}&view=pc&enc={enc}&rt={rt:.2}&videoFaceCaptureEnc={face_enc}\
&dtype=Video&_t={t}&attDuration={duration}&attDurationEnc={att_duration_enc}\
&courseEngineInfo=false",
        t = now_ms(),
    );
    // 来源页与上报地址同域：官方 HAR 里是
    // https://mooc1-2.chaoxing.com/ananas/modules/video/index.html?v=...
    // 只有网页通道才带 Referer：客户端通道要还原成接入网页口径之前的请求形态。
    match channel {
        ReportChannel::Web => {
            let origin = origin_of(report_base);
            if origin.is_empty() {
                return Err(AppError::Api(format!(
                    "上报地址不是合法 URL，无法构造播放页 Referer：{report_base}"
                )));
            }
            let referer = format!("{origin}/ananas/modules/video/index.html");
            // 心跳专用通道：不复用空闲连接、超时收紧（见 client.rs 的 heartbeat_http）
            client.heartbeat_as_web_player(&url, &referer).await
        }
        ReportChannel::App => client.heartbeat_as_app(&url).await,
    }
}

/// 上报回执的判定结果
///
/// 回执不携带进度，`isPassed` 只能当「整段已通过」的提前结束信号，真假仍以卡片为准；
/// 但 `hasJobLimit / videoTimeLimit` 是平台明说的上限，必须照做，继续发心跳只是无效功。
#[derive(Clone, PartialEq, Eq, Debug)]
enum ReportVerdict {
    Continue,
    Passed,
    Limit(StudyLimit),
    /// HTTP 200，但不是心跳回执（登录页 HTML、`{"status":false}`、空正文……）
    ///
    /// 这类响应必须判失败。把它当 `Continue` 的后果是：本地按墙钟继续堆进度，
    /// 服务端一秒都没记，悬浮窗却一路走到片尾——「时间在推进，服务早停了」。
    Rejected(String),
}

/// 解析 `{"isPassed":..,"videoTimeLimit":..,"hasJobLimit":..}`
///
/// 合法回执的唯一形态是「带 `isPassed` 布尔字段的 JSON 对象」，
/// 抓包记录见 `docs/风控进度重置-改造方案.md`：
/// `{"isPassed":false,"videoTimeLimit":false,"hasJobLimit":false}`。
/// 任何不满足这个形态的 200 正文都不算成功——宁可报错，也不虚伪地继续。
///
/// 顺序有意为之：已通过就不必再关心限额（限额只影响还能不能继续攒学时）。
fn parse_verdict(body: &str) -> ReportVerdict {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return ReportVerdict::Rejected(truncate(body));
    };
    let Some(is_passed) = v.get("isPassed").and_then(Value::as_bool) else {
        return ReportVerdict::Rejected(truncate(body));
    };
    if is_passed {
        return ReportVerdict::Passed;
    }
    let flag = |key: &str| v.get(key).and_then(Value::as_bool).unwrap_or(false);
    if flag("hasJobLimit") {
        return ReportVerdict::Limit(StudyLimit::JobLimit);
    }
    if flag("videoTimeLimit") {
        return ReportVerdict::Limit(StudyLimit::VideoTimeLimit);
    }
    ReportVerdict::Continue
}

/// 从 403 正文里取「强制休息」秒数
///
/// 平台拒绝播放上报时返回 `code=20`（也可能是 JSON 的 `"code":20`），正文里带
/// `[restTime:N]`，N 就是必须停下的秒数。取不到 restTime 就返回 None，
/// 交给调用方按普通 403 处理——不猜默认值，也不自动降级。
fn rest_seconds(body: &str) -> Option<i64> {
    if !body.contains("code=20") && !body.contains("\"code\":20") && !body.contains("\"code\": 20")
    {
        return None;
    }
    let idx = body.find("restTime")?;
    let tail = &body[idx + "restTime".len()..];
    let digits: String = tail
        .trim_start_matches(|c: char| c == ':' || c == '=' || c == '"' || c.is_whitespace())
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok().filter(|v| *v > 0)
}

/// 兼容 number / string 两种 JSON 表示
fn value_as_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// 学时上报签名：
/// md5([clazzId][userId][jobid][objectId][playingTime*1000][d_yHJ!$pdA~5][duration*1000][0_duration])
fn study_enc(
    class_id: i64,
    user_id: &str,
    job_id: &str,
    object_id: &str,
    playing_time: i64,
    duration: i64,
) -> String {
    use md5::{Digest, Md5};

    let raw = format!(
        "[{}][{}][{}][{}][{}][d_yHJ!$pdA~5][{}][0_{}]",
        class_id,
        user_id,
        job_id,
        object_id,
        playing_time * 1000,
        duration * 1000,
        duration
    );
    let digest = Md5::digest(raw.as_bytes());
    format!("{digest:x}")
}

/// 在 AttachmentSetting 里按 objectid 找附件
fn find_attachment<'a>(setting: &'a Value, object_id: &str) -> Option<&'a Value> {
    setting.get("attachments")?.as_array()?.iter().find(|a| {
        a.pointer("/property/objectid")
            .and_then(Value::as_str)
            .map(|id| id == object_id)
            .unwrap_or(false)
    })
}

/// isPassed 为 true 才算通过；字段缺失表示未通过
fn is_passed(attachment: &Value) -> bool {
    match attachment.get("isPassed") {
        Some(Value::Bool(v)) => *v,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// jobid 可能是顶层字段，也可能落在 property 里
fn attachment_job_id(attachment: &Value) -> Option<String> {
    for key in ["jobid", "_jobid"] {
        if let Some(v) = attachment.get(key) {
            return value_to_string(v);
        }
        if let Some(v) = attachment.pointer(&format!("/property/{key}")) {
            return value_to_string(v);
        }
    }
    None
}

fn value_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
