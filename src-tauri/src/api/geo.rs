//! 地理编码与坐标系转换
//!
//! 教师位置以**地址文本**形式存在（presign 页 locationText），
//! 需地理编码为坐标；百度返回 BD09，Android GPS 用 WGS84，需转换。

use crate::error::{AppError, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

/// 签到页下发的百度地图 AK。
///
/// 这个 AK 属于第三方，随时可能轮换或被风控，写死常量等于把失效时间交给别人。
/// 改为运行时缓存：每次拉到签到页 HTML 就重新解析一次，变了立刻替换。
/// 解析不产生额外请求——那个 `<script src="api.map.baidu.com/api?...&ak=" >`
/// 本来就在我们已经抓下来的页面里。
static BAIDU_AK: OnceLock<RwLock<Option<String>>> = OnceLock::new();

/// AK 落盘文件（应用私有目录，Android 上由 `secret` 用设备密钥加密）。
///
/// 只存内存会让应用重启后缓存归零：账号当前没有进行中的签到就不会再拉签到页，
/// AK 永远补不回来，地图选点的地址解析因此直接报「未就绪」。
static AK_FILE: OnceLock<PathBuf> = OnceLock::new();

/// 落盘读取失败只提示一次，避免每个请求都刷同一条日志
static LOAD_WARNED: AtomicBool = AtomicBool::new(false);

fn ak_slot() -> &'static RwLock<Option<String>> {
    BAIDU_AK.get_or_init(|| RwLock::new(None))
}

/// 启动时指定 AK 持久化目录（数据目录）。
///
/// 必须在 `secret` 的 DEK 安装完成之后调用，否则首次加密会失败。
/// 重复调用只接受同一个目录：两个进程各写一份会互相覆盖。
pub fn init(dir: &Path) {
    let path = dir.join("geo_ak.bin");
    if let Some(existing) = AK_FILE.get() {
        if existing != &path {
            crate::diag::log("geo", "地址解析凭证目录与已初始化目录不一致，沿用首次设置");
        }
        return;
    }
    let _ = AK_FILE.set(path);
}

/// 从签到页 HTML 解析百度 AK 并更新缓存，返回当前生效的 AK。
pub fn observe_baidu_ak(html: &str) -> Option<String> {
    let Some(found) = extract_baidu_ak(html) else {
        // 页面里没有百度脚本时（例如纯位置签到），不要每页刷一条日志
        let missing = ak_slot()
            .read()
            .map(|guard| guard.is_none())
            .unwrap_or(true);
        if missing {
            crate::diag::log("geo", "签到页未解析到百度 AK，当前没有可用 AK");
        }
        return None;
    };
    let slot = ak_slot();
    let mut cur = match slot.write() {
        Ok(guard) => guard,
        // 锁中毒说明别的线程 panic 过；AK 缓存是纯数据，直接复用内部值
        Err(poisoned) => poisoned.into_inner(),
    };
    if cur.as_deref() != Some(found.as_str()) {
        crate::diag::log("geo", &format!("百度 AK 已更新: {}", mask_ak(&found)));
        *cur = Some(found.clone());
        // 换新值就同步落盘：下次启动直接可用，不必等新的签到页
        persist_ak(&found);
    }
    Some(found)
}

/// 取当前 AK：内存 → 落盘 → 明确报错，不做静默降级
fn current_ak() -> Result<String> {
    {
        let slot = ak_slot();
        let cur = match slot.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(ak) = cur.as_ref() {
            return Ok(ak.clone());
        }
    }
    if let Some(ak) = load_persisted_ak() {
        let slot = ak_slot();
        let mut cur = match slot.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *cur = Some(ak.clone());
        crate::diag::log("geo", &format!("已从本地载入百度 AK: {}", mask_ak(&ak)));
        return Ok(ak);
    }
    Err(AppError::Api(
        "地址解析服务尚未就绪：请先扫描一次签到活动，再重试".into(),
    ))
}

/// 从落盘文件恢复 AK（Android 上是设备密钥加密的密文）
fn load_persisted_ak() -> Option<String> {
    let path = AK_FILE.get()?;
    let bytes = match crate::secret::open(path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return None,
        Err(e) => {
            if !LOAD_WARNED.swap(true, Ordering::Relaxed) {
                crate::diag::log("geo", &format!("本地地址解析凭证读取失败: {e}"));
            }
            return None;
        }
    };
    let ak = String::from_utf8(bytes).ok()?.trim().to_string();
    is_valid_ak(&ak).then_some(ak)
}

