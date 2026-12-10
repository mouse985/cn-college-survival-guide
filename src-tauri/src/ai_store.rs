//! AI（DeepSeek）配置与 API Key 的本地存储
//!
//! ## 为什么拆成两个文件
//!
//! - `ai_config.json`：`base_url` / `model`，不含敏感信息，保持明文便于排查；
//! - `ai_key.bin`：**只存 AK**，先按设备密钥派生置换打乱字符顺序，再用 AES-GCM 加密。
//!
//! 单独存 AK 的目的：即使某个功能需要把配置导给别人排查，也不会顺手把 Key 带出去。
//!
//! ## 乱序混淆
//!
//! AES-GCM 已经保证密文不可读，置换是第二层：解密后拿到的不是原 Key，
//! 还要按同一套由 DEK 派生的置换还原。实现见 [`permutation`]。
//!
//! 置换只与 DEK 和 Key 长度有关，因此同一把 DEK 下可逆；换设备后 DEK 变化，
//! 旧 Key 文件也无法还原——这与 Keystore 的设备绑定性一致。

use crate::error::{AppError, Result};
use crate::models::{AiConfigView, StudentProfile};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// 非敏感的模型配置
const CONFIG_FILE: &str = "ai_config.json";
/// 只存 AK（乱序 + 加密）
const KEY_FILE: &str = "ai_key.bin";

/// 进程内第一个 `AiStore` 的目录
///
/// 网关能力探测（`api::deepseek`）在 `DeepSeekSolver::new` 里就要读结论，而它只拿到
/// [`AiConfig`]——里面没有目录。构造 `DeepSeekSolver` 的调用点分散在 `cmd_ai`、
/// `agent::shared`、代看/答题 worker 里，给 `new` 加一个 store 参数会连带改一串
/// 不属于本次改动的文件；这里记录一次目录，让探测结论的读写不依赖调用方传参。
///
/// 同一进程里有 `:core` 与主进程两条，各自都会调 `AiStore::new`：谁先谁生效，
/// 而两者本来就指向同一个 `ai_config.json`，抢不到也不影响正确性。
static STORE_DIR: OnceLock<PathBuf> = OnceLock::new();

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
/// 默认模型：DeepSeek 对话接口当前推荐的通用模型
pub(crate) const DEFAULT_MODEL: &str = "deepseek-flash";

/// 深度思考档位
///
/// 只有「关 / 低 / 中 / 高」四档，前端不做别的参数调节。
/// 接口侧是 `thinking.type` 与 `reasoning_effort` 两个字段：`reasoning_effort`
/// 官方只认 `high`/`max`，`low`、`medium` 会被服务端映射成 `high`。
/// 这里仍按低/中/高存：档位是本地语义，服务端细化时不改配置格式。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    Off,
    Low,
    Medium,
    #[default]
    High,
}

impl ThinkingLevel {
    /// 前端提交的字符串 → 档位；认不出来就报错，不猜默认值
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            other => Err(AppError::Api(format!(
                "无法识别的深度思考档位: {other:?}，只接受 off/low/medium/high"
            ))),
        }
    }

    /// 请求体里的两个字段：`thinking.type` 与可选的 `reasoning_effort`
    pub fn api_fields(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Off => ("disabled", None),
            Self::Low => ("enabled", Some("low")),
            Self::Medium => ("enabled", Some("medium")),
            Self::High => ("enabled", Some("high")),
        }
    }
}

/// 六个作答作用域各自的深度思考档位
///
/// 一个全局档位满足不了这些场景：批量客观题开高会显著变慢、变贵，还会把
/// 批量输出的 token 预算耗在推理上；审题只有 48~64 token 预算，开思考必然
/// 把正文吃光。所以档位必须按作用域拆开，由用户逐项决定。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThinkingScopes {
    /// 客观题批量作答（主控快车道）
    pub batch: ThinkingLevel,
    /// 单题客观题（带题干图片/附件）
    pub objective: ThinkingLevel,
    /// 主观题多轮工具循环
    pub subjective: ThinkingLevel,
    /// 审题：判断交付形态
    pub classify: ThinkingLevel,
    /// 客观题复核：带着初答候选再查一轮
    pub recheck: ThinkingLevel,
    /// 主观题自检：交卷前复核答案完整性
    pub review: ThinkingLevel,
}

