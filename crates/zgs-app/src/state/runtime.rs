use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::{Local, Utc};
use zgs_core::PRODUCT_VERSION;
use zgs_core::activity::detect_usage_activity;
use zgs_core::ipc::{current_session_pipe_name, spawn_pipe_server};
use zgs_core::ledger::UnifiedTokenLedger;
use zgs_core::mail_sync::{
    DEFAULT_LOOKBACK_DAYS, has_enabled_mail_sync_accounts, mail_sync_status_json, run_mail_sync,
};
use zgs_core::providers::accounts::manage_codex_accounts;
use zgs_core::providers::strategy::{QuotaAlertEvent, QuotaRateHistory, recommend_codex_accounts};
use zgs_core::providers::{QuotaEngine, QuotaSnapshot};
use zgs_core::reset_forecast::{
    ResetForecastCache, ResetForecastSnapshot, reconcile_with_quota_history, refresh_reset_forecast,
};
use zgs_core::router::{RouterClient, RouterDayBucket, RouterOverview};
use zgs_core::scanner::UnifiedConversationScanner;
use zgs_core::settings::{MODULE_ROUTER, MODULE_SYSTEM_METRICS, apply_startup_registration};
use zgs_core::sysmetrics::SystemMetricsSampler;
use zgs_core::updates::check_latest_release;

use super::ipc_handler::handle_ipc_request;
use super::{
    RuntimeCoords, SETTINGS_WRITER, SharedAppState, UiCommand, compute_model_speeds,
    notify_state_dirty, push_ui_command, read_state, write_state,
};

/// Reload masked Codex accounts cache in background (NEVER on UI thread!).
pub fn refresh_codex_accounts_cache(state: &Arc<RwLock<SharedAppState>>, main_hwnd: isize) {
    let paths = read_state(state).paths.clone();
    let mut all_rows = Vec::new();
    let mut offset = 0usize;
    let mut total = 0usize;
    while let Ok(res) = manage_codex_accounts(&paths, "list", &[], &[], false, offset, false) {
        total = res.total;
        all_rows.extend(res.accounts);
        match res.next_offset {
            Some(next) if next > offset => offset = next,
            _ => break,
        }
    }
    {
        let mut s = write_state(state);
        s.codex_accounts_cache = all_rows;
        s.codex_accounts_total = total;
        s.revs.accounts += 1;
    }
    notify_state_dirty(state, main_hwnd);
}

/// Refresh non-secret mail-sync status snapshot in background (NEVER on UI thread!).
pub fn refresh_mail_sync_status_cache(state: &Arc<RwLock<SharedAppState>>, main_hwnd: isize) {
    let (paths, settings) = {
        let s = read_state(state);
        (s.paths.clone(), s.settings.clone())
    };
    let status = mail_sync_status_json(&paths, &settings);
    {
        let mut s = write_state(state);
        s.mail_sync_status = status;
        s.revs.settings += 1;
    }
    notify_state_dirty(state, main_hwnd);
}

/// Single-flight read-only IMAP billing-email sync coordinator.
pub fn trigger_mail_sync_refresh(
    state: Arc<RwLock<SharedAppState>>,
    main_hwnd: isize,
    rt: &tokio::runtime::Handle,
    user_initiated: bool,
    force: bool,
) {
    let coords = read_state(&state).coords.clone();
    if user_initiated {
        coords.mail_sync_user_initiated.store(true, Ordering::Release);
    }
    if force {
        coords.mail_sync_force.store(true, Ordering::Release);
    }
    if coords.mail_sync_in_flight.swap(true, Ordering::AcqRel) {
        coords.mail_sync_pending_rerun.store(true, Ordering::Release);
        return;
    }
    if user_initiated {
        let zh = read_state(&state).is_zh();
        {
            let mut s = write_state(&state);
            s.set_operation(
                "mailSync",
                "pending",
                if zh { "正在检查订阅账单邮件..." } else { "Checking subscription emails..." },
            );
        }
        notify_state_dirty(&state, main_hwnd);
    }

    rt.spawn(async move {
        let mut notify_user = user_initiated;
        loop {
            coords.mail_sync_pending_rerun.store(false, Ordering::Release);
            notify_user |= coords.mail_sync_user_initiated.swap(false, Ordering::AcqRel);
            let force_now = coords.mail_sync_force.swap(false, Ordering::AcqRel);
            let (paths, mut draft_settings, write_protected, zh) = {
                let s = read_state(&state);
                (
                    s.paths.clone(),
                    s.settings.clone(),
                    s.settings_write_protected,
                    s.is_zh(),
                )
            };
            let now = Utc::now();
            let outcome = run_mail_sync(
                &paths,
                &mut draft_settings,
                write_protected,
                force_now,
                DEFAULT_LOOKBACK_DAYS,
                now,
            )
            .await;

            let mut applied_subs = false;
            if let Ok((true, rep)) = &outcome
                && !write_protected
            {
                let p_save = paths.clone();
                let applied_entries: Vec<_> = rep
                    .events
                    .iter()
                    .filter(|e| e.applied)
                    .filter_map(|e| {
                        draft_settings
                            .account_subscriptions
                            .get(&e.key)
                            .cloned()
                            .map(|entry| (e.key.clone(), entry))
                    })
                    .collect();
                let st_save = state.clone();
                applied_subs = tokio::task::spawn_blocking(move || {
                    commit_mail_sync_subscriptions(&st_save, &p_save, &applied_entries)
                })
                .await
                .unwrap_or(false);
            }

            let p_stat = paths.clone();
            let s_snap = read_state(&state).settings.clone();
            let next_status = tokio::task::spawn_blocking(move || {
                mail_sync_status_json(&p_stat, &s_snap)
            })
            .await
            .ok();
            if let Some(st_json) = next_status {
                let mut s = write_state(&state);
                s.mail_sync_status = st_json;
                s.revs.settings += 1;
                if applied_subs {
                    s.revs.quota += 1;
                }
            }

            if coords.mail_sync_pending_rerun.swap(false, Ordering::AcqRel) {
                notify_state_dirty(&state, main_hwnd);
                continue;
            }
            coords.mail_sync_in_flight.store(false, Ordering::Release);
            if coords.mail_sync_pending_rerun.swap(false, Ordering::AcqRel)
                && !coords.mail_sync_in_flight.swap(true, Ordering::AcqRel)
            {
                notify_state_dirty(&state, main_hwnd);
                continue;
            }
            notify_user |= coords.mail_sync_user_initiated.swap(false, Ordering::AcqRel);
            {
                let mut s = write_state(&state);
                if notify_user {
                    let (status, msg) = match &outcome {
                        Ok((_, rep)) if !rep.errors.is_empty() => (
                            "error",
                            if zh {
                                format!("邮件同步部分失败：{}", rep.errors.join("; "))
                            } else {
                                format!("Mail sync errors: {}", rep.errors.join("; "))
                            },
                        ),
                        Ok((_, rep)) => (
                            "success",
                            if zh {
                                format!(
                                    "邮件同步完成：检查 {} 封 · 匹配 {} 条 · 更新 {} 个账号",
                                    rep.checked_messages, rep.matched_events, rep.updated_accounts
                                )
                            } else {
                                format!(
                                    "Mail sync done: {} checked · {} matched · {} updated",
                                    rep.checked_messages, rep.matched_events, rep.updated_accounts
                                )
                            },
                        ),
                        Err(e) => (
                            "error",
                            if zh {
                                format!("邮件同步失败：{}", e.message)
                            } else {
                                format!("Mail sync failed: {}", e.message)
                            },
                        ),
                    };
                    s.set_operation("mailSync", status, msg);
                } else {
                    s.revs.operation += 1;
                }
            }
            notify_state_dirty(&state, main_hwnd);
            break;
        }
    });
}

