use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde_json::{Value, json};
use zgs_core::PRODUCT_VERSION;
use zgs_core::ipc::{ApiRequestEnvelope, ApiResponseEnvelope, UiBounds};
use zgs_core::mail_sync::{
    DEFAULT_LOOKBACK_DAYS, MailSyncConfigureInput, configure_mail_sync_account,
    mail_sync_status_json, remove_mail_sync_accounts, run_mail_sync, run_mail_sync_from_fixture,
};
use zgs_core::providers::accounts::{
    apply_account_subscription_settings, list_cockpit_accounts, manage_codex_accounts,
    manage_provider_accounts, sync_cockpit_accounts,
};
use zgs_core::reset_forecast::{ResetForecastSnapshot, refresh_reset_forecast};
use zgs_core::settings::{
    AppSettings, MODULE_RESET_FORECAST, normalize_reset_forecast_mode, validate_reset_forecast_url,
};

use crate::dock::DockLayout;

use super::{
    SETTINGS_WRITER, SharedAppState, UiCommand, WM_UI_COMMAND, notify_main_raw, notify_state_dirty,
    push_ui_command, read_state, refresh_codex_accounts_cache, refresh_mail_sync_status_cache,
    trigger_quota_refresh, trigger_quota_refresh_with_options, trigger_reset_forecast_refresh,
    trigger_router_history_fetch, write_state,
};