impl ThinkingScopes {
    /// 旧配置只有一个全局档位：迁移时保持现状
    ///
    /// 批量与审题原本就是固定关闭，迁移后继续关闭；其余四个作用域沿用旧档位，
    /// 老用户升级前后的实际行为不变。
    pub fn from_legacy(level: ThinkingLevel) -> Self {
        Self {
            batch: ThinkingLevel::Off,
            objective: level,
            subjective: level,
            classify: ThinkingLevel::Off,
            recheck: level,
            review: level,
        }
    }
}

impl Default for ThinkingScopes {
    fn default() -> Self {
        Self::from_legacy(ThinkingLevel::default())
    }
}

/// 调用方看到的完整配置（AK 已还原）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AiConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    /// 六个作答作用域各自的深度思考档位
    pub thinking_scopes: ThinkingScopes,
    /// 学生基本信息：全局作答规则，随配置一起读出来
    pub student: StudentProfile,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            base_url: DEFAULT_BASE_URL.to_string(),
            model: DEFAULT_MODEL.to_string(),
            thinking_scopes: ThinkingScopes::default(),
            student: StudentProfile::default(),
        }
    }
}

/// `ai_config.json` 的结构
#[derive(Serialize, Deserialize, Default)]
struct StoredConfig {
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    model: String,
    /// 缺失时按默认档（高）读取：与接口自身的默认一致
    ///
    /// 这是旧版本唯一的档位字段。新版仍写它（镜像主观题档位），
    /// 只为让旧版本读到合理值；读取时它只参与迁移。
    #[serde(default)]
    thinking: ThinkingLevel,
    /// 分作用域档位；旧文件没有这个字段，读取时按 `thinking` 迁移
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thinking_scopes: Option<ThinkingScopes>,
    /// 学生基本信息（不含敏感信息，与模型配置同存）
    #[serde(default)]
    student: StudentProfile,
    /// 网关是否接受 `thinking` / `reasoning_effort` 两个字段（`None` = 未探测）
    ///
    /// 默认乐观：只有真的被 400 拒过一次才写 `false`。写 `false` 后就不再往
    /// 请求体里塞这两个字段——第三方中转网关对未知字段的处置是直接 400，
    /// 那会让整卷全挂。换 `base_url` 等于换网关，`save()` 里会清回 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thinking_supported: Option<bool>,
    /// 旧版本字段：迁移时写入 `ai_key.bin`，随后从 JSON 中删除
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_key: Option<String>,
}

pub struct AiStore {
    dir: PathBuf,
}

impl StoredConfig {
    /// 分作用域档位；旧文件没有这个字段时按全局档位迁移
    fn scopes(&self) -> ThinkingScopes {
        self.thinking_scopes
            .unwrap_or_else(|| ThinkingScopes::from_legacy(self.thinking))
    }
}

impl AiStore {
    pub fn new(dir: &Path) -> Self {
        // 只记第一次：探测结论的读写（见 `STORE_DIR`）需要知道配置目录
        let _ = STORE_DIR.set(dir.to_path_buf());
        Self {
            dir: dir.to_path_buf(),
        }
    }

    fn config_path(&self) -> PathBuf {
        self.dir.join(CONFIG_FILE)
    }

    fn key_path(&self) -> PathBuf {
        self.dir.join(KEY_FILE)
    }

    /// 读配置；首次读取旧格式时会完成迁移
    pub fn load(&self) -> Result<AiConfig> {
        let mut stored = self.load_stored()?;

        // 旧版本把 api_key 直接写在 ai_config.json 里：迁移到独立文件并重写 JSON
        if let Some(old) = stored.api_key.take() {
            let old = old.trim().to_string();
            if !old.is_empty() && !self.key_path().exists() {
                self.save_key(&old)?;
            }
            self.save_config(
                &stored.base_url,
                &stored.model,
                stored.scopes(),
                &stored.student,
                stored.thinking_supported,
            )?;
        }

        let api_key = self.load_key()?.unwrap_or_default();
        let scopes = stored.scopes();
        Ok(AiConfig {
            api_key,
            base_url: stored.base_url,
            model: stored.model,
            thinking_scopes: scopes,
            student: stored.student,
        })
    }

