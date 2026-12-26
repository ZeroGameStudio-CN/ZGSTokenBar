use std::fs;
use std::time::Duration;

use serde_json::{Value, json};
use zgs_core::PRODUCT_VERSION;
use zgs_core::ipc::{ApiRequestEnvelope, current_session_pipe_name, invoke_pipe};
use zgs_core::ledger::estimate_usage_usd;
use zgs_core::paths::{AppPaths, sha256_hex};
use zgs_core::providers::accounts::{
    list_cockpit_accounts, manage_codex_accounts, sync_cockpit_accounts,
};
use zgs_core::router::{RouterClient, is_hex};
use zgs_core::settings::{
    ALL_MODULES, AppSettings, SettingsError, apply_startup_registration, normalize_grain,
    normalize_period, normalize_provider_list, normalize_ring_window_mode, normalize_router_scope,
    normalize_selected_provider, parse_tiers,
};

struct CliOpts {
    json: bool,
    profile: String,
    timeout: Duration,
    args: Vec<String>,
}

fn parse_global(raw: Vec<String>) -> Result<CliOpts, (String, bool)> {
    let mut json = false;
    let mut profile = "desktop".to_string();
    let mut timeout_secs = 10u64;
    let mut rest = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "--json" => json = true,
            "--profile" => {
                i += 1;
                let Some(val) = raw.get(i) else {
                    return Err(("Missing value for --profile.".into(), json));
                };
                if val != "desktop" && val != "headless" {
                    return Err(("Expected --profile desktop or headless.".into(), json));
                }
                profile = val.clone();
            }
            "--timeout" => {
                i += 1;
                let Some(val) = raw.get(i).and_then(|v| v.parse::<u64>().ok()) else {
                    return Err(("Expected integer seconds for --timeout.".into(), json));
                };
                timeout_secs = val.clamp(1, 120);
            }
            other => rest.push(other.to_string()),
        }
        i += 1;
    }
    Ok(CliOpts {
        json,
        profile,
        timeout: Duration::from_secs(timeout_secs),
        args: rest,
    })
}

fn emit_ok(as_json: bool, command: &str, result: Value, text: Option<&str>) -> i32 {
    if as_json {
        let env = json!({
            "schemaVersion": 1,
            "command": command,
            "ok": true,
            "result": result,
            "error": null,
        });
        println!("{env}");
    } else if let Some(t) = text {
        println!("{t}");
    } else {
        println!("{}", serde_json::to_string_pretty(&result).unwrap_or_default());
    }
    0
}

fn emit_err(as_json: bool, command: &str, code: &str, message: &str, retryable: bool, exit: i32) -> i32 {
    if as_json {
        let env = json!({
            "schemaVersion": 1,
            "command": command,
            "ok": false,
            "result": null,
            "error": {
                "code": code,
                "message": message,
                "retryable": retryable,
            }
        });
        println!("{env}");
    } else {
        eprintln!("Error [{code}]: {message}");
    }
    exit
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let opts = match parse_global(raw) {
        Ok(o) => o,
        Err((msg, as_json)) => {
            let code = emit_err(as_json, "launcher", "invalid_arguments", &msg, false, 2);
            std::process::exit(code);
        }
    };
    let exit_code = dispatch(&opts).await;
    std::process::exit(exit_code);
}

async fn dispatch(opts: &CliOpts) -> i32 {
    let cmd = opts.args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "help".into());
    let rest: &[String] = if opts.args.len() > 1 { &opts.args[1..] } else { &[] };
    match cmd.as_str() {
        "help" | "h" | "?" | "--help" | "-h" => cmd_help(opts.json),
        "version" | "--version" => emit_ok(
            opts.json,
            "version",
            json!({ "name": "ZGSTokenBar", "version": PRODUCT_VERSION, "runtime": "rust" }),
            Some(&format!("ZGSTokenBar {PRODUCT_VERSION} (Rust)")),
        ),
        "status" => cmd_app(&["status".into()], opts).await,
        "settings" => cmd_app(&["settings".into()], opts).await,
        "app" => cmd_app(rest, opts).await,
        "api" => cmd_api(rest, opts).await,
        "config" => cmd_config(rest, opts).await,
        "plugin" => cmd_plugin(rest, opts).await,
        "mini" => cmd_mini(rest, opts).await,
        "window" => cmd_window(rest, opts).await,
        "router" => cmd_router(rest, opts).await,
        "codex-accounts" => cmd_codex_accounts(rest, opts).await,
        "cockpit-accounts" => cmd_cockpit_accounts(rest, opts).await,
        "codex-usage" => cmd_codex_usage(rest, opts).await,
        other => emit_err(
            opts.json,
            other,
            "unknown_command",
            &format!("Unknown command: {other}"),
            false,
            2,
        ),
    }
}

