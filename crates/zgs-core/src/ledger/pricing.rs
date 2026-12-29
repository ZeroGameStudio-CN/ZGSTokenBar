use super::{CodexDailyModelUsage, ExternalDailyModelUsage};

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CostAccum {
    pub(super) usd: f64,
    pub(super) priced_tokens: i64,
    pub(super) unpriced_tokens: i64,
}

impl CostAccum {
    pub(super) fn add_priced(&mut self, usd: f64, tokens: i64) {
        if usd.is_finite() && usd >= 0.0 {
            self.usd += usd;
        }
        self.priced_tokens = self.priced_tokens.saturating_add(tokens.max(0));
    }

    pub(super) fn add_unpriced(&mut self, tokens: i64) {
        self.unpriced_tokens = self.unpriced_tokens.saturating_add(tokens.max(0));
    }

    pub(super) fn merge(&mut self, other: CostAccum) {
        self.usd += other.usd;
        self.priced_tokens = self.priced_tokens.saturating_add(other.priced_tokens);
        self.unpriced_tokens = self.unpriced_tokens.saturating_add(other.unpriced_tokens);
    }
}

#[derive(Debug, Clone, Copy)]
struct ModelRate {
    input: f64,
    cached_read: f64,
    cache_write: Option<f64>,
    output: f64,
    supports_long_context: bool,
    lc_in_mult: f64,
    lc_out_mult: f64,
}

fn lookup_model_rate(model_raw: &str) -> Option<ModelRate> {
    let m = model_raw.trim().to_ascii_lowercase();
    if m.is_empty() || m.contains("synthetic") {
        return None;
    }
    // Strip common provider prefixes (e.g. "openai/", "anthropic/", "google/", "xai/")
    let m = m.rsplit('/').next().unwrap_or(&m);

    // Explicit unpriced preview/internal models (honestly reported as partial '+' rather than $0)
    if m.contains("gpt-5.3-codex-spark") || m.contains("claude-fable") {
        return None;
    }

    let rate = |input, cached_read, cache_write, output, lc| ModelRate {
        input,
        cached_read,
        cache_write,
        output,
        supports_long_context: lc,
        lc_in_mult: if lc { 2.0 } else { 1.0 },
        lc_out_mult: if lc { 1.5 } else { 1.0 },
    };

    // ── OpenAI / Codex official pricing catalog (matches legacy CodexPricingCatalog.cs) ──
    if m.starts_with("gpt-6") {
        if m.contains("astra") {
            return Some(rate(10.0, 1.00, Some(12.50), 50.0, true));
        }
        if m.starts_with("gpt-6.1-sol") || m.starts_with("gpt-6.2-sol") || m.contains("-6.1-sol") || m.contains("-6.2-sol") {
            return Some(rate(2.0, 0.10, Some(2.50), 10.0, true));
        }
        if m.contains("sol") {
            return Some(rate(2.0, 0.20, Some(2.50), 10.0, true));
        }
        if m.contains("luna") {
            return Some(rate(0.10, 0.01, Some(0.125), 0.50, true));
        }
        return None;
    }
    if m.starts_with("gpt-5.6") {
        if m.contains("terra") {
            return Some(rate(2.0, 0.20, Some(2.50), 12.0, true));
        }
        if m.contains("luna") {
            return Some(rate(0.20, 0.02, Some(0.25), 1.20, true));
        }
        return Some(rate(4.0, 0.40, Some(5.00), 20.0, true));
    }
    if m.starts_with("gpt-5.5") {
        return Some(rate(5.0, 0.50, None, 30.0, true));
    }
    if m.starts_with("gpt-5.4") {
        if m.contains("mini") {
            return Some(rate(0.75, 0.075, None, 4.50, false));
        }
        if m.contains("nano") {
            return Some(rate(0.20, 0.02, None, 1.25, false));
        }
        return Some(rate(2.50, 0.25, None, 15.0, true));
    }
    if m.starts_with("gpt-5.3") || m.starts_with("gpt-5.2") {
        return Some(rate(1.75, 0.175, None, 14.0, false));
    }
    if m.starts_with("gpt-5") || m.starts_with("codex-mini") {
        if m.contains("nano") {
            return Some(rate(0.05, 0.005, None, 0.40, false));
        }
        if m.contains("mini") {
            return Some(rate(0.25, 0.025, None, 2.00, false));
        }
        return Some(rate(1.25, 0.125, None, 10.0, false));
    }
    if m.starts_with("o4-mini") || m.starts_with("o3-mini") {
        return Some(rate(1.10, 0.275, None, 4.40, false));
    }
    if m.starts_with("o3-pro") {
        return Some(rate(20.0, 5.00, None, 80.0, false));
    }
    if m == "o3" || m.starts_with("o3-") {
        return Some(rate(2.0, 0.50, None, 8.0, false));
    }
    if m == "o1" || m.starts_with("o1-") {
        return Some(rate(15.0, 7.50, None, 60.0, false));
    }
    if m.starts_with("gpt-4.1") {
        if m.contains("nano") {
            return Some(rate(0.10, 0.025, None, 0.40, false));
        }
        if m.contains("mini") {
            return Some(rate(0.40, 0.10, None, 1.60, false));
        }
        return Some(rate(2.0, 0.50, None, 8.0, false));
    }
    if m.starts_with("gpt-4o") {
        if m.contains("mini") {
            return Some(rate(0.15, 0.075, None, 0.60, false));
        }
        return Some(rate(2.50, 1.25, None, 10.0, false));
    }

    // ── Anthropic / Claude official API rates ──
    if m.contains("claude") {
        if m.contains("opus") {
            if m.contains("4-0") || m.contains("4-1") || m.contains("4.0") || m.contains("4.1") || m.contains("3-opus") {
                return Some(rate(15.0, 1.50, Some(18.75), 75.0, false));
            }
            return Some(rate(5.0, 0.50, Some(6.25), 25.0, true));
        }
        if m.contains("sonnet") {
            return Some(rate(3.0, 0.30, Some(3.75), 15.0, true));
        }
        if m.contains("haiku") {
            if m.contains("4-5") || m.contains("4.5") || m.contains("haiku-4") || m.contains("haiku-5") {
                return Some(rate(1.0, 0.10, Some(1.25), 5.0, false));
            }
            return Some(rate(0.80, 0.08, Some(1.00), 4.0, false));
        }
        return None;
    }

    // ── Google Gemini / Antigravity API-equivalent rates ──
    if m.contains("gemini") {
        if m.contains("neon") || m.contains("3.1-pro") || m.contains("3-pro") || m.contains("4-pro") {
            return Some(rate(2.00, 0.20, None, 12.0, true));
        }
        if m.contains("carbon") || m.contains("2.5-pro") {
            return Some(rate(1.25, 0.125, None, 10.0, true));
        }
        if m.contains("hydrogen") || m.contains("helium") || m.contains("3-flash") || m.contains("3.1-flash") {
            return Some(rate(0.50, 0.05, None, 3.00, false));
        }
        if m.contains("flash-lite") {
            return Some(rate(0.10, 0.01, None, 0.40, false));
        }
        if m.contains("2.5-flash") {
            return Some(rate(0.30, 0.03, None, 2.50, false));
        }
        if m.contains("flash") {
            return Some(rate(0.10, 0.025, None, 0.40, false));
        }
        if m.contains("pro") {
            return Some(rate(1.25, 0.125, None, 10.0, true));
        }
        return None;
    }

    // ── xAI / Grok fallback rates (used when costUsdTicks is absent) ──
    if m.starts_with("grok") {
        if m.contains("code-fast") {
            return Some(rate(0.20, 0.02, None, 1.50, false));
        }
        if m.contains("mini") || m.contains("fast") {
            return Some(rate(0.30, 0.075, None, 0.50, false));
        }
        return Some(rate(3.00, 0.75, None, 15.0, false));
    }

    None
}