/// Single-flight reset-forecast refresh coordinator: deduplicates triggers, updates cached snapshot,
/// and posts deduplicated tray balloon alerts when new official reset notices arrive.
pub fn trigger_reset_forecast_refresh(
    state: Arc<RwLock<SharedAppState>>,
    main_hwnd: isize,
    rt: &tokio::runtime::Handle,
    user_initiated: bool,
) {
    let coords = read_state(&state).coords.clone();
    if user_initiated {
        coords.forecast_user_initiated.store(true, Ordering::Release);
    }
    if coords.forecast_in_flight.swap(true, Ordering::AcqRel) {
        coords.forecast_pending_rerun.store(true, Ordering::Release);
        return;
    }
    if user_initiated {
        let zh = read_state(&state).is_zh();
        {
            let mut s = write_state(&state);
            s.set_operation(
                "refreshResetForecast",
                "pending",
                if zh { "正在刷新官方重置预告..." } else { "Refreshing reset forecasts..." },
            );
        }
        notify_state_dirty(&state, main_hwnd);
    }

    rt.spawn(async move {
        let mut notify_user = user_initiated;
        loop {
            coords.forecast_pending_rerun.store(false, Ordering::Release);
            notify_user |= coords.forecast_user_initiated.swap(false, Ordering::AcqRel);
            let (paths, settings, zh) = {
                let s = read_state(&state);
                (s.paths.clone(), s.settings.clone(), s.is_zh())
            };
            let (snap, alert) = if settings.is_reset_forecast_enabled() {
                refresh_reset_forecast(&paths, &settings, zh).await
            } else {
                (ResetForecastSnapshot::disabled(&settings.reset_forecast_mode), None)
            };
            let active = snap.active_count();
            let err_opt = snap.error.clone();
            let enabled = snap.enabled;
            let src_kind = snap.source_kind.clone();
            {
                let mut s = write_state(&state);
                s.reset_forecast = snap;
                s.revs.quota += 1;
                s.revs.settings += 1;
            }
            if let Some(ev) = alert {
                push_ui_command(&state, main_hwnd, UiCommand::ShowBalloon(ev));
            }
            if coords.forecast_pending_rerun.swap(false, Ordering::AcqRel) {
                notify_state_dirty(&state, main_hwnd);
                continue;
            }
            coords.forecast_in_flight.store(false, Ordering::Release);
            if coords.forecast_pending_rerun.swap(false, Ordering::AcqRel)
                && !coords.forecast_in_flight.swap(true, Ordering::AcqRel)
            {
                notify_state_dirty(&state, main_hwnd);
                continue;
            }
            notify_user |= coords.forecast_user_initiated.swap(false, Ordering::AcqRel);
            {
                let mut s = write_state(&state);
                if notify_user {
                    let (status, msg) = if !enabled {
                        (
                            "success",
                            if zh {
                                "重置预告模块当前已关闭".to_string()
                            } else {
                                "Reset forecast module is disabled".to_string()
                            },
                        )
                    } else if let Some(err) = err_opt {
                        (
                            "error",
                            if zh {
                                format!("重置预告刷新异常：{err}")
                            } else {
                                format!("Reset forecast error: {err}")
                            },
                        )
                    } else {
                        (
                            "success",
                            if zh {
                                format!("重置预告已更新（{src_kind} · {active} 条有效信号）")
                            } else {
                                format!("Reset forecast updated ({src_kind} · {active} active)")
                            },
                        )
                    };
                    s.set_operation("refreshResetForecast", status, msg);
                } else {
                    s.revs.operation += 1;
                }
            }
            notify_state_dirty(&state, main_hwnd);
            break;
        }
    });
}

/// Single-flight quota refresh coordinator: deduplicates concurrent triggers, updates milestone alerts,
/// and reports crisp pending/success/error feedback to the panel.
pub fn trigger_quota_refresh(
    state: Arc<RwLock<SharedAppState>>,
    main_hwnd: isize,
    rt: &tokio::runtime::Handle,
    user_initiated: bool,
) {
    trigger_quota_refresh_with_options(state, main_hwnd, rt, user_initiated, user_initiated);
}