fn cmd_help(as_json: bool) -> i32 {
    let commands = vec![
        "app status|settings|refresh|quit",
        "api describe",
        "config prefs [options] (see config help)",
        "plugin list|enable <id>|disable <id>",
        "mini status|collapse|expand|toggle [area-id]",
        "mini preview status|pin <rate|system|router|quota> [account]|hover <x> <y>|click <x> <y>|scroll <rows>|clear|unpin|hide",
        "mini overflow status|expand|collapse",
        "mini tiers <codex|antigravity> [--set <tiers|all|none>]",
        "mini move <dock-block-id> [before-dock-block-id]",
        "window inspect",
        "router show|hide|verify|history|details|projects|project <key|all>",
        "codex-accounts list|preview|sync|import|remove|quota|tiers|open (see codex-accounts help)",
        "cockpit-accounts sync|list [--platform <id>] [--offset <n>]",
        "codex-usage export --output <new.csv> | summary",
        "version",
        "help",
    ];
    let text = format!(
        "ZGSTokenBar CLI (v{PRODUCT_VERSION})\n\n{}\n\nGlobal options: --profile desktop|headless --timeout <seconds> --json",
        commands.join("\n")
    );
    emit_ok(
        as_json,
        "help",
        json!({ "title": "ZGSTokenBar CLI", "commands": commands }),
        Some(&text),
    )
}

async fn invoke_desktop(method: &str, params: Option<Value>, opts: &CliOpts) -> zgs_core::ipc::ApiResponseEnvelope {
    let req = ApiRequestEnvelope {
        schema_version: 1,
        request_id: uuid::Uuid::new_v4().simple().to_string(),
        method: method.to_string(),
        params,
    };
    invoke_pipe(&current_session_pipe_name(), &req, opts.timeout).await
}

fn api_err_exit(code: &str) -> i32 {
    match code {
        "invalid_request" | "invalid_arguments" | "unknown_method" | "api_version_unsupported" | "account_not_found" => 2,
        "app_not_running" | "timeout" => 3,
        "state_conflict" | "data_changed" => 5,
        "credential_required" | "credential_forbidden" => 6,
        _ => 4,
    }
}

async fn unary(command: &str, method: &str, params: Option<Value>, opts: &CliOpts) -> i32 {
    if opts.profile == "headless" {
        return emit_err(opts.json, command, "command_requires_desktop", "Command requires the desktop profile.", false, 4);
    }
    let resp = invoke_desktop(method, params, opts).await;
    if resp.ok {
        emit_ok(opts.json, command, resp.result.unwrap_or_else(|| json!({})), None)
    } else {
        let e = resp.error.unwrap_or(zgs_core::ipc::PluginError {
            code: "internal".into(),
            message: "Command failed.".into(),
            retryable: false,
            details: None,
        });
        let exit = api_err_exit(&e.code);
        emit_err(opts.json, command, &e.code, &e.message, e.retryable, exit)
    }
}

async fn cmd_app(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "status".into());
    if opts.profile == "headless" {
        return emit_err(opts.json, &format!("app {sub}"), "command_requires_desktop", "App commands require desktop profile.", false, 4);
    }
    match sub.as_str() {
        "status" => {
            let resp = invoke_desktop("host.describe", None, opts).await;
            if resp.ok {
                let mut res = resp.result.unwrap_or_else(|| json!({}));
                let pid = res.get("processId").and_then(|v| v.as_u64()).map(|p| p as u32);
                let exe = pid.and_then(process_executable);
                let bid = exe.as_deref().and_then(file_sha256);
                if let Some(obj) = res.as_object_mut() {
                    obj.insert("executable".into(), json!(exe));
                    obj.insert("buildId".into(), json!(bid));
                }
                let msg = pid.map(|p| format!("ZGSTokenBar is running (PID {p})."));
                return emit_ok(opts.json, "app status", res, msg.as_deref());
            }
            let paths = AppPaths::resolve();
            let exe = find_running_app_pid();
            let (running, pid, exe_path) = match exe {
                Some((p, path)) => (true, Some(p), Some(path)),
                None => (false, None, None),
            };
            let bid = exe_path.as_deref().and_then(file_sha256);
            emit_ok(
                opts.json,
                "app status",
                json!({
                    "running": running,
                    "pid": pid,
                    "executable": exe_path,
                    "apiAvailable": false,
                    "dataDirectory": paths.data_dir,
                    "buildId": bid,
                }),
                Some(if running { "ZGSTokenBar is running." } else { "ZGSTokenBar is not running." }),
            )
        }
        "settings" => unary("app settings", "app.openSettings", None, opts).await,
        "refresh" => unary("app refresh", "app.requestRefresh", Some(json!({"reloadSettings": false})), opts).await,
        "quit" => unary("app quit", "app.requestExit", None, opts).await,
        _ => emit_err(opts.json, &format!("app {sub}"), "unknown_command", "Unknown app subcommand.", false, 2),
    }
}

async fn cmd_api(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "describe".into());
    if sub == "describe" {
        unary("api describe", "host.describe", None, opts).await
    } else {
        emit_err(opts.json, &format!("api {sub}"), "unknown_command", "Unknown api subcommand.", false, 2)
    }
}

async fn cmd_window(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "inspect".into());
    if sub == "inspect" {
        unary("window inspect", "window.inspect", None, opts).await
    } else {
        emit_err(opts.json, &format!("window {sub}"), "unknown_command", "Unknown window subcommand.", false, 2)
    }
}

