//! Token-usage accounting and DeepSeek cost estimates.
//!
//! The chat client sums the `usage` object returned by every model call in one
//! assistant turn. This module converts that into cache-hit, uncached-input and
//! output totals, then estimates cost (in CNY) from DeepSeek's published
//! peak/idle prices for the official V4 models.

use chrono::{Datelike, NaiveDateTime, Timelike, Weekday};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Aggregated token usage for one assistant turn (or any sub-set of calls).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    /// Prompt tokens served from the context cache (`prompt_cache_hit_tokens`).
    #[serde(default)]
    pub cache_hit_tokens: u64,
    /// Prompt tokens not served from cache (`prompt_cache_miss_tokens`).
    #[serde(default)]
    pub cache_miss_tokens: u64,
    /// Cache-write tokens. DeepSeek's chat usage does not normally report a
    /// separate cache-write count; kept for API parity and custom gateways.
    #[serde(default)]
    pub cache_write_tokens: u64,
    /// Thinking tokens (already included in `completion_tokens`).
    #[serde(default)]
    pub reasoning_tokens: u64,
    /// Number of model calls summed into this usage record.
    #[serde(default)]
    pub calls: u32,
}

impl TokenUsage {
    /// Add one more API call's usage into this total.
    pub fn accumulate(&mut self, other: &TokenUsage) {
        self.prompt_tokens = self.prompt_tokens.saturating_add(other.prompt_tokens);
        self.completion_tokens = self
            .completion_tokens
            .saturating_add(other.completion_tokens);
        self.total_tokens = self.total_tokens.saturating_add(other.total_tokens);
        self.cache_hit_tokens = self
            .cache_hit_tokens
            .saturating_add(other.cache_hit_tokens);
        self.cache_miss_tokens = self
            .cache_miss_tokens
            .saturating_add(other.cache_miss_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(other.cache_write_tokens);
        self.reasoning_tokens = self
            .reasoning_tokens
            .saturating_add(other.reasoning_tokens);
        self.calls = self.calls.saturating_add(other.calls);
    }

    /// Percentage of prompt tokens served from cache, 0–100.
    pub fn cache_hit_rate_percent(&self) -> f64 {
        if self.prompt_tokens == 0 {
            0.0
        } else {
            100.0 * self.cache_hit_tokens as f64 / self.prompt_tokens as f64
        }
    }

    /// Parse the `usage` object of an OpenAI/DeepSeek chat-completion response.
    ///
    /// Handles both DeepSeek's flat `prompt_cache_hit_tokens` /
    /// `prompt_cache_miss_tokens` fields and OpenAI's nested
    /// `prompt_tokens_details.cached_tokens`. Missing cache fields are derived
    /// as far as possible; returns `None` when the payload has no usable usage.
    pub fn from_api_usage(usage: &Value) -> Option<TokenUsage> {
        if !usage.is_object() {
            return None;
        }
        let prompt_tokens = nonnegative_u64(usage, "prompt_tokens")
            .or_else(|| nonnegative_u64(usage, "input_tokens"));
        let completion_tokens = nonnegative_u64(usage, "completion_tokens")
            .or_else(|| nonnegative_u64(usage, "output_tokens"));
        let total_tokens = nonnegative_u64(usage, "total_tokens");
        if prompt_tokens.is_none() && completion_tokens.is_none() && total_tokens.is_none() {
            return None;
        }
        let prompt_tokens = prompt_tokens.unwrap_or(0);
        let completion_tokens = completion_tokens.unwrap_or(0);
        let total_tokens = total_tokens.unwrap_or(prompt_tokens.saturating_add(completion_tokens));

        let cache_hit_tokens = nonnegative_u64(usage, "prompt_cache_hit_tokens")
            .or_else(|| nested_nonnegative_u64(usage, "prompt_tokens_details", "cached_tokens"))
            .unwrap_or(0)
            .min(prompt_tokens);
        let cache_miss_tokens = nonnegative_u64(usage, "prompt_cache_miss_tokens")
            .unwrap_or_else(|| prompt_tokens.saturating_sub(cache_hit_tokens));
        let cache_write_tokens = nonnegative_u64(usage, "prompt_cache_write_tokens")
            .or_else(|| {
                nested_nonnegative_u64(usage, "prompt_tokens_details", "cache_creation_tokens")
            })
            .or_else(|| nonnegative_u64(usage, "cache_creation_input_tokens"))
            .unwrap_or(0);
        let reasoning_tokens = nested_nonnegative_u64(
            usage,
            "completion_tokens_details",
            "reasoning_tokens",
        )
        .unwrap_or(0);

        Some(TokenUsage {
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cache_hit_tokens,
            cache_miss_tokens,
            cache_write_tokens,
            reasoning_tokens,
            calls: 1,
        })
    }
}

fn nonnegative_u64(object: &Value, key: &str) -> Option<u64> {
    object
        .get(key)
        .and_then(|value| value.as_u64().or_else(|| value.as_str()?.parse().ok()))
}

fn nested_nonnegative_u64(object: &Value, outer: &str, inner: &str) -> Option<u64> {
    object
        .get(outer)
        .and_then(|value| nonnegative_u64(value, inner))
}

/// Peak-hour prices in CNY per million tokens. Idle-hour prices are half.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelPricing {
    /// Official model family label shown in the usage panel.
    pub label: &'static str,
    /// Cache-hit input, peak hours.
    pub cache_hit_peak_cny_per_million: f64,
    /// Uncached (cache-miss) input, peak hours.
    pub cache_miss_peak_cny_per_million: f64,
    /// Output tokens (reasoning tokens included), peak hours.
    pub output_peak_cny_per_million: f64,
}