fn persist_ak(ak: &str) {
    let Some(path) = AK_FILE.get() else {
        return;
    };
    if let Err(e) = crate::secret::seal(path, ak.as_bytes()) {
        // 落盘失败不影响本次使用，内存缓存仍然有效
        crate::diag::log("geo", &format!("地址解析凭证保存失败: {e}"));
    }
}

fn forget_persisted_ak() {
    let Some(path) = AK_FILE.get() else {
        return;
    };
    if path.exists() {
        if let Err(e) = std::fs::remove_file(path) {
            crate::diag::log("geo", &format!("地址解析凭证清理失败: {e}"));
        }
    }
}

/// AK 形态校验：长度 ≥ 16 且全 ASCII 字母数字
fn is_valid_ak(ak: &str) -> bool {
    ak.len() >= 16 && ak.chars().all(|c| c.is_ascii_alphanumeric())
}

/// 在 `<script src="...api.map.baidu.com/api?...&ak=XXX">` 里定位 AK
///
/// 页面可能调整参数顺序、把 `&` 写成 `&amp;`、在 `src` 后面追加新参数，
/// 也可能写成协议相对地址（`//api.map.baidu.com/...`，直接用 `url::Url::parse`
/// 会解析失败）。所以这里先还原实体与协议头，再解析所有 script 的 src，按 query 取 `ak`。
fn extract_baidu_ak(html: &str) -> Option<String> {
    let document = scraper::Html::parse_document(html);
    let selector = scraper::Selector::parse("script[src]").ok()?;
    for element in document.select(&selector) {
        let Some(src) = element.value().attr("src") else {
            continue;
        };
        let mut src = src.replace("&amp;", "&");
        if !src.contains("api.map.baidu.com/api") {
            continue;
        }
        if src.starts_with("//") {
            src.insert_str(0, "https:");
        }
        let Ok(url) = url::Url::parse(&src) else {
            continue;
        };
        for (key, value) in url.query_pairs() {
            if key == "ak" && is_valid_ak(&value) {
                return Some(value.into_owned());
            }
        }
    }
    None
}

/// 百度把凭证错误放在 status 里：3=权限校验失败 5=凭证不存在或被禁用
const AK_INVALID_STATUS: [i64; 2] = [3, 5];
/// 4=配额超限：这是临时状态，凭证本身仍然有效，绝不能当成失效清掉
const AK_QUOTA_STATUS: i64 = 4;

/// 统一处理百度 status：凭证失效才清缓存，配额超限只提示稍后重试
fn status_error(status: i64, msg: &str, what: &str) -> AppError {
    if AK_INVALID_STATUS.contains(&status) {
        clear_ak();
        AppError::Api("地址解析凭证已失效，请重新扫描一次签到活动后重试".into())
    } else if status == AK_QUOTA_STATUS {
        AppError::Api("地址解析服务请求过于频繁，请稍后重试".into())
    } else {
        AppError::Api(format!("{what}（status={status}）: {msg}"))
    }
}

fn clear_ak() {
    match ak_slot().write() {
        Ok(mut guard) => *guard = None,
        Err(poisoned) => *poisoned.into_inner() = None,
    }
    forget_persisted_ak();
    crate::diag::log("geo", "地址解析凭证已失效，已清空缓存");
}

fn mask_ak(ak: &str) -> String {
    if ak.len() <= 10 {
        return "****".to_string();
    }
    format!("{}…{}", &ak[..6], &ak[ak.len() - 4..])
}

/// 火星坐标系（GCJ02）参数
const PI: f64 = std::f64::consts::PI;
const X_PI: f64 = PI * 3000.0 / 180.0;
const A: f64 = 6378245.0;
const EE: f64 = 0.00669342162296594323;

/// 单次地理编码的结果
struct GeoPoint {
    lng: f64,
    lat: f64,
    /// 百度给出的匹配粒度：门址 / 楼号 / 单元 / 楼层 / 道路 / 城市 / 教育 …
    level: String,
    /// 百度自评的置信度（0-100）
    confidence: i64,
}

/// 只有这几种 level 表示结果真的落到了具体建筑上
const PRECISE_LEVELS: [&str; 4] = ["门址", "楼号", "单元", "楼层"];