async fn cmd_config(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "help".into());
    if matches!(sub.as_str(), "help" | "--help" | "-h") {
        let cmds = vec![
            "config prefs [--period today|week|30d|all] [--grain daily|weekly] [--provider all|codex|agy|grok|claude] [--provider-order <csv|clear>] [--usage-board-theme dark|light] [--usage-board-collapsed-ledgers <csv|none>] [--router-scope today|all] [--refresh-minutes <1-60>] [--locale zh-CN|en-US] [--palette midnight|navy|plum|graphite|slate|obsidian|frost] [--ring-mode smart|auto|5h|7d] [--antigravity-group <name>] [--open-at-login true|false] [--alerts true|false] [--animations true|false] [--embed-taskbar true|false]",
        ];
        return emit_ok(
            opts.json,
            "config help",
            json!({ "title": "ZGSTokenBar Config", "commands": cmds }),
            Some(cmds[0]),
        );
    }
    if sub != "prefs" {
        return emit_err(opts.json, &format!("config {sub}"), "unknown_command", "Unknown config subcommand.", false, 2);
    }
    let paths = AppPaths::resolve();
    let mut settings = match AppSettings::load_checked(&paths) {
        Ok(s) => s,
        Err(SettingsError::FutureSchema(_)) => {
            return emit_err(
                opts.json,
                "config prefs",
                "settings_unavailable",
                "Settings file uses a newer unsupported schema version.",
                false,
                4,
            );
        }
        Err(e) => {
            return emit_err(opts.json, "config prefs", "settings_unavailable", &e.to_string(), false, 4);
        }
    };

    let mut mutated = false;
    let mut i = 1;
    while i < args.len() {
        let flag = args[i].as_str();
        let Some(val) = args.get(i + 1) else {
            return emit_err(opts.json, "config prefs", "invalid_arguments", &format!("Missing value for {flag}."), false, 2);
        };
        match flag {
            "--period" => {
                let Some(norm) = normalize_period(val) else {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "Invalid --period value.", false, 2);
                };
                settings.usage_breakdown_period = norm.to_string();
                mutated = true;
            }
            "--grain" => {
                let Some(norm) = normalize_grain(val) else {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "Invalid --grain value.", false, 2);
                };
                settings.usage_activity_grain = norm.to_string();
                mutated = true;
            }
            "--provider" => {
                let t = val.trim().to_ascii_lowercase();
                if t == "all" || t == "none" || t.is_empty() {
                    settings.usage_selected_provider = String::new();
                } else {
                    let norm = normalize_selected_provider(&t);
                    if norm.is_empty() {
                        return emit_err(opts.json, "config prefs", "invalid_arguments", "Invalid --provider value.", false, 2);
                    }
                    settings.usage_selected_provider = norm;
                }
                mutated = true;
            }
            "--provider-order" => {
                let t = val.trim().to_ascii_lowercase();
                if t == "clear" || t == "none" || t.is_empty() {
                    settings.usage_provider_order.clear();
                } else {
                    let items: Vec<String> = val.split(',').map(|s| s.trim().to_string()).collect();
                    settings.usage_provider_order = normalize_provider_list(&items);
                }
                mutated = true;
            }
            "--usage-board-theme" => {
                match val.trim().to_ascii_lowercase().as_str() {
                    "light" => settings.usage_board_light_theme = true,
                    "dark" => settings.usage_board_light_theme = false,
                    _ => return emit_err(opts.json, "config prefs", "invalid_arguments", "Expected dark or light.", false, 2),
                }
                mutated = true;
            }
            "--usage-board-collapsed-ledgers" => {
                let t = val.trim().to_ascii_lowercase();
                if t == "none" || t.is_empty() {
                    settings.usage_board_collapsed_ledgers.clear();
                } else {
                    let items: Vec<String> = t.split(',').map(|s| s.trim().to_string()).collect();
                    settings.usage_board_collapsed_ledgers = normalize_provider_list(&items);
                }
                mutated = true;
            }
            "--router-scope" => {
                let Some(norm) = normalize_router_scope(val) else {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "Expected today or all.", false, 2);
                };
                settings.router_history_scope = norm.to_string();
                mutated = true;
            }
            "--refresh-minutes" => {
                let Ok(m) = val.parse::<i32>() else {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "Invalid --refresh-minutes.", false, 2);
                };
                if !(1..=60).contains(&m) {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "--refresh-minutes must be 1..60.", false, 2);
                }
                settings.refresh_minutes = m;
                mutated = true;
            }
            "--locale" => {
                let l = val.trim();
                if l.eq_ignore_ascii_case("zh") || l.eq_ignore_ascii_case("zh-cn") {
                    settings.locale = "zh-CN".into();
                } else if l.eq_ignore_ascii_case("en") || l.eq_ignore_ascii_case("en-us") {
                    settings.locale = "en-US".into();
                } else {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "Expected zh-CN or en-US.", false, 2);
                }
                mutated = true;
            }
            "--palette" => {
                let p = val.trim().to_ascii_lowercase();
                if !matches!(
                    p.as_str(),
                    "midnight" | "navy" | "plum" | "graphite" | "slate" | "obsidian" | "frost"
                ) {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "Invalid --palette value.", false, 2);
                }
                settings.background_palette = p;
                mutated = true;
            }
            "--ring-mode" => {
                let raw = val.trim().to_ascii_lowercase();
                if !matches!(raw.as_str(), "smart" | "auto" | "5h" | "7d") {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "Expected smart, auto, 5h, or 7d.", false, 2);
                }
                settings.dock_ring_window_mode = normalize_ring_window_mode(&raw).to_string();
                mutated = true;
            }
            "--antigravity-group" => {
                let g = val.trim();
                if g.is_empty() {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "Missing --antigravity-group value.", false, 2);
                }
                settings.antigravity_primary_group = g.to_string();
                mutated = true;
            }
            "--open-at-login" => {
                let Some(b) = parse_bool_flag(val) else {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "Expected true or false.", false, 2);
                };
                settings.open_at_login = b;
                if !paths.isolated_data_root {
                    if let Ok(cli_exe) = std::env::current_exe() {
                        let app_exe = cli_exe.with_file_name("ZGSTokenBar.exe");
                        if app_exe.is_file() {
                            apply_startup_registration(b, &app_exe);
                        }
                    }
                }
                mutated = true;
            }
            "--alerts" => {
                let Some(b) = parse_bool_flag(val) else {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "Expected true or false.", false, 2);
                };
                settings.enable_alerts = b;
                mutated = true;
            }
            "--animations" => {
                let Some(b) = parse_bool_flag(val) else {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "Expected true or false.", false, 2);
                };
                settings.enable_animations = b;
                mutated = true;
            }
            "--embed-taskbar" => {
                let Some(b) = parse_bool_flag(val) else {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "Expected true or false.", false, 2);
                };
                settings.embed_in_taskbar = b;
                mutated = true;
            }
            other => {
                return emit_err(opts.json, "config prefs", "invalid_arguments", &format!("Unknown option: {other}"), false, 2);
            }
        }
        i += 2;
    }

    if mutated {
        if let Err(e) = settings.save(&paths) {
            return emit_err(opts.json, "config prefs", "settings_unavailable", &e.to_string(), false, 4);
        }
        if opts.profile == "desktop" {
            let sync = invoke_desktop("app.requestRefresh", Some(json!({"reloadSettings": true})), opts).await;
            if !sync.ok && sync.error.as_ref().map(|e| e.code.as_str()) != Some("app_not_running") {
                let msg = sync
                    .error
                    .as_ref()
                    .map(|e| e.message.as_str())
                    .unwrap_or("Desktop failed to reload settings.");
                return emit_err(opts.json, "config prefs", "runtime_sync_failed", msg, true, 3);
            }
        }
    }
    emit_ok(opts.json, "config prefs", settings.prefs_json(), None)
}