pub fn trigger_quota_refresh_with_options(
    state: Arc<RwLock<SharedAppState>>,
    main_hwnd: isize,
    rt: &tokio::runtime::Handle,
    user_initiated: bool,
    force: bool,
) {
    let coords = read_state(&state).coords.clone();
    if user_initiated {
        coords.quota_user_initiated.store(true, Ordering::Release);
    }
    if force {
        coords.quota_force_refresh.store(true, Ordering::Release);
    }
    if user_initiated || force {
        coords.activity_refresh_needed.store(true, Ordering::Release);
    }
    if coords.quota_in_flight.swap(true, Ordering::AcqRel) {
        coords.quota_pending_rerun.store(true, Ordering::Release);
        return;
    }
    if user_initiated {
        let zh = read_state(&state).is_zh();
        {
            let mut s = write_state(&state);
            s.set_operation(
                "refreshQuota",
                "pending",
                if zh { "正在刷新账号额度..." } else { "Refreshing account quotas..." },
            );
        }
        notify_state_dirty(&state, main_hwnd);
    }

    rt.spawn(async move {
        // Prime persistent milestone baseline & stabilizer once from cached cards.
        let mut first_run = false;
        if !coords.milestone_primed.swap(true, Ordering::AcqRel) {
            first_run = true;
            let (cached_cards, zh) = {
                let s = read_state(&state);
                (s.quota.cards.clone(), s.is_zh())
            };
            if let Ok(mut tr) = coords.milestone_tracker.lock() {
                let _ = tr.evaluate(&cached_cards, false, zh);
            }
            if let Ok(mut st) = coords.stabilizer.lock() {
                let mut prime = cached_cards;
                st.stabilize(&mut prime, Utc::now());
            }
        }

        let mut notify_user = user_initiated;
        loop {
            coords.quota_pending_rerun.store(false, Ordering::Release);
            notify_user |= coords.quota_user_initiated.swap(false, Ordering::AcqRel);
            let force_now =
                notify_user || first_run || coords.quota_force_refresh.swap(false, Ordering::AcqRel);
            first_run = false;
            let (paths, settings, zh) = {
                let s = read_state(&state);
                (s.paths.clone(), s.settings.clone(), s.is_zh())
            };
            let paths_for_rf = paths.clone();
            let engine = QuotaEngine::new(paths);
            let mut snap = engine
                .refresh_all_with_options(&settings, Some(coords.stabilizer.clone()), force_now)
                .await;
            let now = Utc::now();
            let advice = recommend_codex_accounts(&snap.cards, now);
            let alert = coords
                .milestone_tracker
                .lock()
                .ok()
                .and_then(|mut tr| tr.evaluate(&snap.cards, settings.enable_alerts, zh));
            let card_cnt = snap.cards.len();
            let err_cnt = snap.cards.iter().filter(|c| c.error.is_some()).count();
            let has_pending_rf = {
                let s = read_state(&state);
                s.settings.is_reset_forecast_enabled()
                    && s.reset_forecast.providers.values().any(|p| {
                        p.active_forecast
                            .as_ref()
                            .is_some_and(|e| matches!(e.signal.as_str(), "imminent" | "precursor"))
                    })
            };
            let rate_hist_for_rf = if has_pending_rf {
                let p_load = paths_for_rf.clone();
                tokio::task::spawn_blocking(move || QuotaRateHistory::load(&p_load))
                    .await
                    .ok()
            } else {
                None
            };

            let reconciled_rf = {
                let mut s = write_state(&state);
                if s.preview.target.is_some() || s.window.panel_visible {
                    let rank: BTreeMap<_, _> = s.quota.cards.iter().enumerate().map(|(i, c)| (&c.key, i)).collect();
                    snap.cards.sort_by_key(|c| rank.get(&c.key).copied().unwrap_or(usize::MAX));
                }
                s.quota = snap;
                s.codex_advice = advice;
                s.revs.quota += 1;
                if let Some(hist) = rate_hist_for_rf.as_ref() {
                    if reconcile_with_quota_history(&mut s.reset_forecast, hist, now) {
                        s.revs.settings += 1;
                        Some(s.reset_forecast.clone())
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(updated_rf) = reconciled_rf {
                let p_save = paths_for_rf.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    ResetForecastCache::update_snapshot(&p_save, &updated_rf);
                })
                .await;
            }
            if let Some(ev) = alert {
                push_ui_command(&state, main_hwnd, UiCommand::ShowBalloon(ev));
            }

            if coords.quota_pending_rerun.swap(false, Ordering::AcqRel) {
                notify_state_dirty(&state, main_hwnd);
                continue;
            }
            // Clear `quota_in_flight` BEFORE updating `operation` / `revs.operation` so the
            // WebView2 patch always observes `"quotaBusy": false` with a strictly newer rev.
            coords.quota_in_flight.store(false, Ordering::Release);
            if coords.quota_pending_rerun.swap(false, Ordering::AcqRel)
                && !coords.quota_in_flight.swap(true, Ordering::AcqRel)
            {
                notify_state_dirty(&state, main_hwnd);
                continue;
            }
            notify_user |= coords.quota_user_initiated.swap(false, Ordering::AcqRel);
            {
                let mut s = write_state(&state);
                if notify_user {
                    let msg = if err_cnt == 0 {
                        if zh {
                            format!("已刷新 {card_cnt} 个账号额度")
                        } else {
                            format!("Refreshed {card_cnt} account quotas")
                        }
                    } else if zh {
                        format!("已刷新 {card_cnt} 个账号（{err_cnt} 项部分失败）")
                    } else {
                        format!("Refreshed {card_cnt} accounts ({err_cnt} partial errors)")
                    };
                    s.set_operation("refreshQuota", "success", msg);
                } else {
                    s.revs.operation += 1;
                }
            }
            notify_state_dirty(&state, main_hwnd);
            break;
        }
    });
}

pub(super) fn merge_codex_local_telemetry_into_quota(
    quota: &mut QuotaSnapshot,
    quota_rev: &mut u64,
    quota_rev_before: u64,
    updated_cards: Vec<zgs_core::providers::QuotaCard>,
) -> bool {
    // If a concurrent `refresh_all` already committed a fresher QuotaSnapshot (which runs
    // `save_and_enrich_quota_cache`), skip merging our older Loop 4 snapshot so we never regress
    // `windows[].token_estimate` or resurrect an intentionally cleared `account_today_tokens: None`.
    if *quota_rev != quota_rev_before {
        return false;
    }
    let mut quota_touched = false;
    for upd in updated_cards {
        if upd.provider != "codex" {
            continue;
        }
        let Some(cur) = quota
            .cards
            .iter_mut()
            .find(|c| c.provider == "codex" && c.key == upd.key && c.selector == upd.selector)
        else {
            continue;
        };
        if cur.account_today_tokens != upd.account_today_tokens
            || cur.account_today_date != upd.account_today_date
            || cur.account_today_source != upd.account_today_source
        {
            cur.account_today_tokens = upd.account_today_tokens;
            cur.account_today_date = upd.account_today_date;
            cur.account_today_source = upd.account_today_source;
            quota_touched = true;
        }
        for uw in &upd.windows {
            if let Some(cw) = cur.windows.iter_mut().find(|w| w.label == uw.label) {
                let same_cycle = match (cw.resets_at, uw.resets_at) {
                    (Some(a), Some(b)) => (a - b).num_seconds().abs() <= 120,
                    (None, None) => true,
                    _ => false,
                };
                if same_cycle && cw.token_estimate != uw.token_estimate {
                    cw.token_estimate = uw.token_estimate.clone();
                    quota_touched = true;
                }
            }
        }
    }
    if quota_touched {
        *quota_rev += 1;
    }
    quota_touched
}

pub(super) fn apply_router_poll(current: &mut RouterOverview, mut next: RouterOverview) {
    let same_instance = next.instance_id.is_empty() || current.instance_id == next.instance_id;
    let was_godot_only = current.instance_id.starts_with("godot:");
    if !next.available && same_instance && current.observed_at.is_some() {
        if was_godot_only && !next.godot_contended {
            // Godot-only session ended cleanly while Unity remains offline: transition cleanly
            // to unavailable instead of freezing finished Godot tasks forever.
            *current = next;
            return;
        }
        current.available = false;
        current.stale = true;
        current.error = next.error;
        if !next.godot_contended {
            if let Some(old_g) = current.godot_admission.take() {
                current.running_count = (current.running_count - old_g.active_count as i64).max(0);
                current.queued_count = (current.queued_count - old_g.queued_count as i64).max(0);
            }
            if let Some(new_g) = next.godot_admission {
                current.running_count += new_g.active_count as i64;
                current.queued_count += new_g.queued_count as i64;
                current.godot_admission = Some(new_g);
            }
        }
        return;
    }
    if next.godot_contended
        && next.godot_admission.is_none()
        && let Some(g) = current.godot_admission.take()
    {
        next.running_count += g.active_count as i64;
        next.queued_count += g.queued_count as i64;
        if !next.stale && next.state == "idle" {
            if g.active_count > 0 {
                next.state = "running".into();
            } else if g.queued_count > 0 {
                next.state = "queued".into();
            }
        }
        next.godot_admission = Some(g);
    }
    if next.stale && same_instance {
        next.observed_at = current.observed_at;
        if next.verify_overview.is_none() {
            next.verify_overview = current.verify_overview.take();
            next.verify_queued_count = current.verify_queued_count;
            next.verify_blocked_count = current.verify_blocked_count;
            next.verify_source = current.verify_source.take();
            next.compute_admission = current.compute_admission.take();
            next.queued_count += next.verify_queued_count;
            next.running_count += next.verify_overview.as_ref().map_or(0, zgs_core::router::verify_running_count);
        }
        next.history_days = std::mem::take(&mut current.history_days);
    }
    // Always publish a successful poll, including after a cached or partial response.
    *current = next;
}

/// On-demand async Router history & scoped occupation fetch with sequence cancellation
/// (never stalls 2s overview loop!).
pub fn trigger_router_history_fetch(
    state: Arc<RwLock<SharedAppState>>,
    main_hwnd: isize,
    rt: &tokio::runtime::Handle,
) {
    let (coords, seq, scope, project_key, slot_id, projects, supports_verify, category, outcome, query, offset) = {
        let mut s = write_state(&state);
        s.router_history_loading = true;
        s.revs.router += 1;
        (
            s.coords.clone(),
            s.coords.router_hist_seq.fetch_add(1, Ordering::AcqRel) + 1,
            s.settings.router_history_scope.clone(),
            s.router_project_key.clone(),
            s.router_slot_id.clone(),
            s.router.projects.clone(),
            s.router.verify_overview.is_some(),
            s.router_history_category.clone(),
            s.router_history_outcome.clone(),
            s.router_history_query.clone(),
            s.router_history_offset,
        )
    };
    notify_state_dirty(&state, main_hwnd);

    rt.spawn(async move {
        let client = RouterClient::default();
        let day = if scope == "today" {
            Local::now().format("%Y-%m-%d").to_string()
        } else {
            "all".to_string()
        };
        let slot_opt = (!slot_id.trim().is_empty()).then_some(slot_id.as_str());
        let (items, total, merged_days, meta) = client
            .fetch_scoped_history_filtered(
                &projects,
                supports_verify,
                &project_key,
                slot_opt,
                &day,
                &category,
                &outcome,
                &query,
                offset,
                50,
            )
            .await;
        if coords.router_hist_seq.load(Ordering::Acquire) != seq {
            return; // superseded by newer query!
        }
        if let Ok(mut s) = state.write() {
            if coords.router_hist_seq.load(Ordering::Acquire) != seq {
                return;
            }
            s.router_history_loading = false;
            s.router_history_items = items;
            s.router_history_total = total;
            s.router_history_meta = meta;
            let is_filtered =
                !s.router_slot_id.trim().is_empty() || s.router_project_key != "all";
            if is_filtered {
                s.router_scoped_days = merged_days;
            } else {
                s.router_scoped_days.clear();
                if !merged_days.is_empty() {
                    s.router.history_days = merged_days;
                }
            }
            s.revs.router += 1;
        }
        notify_state_dirty(&state, main_hwnd);
    });
}

const ACTIVITY_PROBE_INTERVAL: Duration = Duration::from_secs(7);

struct LedgerDoneGuard(Arc<(Mutex<bool>, Condvar)>);

impl Drop for LedgerDoneGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.0;
        let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
        *done = true;
        cvar.notify_all();
    }
}

