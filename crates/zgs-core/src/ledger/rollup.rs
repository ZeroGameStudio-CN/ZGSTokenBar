use std::collections::{BTreeMap, HashMap};

use chrono::{Duration, Local, NaiveDate, Utc};
use serde::Deserialize;

use crate::rate::{provider_display_name, provider_order};
use crate::settings::PROVIDER_CODEX;

use super::pricing::{CostAccum, estimate_codex_model_usd, estimate_external_model_usd};
use super::{
    CODEX_ACCOUNTING_VERSION, CodexDailyModelUsage, CodexFileIndex, CodexSummaryFile,
    CodexSummaryIndex, ExternalDayCache, ExternalFileEntry, ExternalProviderLedgerState,
    HeatmapDay, PeriodGrandTotal, ProviderTokenShare, UnifiedTokenSummary,
};

#[derive(Debug, Clone, Default)]
pub(super) struct ExtRollup {
    by_prov_day: HashMap<String, BTreeMap<NaiveDate, i64>>,
    by_prov_day_cache: HashMap<String, BTreeMap<NaiveDate, ExternalDayCache>>,
    by_prov_day_cost: HashMap<String, BTreeMap<NaiveDate, CostAccum>>,
    by_prov_all: HashMap<String, i64>,
    by_prov_all_cache: HashMap<String, ExternalDayCache>,
    by_prov_all_cost: HashMap<String, CostAccum>,
}

impl ExtRollup {
    pub(super) fn from_state(ext: &ExternalProviderLedgerState) -> Self {
        let mut out = Self::default();
        for entry in ext.files.values() {
            out.record_entry(entry);
        }
        out
    }

    pub(super) fn record_entry(&mut self, entry: &ExternalFileEntry) {
        let mut has_model_rows = false;
        if let Some(models) = &entry.by_day_model {
            if !models.is_empty() {
                has_model_rows = true;
                for m in models {
                    let tok = m.input_tokens.saturating_add(m.output_tokens);
                    if tok <= 0 {
                        continue;
                    }
                    let cost = estimate_external_model_usd(&entry.provider, m);
                    let ac = self.by_prov_all_cost.entry(entry.provider.clone()).or_default();
                    match cost {
                        Some(usd) => ac.add_priced(usd, tok),
                        None => ac.add_unpriced(tok),
                    }
                    if let Ok(nd) = NaiveDate::parse_from_str(&m.local_date, "%Y-%m-%d") {
                        let dc = self
                            .by_prov_day_cost
                            .entry(entry.provider.clone())
                            .or_default()
                            .entry(nd)
                            .or_default();
                        match cost {
                            Some(usd) => dc.add_priced(usd, tok),
                            None => dc.add_unpriced(tok),
                        }
                    }
                }
            }
        }
        for (day_str, &tok) in &entry.by_day {
            if tok <= 0 {
                continue;
            }
            *self.by_prov_all.entry(entry.provider.clone()).or_default() += tok;
            if !has_model_rows {
                self.by_prov_all_cost
                    .entry(entry.provider.clone())
                    .or_default()
                    .add_unpriced(tok);
            }
            if let Ok(nd) = NaiveDate::parse_from_str(day_str, "%Y-%m-%d") {
                *self
                    .by_prov_day
                    .entry(entry.provider.clone())
                    .or_default()
                    .entry(nd)
                    .or_default() += tok;
                if !has_model_rows {
                    self.by_prov_day_cost
                        .entry(entry.provider.clone())
                        .or_default()
                        .entry(nd)
                        .or_default()
                        .add_unpriced(tok);
                }
            }
        }
        if let Some(caches) = &entry.by_day_cache {
            for (day_str, c) in caches {
                let ac = self.by_prov_all_cache.entry(entry.provider.clone()).or_default();
                ac.input = ac.input.saturating_add(c.input);
                ac.cached_read = ac.cached_read.saturating_add(c.cached_read);
                ac.cache_write = ac.cache_write.saturating_add(c.cache_write);
                if let Ok(nd) = NaiveDate::parse_from_str(day_str, "%Y-%m-%d") {
                    let dc = self
                        .by_prov_day_cache
                        .entry(entry.provider.clone())
                        .or_default()
                        .entry(nd)
                        .or_default();
                    dc.input = dc.input.saturating_add(c.input);
                    dc.cached_read = dc.cached_read.saturating_add(c.cached_read);
                    dc.cache_write = dc.cache_write.saturating_add(c.cache_write);
                }
            }
        }
    }
}

/// Summarize rows as they are decoded. A second full session vector would live
/// alongside the external ledger even when the UI needs only daily totals.
#[derive(Debug, Clone, Default)]
pub(super) struct CodexRollup {
    pub(super) all: i64,
    since_baseline: i64,
    dated: i64,
    cache: ExternalDayCache,
    cost: CostAccum,
    days: BTreeMap<NaiveDate, i64>,
    day_cache: BTreeMap<NaiveDate, ExternalDayCache>,
    day_cost: BTreeMap<NaiveDate, CostAccum>,
}