    /// 保存模型配置：JSON 只写非敏感字段，AK 单独乱序加密
    ///
    /// 学生信息与深度思考档位不经过这个入口：调用方这里只填了模型三项，
    /// 用 `cfg.student` 落盘会清空用户填的学生信息，档位也会被覆盖回默认值。
    pub fn save(&self, cfg: &AiConfig) -> Result<()> {
        let key = cfg.api_key.trim();
        if key.is_empty() {
            return Err(AppError::Api("API Key 不能为空".into()));
        }
        let stored = self.load_stored()?;
        // 换 base_url 等于换网关：旧结论不能带过去，清回 None 让下次重新探测
        let support = if same_gateway(&stored.base_url, &cfg.base_url) {
            stored.thinking_supported
        } else {
            None
        };
        self.save_config(
            &cfg.base_url,
            &cfg.model,
            stored.scopes(),
            &stored.student,
            support,
        )?;
        self.save_key(key)
    }

    /// 只保存学生基本信息，不动模型、Key 与深度思考
    pub fn save_student(&self, student: &StudentProfile) -> Result<()> {
        let stored = self.load_stored()?;
        self.save_config(
            &stored.base_url,
            &stored.model,
            stored.scopes(),
            student,
            stored.thinking_supported,
        )
    }

    /// 只保存深度思考档位，不动模型、Key 与学生信息
    ///
    /// 这里是**唯一的档位写入口**，所以也是「用户要重试」的唯一信号：把
    /// `thinking_supported` 清回 None，让下一道题重新探测一次。否则网关降级过
    /// 一次之后，用户改档位、换 Key 都再也开不回思考——功能看起来就是坏了。
    /// （`save` 里不能这么干：那是保存学生/模型名的路径，每次启动都会多挨一次 400。）
    pub fn save_thinking_scopes(&self, scopes: ThinkingScopes) -> Result<()> {
        let stored = self.load_stored()?;
        self.save_config(
            &stored.base_url,
            &stored.model,
            scopes,
            &stored.student,
            None,
        )
    }

    /// 记录一次探测结论：`false` = 该网关不认 `thinking` / `reasoning_effort`
    ///
    /// 只落非敏感字段，模型、档位、学生信息、Key 全部原样保留。
    pub fn save_thinking_support(&self, supported: bool) -> Result<()> {
        let stored = self.load_stored()?;
        self.save_config(
            &stored.base_url,
            &stored.model,
            stored.scopes(),
            &stored.student,
            Some(supported),
        )
    }

    /// 脱敏视图：前端只用来显示「已接入 / 未接入」
    pub fn view(&self) -> Result<AiConfigView> {
        let cfg = self.load()?;
        Ok(AiConfigView {
            configured: !cfg.api_key.trim().is_empty(),
            api_key_masked: mask_key(&cfg.api_key),
            base_url: cfg.base_url,
            model: cfg.model,
            thinking_scopes: cfg.thinking_scopes,
            student: cfg.student,
        })
    }

    fn load_stored(&self) -> Result<StoredConfig> {
        let path = self.config_path();
        if !path.exists() {
            return Ok(StoredConfig {
                base_url: DEFAULT_BASE_URL.to_string(),
                model: DEFAULT_MODEL.to_string(),
                thinking: ThinkingLevel::default(),
                thinking_scopes: None,
                student: StudentProfile::default(),
                thinking_supported: None,
                api_key: None,
            });
        }
        let text = fs::read_to_string(&path)
            .map_err(|e| AppError::Store(format!("读取 {} 失败: {e}", path.display())))?;
        let mut cfg: StoredConfig = serde_json::from_str(&text)
            .map_err(|e| AppError::Store(format!("解析 {} 失败: {e}", path.display())))?;
        if cfg.base_url.trim().is_empty() {
            cfg.base_url = DEFAULT_BASE_URL.to_string();
        }
        cfg.model = normalize_model(&cfg.model);
        Ok(cfg)
    }

