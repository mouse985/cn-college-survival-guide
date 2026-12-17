// [qingqian] codex-otel 占位实现：青签无遥测。真实 crate 的 global()/global_statsig_metrics_settings()
// 在未初始化时本来就返回 None；本 crate 恒返回 None，调用点的 if let Some(...) 全部跳过。
// 类型形状按 vendored windows-sandbox 的实际用法保留。

/// 指标上报句柄。青签下 global() 恒为 None，本类型不会被构造。
#[derive(Debug)]
pub struct Metrics;

impl Metrics {
    pub fn counter(&self, _name: &str, _inc: i64, _tags: &[(&str, &str)]) -> anyhow::Result<()> {
        Ok(())
    }
}

/// 提权 setup 传给 WFP 安装器的 Statsig 环境配置。青签下恒为 None。
/// （原类型经提权载荷传输，需要 serde。）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StatsigMetricsSettings {
    pub environment: String,
}

/// Setup 助手内的指标 provider。青签下 metrics() 恒为 None。
#[derive(Debug)]
pub struct OtelProvider;

impl OtelProvider {
    pub fn metrics(&self) -> Option<Metrics> {
        None
    }

    pub fn shutdown(self) {}
}

pub struct BlockingHttpService<'a> {
    pub environment: &'a str,
    pub name: &'a str,
    pub version: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub enum BlockingMetricsDestination {
    Statsig,
}

impl BlockingHttpService<'_> {
    pub fn metrics(
        self,
        _destination: BlockingMetricsDestination,
    ) -> anyhow::Result<Option<OtelProvider>> {
        Ok(None)
    }
}

/// 进程级指标句柄。青签无遥测，恒为 None。
pub fn global() -> Option<&'static Metrics> {
    None
}

/// 进程级 Statsig 配置。青签无遥测，恒为 None。
pub fn global_statsig_metrics_settings() -> Option<StatsigMetricsSettings> {
    None
}