/// 教师位置的坐标估算结果
#[derive(Clone)]
pub struct GeoEstimate {
    /// BD09 经纬度（调用方负责转 WGS84）
    pub lng: f64,
    pub lat: f64,
    /// 估算误差半径（米）。不是实测值，用于告诉用户「这个点大概有多准」
    pub accuracy_m: f64,
    /// 命中的 POI 名称，前端展示给用户核对
    pub label: String,
}

/// 地址 → BD09 坐标（尽量做到楼栋级）
///
/// 只调地理编码时，百度会把整串地址匹配成最显眼的 POI：
/// 「…长吉北线677号 长春师范大学(长吉校区)-公寓楼4号楼」会落到
/// 「长春师范大学」这个教育类 POI 的中心点（level=教育，confidence=70），
/// 离目标楼栋约 340 米。
///
/// 实测把地址拆成「学校名 + 楼号 + 主体词」去做 POI 检索，能直接命中楼栋：
/// 「长春师范大学 4 公寓」→「长春师范大学第4学生公寓-西南门」，
/// 与楼栋实际位置相差不到 30 米。因此这里的策略是：
///   1. 地理编码拿基准点，防止检索结果跑到别的校区；
///   2. 用规则生成的检索词做 POI 检索（含 children 门/楼栋明细）；
///   3. 按名称/类型/距离打分，楼号不匹配的候选直接淘汰；
///   4. 分数不够就退回地理编码，并把估算误差一起返回，前端据此提示用户。
///
/// 必须说明的物理上限：如果教师地址只写到「XX大学」而没有楼栋，
/// 任何地理编码都只能给到校区中心，此时误差天然是几百米，
/// 只能靠用户在地图上手动校正（前端已提供该入口）。
///
/// 同一地址 10 分钟内不重复请求百度
///
/// 这个 AK 是超星的，不能拿它当压测目标：同一轮扫描里地址可能被多个入口调用，
/// 缓存既保护对方的配额，也让我们自己的签到扫描更快。
static GEO_CACHE: OnceLock<Mutex<HashMap<String, (Instant, GeoEstimate)>>> = OnceLock::new();

fn geo_cache() -> &'static Mutex<HashMap<String, (Instant, GeoEstimate)>> {
    GEO_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub async fn geocode_address_precise(address: &str) -> Result<GeoEstimate> {
    let hit = {
        let cache = geo_cache().lock().expect("地理编码缓存锁");
        cache
            .get(address)
            .filter(|(at, _)| at.elapsed() < Duration::from_secs(600))
            .map(|(_, estimate)| estimate.clone())
    };
    if let Some(hit) = hit {
        return Ok(hit);
    }

    let estimate = geocode_address_precise_inner(address).await?;
    let mut cache = geo_cache().lock().expect("地理编码缓存锁");
    if cache.len() >= 64 {
        cache.clear();
    }
    cache.insert(address.to_string(), (Instant::now(), estimate.clone()));
    Ok(estimate)
}

async fn geocode_address_precise_inner(address: &str) -> Result<GeoEstimate> {
    let coarse = geocode_once(address).await?;
    let parts = parse_address(address);

    // 地址本身就解析到了门址/楼栋，不需要再检索
    if PRECISE_LEVELS.contains(&coarse.level.as_str()) && coarse.confidence >= 50 {
        return Ok(GeoEstimate {
            lng: coarse.lng,
            lat: coarse.lat,
            accuracy_m: 30.0,
            label: coarse.level.clone(),
        });
    }

    let mut best: Option<(i32, PoiCandidate)> = None;

    // 检索词 1：「学校名 楼号 主体词」，命中率最高
    if let Some(query) = parts.building_query() {
        for c in place_search(&query, &parts.city).await? {
            let s = score_candidate(&c, &parts, &coarse);
            if s > 0 && best.as_ref().map_or(true, |(bs, _)| s > *bs) {
                best = Some((s, c));
            }
        }
    }

    // 检索词 2：原样末段，覆盖「学校名+楼栋」连写、没有独立主体词的情况
    if best.as_ref().map_or(true, |(s, _)| *s < 60) {
        if let Some(tail) = parts.tail_non_empty() {
            for c in place_search(&tail, &parts.city).await? {
                let s = score_candidate(&c, &parts, &coarse);
                if s > 0 && best.as_ref().map_or(true, |(bs, _)| s > *bs) {
                    best = Some((s, c));
                }
            }
        }
    }

    if let Some((s, c)) = best {
        // 分数够高：名称里同时命中了学校、楼号、主体词，属于楼栋级点位
        if s >= 60 {
            return Ok(GeoEstimate {
                lng: c.lng,
                lat: c.lat,
                accuracy_m: 30.0,
                label: c.name,
            });
        }
        // 只命中了一部分（例如只有学校+主体词），当作楼栋附近
        if s >= 35 {
            return Ok(GeoEstimate {
                lng: c.lng,
                lat: c.lat,
                accuracy_m: 80.0,
                label: c.name,
            });
        }
    }

    // 检索没命中楼栋：退回「末段地理编码」，再不行就是整串结果
    if let Some(tail) = parts.tail_non_empty() {
        let refined = geocode_once(&tail).await?;
        // 清洗过头会匹配到别的城市的同名楼（例如整串只剩「4号楼」）
        if distance_meters(coarse.lng, coarse.lat, refined.lng, refined.lat) <= 50_000.0 {
            return Ok(GeoEstimate {
                lng: refined.lng,
                lat: refined.lat,
                accuracy_m: 120.0,
                label: tail,
            });
        }
    }
    Ok(GeoEstimate {
        lng: coarse.lng,
        lat: coarse.lat,
        accuracy_m: 300.0,
        label: coarse.level.clone(),
    })
}