impl CodexRollup {
    pub(super) fn record_index(&mut self, f: &CodexFileIndex, today: NaiveDate) {
        self.record_parts(
            f.has_token_data,
            f.total_tokens,
            f.latest_local_date.as_deref(),
            f.latest_day_tokens,
            f.input_tokens,
            f.cached_input_tokens,
            f.accounting_version,
            f.legacy_lifetime_only,
            f.daily_model_usage.as_deref(),
            f.baseline_tokens,
            today,
        );
    }

    pub(super) fn record(&mut self, f: CodexSummaryFile, today: NaiveDate) {
        self.record_parts(
            f.has_token_data,
            f.total_tokens,
            f.latest_local_date.as_deref(),
            f.latest_day_tokens,
            f.input_tokens,
            f.cached_input_tokens,
            f.accounting_version,
            f.legacy_lifetime_only,
            f.daily_model_usage.as_deref(),
            f.baseline_tokens,
            today,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn record_parts(
        &mut self,
        has_token_data: bool,
        total_tokens: i64,
        latest_local_date: Option<&str>,
        latest_day_tokens: i64,
        input_tokens: Option<i64>,
        cached_input_tokens: Option<i64>,
        accounting_version: i32,
        legacy_lifetime_only: Option<bool>,
        daily_model_usage: Option<&[CodexDailyModelUsage]>,
        baseline_tokens: Option<i64>,
        today: NaiveDate,
    ) {
        if !has_token_data {
            return;
        }
        if let Some(base) = baseline_tokens {
            self.since_baseline = self.since_baseline.saturating_add(total_tokens.saturating_sub(base).max(0));
        }
        if accounting_version != CODEX_ACCOUNTING_VERSION {
            if legacy_lifetime_only == Some(true) {
                self.all = self.all.saturating_add(total_tokens);
            }
            return;
        }
        self.all = self.all.saturating_add(total_tokens);
        if let (Some(input), Some(read)) = (input_tokens, cached_input_tokens) {
            self.cache.input = self.cache.input.saturating_add(input);
            self.cache.cached_read = self.cache.cached_read.saturating_add(read);
        }
        if let Some(daily) = daily_model_usage {
            for row in daily {
                self.cache.cache_write = self.cache.cache_write.saturating_add(row.cache_write_input_tokens);
                let Ok(day) = NaiveDate::parse_from_str(&row.local_date, "%Y-%m-%d") else { continue };
                if row.input_tokens > 0 {
                    let cache = self.day_cache.entry(day).or_default();
                    cache.input = cache.input.saturating_add(row.input_tokens);
                    cache.cached_read = cache.cached_read.saturating_add(row.cached_input_tokens);
                    cache.cache_write = cache.cache_write.saturating_add(row.cache_write_input_tokens);
                }
                let tokens = row.input_tokens.saturating_add(row.output_tokens).saturating_add(row.unattributed_tokens);
                if tokens > 0 {
                    self.record_day(day, tokens, estimate_codex_model_usd(row));
                }
            }
        } else if latest_day_tokens > 0
            && latest_local_date.and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()) == Some(today)
        {
            self.record_day(today, latest_day_tokens, None);
        }
    }

    fn record_day(&mut self, day: NaiveDate, tokens: i64, price: Option<f64>) {
        self.dated = self.dated.saturating_add(tokens);
        let total = self.days.entry(day).or_default();
        *total = total.saturating_add(tokens);
        for cost in [&mut self.cost, self.day_cost.entry(day).or_default()] {
            match price {
                Some(usd) => cost.add_priced(usd, tokens),
                None => cost.add_unpriced(tokens),
            }
        }
    }
}

impl<'de> Deserialize<'de> for CodexRollup {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Rows;
        impl<'de> serde::de::Visitor<'de> for Rows {
            type Value = CodexRollup;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("Codex file entries")
            }
            fn visit_seq<S: serde::de::SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
                let today = Local::now().date_naive();
                let mut totals = CodexRollup::default();
                while let Some(row) = seq.next_element::<CodexSummaryFile>()? {
                    totals.record(row, today);
                }
                Ok(totals)
            }
        }
        deserializer.deserialize_seq(Rows)
    }
}

#[cfg(test)]
pub(super) fn build_summary_from(
    codex_index: Option<CodexSummaryIndex>,
    ext_state: Option<&ExternalProviderLedgerState>,
) -> UnifiedTokenSummary {
    let ext_rollup = ext_state.map(ExtRollup::from_state);
    build_summary_from_rollups(codex_index, ext_rollup.as_ref())
}