/// Race-free sleep that returns `true` when shutdown has been signaled.
/// Registers the `Notify` waiter via `enable()` *before* checking `coords.shutdown`
/// so a concurrent `shutdown.store(true) + notify_waiters()` can never be lost.
pub(super) async fn sleep_or_shutdown(coords: &RuntimeCoords, dur: Duration) -> bool {
    let notified = coords.shutdown_notify.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if coords.shutdown.load(Ordering::Acquire) {
        return true;
    }
    tokio::select! {
        biased;
        _ = notified => true,
        _ = tokio::time::sleep(dur) => coords.shutdown.load(Ordering::Acquire),
    }
}

/// Race-free sleep that also wakes early on `wake` (e.g. `quota_wake`), returning
/// `true` if shutdown was signaled either before entry or during the wait.
pub(super) async fn sleep_or_wake_or_shutdown(
    coords: &RuntimeCoords,
    wake: &tokio::sync::Notify,
    dur: Duration,
) -> bool {
    let notified = coords.shutdown_notify.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if coords.shutdown.load(Ordering::Acquire) {
        return true;
    }
    tokio::select! {
        biased;
        _ = notified => true,
        _ = wake.notified() => coords.shutdown.load(Ordering::Acquire),
        _ = tokio::time::sleep(dur) => coords.shutdown.load(Ordering::Acquire),
    }
}