/// 从学习通下发的地址文本里拆出可用于 POI 检索的片段
struct AddressParts {
    /// 城市名，作为 POI 检索的 region，避免命中外地同名楼
    city: String,
    /// 学校名：「长春师范大学」
    school: String,
    /// 楼号：「4」
    number: String,
    /// 楼栋主体词：「公寓」「宿舍」「教学楼」
    subject: String,
    /// 空格后的末段清洗结果：「长春师范大学公寓楼4号楼」
    tail: String,
}

impl AddressParts {
    /// 「长春师范大学 4 公寓」这种检索词，三个片段齐全才有意义
    fn building_query(&self) -> Option<String> {
        if self.school.is_empty() || self.number.is_empty() || self.subject.is_empty() {
            return None;
        }
        Some(format!("{} {} {}", self.school, self.number, self.subject))
    }

    fn tail_non_empty(&self) -> Option<String> {
        if self.tail.is_empty() {
            None
        } else {
            Some(self.tail.clone())
        }
    }
}

/// 拆地址：头部取城市，末段取学校/楼号/主体词
fn parse_address(address: &str) -> AddressParts {
    let head = address.split_whitespace().next().unwrap_or(address);
    let city = extract_city(head);
    let tail = poi_segment(address).unwrap_or_else(|| {
        strip_brackets(address)
            .chars()
            .filter(|c| *c != '-' && *c != '·')
            .collect()
    });
    let school = extract_school(&tail);
    let subject = extract_subject(&tail);
    let number = extract_number(&tail);
    AddressParts {
        city,
        school,
        number,
        subject,
        tail,
    }
}

/// 取「XX市」，用于 POI 检索的 region 参数
///
/// 向前回溯时遇到「省/区/县/州」等行政后缀必须截断，
/// 否则「吉林省长春市」会被取成「林省长春市」。
fn extract_city(head: &str) -> String {
    let chars: Vec<char> = head.chars().collect();
    let Some(pos) = chars.iter().rposition(|c| *c == '市') else {
        return String::new();
    };
    let mut start = pos;
    while start > 0 && pos - start < 4 {
        let prev = chars[start - 1];
        if is_cjk(prev) && !matches!(prev, '省' | '区' | '县' | '州' | '盟' | '旗') {
            start -= 1;
        } else {
            break;
        }
    }
    chars[start..=pos].iter().collect()
}

fn is_cjk(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}

/// 取「XX大学 / XX学院」直到后缀为止
fn extract_school(tail: &str) -> String {
    for suffix in ["大学", "学院", "学校", "校区"] {
        if let Some(idx) = tail.find(suffix) {
            return tail[..idx + suffix.len()].to_string();
        }
    }
    String::new()
}

/// 楼栋主体词，长的优先，避免「公寓楼」只匹配到「楼」
const SUBJECT_WORDS: [&str; 9] = [
    "公寓",
    "宿舍",
    "教学楼",
    "实验楼",
    "实训楼",
    "图书馆",
    "食堂",
    "办公楼",
    "综合楼",
];

fn extract_subject(tail: &str) -> String {
    let mut hit: Option<(usize, &str)> = None;
    for w in SUBJECT_WORDS {
        if let Some(idx) = tail.find(w) {
            if hit.map_or(true, |(hi, _)| idx < hi) {
                hit = Some((idx, w));
            }
        }
    }
    hit.map(|(_, w)| w.to_string()).unwrap_or_default()
}

