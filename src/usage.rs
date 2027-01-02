use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::Serialize;

use crate::limits::DAY_MS;

/// Tokens and cost totals for one key, one backend or one day.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct UsageTotals {
    pub requests: u64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_usd: f64,
}

impl UsageTotals {
    fn add(&mut self, tokens_in: u32, tokens_out: u32, cost_usd: f64) {
        self.requests += 1;
        self.tokens_in += u64::from(tokens_in);
        self.tokens_out += u64::from(tokens_out);
        self.cost_usd = round8(self.cost_usd + cost_usd);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct KeyUsage {
    pub key: String,
    #[serde(flatten)]
    pub totals: UsageTotals,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackendUsage {
    pub backend: String,
    #[serde(flatten)]
    pub totals: UsageTotals,
}

#[derive(Debug, Clone, Serialize)]
pub struct DayUsage {
    pub day: String,
    #[serde(flatten)]
    pub totals: UsageTotals,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageSnapshot {
    pub since_start: UsageTotals,
    pub by_key: Vec<KeyUsage>,
    pub by_backend: Vec<BackendUsage>,
    pub days: Vec<DayUsage>,
}

#[derive(Default)]
struct Inner {
    by_key: BTreeMap<String, UsageTotals>,
    by_backend: BTreeMap<String, UsageTotals>,
    by_day: BTreeMap<String, UsageTotals>,
}

/// Running cost and token totals since start, plus one bucket per UTC day.
#[derive(Default)]
pub struct UsageTracker {
    inner: Mutex<Inner>,
}

impl UsageTracker {
    pub fn new() -> UsageTracker {
        UsageTracker::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Debit one finished request to its key, its backend and the current day.
    pub fn record(
        &self,
        now_ms: u64,
        key: &str,
        backend: &str,
        tokens_in: u32,
        tokens_out: u32,
        cost_usd: f64,
    ) {
        let mut inner = self.lock();
        inner
            .by_key
            .entry(key.to_string())
            .or_default()
            .add(tokens_in, tokens_out, cost_usd);
        inner
            .by_backend
            .entry(backend.to_string())
            .or_default()
            .add(tokens_in, tokens_out, cost_usd);
        inner
            .by_day
            .entry(day_string(now_ms))
            .or_default()
            .add(tokens_in, tokens_out, cost_usd);
    }

    pub fn snapshot(&self) -> UsageSnapshot {
        let inner = self.lock();
        let mut since_start = UsageTotals::default();
        for totals in inner.by_key.values() {
            since_start.requests += totals.requests;
            since_start.tokens_in += totals.tokens_in;
            since_start.tokens_out += totals.tokens_out;
            since_start.cost_usd = round8(since_start.cost_usd + totals.cost_usd);
        }
        UsageSnapshot {
            since_start,
            by_key: inner
                .by_key
                .iter()
                .map(|(key, totals)| KeyUsage {
                    key: key.clone(),
                    totals: totals.clone(),
                })
                .collect(),
            by_backend: inner
                .by_backend
                .iter()
                .map(|(backend, totals)| BackendUsage {
                    backend: backend.clone(),
                    totals: totals.clone(),
                })
                .collect(),
            days: inner
                .by_day
                .iter()
                .map(|(day, totals)| DayUsage {
                    day: day.clone(),
                    totals: totals.clone(),
                })
                .collect(),
        }
    }
}

fn round8(value: f64) -> f64 {
    (value * 1e8).round() / 1e8
}

/// UTC day as `YYYY-MM-DD` from epoch milliseconds.
pub fn day_string(now_ms: u64) -> String {
    civil_from_days((now_ms / DAY_MS) as i64)
}

/// Convert days since 1970-01-01 to a date string (proleptic Gregorian calendar).
fn civil_from_days(days: i64) -> String {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}")
}