/// DeepSeek-V4.1-Flash pricing (CNY / million tokens, peak hours).
pub const DEEPSEEK_FLASH_PRICING: ModelPricing = ModelPricing {
    label: "DeepSeek-V4.1-Flash",
    cache_hit_peak_cny_per_million: 0.04,
    cache_miss_peak_cny_per_million: 2.0,
    output_peak_cny_per_million: 8.0,
};

/// DeepSeek-V4-Pro pricing (CNY / million tokens, peak hours).
pub const DEEPSEEK_V4_PRO_PRICING: ModelPricing = ModelPricing {
    label: "DeepSeek-V4-Pro",
    cache_hit_peak_cny_per_million: 0.30,
    cache_miss_peak_cny_per_million: 9.0,
    output_peak_cny_per_million: 27.0,
};

/// Look up official DeepSeek pricing for a model identifier or served version.
pub fn pricing_for_model(model: &str) -> Option<ModelPricing> {
    let model = model.trim().to_ascii_lowercase();
    if model == "deepseek-flash"
        || model == "deepseek-chat"
        || model == "deepseek-reasoner"
        || model == "deepseek-v4-flash"
        || model == "deepseek-v4.1-flash"
        || model.starts_with("deepseek-v4-flash-")
        || model.starts_with("deepseek-v4.1-flash-")
    {
        Some(DEEPSEEK_FLASH_PRICING)
    } else if model == "deepseek-v4-pro" || model.starts_with("deepseek-v4-pro-") {
        Some(DEEPSEEK_V4_PRO_PRICING)
    } else {
        None
    }
}