fn parse_bool_flag(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

async fn cmd_plugin(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "list".into());
    let paths = AppPaths::resolve();
    match sub.as_str() {
        "list" => {
            if opts.profile == "desktop" {
                let resp = invoke_desktop("plugin.list", None, opts).await;
                if resp.ok {
                    return emit_ok(opts.json, "plugin list", resp.result.unwrap_or_else(|| json!([])), None);
                }
            }
            let (settings, _) = AppSettings::load_or_default(&paths);
            emit_ok(opts.json, "plugin list", json!(settings.list_modules()), None)
        }
        "enable" | "disable" => {
            let Some(id) = args.get(1) else {
                return emit_err(opts.json, &format!("plugin {sub}"), "invalid_arguments", "Module ID is required.", false, 2);
            };
            let enabled = sub == "enable";
            if opts.profile == "headless" {
                if !ALL_MODULES.iter().any(|(m, _, _, _)| m == id) {
                    return emit_err(opts.json, &format!("plugin {sub}"), "plugin_not_found", "Module not found.", false, 4);
                }
                let mut settings = match AppSettings::load_checked(&paths) {
                    Ok(s) => s,
                    Err(e) => return emit_err(opts.json, &format!("plugin {sub}"), "settings_unavailable", &e.to_string(), false, 4),
                };
                settings.set_module_enabled(id, enabled);
                if let Err(e) = settings.save(&paths) {
                    return emit_err(opts.json, &format!("plugin {sub}"), "settings_unavailable", &e.to_string(), false, 4);
                }
                return emit_ok(opts.json, &format!("plugin {sub}"), json!({"pluginId": id, "enabled": enabled}), None);
            }
            unary(&format!("plugin {sub}"), "plugin.setEnabled", Some(json!({"pluginId": id, "enabled": enabled})), opts).await
        }
        _ => emit_err(opts.json, &format!("plugin {sub}"), "unknown_command", "Unknown plugin subcommand.", false, 2),
    }
}