/// Persist settings for IPC handlers on the blocking pool with strict lock order
/// (`SETTINGS_WRITER` -> brief `state` lock, never holding `state.write()` across disk I/O).
async fn persist_settings_ipc<F, R>(
    state: &Arc<RwLock<SharedAppState>>,
    rt: &tokio::runtime::Handle,
    bump_config: bool,
    bump_ui: bool,
    mutate: F,
) -> Result<(R, bool), (&'static str, String, bool)>
where
    F: FnOnce(&SharedAppState, &mut AppSettings) -> Result<(bool, R), (&'static str, String, bool)>
        + Send
        + 'static,
    R: Send + 'static,
{
    let st = state.clone();
    rt.spawn_blocking(move || {
        let _serial = SETTINGS_WRITER.lock().unwrap_or_else(|e| e.into_inner());
        let (paths, should_write, draft, out, rev_before) = {
            let s = read_state(&st);
            if s.settings_write_protected {
                return Err(("settings_unavailable", "Settings are write-protected.".into(), false));
            }
            let mut draft = s.settings.clone();
            let (should_write, out) = mutate(&s, &mut draft)?;
            (s.paths.clone(), should_write, draft, out, s.app_settings_rev)
        };
        if !should_write {
            return Ok((out, false));
        }
        let merged = draft
            .save_merged(&paths)
            .map_err(|e| ("settings_unavailable", e.to_string(), false))?;
        let mut s = write_state(&st);
        if s.app_settings_rev == rev_before {
            s.settings = merged;
            s.app_settings_rev += 1;
        }
        s.revs.settings += 1;
        if bump_config {
            s.config_revision += 1;
        }
        if bump_ui {
            s.ui_revision += 1;
        }
        Ok((out, true))
    })
    .await
    .map_err(|e| ("internal_error", format!("Settings task failed: {e}"), true))?
}

pub(super) async fn handle_ipc_request(
    state: Arc<RwLock<SharedAppState>>,
    main_hwnd: isize,
    rt: tokio::runtime::Handle,
    req: ApiRequestEnvelope,
) -> ApiResponseEnvelope {
    let rid = req.request_id.clone();
    if main_hwnd == 0 && !matches!(req.method.as_str(), "window.inspect" | "app.requestExit" | "ui.mini.preview") {
        return ApiResponseEnvelope::err(rid, "command_requires_desktop", "Inspection only.", false);
    }
    let params = req.params.unwrap_or_else(|| json!({}));

    match req.method.as_str() {
        "host.describe" => {
            let s = read_state(&state);
            ApiResponseEnvelope::ok(
                rid,
                json!({
                    "apiMajor": 1,
                    "apiMinor": 0,
                    "productVersion": PRODUCT_VERSION,
                    "processId": std::process::id(),
                    "profile": "desktop",
                    "runtime": "rust",
                    "capabilities": ["named-pipe", "modules", "mini", "window-inspect", "router", "reset-forecast"],
                    "revisions": {
                        "revision": s.config_revision + s.ui_revision,
                        "configRevision": s.config_revision,
                        "uiRevision": s.ui_revision,
                    }
                }),
            )
        }
        "window.inspect" => {
            let insp = read_state(&state).window_inspection();
            ApiResponseEnvelope::ok(rid, json!(insp))
        }
        "plugin.list" => {
            let mods = read_state(&state).settings.list_modules();
            ApiResponseEnvelope::ok(rid, json!(mods))
        }
        "plugin.setEnabled" => {
            let Some(id) = params.get("pluginId").and_then(|v| v.as_str()).map(String::from) else {
                return ApiResponseEnvelope::err(rid, "invalid_request", "pluginId required.", false);
            };
            let Some(enabled) = params.get("enabled").and_then(|v| v.as_bool()) else {
                return ApiResponseEnvelope::err(rid, "invalid_request", "enabled required.", false);
            };
            let id_q = id.clone();
            match persist_settings_ipc(&state, &rt, true, false, move |_s, draft| {
                if !draft.set_module_enabled(&id_q, enabled) {
                    return Err(("plugin_not_found", "Module not found.".into(), false));
                }
                Ok((true, ()))
            })
            .await
            {
                Ok(_) => {
                    let res = read_state(&state)
                        .settings
                        .list_modules()
                        .into_iter()
                        .find(|m| m.id == id);
                    if id == MODULE_RESET_FORECAST {
                        if !enabled {
                            let mut s = write_state(&state);
                            s.reset_forecast = ResetForecastSnapshot::disabled(&s.settings.reset_forecast_mode);
                            s.revs.quota += 1;
                        } else {
                            read_state(&state).coords.forecast_wake.notify_one();
                        }
                    }
                    push_ui_command(&state, main_hwnd, UiCommand::SyncPlacement);
                    notify_state_dirty(&state, main_hwnd);
                    let mut payload = res
                        .and_then(|m| serde_json::to_value(m).ok())
                        .unwrap_or_else(|| json!({ "id": id, "enabled": enabled }));
                    if let Some(obj) = payload.as_object_mut() {
                        obj.insert("pluginId".into(), json!(id));
                    }
                    ApiResponseEnvelope::ok(rid, payload)
                }
                Err((code, msg, retryable)) => ApiResponseEnvelope::err(rid, code, &msg, retryable),
            }
        }
        "ui.mini.preview" => {
            let outcome = write_state(&state).preview_command(&params);
            match outcome {
                Ok(data) => {
                    if params["action"] != "status" && main_hwnd != 0 {
                        notify_state_dirty(&state, main_hwnd);
                    }
                    ApiResponseEnvelope::ok(rid, data)
                }
                Err(message) => ApiResponseEnvelope::err(rid, "invalid_arguments", message, false),
            }
        }
        "ui.codex.history.export" => {
            let (rows, at) = {
                let s = read_state(&state);
                if !s.settings.usage_sources()[0] {
                    return ApiResponseEnvelope::err(rid, "data_unavailable", "Local usage disabled.", false);
                }
                (s.turns.clone(), s.live_rate.captured_at)
            };
            match zgs_core::history::retained_chunk(&params, rows, at) {
                Ok(chunk) => ApiResponseEnvelope::ok(rid, chunk),
                Err(code) => {
                    ApiResponseEnvelope::err(rid, code, "Invalid or stale export request.", code == "data_changed")
                }
            }
        }
        "ui.mini.get" => {
            let s = read_state(&state);
            let dock_blocks: Vec<Value> = if !s.window.block_bounds.is_empty() {
                s.window
                    .block_bounds
                    .iter()
                    .map(|(id, b)| json!({"blockId": id, "bounds": b}))
                    .collect()
            } else {
                let layout = DockLayout::compute(&s.dock_model(), 40.0);
                let scale = (s.window.dpi.max(96) as f32) / 96.0;
                layout
                    .blocks
                    .iter()
                    .map(|blk| {
                        let b = UiBounds {
                            x: s.window.bounds.x + (blk.left * scale).round() as i32,
                            y: s.window.bounds.y,
                            width: ((blk.right - blk.left) * scale).round() as i32,
                            height: s.window.bounds.height,
                        };
                        json!({"blockId": blk.id, "bounds": b})
                    })
                    .collect()
            };
            ApiResponseEnvelope::ok(
                rid,
                json!({
                    "collapsed": s.settings.mini_provider_area_collapsed,
                    "taskbarDocked": s.settings.taskbar_docked,
                    "bounds": s.window.bounds,
                    "anchor": "left",
                    "uiRevision": s.ui_revision,
                    "dockBlockOrder": s.settings.dock_block_order,
                    "areas": zgs_core::settings::DEFAULT_DOCK_BLOCK_ORDER.iter().map(|&id|{
                        let (collapsed,width)=s.settings.mini_area(id);
                        let bounds=dock_blocks.iter().find(|v|v["blockId"]==id).map(|v|&v["bounds"]);
                        json!({"areaId":id,"blockId":id,"collapsed":collapsed,"width":width,"bounds":bounds})
                    }).collect::<Vec<_>>(),
                    "accountOffset":s.ring_offset,
                    "dockBlocks": dock_blocks,
                }),
            )
        }
        "ui.mini.setArea" => {
            let params_bg = params.clone();
            match persist_settings_ipc(&state, &rt, false, true, move |s, draft| {
                if params_bg["expectedUiRevision"]
                    .as_i64()
                    .is_some_and(|n| n > 0 && n != s.ui_revision)
                {
                    return Err(("state_conflict", "UI revision changed.".into(), true));
                }
                let resp = draft
                    .set_mini_area(&params_bg)
                    .map_err(|e| ("invalid_arguments", e.to_string(), false))?;
                Ok((true, resp))
            })
            .await
            {
                Ok((mut resp, _)) => {
                    resp["uiRevision"] = Value::from(read_state(&state).ui_revision);
                    push_ui_command(&state, main_hwnd, UiCommand::SyncPlacement);
                    notify_state_dirty(&state, main_hwnd);
                    ApiResponseEnvelope::ok(rid, resp)
                }
                Err((code, msg, retryable)) => ApiResponseEnvelope::err(rid, code, &msg, retryable),
            }
        }
        "ui.mini.setCollapsed" => {
            let toggle = params.get("toggle").and_then(|v| v.as_bool()).unwrap_or(false);
            let collapsed_arg = params.get("collapsed").and_then(|v| v.as_bool()).unwrap_or(false);
            match persist_settings_ipc(&state, &rt, false, true, move |s, draft| {
                let next = if toggle {
                    !s.settings.mini_provider_area_collapsed
                } else {
                    collapsed_arg
                };
                draft.mini_provider_area_collapsed = next;
                Ok((true, next))
            })
            .await
            {
                Ok((collapsed, _)) => {
                    push_ui_command(&state, main_hwnd, UiCommand::SyncPlacement);
                    notify_state_dirty(&state, main_hwnd);
                    ApiResponseEnvelope::ok(rid, json!({ "collapsed": collapsed }))
                }
                Err((code, msg, retryable)) => ApiResponseEnvelope::err(rid, code, &msg, retryable),
            }
        }
        "ui.mini.moveArea" => {
            let Some(area_id) = params.get("areaId").and_then(|v| v.as_str()).map(String::from) else {
                return ApiResponseEnvelope::err(rid, "invalid_request", "areaId required.", false);
            };
            let before_id = params.get("beforeAreaId").and_then(|v| v.as_str()).map(String::from);
            let expected_rev = params
                .get("expectedUiRevision")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            match persist_settings_ipc(&state, &rt, false, true, move |s, draft| {
                if expected_rev > 0 && expected_rev != s.ui_revision {
                    return Err(("state_conflict", "UI revision changed; retry move.".into(), true));
                }
                let ch = draft.move_dock_block(&area_id, before_id.as_deref()).map_err(|code| {
                    ("invalid_request", format!("Invalid dock block ({code})."), false)
                })?;
                Ok((ch, ch))
            })
            .await
            {
                Ok((changed, _)) => {
                    let (order, rev) = {
                        let s = read_state(&state);
                        (s.settings.dock_block_order.clone(), s.ui_revision)
                    };
                    if changed {
                        push_ui_command(&state, main_hwnd, UiCommand::SyncPlacement);
                        notify_state_dirty(&state, main_hwnd);
                    }
                    ApiResponseEnvelope::ok(
                        rid,
                        json!({ "changed": changed, "dockBlockOrder": order, "uiRevision": rev }),
                    )
                }
                Err((code, msg, retryable)) => ApiResponseEnvelope::err(rid, code, &msg, retryable),
            }
        }
        "ui.dock.accountDisplay" => {
            let provider = params
                .get("provider")
                .and_then(|v| v.as_str())
                .unwrap_or("codex")
                .to_string();
            let tiers_opt: Option<Vec<String>> = params
                .get("visibleTiers")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect());
            let open_opt = params.get("openOverflow").and_then(|v| v.as_bool());
            let scroll_rows = params["scrollRows"].as_i64();
            let prov_bg = provider.clone();
            let changed = if tiers_opt.is_some() || open_opt.is_some() {
                match persist_settings_ipc(&state, &rt, false, true, move |_s, draft| {
                    if let Some(tiers) = tiers_opt {
                        draft.set_visible_tiers(&prov_bg, tiers);
                    }
                    if let Some(open) = open_opt {
                        draft.glass_dock_expanded = open;
                    }
                    Ok((true, ()))
                })
                .await
                {
                    Ok((_, ch)) => ch,
                    Err((code, msg, retryable)) => {
                        return ApiResponseEnvelope::err(rid, code, &msg, retryable);
                    }
                }
            } else {
                false
            };
            let resp = {
                let mut s = write_state(&state);
                if open_opt == Some(false) {
                    s.ring_offset = 0;
                }
                let mut sync_needed = changed;
                if let Some(n) = scroll_rows
                    && s.scroll_accounts(n as isize)
                {
                    sync_needed = true;
                }
                if sync_needed {
                    s.pending_commands.push(UiCommand::SyncPlacement);
                    notify_main_raw(main_hwnd, WM_UI_COMMAND);
                }
                let (in_use_count, hidden_when_collapsed) = s.collapsed_overflow_stats();
                let vis_summary: Vec<Value> = s
                    .dock_model()
                    .visible_rings
                    .iter()
                    .map(|r| json!({ "provider": r.provider, "key": r.card_key, "inUse": r.in_use }))
                    .collect();
                json!({
                    "provider": provider,
                    "visibleTiers": s.settings.visible_tiers(&provider),
                    "overflowMode": if s.settings.glass_dock_expanded { "inline-expanded" } else { "collapsed" },
                    "inUseCount": in_use_count,
                    "accountOffset": s.ring_offset,
                    "hiddenWhenCollapsed": hidden_when_collapsed,
                    "visibleRings": vis_summary,
                })
            };
            if changed {
                notify_state_dirty(&state, main_hwnd);
            }
            ApiResponseEnvelope::ok(rid, resp)
        }
        "ui.router.setVisible" => {
            let visible = params.get("visible").and_then(|v| v.as_bool()).unwrap_or(true);
            let hist_req = params.get("history").and_then(|v| v.as_bool()).unwrap_or(false);
            let details_req = params.get("details").and_then(|v| v.as_bool()).unwrap_or(false);
            {
                let mut s = write_state(&state);
                if let Some(pk) = params.get("projectKey").and_then(|v| v.as_str()) {
                    s.router_slot_id.clear();
                    s.reset_history_page();
                    s.router_project_key = if pk.trim().is_empty() { "all".into() } else { pk.to_string() };
                }
                if visible && params.get("projectKey").is_none() {
                    s.router_history_mode = hist_req;
                    s.router_details_mode = details_req;
                }
                s.revs.router += 1;
            }
            if visible {
                trigger_router_history_fetch(state.clone(), main_hwnd, &rt);
                push_ui_command(
                    &state,
                    main_hwnd,
                    UiCommand::OpenPanel {
                        view: "router".into(),
                        pin: true,
                        focus_card_key: None,
                    },
                );
            } else {
                push_ui_command(&state, main_hwnd, UiCommand::HidePanel);
            }
            notify_state_dirty(&state, main_hwnd);
            ApiResponseEnvelope::ok(rid, json!({}))
        }
        "app.openSettings" => {
            push_ui_command(
                &state,
                main_hwnd,
                UiCommand::OpenPanel {
                    view: "settings".into(),
                    pin: true,
                    focus_card_key: None,
                },
            );
            ApiResponseEnvelope::ok(rid, json!({}))
        }
        "ui.codex.import.open" => {
            push_ui_command(
                &state,
                main_hwnd,
                UiCommand::OpenPanel {
                    view: "settings".into(),
                    pin: true,
                    focus_card_key: None,
                },
            );
            push_ui_command(&state, main_hwnd, UiCommand::PickCodexImportFiles);
            ApiResponseEnvelope::ok(rid, json!({}))
        }
        "app.requestRefresh" => {
            let reload = params.get("reloadSettings").and_then(|v| v.as_bool()).unwrap_or(false);
            if reload {
                let st_bg = state.clone();
                let loaded = rt
                    .spawn_blocking(move || {
                        let _serial = SETTINGS_WRITER.lock().unwrap_or_else(|e| e.into_inner());
                        let paths = read_state(&st_bg).paths.clone();
                        match AppSettings::load_checked(&paths) {
                            Ok(next) => {
                                let mut s = write_state(&st_bg);
                                s.settings = next;
                                s.settings_write_protected = false;
                                s.mark_settings_edited();
                                s.revs.quota += 1;
                                Ok(())
                            }
                            Err(_) => {
                                write_state(&st_bg).settings_write_protected = true;
                                Err(())
                            }
                        }
                    })
                    .await;
                if !matches!(loaded, Ok(Ok(()))) {
                    return ApiResponseEnvelope::err(
                        rid,
                        "settings_unavailable",
                        "Reload failed. Last good settings retained.",
                        true,
                    );
                }
            }
            read_state(&state)
                .coords
                .activity_refresh_needed
                .store(true, Ordering::Release);
            trigger_quota_refresh_with_options(state.clone(), main_hwnd, &rt, false, true);
            push_ui_command(&state, main_hwnd, UiCommand::SyncPlacement);
            notify_state_dirty(&state, main_hwnd);
            ApiResponseEnvelope::ok(rid, json!({}))
        }
        "accounts.manage" => {
            let paths = read_state(&state).paths.clone();
            let action = params
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("list")
                .to_string();
            let provider = params
                .get("provider")
                .and_then(|v| v.as_str())
                .map(String::from);
            let from_cockpit = params
                .get("fromCockpit")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let files: Vec<String> = params
                .get("files")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let ids: Vec<String> = params
                .get("ids")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let all = params.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
            let verify = params
                .get("verify")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            match manage_provider_accounts(
                &paths,
                &action,
                provider.as_deref(),
                from_cockpit,
                &files,
                &ids,
                all,
                verify,
                offset,
                true,
            )
            .await
            {
                Ok(res) => {
                    if res.refresh_requested {
                        trigger_quota_refresh_with_options(
                            state.clone(),
                            main_hwnd,
                            &rt,
                            false,
                            true,
                        );
                    }
                    ApiResponseEnvelope::ok(rid, json!(res))
                }
                Err(e) => ApiResponseEnvelope::err(rid, e.code, &e.message, false),
            }
        }
        "accounts.subscription" => {
            let action = params
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("list")
                .to_string();
            let id = params.get("id").and_then(|v| v.as_str()).map(String::from);
            let until = params.get("until").and_then(|v| v.as_str()).map(String::from);
            let cycle = params.get("cycle").and_then(|v| v.as_str()).map(String::from);
            let provider = params
                .get("provider")
                .and_then(|v| v.as_str())
                .map(String::from);
            let all = params.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
            match persist_settings_ipc(&state, &rt, true, false, move |s, draft| {
                apply_account_subscription_settings(
                    &s.paths,
                    draft,
                    &action,
                    id.as_deref(),
                    until.as_deref(),
                    cycle.as_deref(),
                    all,
                    provider.as_deref(),
                    chrono::Utc::now(),
                )
                .map_err(|e| (e.code, e.message, false))
            })
            .await
            {
                Ok((res, changed)) => {
                    if changed {
                        {
                            let mut s = write_state(&state);
                            s.revs.quota += 1;
                        }
                        notify_state_dirty(&state, main_hwnd);
                    }
                    ApiResponseEnvelope::ok(rid, res)
                }
                Err((code, msg, retryable)) => ApiResponseEnvelope::err(rid, code, &msg, retryable),
            }
        }
        "accounts.mailSync" => {
            let action = params
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("status")
                .to_string();
            let paths = read_state(&state).paths.clone();
            match action.as_str() {
                "status" => {
                    let st_c = state.clone();
                    let res = rt
                        .spawn_blocking(move || {
                            let s_snap = read_state(&st_c).settings.clone();
                            mail_sync_status_json(&paths, &s_snap)
                        })
                        .await;
                    match res {
                        Ok(v) => {
                            {
                                let mut s = write_state(&state);
                                s.mail_sync_status = v.clone();
                            }
                            ApiResponseEnvelope::ok(rid, v)
                        }
                        Err(e) => ApiResponseEnvelope::err(rid, "internal_error", e.to_string(), true),
                    }
                }
                "configure" => {
                    let id = params.get("id").and_then(|v| v.as_str()).map(String::from);
                    let email = params.get("email").and_then(|v| v.as_str()).map(String::from);
                    let password = params.get("password").and_then(|v| v.as_str()).map(String::from);
                    let host = params.get("host").and_then(|v| v.as_str()).map(String::from);
                    let port = params.get("port").and_then(|v| v.as_u64()).and_then(|p| u16::try_from(p).ok());
                    let mailbox = params.get("mailbox").and_then(|v| v.as_str()).map(String::from);
                    let proxy = params.get("proxy").and_then(|v| v.as_str()).map(String::from);
                    let account_enabled = params.get("accountEnabled").and_then(|v| v.as_bool());
                    let enabled_opt = params.get("enabled").and_then(|v| v.as_bool());
                    let poll_mins_opt = params.get("pollMinutes").and_then(|v| v.as_i64());

                    if let Some(raw_poll) = params.get("pollMinutes")
                        && !raw_poll.is_null()
                        && !poll_mins_opt.is_some_and(|mins| (15..=1440).contains(&mins))
                    {
                        return ApiResponseEnvelope::err(
                            rid,
                            "invalid_arguments",
                            "pollMinutes must be between 15 and 1440.",
                            false,
                        );
                    }

                    let touch_vault = id.is_some()
                        || email.is_some()
                        || password.is_some()
                        || host.is_some()
                        || port.is_some()
                        || mailbox.is_some()
                        || proxy.is_some()
                        || account_enabled.is_some();

                    let account_summary = if touch_vault {
                        let p_v = paths.clone();
                        let input = MailSyncConfigureInput {
                            id,
                            email,
                            password,
                            host,
                            port,
                            mailbox,
                            proxy,
                            account_enabled,
                        };
                        match rt
                            .spawn_blocking(move || {
                                configure_mail_sync_account(&p_v, input, chrono::Utc::now())
                            })
                            .await
                        {
                            Ok(Ok(sum)) => Some(sum),
                            Ok(Err(e)) => {
                                return ApiResponseEnvelope::err(rid, e.code, &e.message, false);
                            }
                            Err(e) => {
                                return ApiResponseEnvelope::err(rid, "internal_error", e.to_string(), true);
                            }
                        }
                    } else {
                        None
                    };

                    let auto_enable = enabled_opt.or_else(|| account_summary.as_ref().map(|_| true));
                    if (auto_enable.is_some() || poll_mins_opt.is_some())
                        && let Err((code, msg, retryable)) =
                            persist_settings_ipc(&state, &rt, true, false, move |_s, draft| {
                                let mut changed = false;
                                if let Some(en) = auto_enable
                                    && draft.mail_sync_enabled != en
                                {
                                    draft.mail_sync_enabled = en;
                                    changed = true;
                                }
                                if let Some(mins) = poll_mins_opt {
                                    let m = mins as i32;
                                    if draft.mail_sync_poll_minutes != m {
                                        draft.mail_sync_poll_minutes = m;
                                        changed = true;
                                    }
                                }
                                Ok((changed, ()))
                            })
                            .await
                    {
                        return ApiResponseEnvelope::err(rid, code, &msg, retryable);
                    }

                    let st_c = state.clone();
                    let status_res = rt
                        .spawn_blocking(move || {
                            let s_snap = read_state(&st_c).settings.clone();
                            mail_sync_status_json(&paths, &s_snap)
                        })
                        .await;
                    let status = match status_res {
                        Ok(v) => {
                            {
                                let mut s = write_state(&state);
                                s.mail_sync_status = v.clone();
                                s.revs.settings += 1;
                            }
                            if read_state(&state).settings.mail_sync_enabled {
                                read_state(&state).coords.mail_sync_wake.notify_one();
                            }
                            notify_state_dirty(&state, main_hwnd);
                            v
                        }
                        Err(e) => {
                            return ApiResponseEnvelope::err(rid, "internal_error", e.to_string(), true);
                        }
                    };
                    ApiResponseEnvelope::ok(
                        rid,
                        json!({
                            "action": "configure",
                            "account": account_summary,
                            "status": status,
                        }),
                    )
                }
                "remove" => {
                    let id = params.get("id").and_then(|v| v.as_str()).map(String::from);
                    let all = params.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
                    let p_v = paths.clone();
                    let (removed, remaining) = match rt
                        .spawn_blocking(move || remove_mail_sync_accounts(&p_v, id.as_deref(), all))
                        .await
                    {
                        Ok(Ok(pair)) => pair,
                        Ok(Err(e)) => {
                            return ApiResponseEnvelope::err(rid, e.code, &e.message, false);
                        }
                        Err(e) => {
                            return ApiResponseEnvelope::err(rid, "internal_error", e.to_string(), true);
                        }
                    };
                    if remaining == 0 {
                        let _ = persist_settings_ipc(&state, &rt, true, false, |_s, draft| {
                            let changed = draft.mail_sync_enabled;
                            draft.mail_sync_enabled = false;
                            Ok((changed, ()))
                        })
                        .await;
                    }
                    let st_c = state.clone();
                    let _ = rt
                        .spawn_blocking(move || refresh_mail_sync_status_cache(&st_c, main_hwnd))
                        .await;
                    ApiResponseEnvelope::ok(
                        rid,
                        json!({
                            "action": "remove",
                            "removed": removed,
                            "remaining": remaining,
                        }),
                    )
                }
                "run" => {
                    let dry_run = params.get("dryRun").and_then(|v| v.as_bool()).unwrap_or(false);
                    let force = params.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
                    let lookback = params
                        .get("lookbackDays")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(DEFAULT_LOOKBACK_DAYS);
                    let fixture = params.get("fixture").and_then(|v| v.as_str()).map(String::from);
                    let fixture_email = params
                        .get("fixtureEmail")
                        .and_then(|v| v.as_str())
                        .map(String::from);

                    let (mut draft, write_protected) = {
                        let s = read_state(&state);
                        (s.settings.clone(), s.settings_write_protected)
                    };
                    if !dry_run && write_protected {
                        return ApiResponseEnvelope::err(
                            rid,
                            "settings_unavailable",
                            "Settings are write-protected.",
                            false,
                        );
                    }
                    let now = chrono::Utc::now();
                    let outcome = if let Some(ref fdir) = fixture {
                        let p_f = paths.clone();
                        let fd = std::path::PathBuf::from(fdir);
                        let mut d_clone = draft.clone();
                        match rt
                            .spawn_blocking(move || {
                                run_mail_sync_from_fixture(
                                    &p_f,
                                    &mut d_clone,
                                    &fd,
                                    fixture_email.as_deref(),
                                    dry_run,
                                    force,
                                    now,
                                )
                                .map(|(m, rep)| (m, rep, d_clone))
                            })
                            .await
                        {
                            Ok(Ok((m, rep, updated_draft))) => {
                                draft = updated_draft;
                                Ok((m, rep))
                            }
                            Ok(Err(e)) => Err(e),
                            Err(e) => Err(zgs_core::mail_sync::MailSyncError::new(
                                "internal_error",
                                e.to_string(),
                            )),
                        }
                    } else {
                        run_mail_sync(&paths, &mut draft, dry_run, force, lookback, now).await
                    };

                    match outcome {
                        Ok((mutated, report)) => {
                            if mutated && !dry_run {
                                let applied_entries: Vec<_> = report
                                    .events
                                    .iter()
                                    .filter(|e| e.applied)
                                    .filter_map(|e| {
                                        draft
                                            .account_subscriptions
                                            .get(&e.key)
                                            .cloned()
                                            .map(|entry| (e.key.clone(), entry))
                                    })
                                    .collect();
                                if let Err((code, msg, retryable)) =
                                    persist_settings_ipc(&state, &rt, true, false, move |_s, live| {
                                        for (k, entry) in applied_entries {
                                            live.account_subscriptions.insert(k, entry);
                                        }
                                        Ok((true, ()))
                                    })
                                    .await
                                {
                                    return ApiResponseEnvelope::err(rid, code, &msg, retryable);
                                }
                                {
                                    let mut s = write_state(&state);
                                    s.revs.quota += 1;
                                }
                            }
                            let st_c = state.clone();
                            let _ = rt
                                .spawn_blocking(move || refresh_mail_sync_status_cache(&st_c, main_hwnd))
                                .await;
                            ApiResponseEnvelope::ok(rid, json!(report))
                        }
                        Err(e) => ApiResponseEnvelope::err(rid, e.code, &e.message, false),
                    }
                }
                _ => ApiResponseEnvelope::err(
                    rid,
                    "invalid_arguments",
                    "Use accounts.mailSync action status|configure|remove|run.",
                    false,
                ),
            }
        }
        "codex.accounts.manage" => {
            let paths = read_state(&state).paths.clone();
            let action = params
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("list")
                .to_string();
            let files: Vec<String> = params.get("files").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            let ids: Vec<String> = params.get("ids").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            let all = params.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
            let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let res = rt
                .spawn_blocking(move || {
                    manage_codex_accounts(&paths, &action, &files, &ids, all, offset, true)
                })
                .await;
            match res {
                Ok(Ok(res)) => {
                    if res.refresh_requested {
                        let st_c = state.clone();
                        rt.spawn_blocking(move || refresh_codex_accounts_cache(&st_c, main_hwnd));
                        trigger_quota_refresh(state.clone(), main_hwnd, &rt, false);
                    }
                    ApiResponseEnvelope::ok(rid, json!(res))
                }
                Ok(Err(e)) => ApiResponseEnvelope::err(rid, e.code, &e.message, false),
                Err(e) => ApiResponseEnvelope::err(rid, "internal_error", e.to_string(), true),
            }
        }
        "cockpit.accounts.manage" => {
            let paths = read_state(&state).paths.clone();
            let action = params.get("action").and_then(|v| v.as_str()).unwrap_or("list");
            if action == "sync" {
                match sync_cockpit_accounts(&paths).await {
                    Ok(v) => {
                        trigger_quota_refresh_with_options(state.clone(), main_hwnd, &rt, false, true);
                        ApiResponseEnvelope::ok(rid, v)
                    }
                    Err(e) => ApiResponseEnvelope::err(rid, e.code, &e.message, false),
                }
            } else {
                let platform = params.get("platform").and_then(|v| v.as_str()).map(String::from);
                let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                match rt
                    .spawn_blocking(move || {
                        list_cockpit_accounts(&paths, platform.as_deref(), offset)
                    })
                    .await
                {
                    Ok(v) => ApiResponseEnvelope::ok(rid, v),
                    Err(e) => ApiResponseEnvelope::err(rid, "internal_error", e.to_string(), true),
                }
            }
        }
        "resetForecast.get" => {
            let s = read_state(&state);
            let mut snap = s.reset_forecast.clone();
            snap.recompute_all(chrono::Utc::now());
            ApiResponseEnvelope::ok(
                rid,
                json!({
                    "enabled": s.settings.is_reset_forecast_enabled(),
                    "moduleEnabled": s.settings.is_module_enabled(MODULE_RESET_FORECAST, false),
                    "mode": s.settings.reset_forecast_mode,
                    "feedUrl": s.settings.reset_forecast_feed_url,
                    "pollMinutes": s.settings.reset_forecast_poll_minutes,
                    "alerts": s.settings.reset_forecast_alerts,
                    "snapshot": snap,
                }),
            )
        }
        "resetForecast.refresh" => {
            let (paths, settings, zh) = {
                let s = read_state(&state);
                (s.paths.clone(), s.settings.clone(), s.is_zh())
            };
            let (snap, alert) = refresh_reset_forecast(&paths, &settings, zh).await;
            {
                let mut s = write_state(&state);
                s.reset_forecast = snap.clone();
                s.revs.quota += 1;
                s.revs.settings += 1;
            }
            if let Some(ev) = alert {
                push_ui_command(&state, main_hwnd, UiCommand::ShowBalloon(ev));
            }
            notify_state_dirty(&state, main_hwnd);
            ApiResponseEnvelope::ok(
                rid,
                json!({
                    "enabled": settings.is_reset_forecast_enabled(),
                    "mode": settings.reset_forecast_mode,
                    "feedUrl": settings.reset_forecast_feed_url,
                    "pollMinutes": settings.reset_forecast_poll_minutes,
                    "alerts": settings.reset_forecast_alerts,
                    "snapshot": snap,
                }),
            )
        }
        "resetForecast.configure" => {
            let p_bg = params.clone();
            match persist_settings_ipc(&state, &rt, true, false, move |_s, draft| {
                let mut changed = false;
                if let Some(en) = p_bg.get("enabled").and_then(|v| v.as_bool()) {
                    draft.set_module_enabled(MODULE_RESET_FORECAST, en);
                    changed = true;
                }
                if let Some(raw_mode) = p_bg.get("mode").and_then(|v| v.as_str()) {
                    let Some(m) = normalize_reset_forecast_mode(raw_mode) else {
                        return Err(("invalid_arguments", "Expected mode auto|custom|public|off.".into(), false));
                    };
                    draft.reset_forecast_mode = m.to_string();
                    changed = true;
                }
                if let Some(raw_url) = p_bg.get("feedUrl").and_then(|v| v.as_str()) {
                    let clean = validate_reset_forecast_url(raw_url)
                        .map_err(|e| ("invalid_arguments", e.to_string(), false))?;
                    draft.reset_forecast_feed_url = clean;
                    changed = true;
                }
                if let Some(mins) = p_bg.get("pollMinutes").and_then(|v| v.as_i64()) {
                    if !(1..=60).contains(&mins) {
                        return Err(("invalid_arguments", "pollMinutes must be between 1 and 60.".into(), false));
                    }
                    draft.reset_forecast_poll_minutes = mins as i32;
                    changed = true;
                }
                if let Some(al) = p_bg.get("alerts").and_then(|v| v.as_bool()) {
                    draft.reset_forecast_alerts = al;
                    changed = true;
                }
                Ok((changed, draft.clone()))
            })
            .await
            {
                Ok((updated, _)) => {
                    if !updated.is_reset_forecast_enabled() {
                        let mut s = write_state(&state);
                        s.reset_forecast = ResetForecastSnapshot::disabled(&updated.reset_forecast_mode);
                        s.revs.quota += 1;
                    } else {
                        trigger_reset_forecast_refresh(state.clone(), main_hwnd, &rt, false);
                        read_state(&state).coords.forecast_wake.notify_one();
                    }
                    notify_state_dirty(&state, main_hwnd);
                    ApiResponseEnvelope::ok(
                        rid,
                        json!({
                            "enabled": updated.is_reset_forecast_enabled(),
                            "moduleEnabled": updated.is_module_enabled(MODULE_RESET_FORECAST, false),
                            "mode": updated.reset_forecast_mode,
                            "feedUrl": updated.reset_forecast_feed_url,
                            "pollMinutes": updated.reset_forecast_poll_minutes,
                            "alerts": updated.reset_forecast_alerts,
                        }),
                    )
                }
                Err((code, msg, retryable)) => ApiResponseEnvelope::err(rid, code, &msg, retryable),
            }
        }
        "app.requestExit" => {
            // Delay Quit by 60ms so the NamedPipe JSON reply always flushes to the caller before process exit!
            let st_q = state.clone();
            rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(60)).await;
                push_ui_command(&st_q, main_hwnd, UiCommand::Quit);
            });
            ApiResponseEnvelope::ok(rid, json!({}))
        }
        _ => ApiResponseEnvelope::err(rid, "unknown_method", "API method is not supported.", false),
    }
}