/// 取末段里第一段连续数字（1-3 位）当楼号
fn extract_number(tail: &str) -> String {
    let mut digits = String::new();
    for ch in tail.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            if digits.len() == 3 {
                break;
            }
        } else if !digits.is_empty() {
            break;
        }
    }
    digits
}

/// POI 检索结果（含父 POI 下的门/楼栋明细）
struct PoiCandidate {
    name: String,
    lng: f64,
    lat: f64,
    /// 百度 POI 分类标签，如「房地产;内部楼栋」「出入口;门」
    tag: String,
}

/// 百度 POI 检索（place/v2/search，scope=2 返回门/楼栋明细）
async fn place_search(query: &str, city: &str) -> Result<Vec<PoiCandidate>> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| AppError::Http(format!("构建 POI 检索客户端失败: {e}")))?;

    let region = if city.is_empty() { "全国" } else { city };
    let ak = current_ak()?;
    // 串行 + 小间隔：这是别人家的 AK，不能按并发接口的节奏打
    tokio::time::sleep(Duration::from_millis(200)).await;
    let resp: serde_json::Value = http
        .get("https://api.map.baidu.com/place/v2/search")
        .query(&[
            ("query", query),
            ("region", region),
            ("output", "json"),
            ("scope", "2"),
            ("page_size", "10"),
            ("ak", ak.as_str()),
        ])
        .send()
        .await
        .map_err(|e| AppError::Http(format!("POI 检索请求失败: {e}")))?
        .json()
        .await
        .map_err(|e| AppError::Http(format!("POI 检索响应解析失败: {e}")))?;

    let status = resp.get("status").and_then(|v| v.as_i64()).unwrap_or(-1);
    if status != 0 {
        let msg = resp
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("无消息");
        return Err(status_error(
            status,
            msg,
            &format!("POI 检索失败，query: {query}"),
        ));
    }

    let mut out = Vec::new();
    if let Some(results) = resp.get("results").and_then(|v| v.as_array()) {
        for r in results {
            collect_poi(r, &mut out);
            // children 是同一 POI 下的出入口/楼栋明细，往往比父 POI 更精确
            if let Some(children) = r
                .pointer("/detail_info/children")
                .and_then(|v| v.as_array())
            {
                for c in children {
                    collect_poi(c, &mut out);
                }
            }
        }
    }
    Ok(out)
}

fn collect_poi(node: &serde_json::Value, out: &mut Vec<PoiCandidate>) {
    let Some(name) = node.get("name").and_then(|v| v.as_str()) else {
        return;
    };
    let Some(lng) = node.pointer("/location/lng").and_then(|v| v.as_f64()) else {
        return;
    };
    let Some(lat) = node.pointer("/location/lat").and_then(|v| v.as_f64()) else {
        return;
    };
    let tag = node
        .pointer("/detail_info/classified_poi_tag")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    out.push(PoiCandidate {
        name: name.to_string(),
        lng,
        lat,
        tag: tag.to_string(),
    });
}

/// 候选打分（-1 表示直接淘汰）
///
/// 楼号是硬条件：地址写了「4号楼」，名字里没有 4（或「四」）的候选
/// 全部淘汰。否则「公寓楼7号楼」会因为同样命中学校名和主体词而拿到
/// 不低的分数，把位置带偏两百米。
fn score_candidate(c: &PoiCandidate, parts: &AddressParts, coarse: &GeoPoint) -> i32 {
    // 跑到别的校区/城市的候选不可信
    let d = distance_meters(coarse.lng, coarse.lat, c.lng, c.lat);
    if d > 5_000.0 {
        return -1;
    }

    let mut score = 0;
    if !parts.number.is_empty() {
        if !number_matches(&c.name, &parts.number) {
            return -1;
        }
        score += 35;
    }
    if !parts.subject.is_empty() && c.name.contains(&parts.subject) {
        score += 20;
    }
    if !parts.school.is_empty() {
        if c.name.contains(&parts.school) {
            score += 20;
        } else {
            let prefix: String = parts.school.chars().take(4).collect();
            if prefix.chars().count() == 4 && c.name.contains(&prefix) {
                score += 12;
            }
        }
    }
    if c.tag.contains("房地产")
        || c.tag.contains("公寓")
        || c.tag.contains("宿舍")
        || c.tag.contains("楼栋")
    {
        score += 10;
    } else if c.tag.contains("出入口") || c.tag.contains("门") {
        score += 8;
    }
    if d < 1_000.0 {
        score += 15;
    } else if d < 3_000.0 {
        score += 5;
    }
    score
}