async fn cmd_mini(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "status".into());
    if sub == "tiers" {
        return cmd_mini_tiers(&args[1..], opts).await;
    }
    if opts.profile == "headless" {
        return emit_err(opts.json, "mini", "command_requires_desktop", "Mini commands require desktop profile.", false, 4);
    }
    match sub.as_str() {
        "status" => unary("mini status", "ui.mini.get", None, opts).await,
        "preview" => {
            let parts: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
            let params = match parts.as_slice() {
                [] => json!({"action":"status"}),
                [action @ ("status" | "clear" | "unpin" | "hide")] => json!({"action":action}),
                ["pin", view @ ("rate" | "system" | "router" | "quota")] => json!({"action":"pin","view":view}),
                ["pin","quota",n] if n.parse::<usize>().is_ok() =>
                    json!({"action":"pin","view":"quota","account":n.parse::<usize>().unwrap()}),
                [action @ ("hover" | "click"),x,y] => json!({"action":action,"x":x.parse::<i32>().ok(),"y":y.parse::<i32>().ok()}),
                ["scroll",n] => json!({"action":"scroll","rows":n.parse::<i32>().ok()}),
                _ => return emit_err(opts.json, "mini preview", "invalid_arguments",
                    "Use mini preview status|pin <rate|system|router|quota> [account]|hover <x> <y>|click <x> <y>|scroll <rows>|clear|unpin|hide.", false, 2),
            };
            unary("mini preview", "ui.mini.preview", Some(params), opts).await
        }
        "overflow" => {
            let mode = args.get(1).map(|s| s.as_str()).unwrap_or("status");
            if args.len() > 2 || !matches!(mode, "status" | "expand" | "collapse") {
                return emit_err(opts.json, "mini overflow", "invalid_arguments", "Use mini overflow status|expand|collapse.", false, 2);
            }
            let open = match mode {
                "expand" => Some(true),
                "collapse" => Some(false),
                _ => None,
            };
            unary(&format!("mini overflow {mode}"), "ui.dock.accountDisplay", Some(json!({"openOverflow": open})), opts).await
        }
        "collapse" | "expand" | "toggle" => {
            let params = match sub.as_str() {
                "collapse" => json!({"collapsed": true, "expectedUiRevision": 0}),
                "expand" => json!({"collapsed": false, "expectedUiRevision": 0}),
                _ => json!({"toggle": true, "expectedUiRevision": 0}),
            };
            unary(&format!("mini {sub}"), "ui.mini.setCollapsed", Some(params), opts).await
        }
        "move" => {
            let Some(area) = args.get(1) else {
                return emit_err(opts.json, "mini move", "invalid_arguments", "Usage: mini move <id> [before-id] [--expected-ui-revision <n>].", false, 2);
            };
            let mut before: Option<String> = None;
            let mut expected_rev = 0i64;
            let mut j = 2;
            while j < args.len() {
                if args[j] == "--expected-ui-revision" {
                    expected_rev = args.get(j + 1).and_then(|v| v.parse().ok()).unwrap_or(0);
                    j += 2;
                } else {
                    if before.is_none() {
                        before = Some(args[j].clone());
                    }
                    j += 1;
                }
            }
            unary("mini move", "ui.mini.moveArea", Some(json!({"areaId": area, "beforeAreaId": before, "expectedUiRevision": expected_rev})), opts).await
        }
        _ => emit_err(opts.json, &format!("mini {sub}"), "unknown_command", "Unknown mini subcommand.", false, 2),
    }
}

async fn cmd_mini_tiers(args: &[String], opts: &CliOpts) -> i32 {
    let raw_prov = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "codex".into());
    if matches!(raw_prov.as_str(), "help" | "--help" | "-h") {
        return emit_ok(
            opts.json,
            "mini tiers help",
            json!({"title": "Mini Tiers", "commands": ["mini tiers <codex|antigravity|agy> [--set <tiers|all|none>]"]}),
            Some("mini tiers <codex|antigravity|agy> [--set <tiers|all|none>]"),
        );
    }
    let provider = match raw_prov.as_str() {
        "agy" | "antigravity" => "antigravity".to_string(),
        "codex" => "codex".to_string(),
        _ => return emit_err(opts.json, "mini tiers", "invalid_arguments", "Provider must be codex or antigravity (agy).", false, 2),
    };
    let set_idx = args.iter().position(|a| a == "--set");
    let parsed_tiers = if let Some(idx) = set_idx {
        let Some(raw) = args.get(idx + 1) else {
            return emit_err(opts.json, "mini tiers", "invalid_arguments", "Missing value for --set.", false, 2);
        };
        match parse_tiers(&provider, raw) {
            Ok(t) => Some(t),
            Err(e) => return emit_err(opts.json, "mini tiers", "invalid_arguments", &e, false, 2),
        }
    } else {
        None
    };
    if opts.profile == "headless" {
        return emit_err(opts.json, "mini tiers", "command_requires_desktop", "Tier display requires desktop profile.", false, 4);
    }
    unary(
        "mini tiers",
        "ui.dock.accountDisplay",
        Some(json!({"provider": provider, "visibleTiers": parsed_tiers})),
        opts,
    )
    .await
}