/// Whether a local timestamp falls in DeepSeek's peak billing window:
/// Monday–Friday 09:00–12:00 or 14:00–18:00 Beijing time. Chinese statutory
/// holidays are not modelled, so holiday estimates are conservative.
pub fn is_peak_time(at: &str) -> bool {
    let naive = NaiveDateTime::parse_from_str(at.trim(), "%Y-%m-%d %H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(at.trim(), "%Y-%m-%d %H:%M"))
        .ok();
    let Some(naive) = naive else {
        // Unknown timestamps are treated as peak (the conservative estimate).
        return true;
    };
    if matches!(naive.weekday(), Weekday::Sat | Weekday::Sun) {
        return false;
    }
    let minutes = naive.hour() * 60 + naive.minute();
    (9 * 60..12 * 60).contains(&minutes) || (14 * 60..18 * 60).contains(&minutes)
}

/// Cost estimate for one usage total at a given moment.
#[derive(Clone, Debug, PartialEq)]
pub struct CostEstimate {
    pub model: String,
    pub pricing: ModelPricing,
    /// Whether peak (true) or idle (false) prices were applied.
    pub peak: bool,
    pub cache_hit_cny: f64,
    pub cache_miss_cny: f64,
    pub output_cny: f64,
    pub total_cny: f64,
}

/// Estimate CNY cost for a usage total using DeepSeek's official price table.
///
/// Returns `None` for models without a known official price (for example a
/// custom OpenAI-compatible model); the UI then shows token usage without a
/// currency amount.
pub fn estimate_cost(usage: &TokenUsage, model: &str, at: &str) -> Option<CostEstimate> {
    let pricing = pricing_for_model(model)?;
    let peak = is_peak_time(at);
    let factor = if peak { 1.0 } else { 0.5 };
    let per_million = 1_000_000.0;
    let cache_hit_cny =
        usage.cache_hit_tokens as f64 * pricing.cache_hit_peak_cny_per_million / per_million * factor;
    let cache_miss_cny = usage.cache_miss_tokens as f64
        * pricing.cache_miss_peak_cny_per_million
        / per_million
        * factor;
    let output_cny =
        usage.completion_tokens as f64 * pricing.output_peak_cny_per_million / per_million * factor;
    let total_cny = cache_hit_cny + cache_miss_cny + output_cny;
    Some(CostEstimate {
        model: model.trim().to_string(),
        pricing,
        peak,
        cache_hit_cny,
        cache_miss_cny,
        output_cny,
        total_cny,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_windows_follow_weekdays_and_beijing_hours() {
        assert!(is_peak_time("2026-12-29 09:00:00")); // Tuesday
        assert!(is_peak_time("2026-12-29 11:59:59"));
        assert!(!is_peak_time("2026-12-29 12:00:00"));
        assert!(is_peak_time("2026-12-29 14:00:00"));
        assert!(is_peak_time("2026-12-29 17:59:59"));
        assert!(!is_peak_time("2026-12-29 18:00:00"));
        assert!(!is_peak_time("2026-12-26 10:00:00")); // Saturday
        assert!(!is_peak_time("2026-12-27 15:00:00")); // Sunday
        assert!(is_peak_time("not-a-timestamp"));
    }

    #[test]
    fn parses_deepseek_usage_and_openai_cache_aliases() {
        let payload = serde_json::json!({
            "prompt_tokens": 1000,
            "completion_tokens": 200,
            "total_tokens": 1200,
            "prompt_cache_hit_tokens": 800,
            "prompt_cache_miss_tokens": 200,
            "completion_tokens_details": { "reasoning_tokens": 120 }
        });
        let usage = TokenUsage::from_api_usage(&payload).expect("usage parses");
        assert_eq!(usage.prompt_tokens, 1000);
        assert_eq!(usage.completion_tokens, 200);
        assert_eq!(usage.total_tokens, 1200);
        assert_eq!(usage.cache_hit_tokens, 800);
        assert_eq!(usage.cache_miss_tokens, 200);
        assert_eq!(usage.cache_write_tokens, 0);
        assert_eq!(usage.reasoning_tokens, 120);
        assert_eq!(usage.calls, 1);
        assert_eq!(usage.cache_hit_rate_percent(), 80.0);

        // OpenAI-style nested cache fields, missing total and missing miss count.
        let payload = serde_json::json!({
            "prompt_tokens": 500,
            "completion_tokens": 100,
            "prompt_tokens_details": { "cached_tokens": 300, "cache_creation_tokens": 50 }
        });
        let usage = TokenUsage::from_api_usage(&payload).expect("usage parses");
        assert_eq!(usage.total_tokens, 600);
        assert_eq!(usage.cache_hit_tokens, 300);
        assert_eq!(usage.cache_miss_tokens, 200);
        assert_eq!(usage.cache_write_tokens, 50);

        assert!(TokenUsage::from_api_usage(&serde_json::json!({})).is_none());
        assert!(TokenUsage::from_api_usage(&serde_json::json!("nope")).is_none());

        let mut total = TokenUsage::default();
        total.accumulate(&usage);
        total.accumulate(&usage);
        assert_eq!(total.calls, 2);
        assert_eq!(total.prompt_tokens, 1000);
        assert_eq!(total.completion_tokens, 200);
        assert_eq!(total.total_tokens, 1200);
    }

    #[test]
    fn estimates_peak_and_idle_flash_and_pro_costs() {
        let usage = TokenUsage {
            prompt_tokens: 1_000_000,
            completion_tokens: 1_000_000,
            total_tokens: 2_000_000,
            cache_hit_tokens: 900_000,
            cache_miss_tokens: 100_000,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            calls: 1,
        };
        // Flash peak: 0.9M * ¥0.04 + 0.1M * ¥2 + 1M * ¥8 = 0.036 + 0.2 + 8 = ¥8.236.
        let flash_peak = estimate_cost(&usage, "deepseek-flash", "2026-12-29 10:00:00")
            .expect("flash priced");
        assert!(flash_peak.peak);
        assert!((flash_peak.cache_hit_cny - 0.036).abs() < 1e-9);
        assert!((flash_peak.cache_miss_cny - 0.2).abs() < 1e-9);
        assert!((flash_peak.output_cny - 8.0).abs() < 1e-9);
        assert!((flash_peak.total_cny - 8.236).abs() < 1e-9);

        // Idle is half price.
        let flash_idle = estimate_cost(&usage, "deepseek-flash", "2026-12-29 20:00:00")
            .expect("flash priced");
        assert!(!flash_idle.peak);
        assert!((flash_idle.total_cny - 4.118).abs() < 1e-9);

        // Pro peak: 0.9M * ¥0.30 + 0.1M * ¥9 + 1M * ¥27 = 0.27 + 0.9 + 27 = ¥28.17.
        let pro_peak = estimate_cost(&usage, "deepseek-v4-pro-0813", "2026-12-29 15:00:00")
            .expect("pro priced");
        assert!(pro_peak.peak);
        assert!((pro_peak.total_cny - 28.17).abs() < 1e-9);

        // Served version strings and legacy official aliases resolve to a table.
        assert!(pricing_for_model("deepseek-v4.1-flash-1214").is_some());
        assert!(pricing_for_model("deepseek-chat").is_some());
        assert!(pricing_for_model("deepseek-v4-flash").is_some());
        assert!(pricing_for_model("deepseek-v5-unknown").is_none());

        // Unknown/custom models show usage but no currency estimate.
        assert!(estimate_cost(&usage, "gpt-4o-mini", "2026-12-29 10:00:00").is_none());
    }
}