    fn save_config(
        &self,
        base_url: &str,
        model: &str,
        scopes: ThinkingScopes,
        student: &StudentProfile,
        thinking_supported: Option<bool>,
    ) -> Result<()> {
        let stored = StoredConfig {
            base_url: base_url.trim().to_string(),
            model: model.trim().to_string(),
            // 旧字段镜像主观题档位：只用于旧版本读取与缺失迁移
            thinking: scopes.subjective,
            thinking_scopes: Some(scopes),
            student: student.clone(),
            thinking_supported,
            api_key: None,
        };
        let text = serde_json::to_string_pretty(&stored)
            .map_err(|e| AppError::Store(format!("序列化 AI 配置失败: {e}")))?;
        let path = self.config_path();
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, text)
            .map_err(|e| AppError::Store(format!("写入 {} 失败: {e}", tmp.display())))?;
        fs::rename(&tmp, &path)
            .map_err(|e| AppError::Store(format!("替换 {} 失败: {e}", path.display())))?;
        Ok(())
    }

    fn save_key(&self, key: &str) -> Result<()> {
        let shuffled = shuffled(key.as_bytes())?;
        crate::secret::seal(&self.key_path(), &shuffled)
    }

    fn load_key(&self) -> Result<Option<String>> {
        let path = self.key_path();
        let Some(bytes) = crate::secret::open(&path)? else {
            if path.exists() {
                return Err(AppError::Store(
                    "AI Key 文件格式无法识别，请重新填写 Key".into(),
                ));
            }
            return Ok(None);
        };
        let raw = unshuffled(&bytes)?;
        let key = String::from_utf8(raw)
            .map_err(|_| AppError::Store("AI Key 内容不是合法文本，请重新填写".into()))?;
        let key = key.trim().to_string();
        if key.is_empty() {
            return Ok(None);
        }
        if !key.starts_with("sk-") || !(20..=200).contains(&key.len()) {
            return Err(AppError::Store("AI Key 已损坏，请重新填写".into()));
        }
        Ok(Some(key))
    }
}

/// 网关是否接受思考字段：读盘上记录的结论（不读 Key）
///
/// `DeepSeekSolver::new` 手上只有 `&AiConfig`，没有目录；给它加参数会牵动
/// `cmd_ai`、`agent::shared` 等不属于本次改动的文件。这条路让探测结论能跨构造传递。
/// 没注册目录、读盘失败、或盘上的结论属于**另一个** base_url 时返回 `None`，
/// 一律当作支持——探测本来就是「先乐观，被 400 教育一次」。
pub(crate) fn stored_thinking_support(base_url: &str) -> Option<bool> {
    let store = registry_store()?;
    let stored = store.load_stored().ok()?;
    if !same_gateway(&stored.base_url, base_url) {
        return None;
    }
    stored.thinking_supported
}

/// 记录一次探测结论；失败只写日志，不影响答题主流程
pub(crate) fn record_thinking_support(base_url: &str, supported: bool) {
    let Some(store) = registry_store() else {
        return;
    };
    match store.load_stored() {
        // 盘上配的 base_url 与请求用的不一致，说明这份结论不属于当前网关，不写
        Ok(stored) if same_gateway(&stored.base_url, base_url) => {
            if let Err(e) = store.save_thinking_support(supported) {
                crate::diag::log("ai", &format!("thinking.support 落盘失败: {e}"));
            }
        }
        Ok(_) => {}
        Err(e) => crate::diag::log("ai", &format!("thinking.support 读配置失败: {e}")),
    }
}

/// 用进程内注册的目录开一个临时 `AiStore`（不落新状态）
fn registry_store() -> Option<AiStore> {
    STORE_DIR.get().map(|dir| AiStore { dir: dir.clone() })
}

/// 两个 base_url 是否指向同一个网关
///
/// 比较前统一大小写、去掉尾部 `/`：把用户手填的 `https://api.deepseek.com/`
/// 与存量 `https://api.deepseek.com` 判成不同网关，会让每次保存都清掉探测结论，
/// 白挨一次 400。
fn same_gateway(a: &str, b: &str) -> bool {
    normalize_base(a) == normalize_base(b)
}

fn normalize_base(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    while s.ends_with('/') {
        s.pop();
    }
    s
}

/// 旧默认模型名 → 新默认模型；其他名字原样返回
///
/// 旧版本默认写的是 `deepseek-chat`。只在名字仍是这个旧默认（或为空）时迁移，
/// 用户自己填过的模型名一律不动。
fn normalize_model(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "deepseek-chat" {
        return DEFAULT_MODEL.to_string();
    }
    trimmed.to_string()
}