/// 楼号匹配，阿拉伯数字与汉字数字互认（4 ↔ 四）
fn number_matches(name: &str, number: &str) -> bool {
    if name.contains(number) {
        return true;
    }
    let cn = match number {
        "1" => "一",
        "2" => "二",
        "3" => "三",
        "4" => "四",
        "5" => "五",
        "6" => "六",
        "7" => "七",
        "8" => "八",
        "9" => "九",
        "10" => "十",
        _ => return false,
    };
    name.contains(cn)
}

/// 取地址末段（空白之后的部分）并去掉括号修饰与连接符，
/// 得到「长春师范大学公寓楼4号楼」这类能命中楼栋的检索词。
///
/// 单段地址（如「中国吉林省长春市二道区英俊镇新运胡同」）没有更细的信息，返回 None。
fn poi_segment(address: &str) -> Option<String> {
    let tail = address.split_whitespace().last()?;
    if tail == address {
        return None;
    }
    let cleaned: String = strip_brackets(tail)
        .chars()
        .filter(|c| *c != '-' && *c != '·')
        .collect();
    // 太短的串（如只剩「4号楼」）会匹配到完全不相干的同名楼栋
    if cleaned.chars().count() < 6 {
        return None;
    }
    Some(cleaned)
}

/// 去掉半角/全角括号及其内容：「长春师范大学(长吉校区)-公寓楼4号楼」→「长春师范大学-公寓楼4号楼」
fn strip_brackets(s: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for ch in s.chars() {
        match ch {
            '(' | '（' => depth += 1,
            ')' | '）' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

/// 两个 BD09 点的近似平面距离（米），仅用于判断结果是否跑到别的城市
fn distance_meters(lng1: f64, lat1: f64, lng2: f64, lat2: f64) -> f64 {
    let dy = (lat1 - lat2) * 111_320.0;
    let dx = (lng1 - lng2) * 111_320.0 * lat1.to_radians().cos().abs();
    (dx * dx + dy * dy).sqrt()
}

/// 调一次百度地理编码，保留 level 供调用方判断匹配粒度
async fn geocode_once(address: &str) -> Result<GeoPoint> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| AppError::Http(format!("构建地理编码客户端失败: {e}")))?;

    let ak = current_ak()?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let resp: serde_json::Value = http
        .get("https://api.map.baidu.com/geocoding/v3/")
        .query(&[
            ("address", address),
            ("output", "json"),
            ("ak", ak.as_str()),
        ])
        .send()
        .await
        .map_err(|e| AppError::Http(format!("地理编码请求失败: {e}")))?
        .json()
        .await
        .map_err(|e| AppError::Http(format!("地理编码响应解析失败: {e}")))?;

    let status = resp.get("status").and_then(|v| v.as_i64()).unwrap_or(-1);
    if status != 0 {
        let msg = resp.get("msg").and_then(|v| v.as_str()).unwrap_or("无消息");
        return Err(status_error(
            status,
            msg,
            &format!("地理编码失败，地址: {address}"),
        ));
    }
    let loc = resp
        .pointer("/result/location")
        .ok_or_else(|| AppError::Api(format!("地理编码响应缺少 location: {address}")))?;
    let lng = loc.get("lng").and_then(|v| v.as_f64());
    let lat = loc.get("lat").and_then(|v| v.as_f64());
    match (lng, lat) {
        (Some(lng), Some(lat)) => Ok(GeoPoint {
            lng,
            lat,
            level: resp
                .pointer("/result/level")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            confidence: resp
                .pointer("/result/confidence")
                .and_then(|v| v.as_i64())
                .unwrap_or(0),
        }),
        _ => Err(AppError::Api(format!("地理编码坐标字段异常: {address}"))),
    }
}

/// GCJ02 坐标 → 地址文本（百度逆地理编码 v3，手动选点地址显示用）
pub async fn reverse_geocode(lng: f64, lat: f64) -> Result<String> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| AppError::Http(format!("构建逆地理编码客户端失败: {e}")))?;

    let resp: serde_json::Value = http
        .get("https://api.map.baidu.com/reverse_geocoding/v3/")
        .query(&[
            ("location", format!("{lat},{lng}")),
            ("coordtype", "gcj02ll".to_string()),
            ("output", "json".to_string()),
            ("ak", current_ak()?),
        ])
        .send()
        .await
        .map_err(|e| AppError::Http(format!("逆地理编码请求失败: {e}")))?
        .json()
        .await
        .map_err(|e| AppError::Http(format!("逆地理编码响应解析失败: {e}")))?;

    let status = resp.get("status").and_then(|v| v.as_i64()).unwrap_or(-1);
    if status != 0 {
        let msg = resp.get("msg").and_then(|v| v.as_str()).unwrap_or("无消息");
        return Err(status_error(status, msg, "地址解析失败"));
    }
    resp.pointer("/result/formatted_address")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| AppError::Api("逆地理编码响应缺少 formatted_address".into()))
}

