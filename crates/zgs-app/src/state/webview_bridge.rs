use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};

use chrono::Utc;
use serde_json::Value;
use zgs_core::mail_sync::{
    MailSyncConfigureInput, configure_mail_sync_account, remove_mail_sync_accounts,
};
use zgs_core::providers::accounts::{manage_codex_accounts, sync_cockpit_accounts};
use zgs_core::reset_forecast::{ResetForecastSnapshot, is_trusted_notice_url};
use zgs_core::router::RouterClient;
use zgs_core::settings::{
    MODULE_RESET_FORECAST, canonical_subscription_key, normalize_reset_forecast_mode,
    provider_module_id, validate_reset_forecast_url,
};

use super::{
    ImportPreviewState, SharedAppState, UiCommand, notify_state_dirty, read_state,
    refresh_codex_accounts_cache, refresh_mail_sync_status_cache, save_settings_bg,
    trigger_mail_sync_refresh, trigger_quota_refresh, trigger_quota_refresh_with_options,
    trigger_reset_forecast_refresh, trigger_router_history_fetch, write_state,
};

fn subscription_target_from_msg(v: &Value) -> (Option<String>, Vec<String>) {
    let provider = v.get("provider").and_then(|x| x.as_str()).unwrap_or("");
    let card_key = v.get("cardKey").and_then(|x| x.as_str()).unwrap_or("");
    let selector = v.get("selector").and_then(|x| x.as_str());
    let id_hash = v.get("identityHash").and_then(|x| x.as_str());
    let existing_key = v.get("existingKey").and_then(|x| x.as_str());
    let canon = canonical_subscription_key(provider, card_key, selector, id_hash);
    let mut aliases = Vec::new();
    for cand in [Some(card_key), selector, existing_key].into_iter().flatten() {
        let t = cand.trim();
        if !t.is_empty() && !aliases.iter().any(|x| x == t) {
            aliases.push(t.to_string());
        }
    }
    (canon, aliases)
}