/// Signal background loops to stop, let the ledger task drop/flush `UnifiedTokenLedger`
/// cleanly on the blocking pool, and shut down the Tokio runtime with a bounded timeout.
pub fn shutdown_background_runtime(
    state: &Arc<RwLock<SharedAppState>>,
    runtime: tokio::runtime::Runtime,
) {
    let coords = read_state(state).coords.clone();
    coords.shutdown.store(true, Ordering::Release);
    coords.shutdown_notify.notify_waiters();
    if coords.ledger_active.load(Ordering::Acquire) {
        let (lock, cvar) = &*coords.ledger_done;
        let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + Duration::from_millis(2500);
        while !*done {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (guard, timeout) = cvar
                .wait_timeout(done, rem)
                .unwrap_or_else(|e| e.into_inner());
            done = guard;
            if timeout.timed_out() {
                break;
            }
        }
    }
    runtime.shutdown_timeout(Duration::from_secs(2));
}

/// Start background Tokio runtime driving live tok/s scanning, system metrics, ledger, quota, Router & NamedPipe IPC.
pub fn spawn_background_runtime(
    state: Arc<RwLock<SharedAppState>>,
    main_hwnd_raw: isize,
) -> tokio::runtime::Runtime {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let inspect_only = main_hwnd_raw == 0 && read_state(&state).paths.isolated_data_root;
    if !inspect_only {
        let acc_state = state.clone();
        rt.spawn_blocking(move || refresh_codex_accounts_cache(&acc_state, main_hwnd_raw));
    }

    // 1) NamedPipe IPC server
    let ipc_state = state.clone();
    let rt_handle = rt.handle().clone();
    rt.spawn(async move {
        spawn_pipe_server(current_session_pipe_name(), move |req| {
            let st = ipc_state.clone();
            let h = rt_handle.clone();
            async move { handle_ipc_request(st, main_hwnd_raw, h, req).await }
        });
    });

    // 2) Fast loop: live tok/s scanner + Win32 CPU/RAM/Disk/GPU/Network offloaded to blocking pool
    //    so Tokio's 2 async worker threads (IPC + Router + Quota HTTP) are NEVER starved by disk I/O!
    let fast_state = state.clone();
    let rt_fast = rt.handle().clone();
    rt.spawn(async move {
        let (paths, coords) = {
            let s = read_state(&fast_state);
            (s.paths.clone(), s.coords.clone())
        };
        let mut worker = Some((
            UnifiedConversationScanner::new(),
            SystemMetricsSampler::new(&paths),
        ));
        let mut first_pass = true;
        let mut last_activity_at: Option<Instant> = None;
        loop {
            if coords.shutdown.load(Ordering::Acquire) {
                break;
            }
            let Some((mut scanner, mut sys)) = worker.take() else {
                break;
            };
            let p = paths.clone();
            let reset_sys = coords.reset_sys_baselines.swap(false, Ordering::AcqRel);
            let force_activity = coords.activity_refresh_needed.swap(false, Ordering::AcqRel);
            let probe_activity = !p.isolated_data_root
                && (first_pass
                    || force_activity
                    || last_activity_at.is_none_or(|t| t.elapsed() >= ACTIVITY_PROBE_INTERVAL));
            let (sys_enabled, sources) = {
                let s = read_state(&fast_state);
                (
                    !inspect_only && s.settings.is_module_enabled(MODULE_SYSTEM_METRICS, true),
                    s.settings.usage_sources(),
                )
            };
            let res = rt_fast
                .spawn_blocking(move || {
                    if reset_sys {
                        sys.reset_baselines();
                    }
                    let snap = scanner.refresh_enabled(&p, Utc::now(), sources);
                    let speeds = compute_model_speeds(&snap.turns);
                    let metrics = if sys_enabled {
                        Some(sys.sample())
                    } else {
                        None
                    };
                    let activity = if probe_activity {
                        Some(detect_usage_activity(&p))
                    } else {
                        None
                    };
                    (scanner, sys, snap, speeds, metrics, activity)
                })
                .await;
            let Ok((scanner, sys, snap, speeds, metrics_opt, activity_opt)) = res else {
                break;
            };
            worker = Some((scanner, sys));
            if probe_activity {
                last_activity_at = Some(Instant::now());
            }
            let fast_tick = {
                let mut s = write_state(&fast_state);
                s.live_rate = snap.live_rate;
                s.refresh_turns(snap.turns, activity_opt.as_ref());
                s.model_speeds = speeds;
                s.scanned_bytes = snap.scanned_bytes;
                if let Some(metrics) = metrics_opt {
                    s.system = metrics;
                }
                if let Some(act) = activity_opt
                    && s.activity != act
                {
                    s.activity = act;
                    s.revs.quota += 1;
                    // Trigger immediate quota refresh when active provider/account switches!
                    s.coords.quota_wake.notify_one();
                }
                s.revs.live += 1;
                (s.window.panel_visible && s.window.panel_view == "usage")
                    || s.coords.system_preview_active.load(Ordering::Relaxed)
            };
            notify_state_dirty(&fast_state, main_hwnd_raw);
            if first_pass {
                first_pass = false;
                crate::webview::trim_process_memory();
            }
            let wait_ms = if inspect_only {
                100
            } else if fast_tick {
                1000
            } else {
                2000
            };
            if sleep_or_shutdown(&coords, Duration::from_millis(wait_ms)).await {
                break;
            }
        }
    });

    if inspect_only {
        return rt;
    }

    // 3) Router monitor loop (every 2s when enabled; caches daily occupied-time buckets by revision)
    let router_state = state.clone();
    let rt_router = rt.handle().clone();
    rt.spawn(async move {
        let coords = read_state(&router_state).coords.clone();
        let client = RouterClient::default();
        let mut was_enabled = false;
        let mut cached_days: Vec<RouterDayBucket> = Vec::new();
        let mut last_hist_sig = String::new();
        let mut last_days_at: Option<Instant> = None;
        let mut days_task: Option<tokio::task::JoinHandle<(String, Vec<RouterDayBucket>)>> = None;
        loop {
            if coords.shutdown.load(Ordering::Acquire) {
                if let Some(job) = days_task.take() {
                    job.abort();
                }
                break;
            }
            let enabled = read_state(&router_state)
                .settings
                .is_module_enabled(MODULE_ROUTER, false);
            if enabled {
                was_enabled = true;
                let mut ov = client.poll_overview().await;
                if coords.shutdown.load(Ordering::Acquire) {
                    if let Some(job) = days_task.take() {
                        job.abort();
                    }
                    break;
                }
                if !read_state(&router_state)
                    .settings
                    .is_module_enabled(MODULE_ROUTER, false)
                {
                    continue;
                }
                let mut hist_changed = false;
                if ov.available && !ov.stale && !ov.instance_id.starts_with("godot:") {
                    if let Some(job) = days_task.take_if(|j| j.is_finished())
                        && let Ok((instance, days)) = job.await
                        && instance == ov.instance_id
                    {
                        cached_days = days;
                    }
                    let verify_rev = ov
                        .verify_overview
                        .as_ref()
                        .and_then(|v| v.get("historyRevision"))
                        .map(|x| x.to_string())
                        .unwrap_or_default();
                    let recorded_sum: i64 = ov
                        .projects
                        .iter()
                        .filter_map(|p| p.get("recorded").and_then(|v| v.as_i64()))
                        .sum();
                    let today = Local::now().format("%Y-%m-%d").to_string();
                    let sig = format!("{verify_rev}|{recorded_sum}|{today}");
                    let stale_days = last_days_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(30));
                    if (sig != last_hist_sig || stale_days) && days_task.is_none() {
                        let c = client.clone();
                        let instance = ov.instance_id.clone();
                        let projects = ov.projects.clone();
                        let verify = ov.verify_overview.is_some();
                        days_task = Some(tokio::spawn(async move {
                            (instance, c.fetch_all_history_days(&projects, verify).await)
                        }));
                        hist_changed = sig != last_hist_sig;
                        last_hist_sig = sig;
                        last_days_at = Some(Instant::now());
                    }
                    ov.history_days = cached_days.clone();
                } else {
                    cached_days.clear();
                    last_hist_sig.clear();
                    last_days_at = None;
                }
                let need_scoped_refresh = {
                    let mut s = write_state(&router_state);
                    apply_router_poll(&mut s.router, ov);
                    s.revs.router += 1;
                    hist_changed
                        && s.window.panel_visible
                        && s.window.panel_view == "router"
                        && (s.router_history_mode
                            || !s.router_slot_id.is_empty()
                            || s.router_project_key != "all")
                };
                if need_scoped_refresh {
                    trigger_router_history_fetch(router_state.clone(), main_hwnd_raw, &rt_router);
                }
                notify_state_dirty(&router_state, main_hwnd_raw);
            } else if was_enabled {
                was_enabled = false;
                if let Some(job) = days_task.take() {
                    job.abort();
                }
                cached_days.clear();
                last_hist_sig.clear();
                last_days_at = None;
                {
                    let mut s = write_state(&router_state);
                    s.router = RouterOverview::default();
                    s.router_slot_id.clear();
                    s.router_scoped_days.clear();
                    s.router_history_items.clear();
                    s.router_history_total = 0;
                    s.revs.router += 1;
                }
                notify_state_dirty(&router_state, main_hwnd_raw);
            }
            if sleep_or_shutdown(&coords, Duration::from_secs(2)).await {
                if let Some(job) = days_task.take() {
                    job.abort();
                }
                break;
            }
        }
    });

    // 4) Token ledger incremental refresh loop offloaded to blocking pool + immediate working-set trim
    //    and guaranteed blocking-pool Drop on shutdown so any dirty ledger state flushes cleanly.
    let ledger_state = state.clone();
    let rt_ledger = rt.handle().clone();
    let ledger_coords = read_state(&ledger_state).coords.clone();
    ledger_coords.ledger_active.store(true, Ordering::Release);
    rt.spawn(async move {
        let _done_guard = LedgerDoneGuard(ledger_coords.ledger_done.clone());
        let paths = read_state(&ledger_state).paths.clone();
        let init = rt_ledger
            .spawn_blocking(move || {
                let ledger = UnifiedTokenLedger::new(paths);
                let summary = ledger.summary().clone();
                (ledger, summary)
            })
            .await;
        let Ok((ledger, init_summary)) = init else {
            return;
        };
        {
            let mut s = write_state(&ledger_state);
            s.tokens = init_summary;
            s.revs.ledger += 1;
            s.revs.quota += 1;
        }
        notify_state_dirty(&ledger_state, main_hwnd_raw);
        crate::webview::trim_process_memory();

        let mut ledger_opt = Some(ledger);
        if !sleep_or_shutdown(&ledger_coords, Duration::from_secs(5)).await {
            while !ledger_coords.shutdown.load(Ordering::Acquire) {
                let Some(mut ledger) = ledger_opt.take() else {
                    break;
                };
                let (sources, paths_clone, codex_cards_snap, quota_rev_before) = {
                    let s = read_state(&ledger_state);
                    let src = s.settings.usage_sources();
                    let cards_snap = if src[0] {
                        s.quota.cards.clone()
                    } else {
                        Vec::new()
                    };
                    (src, s.paths.clone(), cards_snap, s.revs.quota)
                };
                let res = rt_ledger
                    .spawn_blocking(move || {
                        let now = Utc::now();
                        let summary = ledger.refresh_enabled(now, sources);
                        let mut updated_cards = codex_cards_snap;
                        let local_cal_changed = if sources[0] && !updated_cards.is_empty() {
                            zgs_core::providers::refresh_codex_local_telemetry(
                                &paths_clone,
                                &mut updated_cards,
                                now,
                            )
                        } else {
                            false
                        };
                        (ledger, summary, local_cal_changed.then_some(updated_cards))
                    })
                    .await;
                let Ok((ledger, summary, updated_cards_opt)) = res else {
                    break;
                };
                ledger_opt = Some(ledger);
                {
                    let mut s = write_state(&ledger_state);
                    s.tokens = summary;
                    s.revs.ledger += 1;
                    if let Some(updated_cards) = updated_cards_opt {
                        let s = &mut *s;
                        merge_codex_local_telemetry_into_quota(
                            &mut s.quota,
                            &mut s.revs.quota,
                            quota_rev_before,
                            updated_cards,
                        );
                    }
                }
                notify_state_dirty(&ledger_state, main_hwnd_raw);
                if sleep_or_shutdown(&ledger_coords, Duration::from_secs(30)).await {
                    break;
                }
            }
        }
        if let Some(ledger) = ledger_opt.take() {
            let _ = rt_ledger.spawn_blocking(move || drop(ledger)).await;
        }
    });

    // 5) Scheduled direct Quota auto-refresh loop (respects refreshMinutes, 1m interactive Codex refresh while generating;
    // never polls Cockpit Tools in background — Cockpit is strictly an optional one-shot import source!)
    let quota_state = state.clone();
    let rt_q = rt.handle().clone();
    rt.spawn(async move {
        let coords = read_state(&quota_state).coords.clone();
        loop {
            if coords.shutdown.load(Ordering::Acquire) {
                break;
            }
            let (mins, codex_generating) = {
                let s = read_state(&quota_state);
                let is_gen = s
                    .live_rate
                    .providers
                    .iter()
                    .any(|p| p.provider_id == "codex" && p.generating > 0);
                (s.settings.refresh_minutes.clamp(1, 60) as u64, is_gen)
            };
            trigger_quota_refresh(quota_state.clone(), main_hwnd_raw, &rt_q, false);
            let wait_secs = if codex_generating {
                60.min(mins * 60)
            } else {
                mins * 60
            };
            if sleep_or_wake_or_shutdown(
                &coords,
                &coords.quota_wake,
                Duration::from_secs(wait_secs),
            )
            .await
            {
                break;
            }
        }
    });

    // 6) Non-blocking GitHub Release update checker (15s after start, then every 12h; skipped in isolated tests)
    let upd_state = state.clone();
    rt.spawn(async move {
        let (isolated, coords) = {
            let s = read_state(&upd_state);
            (s.paths.isolated_data_root, s.coords.clone())
        };
        if isolated {
            return;
        }
        if sleep_or_shutdown(&coords, Duration::from_secs(15)).await {
            return;
        }
        let mut notified_tag: Option<String> = None;
        loop {
            if coords.shutdown.load(Ordering::Acquire) {
                break;
            }
            if let Some(info) = check_latest_release().await {
                let should_notify = notified_tag.as_deref() != Some(info.tag_name.as_str());
                let (enable_alerts, zh) = {
                    let mut s = write_state(&upd_state);
                    let changed = s.available_update.as_ref() != Some(&info);
                    s.available_update = Some(info.clone());
                    if changed {
                        s.revs.settings += 1;
                    }
                    (s.settings.enable_alerts, s.is_zh())
                };
                notify_state_dirty(&upd_state, main_hwnd_raw);
                if should_notify {
                    notified_tag = Some(info.tag_name.clone());
                    if enable_alerts {
                        let ev = QuotaAlertEvent {
                            title: if zh {
                                format!("ZGSTokenBar 发现新版本 {}", info.tag_name)
                            } else {
                                format!("ZGSTokenBar {} available", info.tag_name)
                            },
                            body: if zh {
                                format!("当前 v{PRODUCT_VERSION}，可在「设置 → 关于」查看更新。")
                            } else {
                                format!("Current v{PRODUCT_VERSION}. Open Settings → About to view release.")
                            },
                            warning: false,
                        };
                        push_ui_command(&upd_state, main_hwnd_raw, UiCommand::ShowBalloon(ev));
                    }
                }
            }
            if sleep_or_shutdown(&coords, Duration::from_secs(12 * 3600)).await {
                break;
            }
        }
    });

    // 7) Scheduled reset-forecast polling loop (skips network completely when disabled; wakes immediately on config change)
    let rf_state = state.clone();
    let rt_rf = rt.handle().clone();
    rt.spawn(async move {
        let coords = read_state(&rf_state).coords.clone();
        loop {
            if coords.shutdown.load(Ordering::Acquire) {
                break;
            }
            let (enabled, mins) = {
                let s = read_state(&rf_state);
                (
                    s.settings.is_reset_forecast_enabled(),
                    s.settings.reset_forecast_poll_minutes.clamp(1, 60) as u64,
                )
            };
            if enabled {
                trigger_reset_forecast_refresh(rf_state.clone(), main_hwnd_raw, &rt_rf, false);
            }
            let wait_secs = if enabled { mins * 60 } else { 3600 };
            if sleep_or_wake_or_shutdown(
                &coords,
                &coords.forecast_wake,
                Duration::from_secs(wait_secs),
            )
            .await
            {
                break;
            }
        }
    });

    // 8) Scheduled read-only IMAP billing-email sync loop (completely idle when disabled or unconfigured)
    let ms_state = state.clone();
    let rt_ms = rt.handle().clone();
    rt.spawn(async move {
        let (isolated, coords) = {
            let s = read_state(&ms_state);
            (s.paths.isolated_data_root, s.coords.clone())
        };
        if isolated {
            return;
        }
        if sleep_or_wake_or_shutdown(&coords, &coords.mail_sync_wake, Duration::from_secs(20)).await
        {
            return;
        }
        loop {
            if coords.shutdown.load(Ordering::Acquire) {
                break;
            }
            let (paths, enabled, mins) = {
                let s = read_state(&ms_state);
                (
                    s.paths.clone(),
                    s.settings.mail_sync_enabled,
                    s.settings.mail_sync_poll_minutes.clamp(15, 1440) as u64,
                )
            };
            let ready = if enabled {
                let p_chk = paths.clone();
                tokio::task::spawn_blocking(move || has_enabled_mail_sync_accounts(&p_chk))
                    .await
                    .unwrap_or(false)
            } else {
                false
            };
            if ready {
                trigger_mail_sync_refresh(ms_state.clone(), main_hwnd_raw, &rt_ms, false, false);
            }
            let wait_secs = if ready { mins * 60 } else { 3600 };
            if sleep_or_wake_or_shutdown(
                &coords,
                &coords.mail_sync_wake,
                Duration::from_secs(wait_secs),
            )
            .await
            {
                break;
            }
        }
    });

    rt
}