async fn cmd_router(args: &[String], opts: &CliOpts) -> i32 {
    let action = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "show".into());
    if matches!(action.as_str(), "help" | "--help" | "-h" | "h" | "?") {
        let usage = "router show|hide|verify|history|details|projects|project <key|all>";
        let clear = "router project all  Clear the project filter and keep the date range and detail mode.";
        return emit_ok(
            opts.json,
            "router help",
            json!({ "title": "ZGSTokenBar Router", "commands": [usage, clear] }),
            Some(&format!("{usage}\n{clear}")),
        );
    }
    if action.starts_with('-') {
        return emit_err(opts.json, "router", "invalid_arguments", "Unknown router option.", false, 2);
    }
    match action.as_str() {
        "verify" => {
            if args.len() > 1 {
                return emit_err(opts.json, "router verify", "invalid_arguments", "router verify takes no arguments.", false, 2);
            }
            let client = RouterClient::default();
            match client.read_verify_overview().await {
                Ok(payload) => emit_ok(opts.json, "router verify", payload, None),
                Err(e) => emit_err(opts.json, "router verify", "router_monitor_unavailable", &e, true, 3),
            }
        }
        "projects" => {
            if args.len() > 1 {
                return emit_err(opts.json, "router projects", "invalid_arguments", "router projects takes no arguments.", false, 2);
            }
            let client = RouterClient::default();
            match client.read_projects().await {
                Ok(projs) => {
                    let out: Vec<Value> = projs
                        .iter()
                        .map(|p| json!({ "key": p["key"], "name": p["name"] }))
                        .collect();
                    let lines: Vec<String> = out
                        .iter()
                        .map(|p| format!("{}  {}", p["key"].as_str().unwrap_or(""), p["name"].as_str().unwrap_or("")))
                        .collect();
                    emit_ok(opts.json, "router projects", json!(out), Some(&lines.join("\n")))
                }
                Err(e) => emit_err(opts.json, "router projects", "router_monitor_unavailable", &e, true, 3),
            }
        }
        "project" => {
            let Some(key) = args.get(1) else {
                return emit_err(opts.json, "router project", "invalid_arguments", "Use a key from router projects or all.", false, 2);
            };
            if args.len() != 2 || (key != "all" && !is_hex(key, 64)) {
                return emit_err(opts.json, "router project", "invalid_arguments", "Use a key from router projects or all.", false, 2);
            }
            unary("router project", "ui.router.setVisible", Some(json!({"visible": true, "projectKey": key})), opts).await
        }
        "show" | "hide" | "history" | "details" => {
            if args.len() > 1 {
                return emit_err(opts.json, &format!("router {action}"), "invalid_arguments", "Too many arguments.", false, 2);
            }
            let params = json!({
                "visible": action != "hide",
                "history": action == "history",
                "details": action == "details",
            });
            unary(&format!("router {action}"), "ui.router.setVisible", Some(params), opts).await
        }
        _ => emit_err(opts.json, &format!("router {action}"), "unknown_command", "Unknown router subcommand.", false, 2),
    }
}

async fn cmd_codex_accounts(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "list".into());
    if matches!(sub.as_str(), "help" | "--help" | "-h") {
        let lines = vec![
            "codex-accounts list [--offset <n>]",
            "codex-accounts preview [--file <path>]... [--offset <n>]",
            "codex-accounts import --file <path>... (--id <sel>... | --all)",
            "codex-accounts sync (--id <sel>... | --all)",
            "codex-accounts remove --id <sel>...",
            "codex-accounts quota [--offset <n>] (includes previousReset when recorded)",
            "codex-accounts strategy (recommended Codex account usage order)",
            "codex-accounts tiers [--set <free,plus,pro,other|all|none>]",
            "codex-accounts open",
        ];
        return emit_ok(opts.json, "codex-accounts help", json!(lines), Some(&lines.join("\n")));
    }
    if sub == "open" {
        if opts.profile == "headless" {
            return emit_err(opts.json, "codex-accounts open", "command_requires_desktop", "Import picker requires desktop profile.", false, 4);
        }
        return unary("codex-accounts open", "ui.codex.import.open", None, opts).await;
    }
    if sub == "tiers" {
        let mut forwarded = vec!["codex".to_string()];
        forwarded.extend_from_slice(&args[1..]);
        return cmd_mini_tiers(&forwarded, opts).await;
    }
    if sub == "strategy" {
        let paths = AppPaths::resolve();
        let engine = zgs_core::providers::QuotaEngine::new(paths);
        let snap = engine.load_cached();
        let advice = zgs_core::providers::strategy::recommend_codex_accounts(&snap.cards, chrono::Utc::now());
        return emit_ok(
            opts.json,
            "codex-accounts strategy",
            json!({ "accounts": advice, "count": advice.len() }),
            None,
        );
    }

    let mut files = Vec::new();
    let mut ids = Vec::new();
    let mut all = false;
    let mut offset = 0usize;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--file" => {
                i += 1;
                let Some(f) = args.get(i) else {
                    return emit_err(opts.json, &format!("codex-accounts {sub}"), "invalid_arguments", "Missing --file value.", false, 2);
                };
                files.push(f.clone());
            }
            "--id" => {
                i += 1;
                let Some(id) = args.get(i) else {
                    return emit_err(opts.json, &format!("codex-accounts {sub}"), "invalid_arguments", "Missing --id value.", false, 2);
                };
                ids.push(id.clone());
            }
            "--all" => all = true,
            "--offset" => {
                i += 1;
                let Some(o) = args.get(i).and_then(|v| v.parse::<usize>().ok()) else {
                    return emit_err(opts.json, &format!("codex-accounts {sub}"), "invalid_arguments", "Invalid --offset.", false, 2);
                };
                offset = o;
            }
            other => {
                return emit_err(opts.json, &format!("codex-accounts {sub}"), "invalid_arguments", &format!("Unknown option: {other}"), false, 2);
            }
        }
        i += 1;
    }

    // Strict option validation per subcommand.
    if matches!(sub.as_str(), "list" | "quota") && (!files.is_empty() || !ids.is_empty() || all) {
        return emit_err(opts.json, &format!("codex-accounts {sub}"), "invalid_arguments", "Unexpected option for list/quota.", false, 2);
    }

    if opts.profile == "desktop" {
        let resp = invoke_desktop(
            "codex.accounts.manage",
            Some(json!({"action": sub, "files": files, "ids": ids, "all": all, "offset": offset})),
            opts,
        )
        .await;
        if resp.ok {
            return emit_ok(opts.json, &format!("codex-accounts {sub}"), resp.result.unwrap_or_else(|| json!({})), None);
        }
        if resp.error.as_ref().map(|e| e.code.as_str()) != Some("app_not_running") {
            let e = resp.error.unwrap();
            return emit_err(opts.json, &format!("codex-accounts {sub}"), &e.code, &e.message, e.retryable, api_err_exit(&e.code));
        }
    }

    let paths = AppPaths::resolve();
    match manage_codex_accounts(&paths, &sub, &files, &ids, all, offset, false) {
        Ok(res) => emit_ok(opts.json, &format!("codex-accounts {sub}"), json!(res), None),
        Err(e) => emit_err(opts.json, &format!("codex-accounts {sub}"), e.code, &e.message, false, api_err_exit(e.code)),
    }
}