/// Apply a message arriving from the embedded WebView2 UI (non-blocking, with explicit operation feedback!).
pub fn handle_webview_message(
    state: &Arc<RwLock<SharedAppState>>,
    main_hwnd: isize,
    rt: &tokio::runtime::Handle,
    raw_json: &str,
) -> Option<UiCommand> {
    let v: Value = serde_json::from_str(raw_json).ok()?;
    let action = v.get("action")?.as_str()?;
    match action {
        "hide" => return Some(UiCommand::HidePanel),
        "quitApp" => return Some(UiCommand::Quit),
        "openUpdateUrl" => {
            let url = state
                .read()
                .ok()
                .and_then(|s| s.available_update.as_ref().map(|u| u.page_url.clone()))
                .filter(|u| {
                    u.starts_with("https://github.com/ZeroGameStudio-CN/ZGSTokenBar/releases/")
                });
            if let Some(u) = url {
                return Some(UiCommand::OpenUrl(u));
            }
        }
        "openNoticeUrl" => {
            if let Some(url) = v
                .get("url")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|u| is_trusted_notice_url(u))
            {
                return Some(UiCommand::OpenUrl(url.to_string()));
            }
        }
        "refreshResetForecast" => {
            trigger_reset_forecast_refresh(state.clone(), main_hwnd, rt, true);
        }
        "refreshQuota" => {
            trigger_quota_refresh(state.clone(), main_hwnd, rt, true);
        }
        "syncCockpit" => {
            let coords = read_state(state).coords.clone();
            if coords.sync_in_flight.swap(true, Ordering::AcqRel) {
                return None;
            }
            let (paths, zh) = {
                let mut s = write_state(state);
                let zh = s.is_zh();
                s.set_operation(
                    "syncCockpit",
                    "pending",
                    if zh {
                        "正在从 Cockpit 导入并直连验证账号..."
                    } else {
                        "Importing & verifying accounts from Cockpit..."
                    },
                );
                (s.paths.clone(), zh)
            };
            notify_state_dirty(state, main_hwnd);
            let st2 = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                let cockpit_res = sync_cockpit_accounts(&paths).await;
                let paths_bg = paths.clone();
                let st_bg = st2.clone();
                let codex_res = rt2
                    .spawn_blocking(move || {
                        let res = manage_codex_accounts(&paths_bg, "sync", &[], &[], true, 0, true);
                        refresh_codex_accounts_cache(&st_bg, main_hwnd);
                        res
                    })
                    .await
                    .unwrap_or_else(|e| {
                        Err(zgs_core::providers::accounts::AccountsError {
                            code: "internal_error",
                            message: format!("Codex import task failed: {e}"),
                        })
                    });
                coords.sync_in_flight.store(false, Ordering::Release);

                let (status, msg) = match (&cockpit_res, &codex_res) {
                    (Ok(cv), Ok(cx)) => {
                        let tot = cv.get("importedToVault").and_then(|x| x.as_u64())
                            .or_else(|| cv.get("total").and_then(|x| x.as_u64()))
                            .unwrap_or(0);
                        let ver = cv.get("verified").and_then(|x| x.as_u64()).unwrap_or(0);
                        let fail = cv.get("failed").and_then(|x| x.as_u64()).unwrap_or(0);
                        let m = if zh {
                            if fail > 0 {
                                format!("导入验证完成：{ver}/{tot} 验证通过（{fail} 异常）· Codex 更新 {}", cx.changed)
                            } else {
                                format!("导入验证完成：{ver}/{tot} 验证通过 · Codex 更新 {}", cx.changed)
                            }
                        } else if fail > 0 {
                            format!("Imported & verified {ver}/{tot} ({fail} failed) · {} Codex updated", cx.changed)
                        } else {
                            format!("Imported & verified {ver}/{tot} · {} Codex updated", cx.changed)
                        };
                        ("success", m)
                    }
                    (Err(e), Ok(cx)) => {
                        let m = if zh {
                            format!("Codex 已导入（{} 变更）；未找到本机 Cockpit 凭证库（{}）", cx.changed, e.message)
                        } else {
                            format!("Codex imported ({} changed); Cockpit store unavailable ({})", cx.changed, e.message)
                        };
                        ("error", m)
                    }
                    (Ok(cv), Err(e)) => {
                        let ver = cv.get("verified").and_then(|x| x.as_u64()).unwrap_or(0);
                        let tot = cv.get("importedToVault").and_then(|x| x.as_u64())
                            .or_else(|| cv.get("total").and_then(|x| x.as_u64()))
                            .unwrap_or(0);
                        let m = if zh {
                            format!("已导入验证 {ver}/{tot} 个账号；Codex 导入失败（{}）", e.message)
                        } else {
                            format!("Imported & verified {ver}/{tot}; Codex import error ({})", e.message)
                        };
                        ("error", m)
                    }
                    (Err(e), Err(_)) => (
                        "error",
                        if zh {
                            format!("导入验证失败：{}", e.message)
                        } else {
                            format!("Import & verify failed: {}", e.message)
                        },
                    ),
                };
                if let Ok(mut s) = st2.write() {
                    s.set_operation("syncCockpit", status, msg);
                }
                notify_state_dirty(&st2, main_hwnd);
                trigger_quota_refresh_with_options(st2, main_hwnd, &rt2, false, true);
            });
        }
        "pickCodexImportFiles" => {
            return Some(UiCommand::PickCodexImportFiles);
        }
        "cancelCodexImport" => {
            if let Ok(mut s) = state.write() {
                s.import_preview = ImportPreviewState::default();
                s.revs.accounts += 1;
            }
            notify_state_dirty(state, main_hwnd);
        }
        "confirmCodexImport" => {
            let ids: Vec<String> = v
                .get("ids")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().filter_map(|e| e.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let all = v.get("all").and_then(|x| x.as_bool()).unwrap_or(false);
            let (paths, files, zh) = {
                let mut s = write_state(state);
                let zh = s.is_zh();
                let files = s.import_preview.files.clone();
                s.set_operation(
                    "importCodex",
                    "pending",
                    if zh { "正在加密导入 Codex 账号..." } else { "Importing Codex accounts..." },
                );
                (s.paths.clone(), files, zh)
            };
            notify_state_dirty(state, main_hwnd);
            let st2 = state.clone();
            let rt2 = rt.clone();
            rt.spawn_blocking(move || {
                match manage_codex_accounts(&paths, "import", &files, &ids, all, 0, true) {
                    Ok(res) => {
                        if let Ok(mut s) = st2.write() {
                            s.import_preview = ImportPreviewState::default();
                            s.set_operation(
                                "importCodex",
                                "success",
                                if zh {
                                    format!("已导入 {} 个 Codex 账号（共 {} 个）", res.changed, res.total)
                                } else {
                                    format!("Imported {} Codex account(s) ({} total)", res.changed, res.total)
                                },
                            );
                        }
                        refresh_codex_accounts_cache(&st2, main_hwnd);
                        trigger_quota_refresh(st2, main_hwnd, &rt2, false);
                    }
                    Err(e) => {
                        if let Ok(mut s) = st2.write() {
                            s.set_operation("importCodex", "error", e.message);
                        }
                        notify_state_dirty(&st2, main_hwnd);
                    }
                }
            });
        }
        "removeCodexAccount" => {
            if let Some(id) = v.get("id").and_then(|x| x.as_str()).map(String::from) {
                let (paths, zh) = {
                    let mut s = write_state(state);
                    let zh = s.is_zh();
                    s.set_operation(
                        "removeCodex",
                        "pending",
                        if zh { "正在移除 Codex 账号..." } else { "Removing Codex account..." },
                    );
                    (s.paths.clone(), zh)
                };
                notify_state_dirty(state, main_hwnd);
                let st2 = state.clone();
                let rt2 = rt.clone();
                rt.spawn_blocking(move || {
                    match manage_codex_accounts(&paths, "remove", &[], &[id], false, 0, true) {
                        Ok(res) => {
                            if let Ok(mut s) = st2.write() {
                                s.set_operation(
                                    "removeCodex",
                                    "success",
                                    if zh {
                                        format!("已移除账号（剩余 {} 个）", res.total)
                                    } else {
                                        format!("Removed account ({} remaining)", res.total)
                                    },
                                );
                            }
                            refresh_codex_accounts_cache(&st2, main_hwnd);
                            trigger_quota_refresh(st2, main_hwnd, &rt2, false);
                        }
                        Err(e) => {
                            if let Ok(mut s) = st2.write() {
                                s.set_operation("removeCodex", "error", e.message);
                            }
                            notify_state_dirty(&st2, main_hwnd);
                        }
                    }
                });
            }
        }
        "toggleHideCard" => {
            if let (Some(dock_id), Some(hidden)) = (
                v.get("dockId").and_then(|x| x.as_str()),
                v.get("hidden").and_then(|x| x.as_bool()),
            ) {
                let card_key = v.get("cardKey").and_then(|x| x.as_str()).unwrap_or("");
                let provider = v.get("provider").and_then(|x| x.as_str()).unwrap_or("");
                let mod_id = provider_module_id(provider);
                {
                    let mut s = write_state(state);
                    let zh = s.is_zh();
                    s.settings
                        .set_dock_item_hidden_with_aliases(dock_id, &[card_key, provider, mod_id], hidden);
                    s.mark_settings_edited();
                    s.revs.quota += 1;
                    s.set_operation(
                        "toggleHideCard",
                        "success",
                        if hidden {
                            if zh { "已从任务栏隐藏该账号" } else { "Hidden from taskbar" }
                        } else if zh {
                            "已恢复显示到任务栏"
                        } else {
                            "Restored to taskbar"
                        },
                    );
                }
                save_settings_bg(state, rt, main_hwnd);
                notify_state_dirty(state, main_hwnd);
                return Some(UiCommand::SyncPlacement);
            }
        }
        "setAccountSubscription" => {
            let (canon_opt, aliases) = subscription_target_from_msg(&v);
            let active_until = v.get("activeUntil").and_then(|x| x.as_str()).unwrap_or("");
            let renew_cycle = v.get("renewCycle").and_then(|x| x.as_str()).unwrap_or("none");
            if let Some(canon) = canon_opt {
                let alias_refs: Vec<&str> = aliases.iter().map(String::as_str).collect();
                let ok = {
                    let mut s = write_state(state);
                    let zh = s.is_zh();
                    match s.settings.set_manual_subscription(
                        &canon,
                        &alias_refs,
                        active_until,
                        renew_cycle,
                        Some(Utc::now().to_rfc3339()),
                    ) {
                        Ok(_) => {
                            s.mark_settings_edited();
                            s.revs.quota += 1;
                            s.set_operation(
                                "setAccountSubscription",
                                "success",
                                if zh { "已保存订阅日期" } else { "Saved subscription date" },
                            );
                            true
                        }
                        Err(msg) => {
                            s.set_operation("setAccountSubscription", "error", msg);
                            false
                        }
                    }
                };
                if ok {
                    save_settings_bg(state, rt, main_hwnd);
                }
                notify_state_dirty(state, main_hwnd);
            }
        }
        "clearAccountSubscription" => {
            let (canon_opt, aliases) = subscription_target_from_msg(&v);
            let canon = canon_opt.unwrap_or_else(|| aliases.first().cloned().unwrap_or_default());
            let alias_refs: Vec<&str> = aliases.iter().map(String::as_str).collect();
            let removed = {
                let mut s = write_state(state);
                let zh = s.is_zh();
                let ch = s.settings.clear_manual_subscription(&canon, &alias_refs);
                if ch {
                    s.mark_settings_edited();
                    s.revs.quota += 1;
                    s.set_operation(
                        "clearAccountSubscription",
                        "success",
                        if zh { "已清除手动订阅日期" } else { "Cleared manual subscription date" },
                    );
                }
                ch
            };
            if removed {
                save_settings_bg(state, rt, main_hwnd);
                notify_state_dirty(state, main_hwnd);
            }
        }
        "configureMailSync" => {
            let email = v.get("email").and_then(|x| x.as_str()).map(String::from);
            let password = v.get("password").and_then(|x| x.as_str()).map(String::from);
            let host = v
                .get("host")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let proxy = v
                .get("proxy")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let (paths, zh) = {
                let mut s = write_state(state);
                let zh = s.is_zh();
                s.set_operation(
                    "configureMailSync",
                    "pending",
                    if zh { "正在保存邮箱同步凭据..." } else { "Saving mail-sync account..." },
                );
                (s.paths.clone(), zh)
            };
            notify_state_dirty(state, main_hwnd);
            let st2 = state.clone();
            let rt2 = rt.clone();
            rt.spawn_blocking(move || {
                let input = MailSyncConfigureInput {
                    email,
                    password,
                    host,
                    proxy,
                    ..Default::default()
                };
                match configure_mail_sync_account(&paths, input, Utc::now()) {
                    Ok(summary) => {
                        {
                            let mut s = write_state(&st2);
                            s.settings.mail_sync_enabled = true;
                            s.mark_settings_edited();
                            s.set_operation(
                                "configureMailSync",
                                "success",
                                if zh {
                                    format!("已保存邮箱 {}（{}），正在同步...", summary.label, summary.host)
                                } else {
                                    format!("Saved {} ({}), syncing...", summary.label, summary.host)
                                },
                            );
                        }
                        save_settings_bg(&st2, &rt2, main_hwnd);
                        refresh_mail_sync_status_cache(&st2, main_hwnd);
                        read_state(&st2).coords.mail_sync_wake.notify_one();
                        trigger_mail_sync_refresh(st2, main_hwnd, &rt2, true, false);
                    }
                    Err(e) => {
                        {
                            let mut s = write_state(&st2);
                            s.set_operation("configureMailSync", "error", e.message);
                        }
                        notify_state_dirty(&st2, main_hwnd);
                    }
                }
            });
        }
        "removeMailSyncAccount" => {
            if let Some(id) = v.get("id").and_then(|x| x.as_str()).map(String::from) {
                let (paths, zh) = {
                    let s = read_state(state);
                    (s.paths.clone(), s.is_zh())
                };
                let st2 = state.clone();
                let rt2 = rt.clone();
                rt.spawn_blocking(move || {
                    match remove_mail_sync_accounts(&paths, Some(&id), false) {
                        Ok((_, remaining)) => {
                            let need_save = {
                                let mut s = write_state(&st2);
                                let disabled = remaining == 0 && s.settings.mail_sync_enabled;
                                if disabled {
                                    s.settings.mail_sync_enabled = false;
                                    s.mark_settings_edited();
                                } else {
                                    s.revs.settings += 1;
                                }
                                s.set_operation(
                                    "removeMailSyncAccount",
                                    "success",
                                    if zh { "已移除邮箱同步账号" } else { "Removed mail-sync account" },
                                );
                                disabled
                            };
                            if need_save {
                                save_settings_bg(&st2, &rt2, main_hwnd);
                            }
                            refresh_mail_sync_status_cache(&st2, main_hwnd);
                        }
                        Err(e) => {
                            {
                                let mut s = write_state(&st2);
                                s.set_operation("removeMailSyncAccount", "error", e.message);
                            }
                            notify_state_dirty(&st2, main_hwnd);
                        }
                    }
                });
            }
        }
        "runMailSync" => {
            let force = v.get("force").and_then(|x| x.as_bool()).unwrap_or(false);
            trigger_mail_sync_refresh(state.clone(), main_hwnd, rt, true, force);
        }
        "clearHiddenItems" => {
            {
                let mut s = write_state(state);
                let zh = s.is_zh();
                s.settings.hidden_dock_items.clear();
                s.mark_settings_edited();
                s.revs.quota += 1;
                s.set_operation(
                    "clearHiddenItems",
                    "success",
                    if zh { "已恢复全部隐藏的任务栏项" } else { "Restored all hidden dock items" },
                );
            }
            save_settings_bg(state, rt, main_hwnd);
            notify_state_dirty(state, main_hwnd);
            return Some(UiCommand::SyncPlacement);
        }
        "setTiers" => {
            if let (Some(prov), Some(arr)) = (
                v.get("provider").and_then(|x| x.as_str()),
                v.get("tiers").and_then(|x| x.as_array()),
            ) {
                let tiers: Vec<String> = arr.iter().filter_map(|x| x.as_str().map(String::from)).collect();
                {
                    let mut s = write_state(state);
                    s.settings.set_visible_tiers(prov, tiers);
                    s.mark_settings_edited();
                    s.revs.quota += 1;
                }
                save_settings_bg(state, rt, main_hwnd);
                notify_state_dirty(state, main_hwnd);
                return Some(UiCommand::SyncPlacement);
            }
        }
        "setProviderRingWindow" => {
            if let Some(prov) = v.get("provider").and_then(|x| x.as_str()) {
                let mode = v
                    .get("mode")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty() && *s != "default");
                {
                    let mut s = write_state(state);
                    s.settings.set_provider_ring_window_mode(prov, mode);
                    s.mark_settings_edited();
                    s.revs.quota += 1;
                }
                save_settings_bg(state, rt, main_hwnd);
                notify_state_dirty(state, main_hwnd);
                return Some(UiCommand::SyncPlacement);
            }
        }
        "moveBlock" => {
            if let Some(block_id) = v.get("blockId").and_then(|x| x.as_str()) {
                let before = v.get("beforeBlockId").and_then(|x| x.as_str());
                let changed = {
                    let mut s = write_state(state);
                    let ok = s.settings.move_dock_block(block_id, before).unwrap_or(false);
                    if ok {
                        s.ui_revision += 1;
                        s.mark_settings_edited();
                    }
                    ok
                };
                if changed {
                    save_settings_bg(state, rt, main_hwnd);
                    notify_state_dirty(state, main_hwnd);
                    return Some(UiCommand::SyncPlacement);
                }
            }
        }
        "selectRouterProject" => {
            if let Some(pk) = v.get("projectKey").and_then(|x| x.as_str()) {
                let is_all = pk.trim().is_empty() || pk.eq_ignore_ascii_case("all");
                let need_fetch = {
                    let mut s = write_state(state);
                    s.reset_history_page();
                    s.router_slot_id.clear();
                    s.router_project_key = if is_all { "all".into() } else { pk.to_string() };
                    if is_all && s.router_slot_id.is_empty() {
                        s.router_scoped_days.clear();
                    }
                    s.revs.router += 1;
                    !is_all || !s.router_slot_id.is_empty() || s.router_history_mode
                };
                if need_fetch {
                    trigger_router_history_fetch(state.clone(), main_hwnd, rt);
                }
                notify_state_dirty(state, main_hwnd);
            }
        }
        "selectRouterSlot" => {
            let sid = v
                .get("slotId")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .unwrap_or("");
            let need_fetch = {
                let mut s = write_state(state);
                s.reset_history_page();
                s.router_slot_id = sid.to_string();
                if sid.is_empty() && s.router_project_key == "all" {
                    s.router_scoped_days.clear();
                }
                s.revs.router += 1;
                !sid.is_empty() || s.router_project_key != "all" || s.router_history_mode
            };
            if need_fetch {
                trigger_router_history_fetch(state.clone(), main_hwnd, rt);
            }
            notify_state_dirty(state, main_hwnd);
        }
        "setRouterViewMode" => {
            {
                let mut s = write_state(state);
                if let Some(h) = v.get("historyMode").and_then(|x| x.as_bool()) {
                    s.router_history_mode = h;
                }
                if let Some(d) = v.get("detailsMode").and_then(|x| x.as_bool()) {
                    s.router_details_mode = d;
                }
                s.revs.router += 1;
            }
            trigger_router_history_fetch(state.clone(), main_hwnd, rt);
            notify_state_dirty(state, main_hwnd);
        }
        "setRouterFilters" => {
            {
                let mut s = write_state(state);
                if let Some(cat) = v.get("category").and_then(|x| x.as_str()) {
                    s.router_history_category = cat.to_string();
                }
                if let Some(out) = v.get("outcome").and_then(|x| x.as_str()) {
                    s.router_history_outcome = out.to_string();
                }
                if let Some(q) = v.get("query").and_then(|x| x.as_str()) {
                    s.router_history_query = q.to_string();
                }
                if let Some(off) = v.get("offset").and_then(|x| x.as_u64()) {
                    let offset = off as usize;
                    s.reset_history_page();
                    s.router_history_offset = offset;
                }
                s.revs.router += 1;
            }
            trigger_router_history_fetch(state.clone(), main_hwnd, rt);
            notify_state_dirty(state, main_hwnd);
        }
        "exportRouterCsv" => {
            let pk = v
                .get("projectKey")
                .and_then(|x| x.as_str())
                .map(String::from)
                .unwrap_or_else(|| read_state(state).router_project_key.clone());
            return Some(UiCommand::ExportRouterCsv(pk));
        }
        "routerControl" => {
            let project_key = v
                .get("projectKey")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let request_id = v
                .get("requestId")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let ctrl_action = v
                .get("controlAction")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let queue_version = v
                .get("queueVersion")
                .and_then(|x| x.as_str())
                .map(String::from);
            let position = v.get("position").and_then(|x| x.as_i64());
            let queued_only = v.get("queuedOnly").and_then(|x| x.as_bool()).unwrap_or(false);
            let (instance_id, stale, zh, action, native_stop) = {
                let s = read_state(state);
                let router = &s.router;
                let mut action = ctrl_action.clone();
                let mut stop = None;
                let valid = if queued_only || ctrl_action == "move" {
                    s.router_project_key == project_key
                        && queue_version.as_ref().is_some_and(|v| !v.is_empty())
                        && router.direct_queued.iter().any(|item| {
                            item["projectKey"] == project_key
                                && item["requestId"].as_str().or_else(|| item["id"].as_str())
                                    == Some(request_id.as_str())
                                && item["version"].as_str().or_else(|| item["queueVersion"].as_str())
                                    == queue_version.as_deref()
                                && match ctrl_action.as_str() {
                                    "cancel" => queued_only && position.is_none(),
                                    "move" => {
                                        !queued_only
                                            && position.is_some_and(|n| {
                                                n > 0
                                                    && (n == 1
                                                        || item["rank"]
                                                            .as_i64()
                                                            .is_some_and(|rank| rank.abs_diff(n) == 1))
                                            })
                                    }
                                    _ => false,
                                }
                        })
                } else {
                    position.is_none()
                        && queue_version.is_none()
                        && router.active_views.iter().any(|view| {
                            if view["projectKey"] != project_key
                                || !zgs_core::router::direct_view_active_request(view)
                                    .is_some_and(|a| a["requestId"] == request_id)
                            {
                                return false;
                            }
                            match ctrl_action.as_str() {
                                "cancel" | "release" => true,
                                "stop" => {
                                    let primary = &view["resourceRecovery"]["primary"];
                                    let Some(qualified) = primary["action"].as_str().filter(|x| !x.is_empty())
                                    else {
                                        return false;
                                    };
                                    action = qualified.into();
                                    stop =
                                        primary["nativeStop"].as_str().filter(|n| !n.is_empty()).map(String::from);
                                    stop.is_some()
                                }
                                _ => false,
                            }
                        })
                };
                let fresh =
                    router.observed_at.is_some_and(|ts| (0..=10).contains(&(Utc::now() - ts).num_seconds()));
                (
                    router.instance_id.clone(),
                    !router.available || router.stale || !valid || !fresh || v["instanceId"] != router.instance_id,
                    s.settings.locale.to_ascii_lowercase().starts_with("zh"),
                    action,
                    stop,
                )
            };
            if stale || instance_id.is_empty() || project_key.is_empty() || request_id.is_empty() || ctrl_action.is_empty() {
                if let Ok(mut s) = state.write() {
                    s.set_operation(
                        "routerControl",
                        "error",
                        if zh {
                            "Router 离线或目标状态已过期，无法执行控制操作"
                        } else {
                            "Router offline or stale; control rejected"
                        },
                    );
                }
                notify_state_dirty(state, main_hwnd);
                return None;
            }
            let st2 = state.clone();
            rt.spawn(async move {
                let client = RouterClient::default();
                let res = client
                    .send_qualified_control(
                        &instance_id,
                        &project_key,
                        &request_id,
                        &action,
                        queue_version.as_deref(),
                        position,
                        queued_only,
                        native_stop.as_deref(),
                    )
                    .await;
                if let Ok(mut s) = st2.write() {
                    match res {
                        Ok(_) => s.set_operation(
                            "routerControl",
                            "success",
                            if zh {
                                format!("Router 控制指令已提交：{ctrl_action}")
                            } else {
                                format!("Router control sent: {ctrl_action}")
                            },
                        ),
                        Err(e) => s.set_operation(
                            "routerControl",
                            "error",
                            if zh {
                                format!("Router 控制失败：{e}")
                            } else {
                                format!("Router control failed: {e}")
                            },
                        ),
                    }
                }
                notify_state_dirty(&st2, main_hwnd);
            });
        }
        "clearFocusCard" => {
            if let Ok(mut s) = state.write() {
                s.focus_card_key = None;
                s.revs.quota += 1;
            }
            notify_state_dirty(state, main_hwnd);
        }
        "setModule" => {
            if let (Some(id), Some(en)) = (
                v.get("id").and_then(|x| x.as_str()),
                v.get("enabled").and_then(|x| x.as_bool()),
            ) {
                {
                    let mut s = write_state(state);
                    s.settings.set_module_enabled(id, en);
                    if id == MODULE_RESET_FORECAST && !en {
                        s.reset_forecast =
                            ResetForecastSnapshot::disabled(&s.settings.reset_forecast_mode);
                        s.revs.quota += 1;
                    }
                    s.mark_settings_edited();
                }
                if id == MODULE_RESET_FORECAST && en {
                    trigger_reset_forecast_refresh(state.clone(), main_hwnd, rt, false);
                    read_state(state).coords.forecast_wake.notify_one();
                }
                save_settings_bg(state, rt, main_hwnd);
                notify_state_dirty(state, main_hwnd);
                return Some(UiCommand::SyncPlacement);
            }
        }
        "setPref" | "setSetting" => {
            let key = v.get("key").and_then(|x| x.as_str()).unwrap_or("");
            let val = v.get("value")?;
            let mut placement_changed = false;
            let mut wake_quota = false;
            let mut wake_forecast = false;
            let mut wake_mail_sync = false;
            let mut reload_router_hist = false;
            let mut should_save = true;
            {
                let mut s = write_state(state);
                match key {
                    "usageBoardCollapsedLedgers" | "usageProviderOrder" => {
                        let values = val
                            .as_array()?
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect::<Vec<_>>();
                        let values = zgs_core::settings::normalize_provider_list(&values);
                        if key == "usageProviderOrder" {
                            s.settings.usage_provider_order = values;
                        } else {
                            s.settings.usage_board_collapsed_ledgers = values;
                        }
                    }
                    "usageSelectedProvider" => {
                        if let Some(x) = val.as_str() {
                            s.settings.usage_selected_provider = x.to_string();
                        }
                    }
                    "usageBreakdownPeriod" => {
                        if let Some(x) = val.as_str() {
                            s.settings.usage_breakdown_period = x.to_string();
                        }
                    }
                    "usageActivityGrain" => {
                        if let Some(x) = val.as_str() {
                            s.settings.usage_activity_grain = x.to_string();
                        }
                    }
                    "usageBoardLightTheme" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.usage_board_light_theme = b;
                        }
                    }
                    "routerHistoryScope" => {
                        if let Some(x) = val.as_str() {
                            s.reset_history_page();
                            s.settings.router_history_scope = x.to_string();
                            reload_router_hist = true;
                        }
                    }
                    "locale" => {
                        if let Some(x) = val.as_str() {
                            s.settings.locale = x.to_string();
                        }
                    }
                    "refreshMinutes" => {
                        if let Some(n) = val.as_i64() {
                            s.settings.refresh_minutes = (n as i32).clamp(1, 60);
                            wake_quota = true;
                        }
                    }
                    "glassDockMaxRings" => {
                        if let Some(n) = val.as_i64() {
                            s.settings.glass_dock_max_rings = (n as i32).clamp(1, 12);
                            placement_changed = true;
                        }
                    }
                    "glassDockExpanded" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.glass_dock_expanded = b;
                            placement_changed = true;
                        }
                    }
                    "miniProviderAreaCollapsed" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.mini_provider_area_collapsed = b;
                            placement_changed = true;
                        }
                    }
                    "useTaskbarRings" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.use_taskbar_rings = b;
                            placement_changed = true;
                        }
                    }
                    "enableAlerts" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.enable_alerts = b;
                        }
                    }
                    "autoRefreshClaudeOAuth" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.auto_refresh_claude_oauth = b;
                        }
                    }
                    "enableAnimations" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.enable_animations = b;
                        }
                    }
                    "backgroundPalette" => {
                        if let Some(x) = val.as_str() {
                            s.settings.background_palette = x.to_string();
                            placement_changed = true;
                        }
                    }
                    "antigravityPrimaryGroup" => {
                        if let Some(x) = val.as_str() {
                            s.settings.antigravity_primary_group = x.to_string();
                            placement_changed = true;
                        }
                    }
                    "taskbarDocked" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.taskbar_docked = b;
                            placement_changed = true;
                        }
                    }
                    "embedInTaskbar" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.embed_in_taskbar = b;
                            placement_changed = true;
                        }
                    }
                    "openAtLogin" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.open_at_login = b;
                        }
                    }
                    "dockRingWindowMode" => {
                        if let Some(x) = val.as_str() {
                            s.settings.dock_ring_window_mode = x.to_string();
                            placement_changed = true;
                        }
                    }
                    "resetForecastMode" => {
                        if let Some(x) = val.as_str().and_then(normalize_reset_forecast_mode) {
                            s.settings.reset_forecast_mode = x.to_string();
                            if x == "off" {
                                s.reset_forecast = ResetForecastSnapshot::disabled(x);
                                s.revs.quota += 1;
                            } else {
                                wake_forecast = true;
                            }
                        }
                    }
                    "resetForecastFeedUrl" => {
                        if let Some(x) = val.as_str() {
                            let zh = s.is_zh();
                            match validate_reset_forecast_url(x) {
                                Ok(clean) => {
                                    s.settings.reset_forecast_feed_url = clean;
                                    s.set_operation(
                                        "saveSettings",
                                        "success",
                                        if zh {
                                            "已保存重置预告源地址并触发刷新"
                                        } else {
                                            "Saved reset forecast URL"
                                        },
                                    );
                                    wake_forecast = true;
                                }
                                Err(err) => {
                                    should_save = false;
                                    s.set_operation(
                                        "saveSettings",
                                        "error",
                                        if zh {
                                            format!("重置预告源 URL 无效：{err}")
                                        } else {
                                            format!("Invalid reset forecast URL: {err}")
                                        },
                                    );
                                }
                            }
                        } else {
                            should_save = false;
                        }
                    }
                    "resetForecastPollMinutes" => {
                        if let Some(n) = val.as_i64() {
                            s.settings.reset_forecast_poll_minutes = (n as i32).clamp(1, 60);
                            wake_forecast = true;
                        }
                    }
                    "resetForecastAlerts" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.reset_forecast_alerts = b;
                        }
                    }
                    "mailSyncEnabled" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.mail_sync_enabled = b;
                            wake_mail_sync = true;
                        }
                    }
                    "mailSyncPollMinutes" => {
                        if let Some(n) = val.as_i64() {
                            s.settings.mail_sync_poll_minutes = (n as i32).clamp(15, 1440);
                            wake_mail_sync = true;
                        }
                    }
                    _ => {
                        should_save = false;
                    }
                }
                if should_save {
                    s.mark_settings_edited();
                }
            }
            if !should_save {
                notify_state_dirty(state, main_hwnd);
                return None;
            }
            if wake_quota {
                read_state(state).coords.quota_wake.notify_one();
            }
            if wake_forecast {
                trigger_reset_forecast_refresh(state.clone(), main_hwnd, rt, false);
                read_state(state).coords.forecast_wake.notify_one();
            }
            if wake_mail_sync {
                let st_m = state.clone();
                rt.spawn_blocking(move || refresh_mail_sync_status_cache(&st_m, main_hwnd));
                read_state(state).coords.mail_sync_wake.notify_one();
            }
            if reload_router_hist {
                trigger_router_history_fetch(state.clone(), main_hwnd, rt);
            }
            save_settings_bg(state, rt, main_hwnd);
            notify_state_dirty(state, main_hwnd);
            if placement_changed {
                return Some(UiCommand::SyncPlacement);
            }
        }
        _ => {}
    }
    None
}