/// BD09 → WGS84（百度坐标 → GPS 坐标），两步：BD09→GCJ02→WGS84
pub fn bd09_to_wgs84(lng: f64, lat: f64) -> (f64, f64) {
    let (g_lng, g_lat) = bd09_to_gcj02(lng, lat);
    gcj02_to_wgs84(g_lng, g_lat)
}

/// BD09 → GCJ02
fn bd09_to_gcj02(lng: f64, lat: f64) -> (f64, f64) {
    let x = lng - 0.0065;
    let y = lat - 0.006;
    let z = (x * x + y * y).sqrt() - 0.00002 * (y * X_PI).sin();
    let theta = y.atan2(x) - 0.000003 * (x * X_PI).cos();
    (z * theta.cos(), z * theta.sin())
}

/// GCJ02 → BD09（国测局 → 百度）
fn gcj02_to_bd09(lng: f64, lat: f64) -> (f64, f64) {
    let z = (lng * lng + lat * lat).sqrt() + 0.00002 * (lat * X_PI).sin();
    let theta = lat.atan2(lng) + 0.000003 * (lng * X_PI).cos();
    (z * theta.cos() + 0.0065, z * theta.sin() + 0.006)
}

/// WGS84 → BD09（GPS 坐标 → 百度地图坐标）
///
/// 服务端校验围栏用的就是教师选点的那套百度坐标，所以直发时若拿 GPS 坐标直接发，
/// 会被算成偏了一公里多——这正是「瓦片上明明在圈里，请求却说 1447 米」的原因。
pub fn wgs84_to_bd09(lng: f64, lat: f64) -> (f64, f64) {
    let (g_lng, g_lat) = wgs84_to_gcj02(lng, lat);
    gcj02_to_bd09(g_lng, g_lat)
}

/// GCJ02 → WGS84（一阶差分反解，误差 < 1-2 米，满足签到场景）
pub fn gcj02_to_wgs84(lng: f64, lat: f64) -> (f64, f64) {
    let (d_lng, d_lat) = gcj02_delta(lng, lat);
    (lng - d_lng, lat - d_lat)
}

/// WGS84 → GCJ02（正向加偏，系统 GPS 坐标上地图显示用）
pub fn wgs84_to_gcj02(lng: f64, lat: f64) -> (f64, f64) {
    let (d_lng, d_lat) = gcj02_delta(lng, lat);
    (lng + d_lng, lat + d_lat)
}

/// 计算 GCJ02 相对 WGS84 的偏移量
fn gcj02_delta(lng: f64, lat: f64) -> (f64, f64) {
    let d_lat = transform_lat(lng - 105.0, lat - 35.0);
    let d_lng = transform_lng(lng - 105.0, lat - 35.0);
    let rad_lat = lat / 180.0 * PI;
    let mut magic = rad_lat.sin();
    magic = 1.0 - EE * magic * magic;
    let sqrt_magic = magic.sqrt();
    let d_lat = (d_lat * 180.0) / ((A * (1.0 - EE)) / (magic * sqrt_magic) * PI);
    let d_lng = (d_lng * 180.0) / (A / sqrt_magic * rad_lat.cos() * PI);
    (d_lng, d_lat)
}

/// 国测局偏移多项式（业内标准实现）
fn transform_lat(x: f64, y: f64) -> f64 {
    let mut ret = -100.0 + 2.0 * x + 3.0 * y + 0.2 * y * y + 0.1 * x * y + 0.2 * x.abs().sqrt();
    ret += (20.0 * (6.0 * x * PI).sin() + 20.0 * (2.0 * x * PI).sin()) * (2.0 / 3.0);
    ret += (20.0 * (y * PI).sin() + 40.0 * (y / 3.0 * PI).sin()) * (2.0 / 3.0);
    ret += (160.0 * (y / 12.0 * PI).sin() + 320.0 * (y * PI / 30.0).sin()) * (2.0 / 3.0);
    ret
}

