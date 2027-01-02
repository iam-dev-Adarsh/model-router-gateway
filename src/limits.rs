use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use serde::Serialize;

use crate::config::RateLimitsConfig;

pub const MINUTE_MS: u64 = 60_000;
pub const DAY_MS: u64 = 86_400_000;

/// Effective limits for one key after config defaults and per key overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct KeyLimits {
    pub requests_per_minute: u64,
    pub tokens_per_minute: u64,
    pub daily_token_quota: u64,
}

impl KeyLimits {
    pub fn for_key(config: &RateLimitsConfig, key: &str) -> KeyLimits {
        let base = KeyLimits {
            requests_per_minute: u64::from(config.requests_per_minute),
            tokens_per_minute: config.tokens_per_minute,
            daily_token_quota: config.daily_token_quota,
        };
        match config.keys.get(key) {
            Some(overrides) => KeyLimits {
                requests_per_minute: overrides
                    .requests_per_minute
                    .map(u64::from)
                    .unwrap_or(base.requests_per_minute),
                tokens_per_minute: overrides
                    .tokens_per_minute
                    .unwrap_or(base.tokens_per_minute),
                daily_token_quota: overrides
                    .daily_token_quota
                    .unwrap_or(base.daily_token_quota),
            },
            None => base,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitKind {
    RequestsPerMinute,
    TokensPerMinute,
    DailyQuota,
}

impl LimitKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LimitKind::RequestsPerMinute => "requests_per_minute",
            LimitKind::TokensPerMinute => "tokens_per_minute",
            LimitKind::DailyQuota => "daily_token_quota",
        }
    }

    pub fn window(self) -> &'static str {
        match self {
            LimitKind::DailyQuota => "day",
            _ => "minute",
        }
    }
}

/// Why a key is over a limit and when the window resets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitRejection {
    pub kind: LimitKind,
    pub limit: u64,
    pub used: u64,
    pub reset_at_ms: u64,
    pub retry_after_s: u64,
}

impl LimitRejection {
    pub fn message(&self, key: &str) -> String {
        format!(
            "key `{key}` is over its {} limit ({}, used {}); resets at {} ms (in {} s)",
            self.kind.as_str(),
            describe_limit(self.kind, self.limit),
            self.used,
            self.reset_at_ms,
            self.retry_after_s
        )
    }
}