/// Persist mail-sync subscription updates while holding `SETTINGS_WRITER` through the memory
/// commit and checking `app_settings_rev`, so concurrent UI/IPC settings edits are never clobbered.
pub(super) fn commit_mail_sync_subscriptions(
    state: &Arc<RwLock<SharedAppState>>,
    paths: &zgs_core::paths::AppPaths,
    applied_entries: &[(String, zgs_core::settings::ManualSubscription)],
) -> bool {
    let _serial = SETTINGS_WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let (mut live_draft, rev_before) = {
        let s = read_state(state);
        if s.settings_write_protected {
            return false;
        }
        (s.settings.clone(), s.app_settings_rev)
    };
    for (k, entry) in applied_entries {
        live_draft
            .account_subscriptions
            .insert(k.clone(), entry.clone());
    }
    let Ok(merged) = live_draft.save_merged(paths) else {
        return false;
    };
    let mut s = write_state(state);
    if s.app_settings_rev == rev_before {
        s.settings = merged;
        s.app_settings_rev += 1;
    }
    s.revs.quota += 1;
    s.revs.settings += 1;
    true
}

/// Save settings asynchronously on blocking pool so UI thread never blocks on the 5s file lock.
pub fn save_settings_bg(state: &Arc<RwLock<SharedAppState>>, rt: &tokio::runtime::Handle, main_hwnd: isize) {
    let (zh, write_protected) = {
        let s = read_state(state);
        (s.is_zh(), s.settings_write_protected)
    };
    if write_protected {
        {
            let mut s = write_state(state);
            s.settings = s.settings.committed();
            s.mark_settings_edited();
            s.set_operation(
                "saveSettings",
                "error",
                if zh {
                    "设置处于只读保护状态，已阻止覆盖原 settings.json"
                } else {
                    "Settings are write-protected; refused to overwrite settings.json"
                },
            );
        }
        notify_state_dirty(state, main_hwnd);
        return;
    }
    let st2 = state.clone();
    rt.spawn_blocking(move || {
        // Strict lock order: SETTINGS_WRITER -> brief state lock (never held across disk I/O).
        let _serial = SETTINGS_WRITER.lock().unwrap_or_else(|e| e.into_inner());
        let (paths, snapshot, rev) = {
            let s = read_state(&st2);
            if s.settings_write_protected {
                return;
            }
            (s.paths.clone(), s.settings.clone(), s.app_settings_rev)
        };
        let saved = snapshot.save_merged(&paths);
        if !paths.isolated_data_root
            && let Ok(merged) = &saved
            && merged.open_at_login != snapshot.committed().open_at_login
            && let Ok(exe) = std::env::current_exe()
        {
            apply_startup_registration(merged.open_at_login, &exe);
        }
        if let Ok(merged) = saved {
            {
                let mut s = write_state(&st2);
                if s.app_settings_rev == rev {
                    s.settings = merged;
                    s.revs.settings += 1;
                }
            }
            notify_state_dirty(&st2, main_hwnd);
        } else if let Err(e) = saved {
            {
                let mut s = write_state(&st2);
                if s.app_settings_rev == rev {
                    s.settings = s.settings.committed();
                    s.revs.settings += 1;
                }
                s.set_operation(
                    "saveSettings",
                    "error",
                    if zh {
                        format!("设置保存失败：{e}")
                    } else {
                        format!("Failed to save settings: {e}")
                    },
                );
            }
            notify_state_dirty(&st2, main_hwnd);
        }
    });
}