async fn cmd_cockpit_accounts(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "list".into());
    if matches!(sub.as_str(), "help" | "--help" | "-h") {
        return emit_ok(opts.json, "cockpit-accounts help", json!(["cockpit-accounts sync", "cockpit-accounts list [--platform <id>] [--offset <n>]"]), None);
    }
    if sub != "sync" && sub != "list" {
        return emit_err(opts.json, &format!("cockpit-accounts {sub}"), "invalid_arguments", "Use cockpit-accounts sync or list.", false, 2);
    }
    let mut platform: Option<String> = None;
    let mut offset = 0usize;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--platform" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    return emit_err(opts.json, &format!("cockpit-accounts {sub}"), "invalid_arguments", "Missing --platform.", false, 2);
                };
                platform = Some(p.clone());
            }
            "--offset" => {
                i += 1;
                let Some(o) = args.get(i).and_then(|v| v.parse::<usize>().ok()) else {
                    return emit_err(opts.json, &format!("cockpit-accounts {sub}"), "invalid_arguments", "Invalid --offset.", false, 2);
                };
                offset = o;
            }
            other => {
                return emit_err(opts.json, &format!("cockpit-accounts {sub}"), "invalid_arguments", &format!("Unknown option: {other}"), false, 2);
            }
        }
        i += 1;
    }

    let paths = AppPaths::resolve();
    if sub == "list" {
        return emit_ok(opts.json, "cockpit-accounts list", list_cockpit_accounts(&paths, platform.as_deref(), offset), None);
    }
    if opts.profile == "desktop" {
        let resp = invoke_desktop(
            "cockpit.accounts.manage",
            Some(json!({"action": "sync"})),
            opts,
        )
        .await;
        if resp.ok {
            return emit_ok(opts.json, "cockpit-accounts sync", resp.result.unwrap_or_else(|| json!({})), None);
        }
        if resp.error.as_ref().map(|e| e.code.as_str()) != Some("app_not_running") {
            let e = resp.error.unwrap();
            return emit_err(opts.json, "cockpit-accounts sync", &e.code, &e.message, e.retryable, api_err_exit(&e.code));
        }
    }
    match sync_cockpit_accounts(&paths).await {
        Ok(res) => emit_ok(opts.json, "cockpit-accounts sync", res, None),
        Err(e) => emit_err(opts.json, "cockpit-accounts sync", e.code, &e.message, false, 4),
    }
}