/// Compute official API-equivalent USD estimate with service tier, long-context (>272K / >200K),
/// cached-input, and cache-write multipliers. Returns `None` for unpriced models or tiers so callers
/// mark the aggregate partial (`+`) rather than silently counting `$0`.
#[allow(clippy::too_many_arguments)]
pub fn estimate_usage_usd(
    model: Option<&str>,
    pricing_tier: &str,
    is_long_context: bool,
    input_tokens: i64,
    cached_input_tokens: i64,
    cache_write_input_tokens: i64,
    output_tokens: i64,
    direct_usd: Option<f64>,
) -> Option<f64> {
    if let Some(d) = direct_usd.filter(|v| v.is_finite() && *v > 0.0) {
        return Some(d);
    }
    let rate = lookup_model_rate(model?)?;
    let tier_mult = match pricing_tier.trim().to_ascii_lowercase().as_str() {
        "" | "standard" | "default" | "auto" => 1.0,
        "ultrafast" => 6.0,
        "fast" | "priority" => 2.0,
        "flex" | "batch" => 0.5,
        _ => return None,
    };
    let cw_tokens = cache_write_input_tokens.max(0);
    if cw_tokens > 0 && rate.cache_write.is_none() {
        return None;
    }
    let in_mult = if is_long_context && rate.supports_long_context {
        rate.lc_in_mult
    } else {
        1.0
    };
    let out_mult = if is_long_context && rate.supports_long_context {
        rate.lc_out_mult
    } else {
        1.0
    };

    let cached = cached_input_tokens.clamp(0, input_tokens.max(0));
    let cw = cw_tokens.min(input_tokens.saturating_sub(cached).max(0));
    let uncached = input_tokens
        .saturating_sub(cached)
        .saturating_sub(cw)
        .max(0) as f64;
    let cached_f = cached as f64;
    let cw_f = cw as f64;
    let out_f = output_tokens.max(0) as f64;
    let cw_rate = rate.cache_write.unwrap_or(0.0);

    let cost = ((uncached * rate.input * in_mult
        + cached_f * rate.cached_read * in_mult
        + cw_f * cw_rate * in_mult
        + out_f * rate.output * out_mult)
        / 1_000_000.0)
        * tier_mult;
    cost.is_finite().then_some(cost)
}

pub(super) fn estimate_codex_model_usd(d: &CodexDailyModelUsage) -> Option<f64> {
    if d.unattributed_tokens > 0 {
        return None;
    }
    estimate_usage_usd(
        d.model.as_deref(),
        &d.pricing_tier,
        d.is_long_context,
        d.input_tokens,
        d.cached_input_tokens,
        d.cache_write_input_tokens,
        d.output_tokens,
        None,
    )
}

pub(super) fn estimate_external_model_usd(_provider: &str, d: &ExternalDailyModelUsage) -> Option<f64> {
    estimate_usage_usd(
        d.model.as_deref(),
        "standard",
        d.is_long_context,
        d.input_tokens,
        d.cached_input_tokens,
        d.cache_write_input_tokens,
        d.output_tokens,
        d.direct_usd,
    )
}