/// 打乱：`shuffled[i] = original[perm[i]]`
fn shuffled(original: &[u8]) -> Result<Vec<u8>> {
    let perm = permutation(original.len())?;
    let mut out = vec![0u8; original.len()];
    for (i, &src) in perm.iter().enumerate() {
        out[i] = original[src];
    }
    Ok(out)
}

/// 还原：`original[perm[i]] = shuffled[i]`
fn unshuffled(buffered: &[u8]) -> Result<Vec<u8>> {
    let perm = permutation(buffered.len())?;
    let mut out = vec![0u8; buffered.len()];
    for (i, &dst) in perm.iter().enumerate() {
        out[dst] = buffered[i];
    }
    Ok(out)
}

/// 由 DEK 与长度派生一个 Fisher-Yates 置换
///
/// xorshift64 只负责生成可复现的随机序列；真正的保密性由 AES-GCM 提供，
/// 置换是「即使密文被解开也不直接看到 Key 顺序」的第二层。
fn permutation(n: usize) -> Result<Vec<usize>> {
    let seed_key = seed_key()?;
    let mut hasher = Sha256::new();
    hasher.update(seed_key);
    hasher.update(b"qq.ak.v1");
    hasher.update((n as u64).to_be_bytes());
    let digest = hasher.finalize();
    let mut seed = u64::from_be_bytes(
        digest[..8]
            .try_into()
            .map_err(|_| AppError::Store("派生 AK 置换种子失败".into()))?,
    );
    if seed == 0 {
        // xorshift 的 0 是不动点，换一个非零常量
        seed = 0x9E37_79B9_7F4A_7C15;
    }

    let mut perm: Vec<usize> = (0..n).collect();
    for i in (1..n).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let j = (seed % (i as u64 + 1)) as usize;
        perm.swap(i, j);
    }
    Ok(perm)
}

/// 置换种子材料
///
/// Android 用真实 DEK；桌面端不在本轮加固范围（文件本来就不加密），
/// 用固定值保证同一台机器上可逆即可。
#[cfg(target_os = "android")]
fn seed_key() -> Result<[u8; 32]> {
    crate::secret::dek()
}

#[cfg(not(target_os = "android"))]
fn seed_key() -> Result<[u8; 32]> {
    Ok([0u8; 32])
}