async fn cmd_codex_usage(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    if sub == "summary" {
        let paths = AppPaths::resolve();
        let mut ledger = zgs_core::ledger::UnifiedTokenLedger::new(paths.clone());
        let summary = ledger.load_snapshot();
        let mut scanner = zgs_core::scanner::UnifiedConversationScanner::new();
        let scan = scanner.refresh(&paths, chrono::Utc::now());
        return emit_ok(
            opts.json,
            "codex-usage summary",
            json!({
                "allTimeTotal": summary.all_time_total,
                "codexTotal": summary.codex_total,
                "todayTotal": summary.today_total,
                "todayUsdEstimate": summary.today_usd_estimate,
                "todayCostPartial": summary.today_cost_partial,
                "periodTotals": summary.period_totals,
                "liveRate": scan.live_rate,
                "recentConversations": scan.turns.len(),
                "scannedBytes": scan.scanned_bytes,
            }),
            None,
        );
    }
    if sub != "export" {
        return emit_err(opts.json, "codex-usage", "unknown_command", "Use codex-usage export --output <path.csv> [--range 1d|7d|30d|all] [--model <m>] [--project <p>] [--search <q>] [--sort date|tokens|speed] [--ascending] or summary.", false, 2);
    }
    let mut out_path: Option<String> = None;
    let mut range = "all".to_string();
    let mut model_f: Option<String> = None;
    let mut project_f: Option<String> = None;
    let mut search_f: Option<String> = None;
    let mut sort_by = "date".to_string();
    let mut ascending = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--output" => {
                i += 1;
                out_path = args.get(i).cloned();
            }
            "--range" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    range = v.to_ascii_lowercase();
                }
            }
            "--model" => {
                i += 1;
                model_f = args.get(i).map(|s| s.to_ascii_lowercase());
            }
            "--project" => {
                i += 1;
                project_f = args.get(i).map(|s| s.to_ascii_lowercase());
            }
            "--search" => {
                i += 1;
                search_f = args.get(i).map(|s| s.to_ascii_lowercase());
            }
            "--sort" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    sort_by = v.to_ascii_lowercase();
                }
            }
            "--ascending" => ascending = true,
            other => {
                return emit_err(opts.json, "codex-usage export", "invalid_arguments", &format!("Unknown option: {other}"), false, 2);
            }
        }
        i += 1;
    }
    let Some(out_path) = out_path.filter(|s| !s.trim().is_empty()) else {
        return emit_err(opts.json, "codex-usage export", "invalid_arguments", "--output <path.csv> is required.", false, 2);
    };
    if std::path::Path::new(&out_path).exists() {
        return emit_err(
            opts.json,
            "codex-usage export",
            "file_exists",
            &format!("Refusing to overwrite existing file: {out_path}"),
            false,
            2,
        );
    }
    let paths = AppPaths::resolve();
    let now = chrono::Utc::now();
    let mut scanner = zgs_core::scanner::UnifiedConversationScanner::new();
    let snap = scanner.refresh(&paths, now);
    let cutoff = match range.as_str() {
        "today" | "1d" => Some(now - chrono::Duration::days(1)),
        "week" | "7d" => Some(now - chrono::Duration::days(7)),
        "30d" | "month" => Some(now - chrono::Duration::days(30)),
        _ => None,
    };
    let mut rows: Vec<_> = snap
        .turns
        .into_iter()
        .filter(|t| {
            if let Some(c) = cutoff {
                if t.observed_at < c {
                    return false;
                }
            }
            if let Some(mf) = &model_f {
                if !t.model.as_deref().unwrap_or("").to_ascii_lowercase().contains(mf) {
                    return false;
                }
            }
            if let Some(pf) = &project_f {
                if !t.project_name.as_deref().unwrap_or("").to_ascii_lowercase().contains(pf) {
                    return false;
                }
            }
            if let Some(sf) = &search_f {
                let hay = format!(
                    "{} {} {} {}",
                    t.title.as_deref().unwrap_or(""),
                    t.model.as_deref().unwrap_or(""),
                    t.project_name.as_deref().unwrap_or(""),
                    t.session_id
                )
                .to_ascii_lowercase();
                if !hay.contains(sf) {
                    return false;
                }
            }
            true
        })
        .collect();
    rows.sort_by(|a, b| {
        let ord = match sort_by.as_str() {
            "tokens" => (a.input_tokens.unwrap_or(0) + a.output_tokens)
                .cmp(&(b.input_tokens.unwrap_or(0) + b.output_tokens)),
            "speed" => a
                .last_response_tok_s
                .unwrap_or(0.0)
                .total_cmp(&b.last_response_tok_s.unwrap_or(0.0)),
            _ => a.observed_at.cmp(&b.observed_at),
        };
        if ascending { ord } else { ord.reverse() }
    });

    // RFC-4180 escaping + spreadsheet formula injection neutralization
    let csv_esc = |raw: &str| -> String {
        let safe = if raw.starts_with(['=', '+', '-', '@', '\t', '\r']) {
            format!("'{raw}")
        } else {
            raw.to_string()
        };
        if safe.contains([',', '"', '\n', '\r']) {
            format!("\"{}\"", safe.replace('"', "\"\""))
        } else {
            safe
        }
    };
    let mut csv = String::from("\u{FEFF}provider,session_id,turn_id,project,model,started_at,observed_at,input_tokens,cached_input_tokens,output_tokens,cache_hit_pct,estimated_usd,elapsed_s,last_llm_tok_s,turn_avg_tok_s,phase\n");
    for t in &rows {
        let inp = t.input_tokens.unwrap_or(0);
        let cached = t.cached_input_tokens.unwrap_or(0);
        let est_usd = estimate_usage_usd(
            t.model.as_deref(),
            "standard",
            inp > 272_000,
            inp,
            cached,
            0,
            t.output_tokens,
            None,
        );
        csv.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{:.2},{},{},{}\n",
            csv_esc(&t.provider_id),
            csv_esc(&t.session_id),
            csv_esc(&t.turn_id),
            csv_esc(t.project_name.as_deref().unwrap_or("")),
            csv_esc(t.model.as_deref().unwrap_or("")),
            t.started_at.to_rfc3339(),
            t.observed_at.to_rfc3339(),
            inp,
            cached,
            t.output_tokens,
            t.cache_hit_percent.map(|v| format!("{v:.1}")).unwrap_or_default(),
            est_usd.map(|v| format!("{v:.4}")).unwrap_or_default(),
            t.elapsed_seconds,
            t.last_response_tok_s.map(|v| format!("{v:.2}")).unwrap_or_default(),
            t.turn_avg_tok_s.map(|v| format!("{v:.2}")).unwrap_or_default(),
            csv_esc(&t.phase),
        ));
    }
    if let Err(e) = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&out_path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, csv.as_bytes()))
    {
        return emit_err(opts.json, "codex-usage export", "io_error", &e.to_string(), false, 4);
    }
    emit_ok(opts.json, "codex-usage export", json!({"output": out_path, "rows": rows.len()}), None)
}

fn file_sha256(path: &str) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    Some(sha256_hex(&bytes))
}

fn process_executable(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    use windows::core::PWSTR;

    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(handle);
        if ok {
            Some(String::from_utf16_lossy(&buf[..len as usize]))
        } else {
            None
        }
    }
}

fn find_running_app_pid() -> Option<(u32, String)> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };

    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = None;
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let end = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                if name.eq_ignore_ascii_case("ZGSTokenBar.exe") {
                    if let Some(p) = process_executable(entry.th32ProcessID) {
                        found = Some((entry.th32ProcessID, p));
                        break;
                    }
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}