pub(super) fn build_summary_from_rollups(
    codex_index: Option<CodexSummaryIndex>,
    ext_rollup: Option<&ExtRollup>,
) -> UnifiedTokenSummary {
    let today = Local::now().date_naive();
    let yesterday = today - Duration::days(1);
    let week_start = today - Duration::days(6);
    let month_start = today - Duration::days(29);
    let heat_start = today - Duration::days(83);

    // Per-provider daily totals, cache counters & API-equivalent USD accumulators
    let mut by_prov_day: HashMap<String, BTreeMap<NaiveDate, i64>> =
        ext_rollup.map(|e| e.by_prov_day.clone()).unwrap_or_default();
    let mut by_prov_day_cache: HashMap<String, BTreeMap<NaiveDate, ExternalDayCache>> =
        ext_rollup.map(|e| e.by_prov_day_cache.clone()).unwrap_or_default();
    let mut by_prov_day_cost: HashMap<String, BTreeMap<NaiveDate, CostAccum>> =
        ext_rollup.map(|e| e.by_prov_day_cost.clone()).unwrap_or_default();
    let mut by_prov_all: HashMap<String, i64> =
        ext_rollup.map(|e| e.by_prov_all.clone()).unwrap_or_default();
    let mut by_prov_all_cache: HashMap<String, ExternalDayCache> =
        ext_rollup.map(|e| e.by_prov_all_cache.clone()).unwrap_or_default();
    let mut by_prov_all_cost: HashMap<String, CostAccum> =
        ext_rollup.map(|e| e.by_prov_all_cost.clone()).unwrap_or_default();

    let mut codex_total = 0;
    if let Some(idx) = codex_index {
        let totals = idx.files;
        codex_total = match idx.historical_baseline_tokens {
            Some(base) => base.saturating_add(totals.since_baseline),
            None => totals.all,
        };
        if !totals.days.is_empty() {
            by_prov_day.insert(PROVIDER_CODEX.into(), totals.days);
        }
        if !totals.day_cache.is_empty() {
            by_prov_day_cache.insert(PROVIDER_CODEX.into(), totals.day_cache);
        }
        if !totals.day_cost.is_empty() {
            by_prov_day_cost.insert(PROVIDER_CODEX.into(), totals.day_cost);
        }
        if codex_total > 0 {
            by_prov_all.insert(PROVIDER_CODEX.into(), codex_total);
            by_prov_all_cache.insert(PROVIDER_CODEX.into(), totals.cache);
            let mut cost = totals.cost;
            cost.add_unpriced(codex_total.saturating_sub(totals.dated));
            by_prov_all_cost.insert(PROVIDER_CODEX.into(), cost);
        }
    }

    let all_time_total: i64 = by_prov_all.values().copied().fold(0i64, i64::saturating_add);
    let build_period =
        |range_opt: Option<(NaiveDate, NaiveDate)>| -> (Vec<ProviderTokenShare>, PeriodGrandTotal) {
            let mut rows = Vec::new();
            let mut sum = 0i64;
            let mut grand_cache = ExternalDayCache::default();
            let mut grand_cost = CostAccum::default();
            let provs: Vec<String> = by_prov_all.keys().cloned().collect();
            let mut raw_rows = Vec::new();
            for pid in provs {
                let (tok, cache, cost) = match range_opt {
                    None => (
                        by_prov_all.get(&pid).copied().unwrap_or(0),
                        by_prov_all_cache.get(&pid).copied().unwrap_or_default(),
                        by_prov_all_cost.get(&pid).copied().unwrap_or_default(),
                    ),
                    Some((since, until)) => {
                        let t: i64 = by_prov_day
                            .get(&pid)
                            .map(|m| {
                                m.range(since..=until)
                                    .map(|(_, &v)| v)
                                    .fold(0i64, i64::saturating_add)
                            })
                            .unwrap_or(0);
                        let mut c = ExternalDayCache::default();
                        if let Some(cm) = by_prov_day_cache.get(&pid) {
                            for (_, v) in cm.range(since..=until) {
                                c.input = c.input.saturating_add(v.input);
                                c.cached_read = c.cached_read.saturating_add(v.cached_read);
                                c.cache_write = c.cache_write.saturating_add(v.cache_write);
                            }
                        }
                        let mut ca = CostAccum::default();
                        if let Some(km) = by_prov_day_cost.get(&pid) {
                            for (_, v) in km.range(since..=until) {
                                ca.merge(*v);
                            }
                        }
                        (t, c, ca)
                    }
                };
                if tok > 0 {
                    sum = sum.saturating_add(tok);
                    grand_cache.input = grand_cache.input.saturating_add(cache.input);
                    grand_cache.cached_read =
                        grand_cache.cached_read.saturating_add(cache.cached_read);
                    grand_cache.cache_write =
                        grand_cache.cache_write.saturating_add(cache.cache_write);
                    grand_cost.merge(cost);
                    raw_rows.push((pid, tok, cache, cost));
                }
            }
            for (pid, tok, cache, cost) in raw_rows {
                let share = if sum > 0 {
                    (tok as f64 / sum as f64 * 100.0).clamp(0.0, 100.0)
                } else {
                    0.0
                };
                let hit = if cache.input > 0 && cache.cached_read <= cache.input {
                    Some((cache.cached_read as f64 / cache.input as f64) * 100.0)
                } else {
                    None
                };
                rows.push(ProviderTokenShare {
                    display_name: provider_display_name(&pid).to_string(),
                    tokens: tok,
                    share_percent: share,
                    input_tokens: cache.input,
                    cache_read_tokens: cache.cached_read,
                    cache_write_tokens: cache.cache_write,
                    cache_hit_percent: hit,
                    usd_estimate: (cost.priced_tokens > 0 && cost.usd > 0.0).then_some(cost.usd),
                    cost_partial: cost.unpriced_tokens > 0,
                    unpriced_tokens: cost.unpriced_tokens,
                    provider_id: pid,
                });
            }
            rows.sort_by(|a, b| {
                b.tokens
                    .cmp(&a.tokens)
                    .then_with(|| provider_order(&a.provider_id).cmp(&provider_order(&b.provider_id)))
            });
            let grand_hit =
                if grand_cache.input > 0 && grand_cache.cached_read <= grand_cache.input {
                    Some((grand_cache.cached_read as f64 / grand_cache.input as f64) * 100.0)
                } else {
                    None
                };
            let grand = PeriodGrandTotal {
                tokens: sum,
                input_tokens: grand_cache.input,
                cache_read_tokens: grand_cache.cached_read,
                cache_write_tokens: grand_cache.cache_write,
                cache_hit_percent: grand_hit,
                usd_estimate: (grand_cost.priced_tokens > 0 && grand_cost.usd > 0.0)
                    .then_some(grand_cost.usd),
                cost_partial: grand_cost.unpriced_tokens > 0,
                priced_tokens: grand_cost.priced_tokens,
                unpriced_tokens: grand_cost.unpriced_tokens,
            };
            (rows, grand)
        };

    let mut periods = BTreeMap::new();
    let mut period_totals = BTreeMap::new();
    let (today_rows, today_grand) = build_period(Some((today, today)));
    let (yest_rows, yest_grand) = build_period(Some((yesterday, yesterday)));
    let (week_rows, week_grand) = build_period(Some((week_start, today)));
    let (month_rows, month_grand) = build_period(Some((month_start, today)));
    let (all_rows, all_grand) = build_period(None);

    let today_total = today_grand.tokens;
    periods.insert("today".into(), today_rows);
    periods.insert("yesterday".into(), yest_rows);
    periods.insert("week".into(), week_rows);
    periods.insert("30d".into(), month_rows);
    periods.insert("all".into(), all_rows);

    period_totals.insert("today".into(), today_grand.clone());
    period_totals.insert("yesterday".into(), yest_grand.clone());
    period_totals.insert("week".into(), week_grand.clone());
    period_totals.insert("30d".into(), month_grand.clone());
    period_totals.insert("all".into(), all_grand);

    // 84-day heatmap
    let mut heatmap = Vec::with_capacity(84);
    let mut heat_sum = 0i64;
    for i in 0..84 {
        let d = heat_start + Duration::days(i);
        let mut by_p = BTreeMap::new();
        let mut day_tot = 0i64;
        for (pid, map) in &by_prov_day {
            if let Some(&v) = map.get(&d) {
                if v > 0 {
                    by_p.insert(pid.clone(), v);
                    day_tot = day_tot.saturating_add(v);
                }
            }
        }
        heat_sum = heat_sum.saturating_add(day_tot);
        heatmap.push(HeatmapDay {
            date: d.format("%Y-%m-%d").to_string(),
            total: day_tot,
            by_provider: by_p,
        });
    }

    UnifiedTokenSummary {
        updated_at: Utc::now(),
        all_time_total,
        codex_total,
        today_total,
        day_average_84d: heat_sum / 84,
        week_average_12w: heat_sum / 12,
        today_usd_estimate: today_grand.usd_estimate,
        today_cost_partial: today_grand.cost_partial,
        yesterday_usd_estimate: yest_grand.usd_estimate,
        yesterday_cost_partial: yest_grand.cost_partial,
        last_7d_usd_estimate: week_grand.usd_estimate,
        last_7d_cost_partial: week_grand.cost_partial,
        last_30d_usd_estimate: month_grand.usd_estimate,
        last_30d_cost_partial: month_grand.cost_partial,
        periods,
        period_totals,
        heatmap_84d: heatmap,
    }
}