fn transform_lng(x: f64, y: f64) -> f64 {
    let mut ret = 300.0 + x + 2.0 * y + 0.1 * x * x + 0.1 * x * y + 0.1 * x.abs().sqrt();
    ret += (20.0 * (6.0 * x * PI).sin() + 20.0 * (2.0 * x * PI).sin()) * (2.0 / 3.0);
    ret += (20.0 * (x * PI).sin() + 40.0 * (x / 3.0 * PI).sin()) * (2.0 / 3.0);
    ret += (150.0 * (x / 12.0 * PI).sin() + 300.0 * (x / 30.0 * PI).sin()) * (2.0 / 3.0);
    ret
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poi_segment_strips_admin_prefix_brackets_and_dash() {
        let addr = "吉林省长春市二道区长吉北线677号 长春师范大学(长吉校区)-公寓楼4号楼";
        assert_eq!(
            poi_segment(addr).as_deref(),
            Some("长春师范大学公寓楼4号楼")
        );
    }

    #[test]
    fn poi_segment_returns_none_for_single_segment_address() {
        // 单段地址没有更细的信息，重查只会拿到同一个点
        assert_eq!(poi_segment("中国吉林省长春市二道区英俊镇新运胡同"), None);
    }

    #[test]
    fn parse_address_builds_building_query() {
        let addr = "吉林省长春市二道区长吉北线677号 长春师范大学(长吉校区)-公寓楼4号楼";
        let parts = parse_address(addr);
        assert_eq!(parts.city, "长春市");
        assert_eq!(parts.school, "长春师范大学");
        assert_eq!(parts.number, "4");
        assert_eq!(parts.subject, "公寓");
        assert_eq!(
            parts.building_query().as_deref(),
            Some("长春师范大学 4 公寓")
        );
    }

    #[test]
    fn score_rejects_wrong_building_number() {
        let addr = "吉林省长春市二道区长吉北线677号 长春师范大学(长吉校区)-公寓楼4号楼";
        let parts = parse_address(addr);
        let coarse = GeoPoint {
            lng: 125.402014,
            lat: 43.920120,
            level: "教育".into(),
            confidence: 70,
        };

        // 7 号楼离基准点更近，但楼号不对，必须淘汰，否则会把位置带偏两百米
        let wrong = PoiCandidate {
            name: "长春师范大学(长吉校区)-公寓楼7号楼".into(),
            lng: 125.403524,
            lat: 43.922620,
            tag: "房地产;内部楼栋".into(),
        };
        assert_eq!(score_candidate(&wrong, &parts, &coarse), -1);

        // 实测中命中的楼栋级点位：学校名、楼号、主体词全命中
        let right = PoiCandidate {
            name: "长春师范大学第4学生公寓-西南门".into(),
            lng: 125.405785,
            lat: 43.922311,
            tag: "出入口;门".into(),
        };
        assert!(score_candidate(&right, &parts, &coarse) >= 60);
    }

    #[test]
    fn number_matches_accepts_chinese_numeral() {
        assert!(number_matches("长春大学-学生四公寓", "4"));
        assert!(!number_matches("长春大学-学生三公寓", "4"));
    }

    #[test]
    fn extract_ak_handles_entity_and_relative_url() {
        let entity = r#"<script src="https://api.map.baidu.com/api?v=2.0&amp;ak=xYjRz7D6pjc3xV516qReaRgcTdoZTyxP"></script>"#;
        assert_eq!(
            extract_baidu_ak(entity).as_deref(),
            Some("xYjRz7D6pjc3xV516qReaRgcTdoZTyxP")
        );

        // 协议相对写法：url::Url::parse 直接解析会失败，必须先补 https:
        let relative =
            r#"<script src="//api.map.baidu.com/api?v=2.0&ak=AbCdEfGh12345678"></script>"#;
        assert_eq!(
            extract_baidu_ak(relative).as_deref(),
            Some("AbCdEfGh12345678")
        );
    }

    #[test]
    fn extract_ak_rejects_short_value() {
        let html = r#"<script src="https://api.map.baidu.com/api?v=2.0&ak=short"></script>"#;
        assert_eq!(extract_baidu_ak(html), None);
    }
}