fn describe_limit(kind: LimitKind, limit: u64) -> String {
    match kind {
        LimitKind::RequestsPerMinute => format!("{limit} requests per minute"),
        LimitKind::TokensPerMinute => format!("{limit} tokens per minute"),
        LimitKind::DailyQuota => format!("{limit} tokens per day"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeyLimitSnapshot {
    pub key: String,
    pub limits: KeyLimits,
    pub used_requests: u64,
    pub used_tokens: u64,
    pub used_daily_tokens: u64,
    pub minute_reset_at_ms: u64,
    pub day_reset_at_ms: u64,
}

#[derive(Default)]
struct Bucket {
    minute: u64,
    requests: u64,
    tokens: u64,
    day: u64,
    day_tokens: u64,
}

impl Bucket {
    fn at(now_ms: u64) -> Bucket {
        Bucket {
            minute: now_ms / MINUTE_MS,
            day: now_ms / DAY_MS,
            ..Bucket::default()
        }
    }

    fn refresh(&mut self, now_ms: u64) {
        let minute = now_ms / MINUTE_MS;
        if self.minute != minute {
            self.minute = minute;
            self.requests = 0;
            self.tokens = 0;
        }
        let day = now_ms / DAY_MS;
        if self.day != day {
            self.day = day;
            self.day_tokens = 0;
        }
    }
}

/// Counters for per key limits. All methods take the time in epoch milliseconds,
/// so window arithmetic can be tested with any clock.
#[derive(Default)]
pub struct Limiter {
    buckets: Mutex<BTreeMap<String, Bucket>>,
}

impl Limiter {
    pub fn new() -> Limiter {
        Limiter::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Bucket>> {
        self.buckets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Check all three limits for one request and, when allowed, count the request.
    /// Order: requests per minute, then tokens per minute, then the daily quota.
    /// A rejected request does not use a request slot and counts no tokens.
    pub fn check(&self, key: &str, limits: &KeyLimits, now_ms: u64) -> Result<(), LimitRejection> {
        let mut buckets = self.lock();
        let bucket = buckets
            .entry(key.to_string())
            .or_insert_with(|| Bucket::at(now_ms));
        bucket.refresh(now_ms);
        let minute_reset = (now_ms / MINUTE_MS + 1) * MINUTE_MS;
        let day_reset = (now_ms / DAY_MS + 1) * DAY_MS;
        if bucket.requests >= limits.requests_per_minute {
            return Err(LimitRejection {
                kind: LimitKind::RequestsPerMinute,
                limit: limits.requests_per_minute,
                used: bucket.requests,
                reset_at_ms: minute_reset,
                retry_after_s: retry_after_s(now_ms, minute_reset),
            });
        }
        if bucket.tokens >= limits.tokens_per_minute {
            return Err(LimitRejection {
                kind: LimitKind::TokensPerMinute,
                limit: limits.tokens_per_minute,
                used: bucket.tokens,
                reset_at_ms: minute_reset,
                retry_after_s: retry_after_s(now_ms, minute_reset),
            });
        }
        if bucket.day_tokens >= limits.daily_token_quota {
            return Err(LimitRejection {
                kind: LimitKind::DailyQuota,
                limit: limits.daily_token_quota,
                used: bucket.day_tokens,
                reset_at_ms: day_reset,
                retry_after_s: retry_after_s(now_ms, day_reset),
            });
        }
        bucket.requests += 1;
        Ok(())
    }

    /// Add tokens used by a finished request to the minute and day windows.
    pub fn record_tokens(&self, key: &str, tokens: u64, now_ms: u64) {
        if tokens == 0 {
            return;
        }
        let mut buckets = self.lock();
        let bucket = buckets
            .entry(key.to_string())
            .or_insert_with(|| Bucket::at(now_ms));
        bucket.refresh(now_ms);
        bucket.tokens += tokens;
        bucket.day_tokens += tokens;
    }

    /// Current usage for every key seen so far plus keys named in the config.
    pub fn snapshot(&self, now_ms: u64, config: &RateLimitsConfig) -> Vec<KeyLimitSnapshot> {
        let minute = now_ms / MINUTE_MS;
        let day = now_ms / DAY_MS;
        let minute_reset = (minute + 1) * MINUTE_MS;
        let day_reset = (day + 1) * DAY_MS;
        let buckets = self.lock();
        let mut names: BTreeSet<String> = buckets.keys().cloned().collect();
        for name in config.keys.keys() {
            names.insert(name.clone());
        }
        names
            .into_iter()
            .map(|key| {
                let limits = KeyLimits::for_key(config, &key);
                let (used_requests, used_tokens, used_daily_tokens) = match buckets.get(&key) {
                    Some(bucket) => (
                        if bucket.minute == minute {
                            bucket.requests
                        } else {
                            0
                        },
                        if bucket.minute == minute {
                            bucket.tokens
                        } else {
                            0
                        },
                        if bucket.day == day {
                            bucket.day_tokens
                        } else {
                            0
                        },
                    ),
                    None => (0, 0, 0),
                };
                KeyLimitSnapshot {
                    key,
                    limits,
                    used_requests,
                    used_tokens,
                    used_daily_tokens,
                    minute_reset_at_ms: minute_reset,
                    day_reset_at_ms: day_reset,
                }
            })
            .collect()
    }
}

fn retry_after_s(now_ms: u64, reset_at_ms: u64) -> u64 {
    reset_at_ms
        .saturating_sub(now_ms)
        .saturating_add(999)
        .div_euclid(1000)
        .max(1)
}
