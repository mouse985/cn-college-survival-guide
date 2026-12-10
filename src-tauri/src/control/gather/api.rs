//! 接口采集的限频包装
//!
//! 设计见 `docs/主控智能体-设计.md` 第 4.3 节。任何采集器套上这一层后：
//! - 串行、按最小间隔发送；
//! - 失败按 1s / 2s / 4s 退避重试；
//! - 超过重试上限或请求数上限立即熔断，不再放行。

use std::time::Duration;

use crate::error::{AppError, Result};

use super::super::ir::QuestionIR;
use super::super::ratelimit::{RateLimiter, RateLimitPolicy};
use super::Gather;

/// 限频采集器
pub struct RateLimited<G: Gather> {
    inner: G,
    limiter: RateLimiter,
}

impl<G: Gather> RateLimited<G> {
    pub fn new(inner: G, policy: RateLimitPolicy) -> Self {
        Self {
            inner,
            limiter: RateLimiter::new(policy),
        }
    }

    pub fn limiter(&self) -> &RateLimiter {
        &self.limiter
    }
}

impl<G: Gather> Gather for RateLimited<G> {
    async fn next(&mut self) -> Result<Option<QuestionIR>> {
        loop {
            let now = crate::diag::now_ms().max(0) as u64;
            let wait = self.limiter.acquire(now)?;
            if wait > 0 {
                tokio::time::sleep(Duration::from_millis(wait)).await;
            }
            match self.inner.next().await {
                Ok(next) => {
                    self.limiter.record_success();
                    return Ok(next);
                }
                Err(error) => {
                    // 失败后按退避重试；超过上限 record_failure 返回熔断错误
                    match self.limiter.record_failure() {
                        Ok(backoff) => {
                            crate::diag::log(
                                "control",
                                &format!("采集失败，{}ms 后重试：{error}", backoff),
                            );
                            tokio::time::sleep(Duration::from_millis(backoff)).await;
                        }
                        Err(fused) => {
                            return Err(AppError::Api(format!("{error}；{fused}")));
                        }
                    }
                }
            }
        }
    }
}
