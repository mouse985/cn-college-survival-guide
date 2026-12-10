//! 接口采集的限频器
//!
//! 设计见 `docs/主控智能体-设计.md` 第 4.3 节。接口取题是主控唯一会「主动发请求」
//! 的地方，必须严格限频：
//! - 同一入口串行（并发 1）；
//! - 两次请求之间至少间隔 `min_interval_ms`；
//! - 失败按 1s / 2s / 4s 指数退避，超过重试上限即熔断；
//! - 单任务请求数有硬上限，异常放大时立刻停。
//!
//! 熔断后不再放行任何请求，由调度层把整卷标记为失败并上报，不做「换条路继续」。

use crate::error::{AppError, Result};

/// 限频参数
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateLimitPolicy {
    /// 两次请求之间的最小间隔
    pub min_interval_ms: u64,
    /// 连续失败多少次后熔断
    pub max_retries: u32,
    /// 单任务请求数硬上限
    pub max_requests: usize,
}

impl Default for RateLimitPolicy {
    fn default() -> Self {
        Self {
            min_interval_ms: 300,
            max_retries: 3,
            max_requests: 500,
        }
    }
}

/// 接口采集限频器
pub struct RateLimiter {
    policy: RateLimitPolicy,
    /// 上一次请求的计划发出时刻
    last_ms: Option<u64>,
    requests: usize,
    failures: u32,
    tripped: Option<String>,
}

impl RateLimiter {
    pub fn new(policy: RateLimitPolicy) -> Self {
        Self {
            policy,
            last_ms: None,
            requests: 0,
            failures: 0,
            tripped: None,
        }
    }

    pub fn policy(&self) -> &RateLimitPolicy {
        &self.policy
    }

    pub fn requests(&self) -> usize {
        self.requests
    }

    /// 熔断原因；`None` 表示尚未熔断
    pub fn tripped(&self) -> Option<&str> {
        self.tripped.as_deref()
    }

    /// 取一次发送许可，返回需要等待的毫秒数
    ///
    /// 调用方按返回值 sleep 后再发请求。这里只做记账，不真的 sleep——
    /// 便于单测用注入的时间戳验证节奏。
    pub fn acquire(&mut self, now_ms: u64) -> Result<u64> {
        if let Some(reason) = &self.tripped {
            return Err(AppError::Api(format!("采集已熔断：{reason}")));
        }
        if self.requests >= self.policy.max_requests {
            self.tripped = Some(format!("单任务请求数超过 {} 次", self.policy.max_requests));
            return Err(AppError::Api(
                self.tripped.clone().unwrap_or_default(),
            ));
        }
        let wait = match self.last_ms {
            Some(last) => self
                .policy
                .min_interval_ms
                .saturating_sub(now_ms.saturating_sub(last)),
            None => 0,
        };
        self.last_ms = Some(now_ms.saturating_add(wait));
        self.requests += 1;
        Ok(wait)
    }

    /// 请求成功：清空连续失败计数
    pub fn record_success(&mut self) {
        self.failures = 0;
    }

    /// 请求失败：返回下一次重试前的退避毫秒数；超过重试上限则熔断
    pub fn record_failure(&mut self) -> Result<u64> {
        self.failures += 1;
        if self.failures > self.policy.max_retries {
            self.tripped = Some(format!("连续失败超过 {} 次", self.policy.max_retries));
            return Err(AppError::Api(
                self.tripped.clone().unwrap_or_default(),
            ));
        }
        Ok(backoff_ms(self.failures))
    }

    /// 外部主动熔断（例如接口明确返回风控/限流）
    pub fn trip(&mut self, reason: impl Into<String>) {
        self.tripped = Some(reason.into());
    }
}

/// 第 `attempt` 次失败后的退避：1s / 2s / 4s / 8s …（上限 64s）
pub fn backoff_ms(attempt: u32) -> u64 {
    let shift = attempt.saturating_sub(1).min(6);
    1000u64.saturating_mul(1u64 << shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> RateLimitPolicy {
        RateLimitPolicy {
            min_interval_ms: 300,
            max_retries: 2,
            max_requests: 3,
        }
    }

    #[test]
    fn first_request_has_no_wait() {
        let mut limiter = RateLimiter::new(policy());
        assert_eq!(limiter.acquire(1_000).unwrap(), 0);
        assert_eq!(limiter.requests(), 1);
    }

    #[test]
    fn enforces_min_interval() {
        let mut limiter = RateLimiter::new(policy());
        limiter.acquire(1_000).unwrap();
        // 只过了 100ms，还要再等 200ms
        assert_eq!(limiter.acquire(1_100).unwrap(), 200);
        // 上一请求计划在 1300ms 发出；到 1500ms 时已经等够
        assert_eq!(limiter.acquire(1_500).unwrap(), 0);
    }

    #[test]
    fn trips_after_request_cap() {
        let mut limiter = RateLimiter::new(policy());
        limiter.acquire(0).unwrap();
        limiter.acquire(1_000).unwrap();
        limiter.acquire(2_000).unwrap();
        let err = limiter.acquire(3_000).unwrap_err();
        assert!(err.to_string().contains("超过 3 次"));
        assert!(limiter.tripped().is_some());
        // 熔断后继续调用仍然失败
        assert!(limiter.acquire(4_000).is_err());
    }

    #[test]
    fn backoff_sequence_is_exponential() {
        assert_eq!(backoff_ms(1), 1_000);
        assert_eq!(backoff_ms(2), 2_000);
        assert_eq!(backoff_ms(3), 4_000);
        assert_eq!(backoff_ms(4), 8_000);
        assert_eq!(backoff_ms(10), 64_000);
    }

    #[test]
    fn failure_budget_then_fuse() {
        let mut limiter = RateLimiter::new(policy());
        assert_eq!(limiter.record_failure().unwrap(), 1_000);
        assert_eq!(limiter.record_failure().unwrap(), 2_000);
        // 第 3 次失败超过 max_retries=2
        assert!(limiter.record_failure().is_err());
        assert!(limiter.tripped().is_some());
    }

    #[test]
    fn success_resets_failure_streak() {
        let mut limiter = RateLimiter::new(policy());
        limiter.record_failure().unwrap();
        limiter.record_success();
        // 重置后重新从 1s 起算
        assert_eq!(limiter.record_failure().unwrap(), 1_000);
    }

    #[test]
    fn manual_trip_blocks_requests() {
        let mut limiter = RateLimiter::new(policy());
        limiter.trip("接口返回风控");
        let err = limiter.acquire(0).unwrap_err();
        assert!(err.to_string().contains("风控"));
    }
}