/// `sk-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` → `sk-xxxx****xxx`
fn mask_key(key: &str) -> String {
    let key = key.trim();
    if key.is_empty() {
        return String::new();
    }
    // 太短的 key 直接全遮，避免「脱敏」反而泄露
    if key.chars().count() <= 10 {
        return "****".to_string();
    }
    let head: String = key.chars().take(6).collect();
    let tail: String = key
        .chars()
        .rev()
        .take(3)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{head}****{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 只迁移旧默认模型名，自定义模型必须原样保留
    #[test]
    fn migrates_only_the_old_default_model() {
        assert_eq!(normalize_model("deepseek-chat"), "deepseek-flash");
        assert_eq!(normalize_model("  "), "deepseek-flash");
        assert_eq!(normalize_model("deepseek-flash"), "deepseek-flash");
        assert_eq!(normalize_model("deepseek-reasoner"), "deepseek-reasoner");
    }

    /// 思考档位的字符串映射：关必须能和「低」区分开
    #[test]
    fn thinking_level_roundtrip() {
        assert_eq!(ThinkingLevel::parse("off").unwrap(), ThinkingLevel::Off);
        assert_eq!(ThinkingLevel::parse("low").unwrap(), ThinkingLevel::Low);
        assert_eq!(ThinkingLevel::parse("MEDIUM").unwrap(), ThinkingLevel::Medium);
        assert_eq!(ThinkingLevel::parse("high").unwrap(), ThinkingLevel::High);
        assert!(ThinkingLevel::parse("on").is_err());
        // 默认档是「高」：与接口自身的默认一致
        assert_eq!(ThinkingLevel::default(), ThinkingLevel::High);
    }

    /// 测试用临时目录；同一进程里两条测试并行，名字必须各自独立
    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qq-ai-store-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 探测结论必须只改 `thinking_supported`，模型 / 档位 / 网关一个都不许动
    #[test]
    fn thinking_support_roundtrip_keeps_other_fields() {
        // 直接用结构体字面量，避免动到进程级 STORE_DIR（那会串到别的测试里）
        let store = AiStore {
            dir: temp_dir("support"),
        };
        store
            .save_config(
                "https://relay.example.com/",
                "deepseek-flash",
                ThinkingScopes::from_legacy(ThinkingLevel::Low),
                &StudentProfile::default(),
                None,
            )
            .unwrap();
        // 没探测过的网关：None，不能预设成 false 把思考关掉
        assert_eq!(store.load_stored().unwrap().thinking_supported, None);

        store.save_thinking_support(false).unwrap();
        assert_eq!(store.load_stored().unwrap().thinking_supported, Some(false));
        // 落盘的是「一条探测结论」，不是整份配置：其余字段必须原样
        let stored = store.load_stored().unwrap();
        assert_eq!(stored.scopes().subjective, ThinkingLevel::Low);
        assert_eq!(stored.scopes().batch, ThinkingLevel::Off);
        assert_eq!(stored.model, "deepseek-flash");
        assert_eq!(stored.base_url, "https://relay.example.com/");

        store.save_thinking_support(true).unwrap();
        assert_eq!(store.load_stored().unwrap().thinking_supported, Some(true));
        let _ = fs::remove_dir_all(&store.dir);
    }

    /// 换网关必须重新探测：base_url 变了就清回 None，同一个网关则保留
    #[test]
    fn saving_another_gateway_resets_probe() {
        let dir = temp_dir("gateway");
        let store = AiStore { dir: dir.clone() };
        store
            .save_config(
                "https://a.example.com",
                "deepseek-flash",
                ThinkingScopes::from_legacy(ThinkingLevel::Medium),
                &StudentProfile::default(),
                Some(false),
            )
            .unwrap();

        // 同一个网关（只差尾部斜杠与大小写）：结论跟着走，不白挨一次 400
        let mut cfg = AiConfig {
            api_key: "sk-test-0123456789abcdef".to_string(),
            base_url: "https://A.example.com/".to_string(),
            ..AiConfig::default()
        };
        store.save(&cfg).unwrap();
        assert_eq!(store.load_stored().unwrap().thinking_supported, Some(false));

        // 真换了网关：旧结论作废
        cfg.base_url = "https://b.example.com".to_string();
        store.save(&cfg).unwrap();
        assert_eq!(store.load_stored().unwrap().thinking_supported, None);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 用户改档位 = 要求重新探测：`save_thinking` 必须把探测结论清回 None
    ///
    /// 否则降级过一次之后（`thinking_supported = Some(false)` 已落盘），用户在
    /// 设置里换档位、换 Key 都再也开不回思考——功能看起来就是坏了。
    #[test]
    fn changing_thinking_level_reprobes_gateway() {
        let dir = temp_dir("reprobe");
        let base_url = "https://relay.example.com";
        let store = AiStore { dir: dir.clone() };
        store
            .save_config(
                base_url,
                "deepseek-flash",
                ThinkingScopes::from_legacy(ThinkingLevel::High),
                &StudentProfile::default(),
                None,
            )
            .unwrap();
        // 探测结论的读写走进程级目录：这里第一条设它的测试，之后没人会改
        let _ = STORE_DIR.set(dir.clone());
        store.save_thinking_support(false).unwrap();
        assert_eq!(stored_thinking_support(base_url), Some(false));

        store
            .save_thinking_scopes(ThinkingScopes::from_legacy(ThinkingLevel::Low))
            .unwrap();
        assert_eq!(
            stored_thinking_support(base_url),
            None,
            "改档位后必须重新探测，否则降级过就再也开不回来"
        );
        let stored = store.load_stored().unwrap();
        assert_eq!(stored.scopes().subjective, ThinkingLevel::Low);
        assert_eq!(stored.thinking_supported, None);
        let _ = fs::remove_dir_all(&dir);
    }

    /// base_url 归一化：只抹尾部斜杠与大小写，路径不能被吞掉
    #[test]
    fn gateway_compare_ignores_trailing_slash_only() {
        assert!(same_gateway(
            "https://api.deepseek.com",
            "https://API.deepseek.com/"
        ));
        assert!(same_gateway("  https://x.y/  ", "https://x.y"));
        assert!(!same_gateway("https://x.y", "https://x.y/v1"));
        assert!(!same_gateway("https://x.y", "https://z.y"));
    }
}
