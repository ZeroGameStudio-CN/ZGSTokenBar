use std::collections::HashSet;
use std::fs;
use std::io::Read;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use zgs_core::PRODUCT_VERSION;
use zgs_core::ipc::{ApiRequestEnvelope, current_session_pipe_name, invoke_pipe};
use zgs_core::paths::{AppPaths, sha256_hex};
use zgs_core::providers::accounts::{
    apply_account_subscription_settings, list_cockpit_accounts, manage_codex_accounts,
    manage_provider_accounts, sync_cockpit_accounts,
};
use zgs_core::reset_forecast::{load_cached_reset_forecast, refresh_reset_forecast};
use zgs_core::router::{RouterClient, is_hex};
use zgs_core::settings::{
    ALL_MODULES, AppSettings, MODULE_RESET_FORECAST, SettingsError, apply_startup_registration,
    normalize_grain, normalize_period, normalize_provider_list, normalize_provider_token,
    normalize_reset_forecast_mode, normalize_ring_window_mode, normalize_router_scope,
    normalize_selected_provider, parse_tiers, validate_reset_forecast_url,
};

struct CliOpts {
    json: bool,
    profile: String,
    timeout: Duration,
    timeout_explicit: bool,
    args: Vec<String>,
}

fn parse_global(raw: Vec<String>) -> Result<CliOpts, (String, bool)> {
    // Detect `--json` before `--` up front so errors on earlier flags still emit JSON envelopes.
    let json = raw
        .iter()
        .take_while(|a| a.as_str() != "--")
        .any(|a| a == "--json");
    let mut profile = "desktop".to_string();
    let mut timeout_secs = 10u64;
    let mut timeout_explicit = false;
    let mut rest = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "--" => {
                rest.extend(raw[i + 1..].iter().cloned());
                break;
            }
            "--json" => {}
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
                if !(1..=120).contains(&val) {
                    return Err(("--timeout must be between 1 and 120 seconds.".into(), json));
                }
                timeout_secs = val;
                timeout_explicit = true;
            }
            other => rest.push(other.to_string()),
        }
        i += 1;
    }
    Ok(CliOpts {
        json,
        profile,
        timeout: Duration::from_secs(timeout_secs),
        timeout_explicit,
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
        "status" => {
            if !rest.is_empty() {
                return emit_err(opts.json, "status", "invalid_arguments", "status takes no arguments.", false, 2);
            }
            cmd_app(&["status".into()], opts).await
        }
        "settings" => {
            if !rest.is_empty() {
                return emit_err(opts.json, "settings", "invalid_arguments", "settings takes no arguments.", false, 2);
            }
            cmd_app(&["settings".into()], opts).await
        }
        "app" => cmd_app(rest, opts).await,
        "api" => cmd_api(rest, opts).await,
        "config" => cmd_config(rest, opts).await,
        "plugin" => cmd_plugin(rest, opts).await,
        "mini" => cmd_mini(rest, opts).await,
        "window" => cmd_window(rest, opts).await,
        "router" => cmd_router(rest, opts).await,
        "reset-forecast" => cmd_reset_forecast(rest, opts).await,
        "accounts" => cmd_accounts(rest, opts).await,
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
        "status | settings (shorthands for app status | app settings)",
        "app status|settings|refresh|quit",
        "api describe",
        "config prefs [options] (see config help)",
        "plugin list|enable <id>|disable <id>",
        "mini status|collapse|expand|toggle [area-id]",
        "mini preview status|pin <rate|system|router|quota> [account]|hover <x> <y>|click <x> <y>|scroll <rows>|clear|unpin|hide",
        "mini width <accounts|rate|system|router> <logical-px>",
        "mini overflow status|expand|collapse|scroll <rows>",
        "mini tiers <codex|antigravity|agy> [--set <tiers|all|none>]",
        "mini move <dock-block-id> [before-dock-block-id] [--expected-ui-revision <n>]",
        "window inspect",
        "router show|hide|verify|godot|history|details|projects|project <key|all> (v6 18762 primary + 18761 fallback + local Godot SHM)",
        "reset-forecast status|refresh|config [--mode auto|custom|public|off] [--url <https-url|none>] [--poll-minutes <1-60>] [--alerts on|off] [--enable|--disable]",
        "accounts list|preview|import|verify|remove|quota|subscription|mail-sync (see accounts help)",
        "codex-accounts list|preview|sync|import|remove|quota|strategy|tiers|open (see codex-accounts help)",
        "cockpit-accounts sync|list [--platform <id>] [--offset <n>]",
        "codex-usage export --output <new.csv> [--range retained|today|1d|7d|30d|all] [--sort recent|date|tokens|name|state|started|input|output|cache|cache-hit|cost|speed|first] [--ascending] [--model <model>] [--project <name>] [--search <text>] | summary",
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

async fn invoke_desktop_with_timeout(
    method: &str,
    params: Option<Value>,
    timeout: Duration,
) -> zgs_core::ipc::ApiResponseEnvelope {
    let req = ApiRequestEnvelope {
        schema_version: 1,
        request_id: uuid::Uuid::new_v4().simple().to_string(),
        method: method.to_string(),
        params,
    };
    invoke_pipe(&current_session_pipe_name(), &req, timeout).await
}

async fn invoke_desktop(method: &str, params: Option<Value>, opts: &CliOpts) -> zgs_core::ipc::ApiResponseEnvelope {
    invoke_desktop_with_timeout(method, params, opts.timeout).await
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

fn desktop_or_fallback(
    resp: zgs_core::ipc::ApiResponseEnvelope,
    command: &str,
    opts: &CliOpts,
) -> Option<i32> {
    if resp.ok {
        return Some(emit_ok(
            opts.json,
            command,
            resp.result.unwrap_or_else(|| json!({})),
            None,
        ));
    }
    match resp.error {
        Some(e) if e.code == "app_not_running" => None,
        Some(e) => Some(emit_err(
            opts.json,
            command,
            &e.code,
            &e.message,
            e.retryable,
            api_err_exit(&e.code),
        )),
        None => Some(emit_err(
            opts.json,
            command,
            "internal",
            "Command failed.",
            false,
            4,
        )),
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

#[derive(Debug)]
struct StatusError {
    code: String,
    message: String,
    retryable: bool,
    exit: i32,
}

fn format_app_status_outcome<FExe, FHash>(
    resp: zgs_core::ipc::ApiResponseEnvelope,
    paths: &AppPaths,
    exe_lookup: FExe,
    hash_lookup: FHash,
) -> Result<(Value, Option<String>), StatusError>
where
    FExe: FnOnce(u32) -> Option<String>,
    FHash: FnOnce(&str) -> Option<String>,
{
    if resp.ok {
        let mut res = resp.result.unwrap_or_else(|| json!({}));
        let pid = res.get("processId").and_then(|v| v.as_u64()).map(|p| p as u32);
        let exe = pid.and_then(exe_lookup);
        let bid = exe.as_deref().and_then(hash_lookup);
        if let Some(obj) = res.as_object_mut() {
            obj.insert("running".into(), json!(true));
            obj.insert("pid".into(), json!(pid));
            obj.insert("apiAvailable".into(), json!(true));
            obj.insert("dataDirectory".into(), json!(paths.data_dir));
            obj.insert("executable".into(), json!(exe));
            obj.insert("buildId".into(), json!(bid));
        }
        let msg = pid.map(|p| format!("ZGSTokenBar is running (PID {p})."));
        return Ok((res, msg));
    }
    match resp.error {
        Some(e) if e.code == "app_not_running" => Ok((
            json!({
                "running": false,
                "pid": null,
                "executable": null,
                "apiAvailable": false,
                "dataDirectory": paths.data_dir,
                "buildId": null,
            }),
            Some("No responding instance for this data root.".into()),
        )),
        Some(e) => {
            let exit = api_err_exit(&e.code);
            Err(StatusError {
                code: e.code,
                message: e.message,
                retryable: e.retryable,
                exit,
            })
        }
        None => Err(StatusError {
            code: "internal".into(),
            message: "Failed to query app status.".into(),
            retryable: false,
            exit: 4,
        }),
    }
}

async fn cmd_app(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "status".into());
    if matches!(sub.as_str(), "help" | "--help" | "-h") {
        let cmds = vec!["app status", "app settings", "app refresh", "app quit"];
        return emit_ok(opts.json, "app help", json!({ "title": "ZGSTokenBar App", "commands": cmds }), Some(&cmds.join("\n")));
    }
    if opts.profile == "headless" {
        return emit_err(opts.json, &format!("app {sub}"), "command_requires_desktop", "App commands require desktop profile.", false, 4);
    }
    match sub.as_str() {
        "status" => {
            if args.len() > 1 {
                return emit_err(opts.json, "app status", "invalid_arguments", "app status takes no arguments.", false, 2);
            }
            let resp = invoke_desktop("host.describe", None, opts).await;
            let paths = AppPaths::resolve();
            match format_app_status_outcome(resp, &paths, process_executable, file_sha256) {
                Ok((payload, msg)) => emit_ok(opts.json, "app status", payload, msg.as_deref()),
                Err(e) => emit_err(opts.json, "app status", &e.code, &e.message, e.retryable, e.exit),
            }
        }
        "settings" => {
            if args.len() != 1 {
                return emit_err(opts.json, "app settings", "invalid_arguments", "Use app settings.", false, 2);
            }
            let deadline = std::time::Instant::now() + opts.timeout;
            let remaining = || {
                deadline
                    .checked_duration_since(std::time::Instant::now())
                    .filter(|d| !d.is_zero())
            };
            let resp = invoke_desktop_with_timeout("app.openSettings", None, opts.timeout).await;
            if resp.ok {
                return emit_ok(opts.json, "app settings", resp.result.unwrap_or_else(|| json!({})), None);
            }
            if resp.error.as_ref().is_some_and(|e| e.code == "app_not_running")
                && !AppPaths::resolve().isolated_data_root
                && let Ok(exe) = std::env::current_exe()
            {
                let app = exe.with_file_name("ZGSTokenBar.exe");
                if app.is_file() {
                    if remaining().is_none() {
                        return emit_err(
                            opts.json,
                            "app settings",
                            "timeout",
                            "Timed out before launching ZGSTokenBar.",
                            true,
                            3,
                        );
                    }
                    let mut spawn_cmd = std::process::Command::new(&app);
                    spawn_cmd
                        .arg("--settings")
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null());
                    #[cfg(windows)]
                    spawn_cmd.creation_flags(0x0800_0000);
                    if let Err(e) = spawn_cmd.spawn() {
                        return emit_err(
                            opts.json,
                            "app settings",
                            "launch_failed",
                            &format!("Failed to launch ZGSTokenBar: {e}"),
                            false,
                            4,
                        );
                    }
                    while let Some(rem) = remaining() {
                        tokio::time::sleep(Duration::from_millis(100).min(rem)).await;
                        let Some(poll_rem) = remaining() else {
                            break;
                        };
                        let check = invoke_desktop_with_timeout(
                            "window.inspect",
                            None,
                            poll_rem.min(Duration::from_secs(2)),
                        )
                        .await;
                        if check.ok && check.result.is_some_and(|v| v["settingsVisible"] == true) {
                            return emit_ok(
                                opts.json,
                                "app settings",
                                json!({"launched": true, "settingsVisible": true}),
                                None,
                            );
                        }
                        if !check.ok
                            && let Some(err) = check.error
                            && err.code != "app_not_running"
                            && err.code != "timeout"
                        {
                            return emit_err(
                                opts.json,
                                "app settings",
                                &err.code,
                                &err.message,
                                err.retryable,
                                api_err_exit(&err.code),
                            );
                        }
                    }
                    return emit_err(
                        opts.json,
                        "app settings",
                        "timeout",
                        "Launched ZGSTokenBar, but Settings did not become visible before timeout.",
                        true,
                        3,
                    );
                }
            }
            let Some(e) = resp.error else {
                return emit_err(opts.json, "app settings", "invalid_response", "Missing response.", false, 4);
            };
            emit_err(opts.json, "app settings", &e.code, &e.message, e.retryable, api_err_exit(&e.code))
        }
        "refresh" => {
            if args.len() > 1 {
                return emit_err(opts.json, "app refresh", "invalid_arguments", "app refresh takes no arguments.", false, 2);
            }
            unary("app refresh", "app.requestRefresh", Some(json!({"reloadSettings": false})), opts).await
        }
        "quit" => {
            if args.len() > 1 {
                return emit_err(opts.json, "app quit", "invalid_arguments", "app quit takes no arguments.", false, 2);
            }
            unary("app quit", "app.requestExit", None, opts).await
        }
        _ => emit_err(opts.json, &format!("app {sub}"), "unknown_command", "Unknown app subcommand.", false, 2),
    }
}

async fn cmd_api(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "describe".into());
    if matches!(sub.as_str(), "help" | "--help" | "-h") {
        return emit_ok(opts.json, "api help", json!({ "title": "ZGSTokenBar API", "commands": ["api describe"] }), Some("api describe"));
    }
    if sub == "describe" {
        if args.len() > 1 {
            return emit_err(opts.json, "api describe", "invalid_arguments", "api describe takes no arguments.", false, 2);
        }
        unary("api describe", "host.describe", None, opts).await
    } else {
        emit_err(opts.json, &format!("api {sub}"), "unknown_command", "Unknown api subcommand.", false, 2)
    }
}

async fn cmd_window(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "inspect".into());
    if matches!(sub.as_str(), "help" | "--help" | "-h") {
        return emit_ok(opts.json, "window help", json!({ "title": "ZGSTokenBar Window", "commands": ["window inspect"] }), Some("window inspect"));
    }
    if sub == "inspect" {
        if args.len() > 1 {
            return emit_err(opts.json, "window inspect", "invalid_arguments", "window inspect takes no arguments.", false, 2);
        }
        unary("window inspect", "window.inspect", None, opts).await
    } else {
        emit_err(opts.json, &format!("window {sub}"), "unknown_command", "Unknown window subcommand.", false, 2)
    }
}

async fn cmd_config(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "help".into());
    if matches!(sub.as_str(), "help" | "--help" | "-h") {
        let cmds = vec![
            "config prefs [--period today|week|30d|all] [--grain daily|weekly] [--provider all|codex|agy|grok|claude] [--provider-order <csv|clear>] [--usage-board-theme dark|light] [--usage-board-collapsed-ledgers <csv|none>] [--router-scope today|all] [--refresh-minutes <1-60>] [--locale zh-CN|en-US] [--palette midnight|navy|plum|graphite|slate|obsidian|frost] [--ring-mode smart|auto|5h|7d] [--provider-ring-mode <provider:smart|5h|7d|default|clear>] [--antigravity-group <name>] [--open-at-login true|false] [--alerts true|false] [--animations true|false] [--embed-taskbar true|false] [--taskbar-docked true|false] [--taskbar-rings true|false] [--auto-refresh-claude true|false] [--max-rings <1-12>] [--hide-dock-item <id>] [--unhide-dock-item <id>] [--clear-hidden-items]",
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
        if flag == "--clear-hidden-items" {
            settings.hidden_dock_items.clear();
            mutated = true;
            i += 1;
            continue;
        }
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
                    match parse_strict_provider_csv(val) {
                        Ok(list) => settings.usage_provider_order = list,
                        Err(msg) => return emit_err(opts.json, "config prefs", "invalid_arguments", &msg, false, 2),
                    }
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
                    match parse_strict_provider_csv(val) {
                        Ok(list) => settings.usage_board_collapsed_ledgers = list,
                        Err(msg) => return emit_err(opts.json, "config prefs", "invalid_arguments", &msg, false, 2),
                    }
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
            "--open-at-login"
            | "--alerts"
            | "--animations"
            | "--embed-taskbar"
            | "--taskbar-docked"
            | "--taskbar-rings"
            | "--auto-refresh-claude" => {
                let Some(b) = parse_bool_flag(val) else {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "Expected true or false.", false, 2);
                };
                match flag {
                    "--open-at-login" => settings.open_at_login = b,
                    "--alerts" => settings.enable_alerts = b,
                    "--animations" => settings.enable_animations = b,
                    "--embed-taskbar" => settings.embed_in_taskbar = b,
                    "--taskbar-docked" => settings.taskbar_docked = b,
                    "--taskbar-rings" => settings.use_taskbar_rings = b,
                    "--auto-refresh-claude" => settings.auto_refresh_claude_oauth = b,
                    _ => {}
                }
                mutated = true;
            }
            "--max-rings" => {
                let Ok(n) = val.parse::<i32>() else {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "Invalid --max-rings.", false, 2);
                };
                if !(1..=12).contains(&n) {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "--max-rings must be 1..12.", false, 2);
                }
                settings.glass_dock_max_rings = n;
                mutated = true;
            }
            "--provider-ring-mode" => {
                let trimmed = val.trim();
                if trimmed.eq_ignore_ascii_case("clear") {
                    settings.dock_ring_provider_window_modes.clear();
                    mutated = true;
                } else {
                    let Some((raw_prov, raw_mode)) = trimmed.split_once(':') else {
                        return emit_err(
                            opts.json,
                            "config prefs",
                            "invalid_arguments",
                            "Expected <provider:smart|auto|5h|7d|default> or clear.",
                            false,
                            2,
                        );
                    };
                    let prov = match raw_prov.trim().to_ascii_lowercase().as_str() {
                        "codex" => "codex",
                        "claude" => "claude",
                        "agy" | "antigravity" => "antigravity",
                        "grok" => "grok",
                        _ => {
                            return emit_err(
                                opts.json,
                                "config prefs",
                                "invalid_arguments",
                                "Provider must be codex, claude, antigravity (agy), or grok.",
                                false,
                                2,
                            );
                        }
                    };
                    let mode_l = raw_mode.trim().to_ascii_lowercase();
                    match mode_l.as_str() {
                        "default" | "clear" | "" => {
                            settings.set_provider_ring_window_mode(prov, None);
                        }
                        "smart" | "auto" | "5h" | "7d" => {
                            settings.set_provider_ring_window_mode(prov, Some(&mode_l));
                        }
                        _ => {
                            return emit_err(
                                opts.json,
                                "config prefs",
                                "invalid_arguments",
                                "Mode must be smart, auto, 5h, 7d, or default.",
                                false,
                                2,
                            );
                        }
                    }
                    mutated = true;
                }
            }
            "--hide-dock-item" | "--unhide-dock-item" => {
                let item = val.trim();
                if item.is_empty() {
                    return emit_err(opts.json, "config prefs", "invalid_arguments", "Dock item ID cannot be empty.", false, 2);
                }
                settings.set_dock_item_hidden_with_aliases(item, &[], flag == "--hide-dock-item");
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
        if args.iter().any(|s| s == "--open-at-login")
            && !paths.isolated_data_root
            && let Ok(cli_exe) = std::env::current_exe()
        {
            let app_exe = cli_exe.with_file_name("ZGSTokenBar.exe");
            if app_exe.is_file() {
                apply_startup_registration(settings.open_at_login, &app_exe);
            }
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

fn parse_strict_provider_csv(raw: &str) -> Result<Vec<String>, String> {
    let mut items = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            return Err("Empty provider token in comma-separated list.".into());
        }
        if normalize_provider_token(trimmed).is_none() {
            return Err(format!(
                "Invalid provider token '{trimmed}'. Expected codex, agy (antigravity), grok, or claude."
            ));
        }
        items.push(trimmed.to_string());
    }
    Ok(normalize_provider_list(&items))
}

fn parse_bool_flag(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn module_toggle_payload(settings: &AppSettings, id: &str, enabled: bool) -> Value {
    let mut val = settings
        .list_modules()
        .into_iter()
        .find(|m| m.id == id)
        .and_then(|m| serde_json::to_value(m).ok())
        .unwrap_or_else(|| json!({ "id": id, "enabled": enabled }));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("pluginId".into(), json!(id));
    }
    val
}

async fn cmd_plugin(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "list".into());
    if matches!(sub.as_str(), "help" | "--help" | "-h") {
        let cmds = vec!["plugin list", "plugin enable <id>", "plugin disable <id>"];
        return emit_ok(opts.json, "plugin help", json!({ "title": "ZGSTokenBar Plugins", "commands": cmds }), Some(&cmds.join("\n")));
    }
    let paths = AppPaths::resolve();
    match sub.as_str() {
        "list" => {
            if args.len() > 1 {
                return emit_err(opts.json, "plugin list", "invalid_arguments", "plugin list takes no arguments.", false, 2);
            }
            if opts.profile == "desktop" {
                let resp = invoke_desktop("plugin.list", None, opts).await;
                if let Some(code) = desktop_or_fallback(resp, "plugin list", opts) {
                    return code;
                }
            }
            let settings = AppSettings::load_checked(&paths).unwrap_or_default();
            emit_ok(opts.json, "plugin list", json!(settings.list_modules()), None)
        }
        "enable" | "disable" => {
            if args.len() != 2 {
                return emit_err(opts.json, &format!("plugin {sub}"), "invalid_arguments", "Usage: plugin enable|disable <id>.", false, 2);
            }
            let id = &args[1];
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
                return emit_ok(
                    opts.json,
                    &format!("plugin {sub}"),
                    module_toggle_payload(&settings, id, enabled),
                    None,
                );
            }
            let resp = invoke_desktop("plugin.setEnabled", Some(json!({"pluginId": id, "enabled": enabled})), opts).await;
            if resp.ok {
                let mut res = resp.result.unwrap_or_else(|| json!({}));
                if let Some(obj) = res.as_object_mut() {
                    obj.entry("pluginId".to_string()).or_insert_with(|| json!(id));
                }
                emit_ok(opts.json, &format!("plugin {sub}"), res, None)
            } else {
                let e = resp.error.unwrap_or(zgs_core::ipc::PluginError {
                    code: "internal".into(),
                    message: "Command failed.".into(),
                    retryable: false,
                    details: None,
                });
                emit_err(opts.json, &format!("plugin {sub}"), &e.code, &e.message, e.retryable, api_err_exit(&e.code))
            }
        }
        _ => emit_err(opts.json, &format!("plugin {sub}"), "unknown_command", "Unknown plugin subcommand.", false, 2),
    }
}

async fn cmd_mini(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "status".into());
    if matches!(sub.as_str(), "help" | "--help" | "-h") {
        let cmds = vec![
            "mini status",
            "mini collapse|expand|toggle [area-id]",
            "mini width <accounts|rate|system|router> <logical-px>",
            "mini overflow status|expand|collapse|scroll <rows>",
            "mini tiers <codex|antigravity|agy> [--set <tiers|all|none>]",
            "mini move <dock-block-id> [before-dock-block-id] [--expected-ui-revision <n>]",
            "mini preview status|pin <rate|system|router|quota> [account]|hover <x> <y>|click <x> <y>|scroll <rows>|clear|unpin|hide",
        ];
        return emit_ok(opts.json, "mini help", json!({ "title": "ZGSTokenBar Mini", "commands": cmds }), Some(&cmds.join("\n")));
    }
    if sub == "tiers" {
        return cmd_mini_tiers(&args[1..], opts).await;
    }
    if sub == "width" || (args.len() > 1 && matches!(sub.as_str(), "collapse" | "expand" | "toggle")) {
        let fail = |e: &str| emit_err(opts.json, "mini", "invalid_arguments", e, false, 2);
        let Some(id) = args.get(1).and_then(|k| zgs_core::settings::normalize_dock_block_id(k)) else {
            return fail("Unknown Mini area.");
        };
        let params = match (sub.as_str(), args.len()) {
            ("width", 3) => json!({"areaId":id,"width":args[2].parse::<i64>().ok()}),
            ("collapse" | "expand" | "toggle", 2) => {
                json!({"areaId":id,"toggle":sub=="toggle","collapsed":sub=="collapse"})
            }
            _ => return fail("Use mini width <area-id> <logical-px> or mini collapse|expand|toggle <area-id>."),
        };
        if let Err(e) = AppSettings::default().set_mini_area(&params) {
            return fail(e);
        }
        if opts.profile == "headless" {
            let paths = AppPaths::resolve();
            let mut draft = match AppSettings::load_checked(&paths) {
                Ok(s) => s,
                Err(e) => return emit_err(opts.json, "mini", "settings_unavailable", &e.to_string(), false, 4),
            };
            let res = match draft.set_mini_area(&params) {
                Ok(v) => v,
                Err(e) => return fail(e),
            };
            if let Err(e) = draft.save(&paths) {
                return emit_err(opts.json, "mini", "settings_unavailable", &e.to_string(), false, 4);
            }
            return emit_ok(opts.json, &format!("mini {sub}"), res, None);
        }
        return unary(&format!("mini {sub}"), "ui.mini.setArea", Some(params), opts).await;
    }

    // Headless support for settings-backed bar-level mini mutations.
    if opts.profile == "headless" {
        let paths = AppPaths::resolve();
        match sub.as_str() {
            "collapse" | "expand" | "toggle" => {
                let mut draft = match AppSettings::load_checked(&paths) {
                    Ok(s) => s,
                    Err(e) => return emit_err(opts.json, &format!("mini {sub}"), "settings_unavailable", &e.to_string(), false, 4),
                };
                let next = match sub.as_str() {
                    "collapse" => true,
                    "expand" => false,
                    _ => !draft.mini_provider_area_collapsed,
                };
                draft.mini_provider_area_collapsed = next;
                if let Err(e) = draft.save(&paths) {
                    return emit_err(opts.json, &format!("mini {sub}"), "settings_unavailable", &e.to_string(), false, 4);
                }
                return emit_ok(opts.json, &format!("mini {sub}"), json!({ "collapsed": next }), None);
            }
            "overflow" => {
                let mode = args.get(1).map(|s| s.as_str()).unwrap_or("status");
                if args.len() > 2 || !matches!(mode, "expand" | "collapse") {
                    return emit_err(opts.json, "mini overflow", "command_requires_desktop", "Headless mode supports mini overflow expand|collapse only.", false, 4);
                }
                let mut draft = match AppSettings::load_checked(&paths) {
                    Ok(s) => s,
                    Err(e) => return emit_err(opts.json, &format!("mini overflow {mode}"), "settings_unavailable", &e.to_string(), false, 4),
                };
                draft.glass_dock_expanded = mode == "expand";
                if let Err(e) = draft.save(&paths) {
                    return emit_err(opts.json, &format!("mini overflow {mode}"), "settings_unavailable", &e.to_string(), false, 4);
                }
                return emit_ok(
                    opts.json,
                    &format!("mini overflow {mode}"),
                    json!({ "overflowMode": if draft.glass_dock_expanded { "inline-expanded" } else { "collapsed" } }),
                    None,
                );
            }
            "move" => {
                let (area, before, _) = match parse_mini_move_args(args) {
                    Ok(v) => v,
                    Err(msg) => return emit_err(opts.json, "mini move", "invalid_arguments", &msg, false, 2),
                };
                let mut draft = match AppSettings::load_checked(&paths) {
                    Ok(s) => s,
                    Err(e) => return emit_err(opts.json, "mini move", "settings_unavailable", &e.to_string(), false, 4),
                };
                let changed = match draft.move_dock_block(&area, before.as_deref()) {
                    Ok(ch) => ch,
                    Err(code) => return emit_err(opts.json, "mini move", "invalid_request", &format!("Invalid dock block ({code})."), false, 2),
                };
                if changed
                    && let Err(e) = draft.save(&paths)
                {
                    return emit_err(opts.json, "mini move", "settings_unavailable", &e.to_string(), false, 4);
                }
                return emit_ok(
                    opts.json,
                    "mini move",
                    json!({ "changed": changed, "dockBlockOrder": draft.dock_block_order }),
                    None,
                );
            }
            _ => {
                return emit_err(opts.json, "mini", "command_requires_desktop", "Mini commands require desktop profile.", false, 4);
            }
        }
    }
    match sub.as_str() {
        "status" => {
            if args.len() > 1 {
                return emit_err(opts.json, "mini status", "invalid_arguments", "mini status takes no arguments.", false, 2);
            }
            unary("mini status", "ui.mini.get", None, opts).await
        }
        "preview" => {
            let Some(params) = parse_mini_preview_args(&args[1..]) else {
                return emit_err(opts.json, "mini preview", "invalid_arguments",
                    "Use mini preview status|pin <rate|system|router|quota> [account]|hover <x> <y>|click <x> <y>|scroll <rows>|clear|unpin|hide.", false, 2);
            };
            unary("mini preview", "ui.mini.preview", Some(params), opts).await
        }
        "overflow" => {
            let mode = args.get(1).map(|s| s.as_str()).unwrap_or("status");
            if mode == "scroll"
                && args.len() == 3
                && let Ok(rows) = args[2].parse::<i32>()
            {
                return unary(
                    "mini overflow scroll",
                    "ui.dock.accountDisplay",
                    Some(json!({"scrollRows":rows})),
                    opts,
                )
                .await;
            }
            if args.len() > 2 || !matches!(mode, "status" | "expand" | "collapse") {
                return emit_err(opts.json, "mini overflow", "invalid_arguments", "Use mini overflow status|expand|collapse|scroll <rows>.", false, 2);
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
            let (area, before, expected_rev) = match parse_mini_move_args(args) {
                Ok(v) => v,
                Err(msg) => return emit_err(opts.json, "mini move", "invalid_arguments", &msg, false, 2),
            };
            unary("mini move", "ui.mini.moveArea", Some(json!({"areaId": area, "beforeAreaId": before, "expectedUiRevision": expected_rev})), opts).await
        }
        _ => emit_err(opts.json, &format!("mini {sub}"), "unknown_command", "Unknown mini subcommand.", false, 2),
    }
}

fn parse_mini_preview_args(args: &[String]) -> Option<Value> {
    let parts: Vec<&str> = args.iter().map(String::as_str).collect();
    match parts.as_slice() {
        [] => Some(json!({"action":"status"})),
        [action @ ("status" | "clear" | "unpin" | "hide")] => Some(json!({"action":action})),
        ["pin", view @ ("rate" | "system" | "router" | "quota")] => {
            Some(json!({"action":"pin","view":view}))
        }
        ["pin", "quota", n] => {
            let account = n.parse::<usize>().ok()?;
            Some(json!({"action":"pin","view":"quota","account":account}))
        }
        [action @ ("hover" | "click"), x, y] => {
            let x = x.parse::<i32>().ok()?;
            let y = y.parse::<i32>().ok()?;
            Some(json!({"action": action, "x": x, "y": y}))
        }
        ["scroll", n] => {
            let rows = n.parse::<i32>().ok()?;
            Some(json!({"action": "scroll", "rows": rows}))
        }
        _ => None,
    }
}

fn parse_mini_move_args(args: &[String]) -> Result<(String, Option<String>, i64), String> {
    let Some(area) = args.get(1).filter(|s| !s.starts_with('-')) else {
        return Err("Usage: mini move <id> [before-id] [--expected-ui-revision <n>].".into());
    };
    let mut before: Option<String> = None;
    let mut expected_rev: Option<i64> = None;
    let mut j = 2;
    while j < args.len() {
        let arg = args[j].as_str();
        if arg == "--expected-ui-revision" {
            if expected_rev.is_some() {
                return Err("Duplicate --expected-ui-revision option.".into());
            }
            let Some(raw) = args.get(j + 1) else {
                return Err("Missing value for --expected-ui-revision.".into());
            };
            let Ok(rev) = raw.parse::<i64>() else {
                return Err("Invalid integer for --expected-ui-revision.".into());
            };
            if rev <= 0 {
                return Err("--expected-ui-revision must be a positive integer.".into());
            }
            expected_rev = Some(rev);
            j += 2;
        } else if arg.starts_with('-') {
            return Err(format!("Unknown option: {arg}"));
        } else if before.is_none() {
            before = Some(arg.to_string());
            j += 1;
        } else {
            return Err(format!("Unexpected extra argument: {arg}"));
        }
    }
    Ok((area.clone(), before, expected_rev.unwrap_or(0)))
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
    let mut parsed_tiers: Option<Vec<String>> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--set" => {
                if parsed_tiers.is_some() {
                    return emit_err(opts.json, "mini tiers", "invalid_arguments", "Duplicate --set option.", false, 2);
                }
                let Some(raw) = args.get(i + 1) else {
                    return emit_err(opts.json, "mini tiers", "invalid_arguments", "Missing value for --set.", false, 2);
                };
                match parse_tiers(&provider, raw) {
                    Ok(t) => parsed_tiers = Some(t),
                    Err(e) => return emit_err(opts.json, "mini tiers", "invalid_arguments", &e, false, 2),
                }
                i += 2;
            }
            other => {
                return emit_err(opts.json, "mini tiers", "invalid_arguments", &format!("Unknown option: {other}"), false, 2);
            }
        }
    }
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
        let usage = "router show|hide|verify|godot|history|details|projects|project <key|all>";
        let clocks = "router verify  Prefers v6 Verify Pool (127.0.0.1:18762, fallback 18761): slots[].currentLease reports occupiedSeconds and prior queueSeconds, plus hostLabel/canCheckin/revisionLabel, liveActive vs blockedSummary, and computeAdmission.";
        let godot = "router godot   Read-only snapshot of local godot_review admission coordinator (active GPU/CPU leases, queued waiters, fair level).";
        let clear = "router project all  Clear the project filter and keep the date range and detail mode.";
        return emit_ok(
            opts.json,
            "router help",
            json!({ "title": "ZGSTokenBar Router", "commands": [usage, clocks, godot, clear] }),
            Some(&format!("{usage}\n{clocks}\n{godot}\n{clear}")),
        );
    }
    if action.starts_with('-') {
        return emit_err(opts.json, "router", "invalid_arguments", "Unknown router option.", false, 2);
    }
    match action.as_str() {
        "godot" => {
            if args.len() > 1 {
                return emit_err(opts.json, "router godot", "invalid_arguments", "router godot takes no arguments.", false, 2);
            }
            let overview = match zgs_core::router::resolved_godot_admission_scope() {
                Some(scope) => zgs_core::router::read_local_godot_admission_scope(&scope).unwrap_or_else(|| {
                    zgs_core::router::GodotAdmissionOverview {
                        available: false,
                        scope,
                        ..Default::default()
                    }
                }),
                None => zgs_core::router::GodotAdmissionOverview {
                    available: false,
                    scope: "off".into(),
                    ..Default::default()
                },
            };
            let text = format_godot_admission_text(&overview);
            let payload = serde_json::to_value(&overview).unwrap_or_else(|_| json!({}));
            emit_ok(opts.json, "router godot", payload, Some(&text))
        }
        "verify" => {
            if args.len() > 1 {
                return emit_err(opts.json, "router verify", "invalid_arguments", "router verify takes no arguments.", false, 2);
            }
            let client = RouterClient::default();
            match client.read_verify_overview().await {
                Ok(payload) => {
                    let text = format_verify_overview_text(&payload);
                    emit_ok(opts.json, "router verify", payload, Some(&text))
                }
                Err(e) => emit_err(opts.json, "router verify", "router_monitor_unavailable", &e, true, 3),
            }
        }
        "projects" => {
            if args.len() > 1 {
                return emit_err(opts.json, "router projects", "invalid_arguments", "router projects takes no arguments.", false, 2);
            }
            let client = RouterClient::default();
            let (dc_res, verify_res) = tokio::join!(client.read_projects(), client.read_verify_overview());
            if dc_res.is_err() && verify_res.is_err() {
                let msg = dc_res
                    .err()
                    .or_else(|| verify_res.err())
                    .unwrap_or_else(|| "Router monitor unavailable.".into());
                return emit_err(opts.json, "router projects", "router_monitor_unavailable", &msg, true, 3);
            }
            let out = merge_router_projects(dc_res.ok().as_deref(), verify_res.ok().as_ref());
            let lines: Vec<String> = out
                .iter()
                .map(|p| format!("{}  {}", p["key"].as_str().unwrap_or(""), p["name"].as_str().unwrap_or("")))
                .collect();
            emit_ok(opts.json, "router projects", json!(out), Some(&lines.join("\n")))
        }
        "project" => {
            let Some(key) = args.get(1) else {
                return emit_err(opts.json, "router project", "invalid_arguments", "Use a key from router projects or all.", false, 2);
            };
            if args.len() != 2 || !is_valid_router_project_key(key) {
                return emit_err(opts.json, "router project", "invalid_arguments", "Use a key from router projects or all.", false, 2);
            }
            let normalized = if key.eq_ignore_ascii_case("all") {
                "all"
            } else {
                key.as_str()
            };
            unary("router project", "ui.router.setVisible", Some(json!({"visible": true, "projectKey": normalized})), opts).await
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

fn is_valid_router_project_key(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > 128 || raw.trim() != raw || raw.starts_with('-') {
        return false;
    }
    if raw.eq_ignore_ascii_case("all") || is_hex(raw, 64) {
        return true;
    }
    let repo = raw
        .strip_prefix("project:")
        .or_else(|| raw.strip_prefix("repo:"))
        .or_else(|| raw.strip_prefix("v6:"))
        .unwrap_or(raw);
    if repo.is_empty() || repo == "." || repo == ".." || repo.starts_with('-') {
        return false;
    }
    repo.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn merge_router_projects(dc_projects: Option<&[Value]>, verify_overview: Option<&Value>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    if let Some(projs) = dc_projects {
        for p in projs {
            let key = p.get("key").and_then(Value::as_str).map(str::trim).unwrap_or("");
            let name = p.get("name").and_then(Value::as_str).map(str::trim).unwrap_or(key);
            if key.is_empty() {
                continue;
            }
            if !seen.insert(key.to_ascii_lowercase()) {
                continue;
            }
            if !name.is_empty() {
                seen.insert(name.to_ascii_lowercase());
            }
            out.push(json!({ "key": key, "name": name }));
        }
    }
    if let Some(ov) = verify_overview {
        let mut v6_repos: Vec<String> = Vec::new();
        for section in ["slots", "active", "queued"] {
            let Some(rows) = ov.get(section).and_then(Value::as_array) else {
                continue;
            };
            for row in rows {
                let Some(branch_key) = row.get("repoBranchKey").and_then(Value::as_str) else {
                    continue;
                };
                if let Some(repo) = zgs_core::router::repo_prefix_from_branch_key(branch_key) {
                    let lower = repo.to_ascii_lowercase();
                    if seen.insert(lower) {
                        v6_repos.push(repo.to_string());
                    }
                }
            }
        }
        v6_repos.sort_by_key(|a| a.to_ascii_lowercase());
        for repo in v6_repos {
            out.push(json!({ "key": repo, "name": repo }));
        }
    }
    out
}

fn format_godot_admission_text(ov: &zgs_core::router::GodotAdmissionOverview) -> String {
    if !ov.available {
        return format!("Godot Scheduler (scope={})  idle / no active coordinator", ov.scope);
    }
    let now = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
    let mut lines = vec![format!(
        "Godot Scheduler (scope={})  running={} (gpu={} ex={} cpu={})  queued={} (gpu={} ex={} legacy={})",
        ov.scope,
        ov.active_count,
        ov.active_gpu_count,
        ov.active_exclusive_count,
        ov.active_cpu_count,
        ov.queued_count,
        ov.queued_gpu_count,
        ov.queued_exclusive_count,
        ov.legacy_waiter_count
    )];
    for a in &ov.active {
        let host = a.host.as_deref().unwrap_or("9950");
        let lane = if a.exclusive { "GPU-EX" } else if a.gpu { "GPU" } else { "CPU" };
        let proj = a.project.as_deref().unwrap_or("-");
        let dur = a
            .since_unix
            .map(|t| format!(" {:.0}s", (now - t).max(0.0)))
            .unwrap_or_default();
        lines.push(format!("  RUN  [{host}/{lane}] {}  proj={proj}  pid={}{dur}", a.mode, a.pid));
    }
    for q in &ov.queued {
        let lane = if q.exclusive { "GPU-EX" } else if q.gpu { "GPU" } else { "CPU" };
        let proj = q.project.as_deref().unwrap_or("-");
        let seq = q.seq.map(|s| format!("#{s}")).unwrap_or_else(|| "#?".into());
        let fair = match q.fair_level {
            0 => "legacy",
            1 => "fair-v1",
            2 => "fair-v2",
            _ => "fair",
        };
        let wait = q
            .since_unix
            .map(|t| format!(" wait={:.0}s", (now - t).max(0.0)))
            .unwrap_or_default();
        lines.push(format!("  WAIT {seq} [{lane}] {}  proj={proj}  pid={}  {fair}{wait}", q.mode, q.pid));
    }
    lines.join("\n")
}

fn format_verify_overview_text(payload: &Value) -> String {
    let mut lines = Vec::new();
    let src = payload["verifySource"].as_str().unwrap_or("verify");
    let running = zgs_core::router::verify_running_count(payload);
    let queued = payload["queued"].as_array().map_or(0, Vec::len);
    let blocked = zgs_core::router::verify_blocked_count(payload);
    lines.push(format!(
        "Verify Pool ({src})  running={running}  queued={queued}  historical_blocked={blocked}"
    ));
    if let Some(adm) = payload.get("computeAdmission").filter(|v| v.is_object()) {
        let engine = adm["engine"].as_str().unwrap_or("v6");
        let seq = adm["targetSeq"]
            .as_i64()
            .map(|n| format!(" #{n}"))
            .unwrap_or_default();
        let rev = adm["revision"]
            .as_str()
            .map(|s| format!(" {}", s.chars().take(7).collect::<String>()))
            .unwrap_or_default();
        let summary = adm["summaryEn"].as_str().unwrap_or("");
        if !summary.is_empty() {
            lines.push(format!("Compute ({engine}{seq}{rev}): {summary}"));
        }
    }
    if let Some(slots) = payload["slots"].as_array() {
        let active = payload["active"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        for s in slots {
            let sid = s["slotDisplayName"]
                .as_str()
                .or_else(|| s["slotId"].as_str())
                .unwrap_or("?");
            let host = s["hostLabel"]
                .as_str()
                .filter(|x| !x.is_empty())
                .map(|h| format!("[{h}] "))
                .unwrap_or_default();
            let cap = match s["canCheckin"].as_bool() {
                Some(true) => " checkin",
                Some(false) => " verify-only",
                None => "",
            };
            let rev = s["revisionLabel"]
                .as_str()
                .map(|r| format!(" {r}"))
                .unwrap_or_default();
            let state = s["state"].as_str().unwrap_or("unknown");
            let task = s["currentLease"]["activeIndex"]
                .as_u64()
                .and_then(|i| active.get(i as usize))
                .and_then(|a| a["displayName"].as_str().or_else(|| a["sourceTaskId"].as_str()))
                .map(|t| format!(" -> {t}"))
                .unwrap_or_default();
            lines.push(format!("  {host}{sid}{cap}{rev}  [{state}]{task}"));
        }
    }
    lines.join("\n")
}

async fn cmd_accounts(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "list".into());
    if matches!(sub.as_str(), "help" | "--help" | "-h") {
        let lines = vec![
            "accounts list [--provider <antigravity|copilot|grok|cursor|all>] [--offset <n>]",
            "accounts preview [--provider <id>] [--file <path>...] [--offset <n>]",
            "accounts import (--from-cockpit | --file <path>...) [--provider <id>] (--id <sel>... | --all) [--verify] [--offset <n>]",
            "accounts verify [--provider <id>] [--id <sel>...] [--offset <n>]",
            "accounts remove --id <sel>... [--provider <id>] [--offset <n>]",
            "accounts quota [--provider <all|antigravity|codex|claude|grok|copilot|cursor|deepseek|...>] (read-only quota cache including previousReset)",
            "accounts subscription list [--provider <id>]",
            "accounts subscription set --id <account-id> --until <YYYY-MM-DD|RFC3339> [--cycle none|monthly|yearly]",
            "accounts subscription clear (--id <account-id> | --all)",
            "accounts mail-sync status|configure|remove|run (see accounts mail-sync help)",
        ];
        return emit_ok(opts.json, "accounts help", json!(lines), Some(&lines.join("\n")));
    }
    if sub == "quota" {
        return cmd_accounts_quota(&args[1..], opts);
    }
    if sub == "subscription" {
        return cmd_accounts_subscription(&args[1..], opts).await;
    }
    if sub == "mail-sync" || sub == "mailsync" {
        return cmd_accounts_mail_sync(&args[1..], opts).await;
    }
    if !matches!(sub.as_str(), "list" | "preview" | "import" | "verify" | "remove") {
        return emit_err(
            opts.json,
            &format!("accounts {sub}"),
            "invalid_arguments",
            "Use accounts list|preview|import|verify|remove|quota|subscription|mail-sync.",
            false,
            2,
        );
    }

    let mut provider: Option<String> = None;
    let mut from_cockpit = false;
    let mut files = Vec::new();
    let mut ids = Vec::new();
    let mut all = false;
    let mut verify = false;
    let mut offset = 0usize;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--provider" | "--platform" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    return emit_err(opts.json, &format!("accounts {sub}"), "invalid_arguments", "Missing --provider value.", false, 2);
                };
                provider = Some(p.clone());
            }
            "--from-cockpit" => from_cockpit = true,
            "--file" => {
                i += 1;
                let Some(f) = args.get(i) else {
                    return emit_err(opts.json, &format!("accounts {sub}"), "invalid_arguments", "Missing --file value.", false, 2);
                };
                files.push(f.clone());
            }
            "--id" => {
                i += 1;
                let Some(id) = args.get(i) else {
                    return emit_err(opts.json, &format!("accounts {sub}"), "invalid_arguments", "Missing --id value.", false, 2);
                };
                ids.push(id.clone());
            }
            "--all" => all = true,
            "--verify" => verify = true,
            "--offset" => {
                i += 1;
                let Some(o) = args.get(i).and_then(|v| v.parse::<usize>().ok()) else {
                    return emit_err(opts.json, &format!("accounts {sub}"), "invalid_arguments", "Invalid --offset.", false, 2);
                };
                offset = o;
            }
            other => {
                return emit_err(opts.json, &format!("accounts {sub}"), "invalid_arguments", &format!("Unknown option: {other}"), false, 2);
            }
        }
        i += 1;
    }

    if sub == "list" && (from_cockpit || !files.is_empty() || !ids.is_empty() || all || verify) {
        return emit_err(opts.json, "accounts list", "invalid_arguments", "Unexpected option for accounts list.", false, 2);
    }
    if sub == "preview" && (!ids.is_empty() || all || verify) {
        return emit_err(opts.json, "accounts preview", "invalid_arguments", "Unexpected option for accounts preview.", false, 2);
    }
    if sub == "verify" && (from_cockpit || !files.is_empty() || all || verify) {
        return emit_err(opts.json, "accounts verify", "invalid_arguments", "Unexpected option for accounts verify.", false, 2);
    }
    if sub == "remove" && (from_cockpit || !files.is_empty() || verify) {
        return emit_err(opts.json, "accounts remove", "invalid_arguments", "Unexpected option for accounts remove.", false, 2);
    }

    if opts.profile == "desktop" {
        let ipc_timeout = if !opts.timeout_explicit && (sub == "verify" || (sub == "import" && verify)) {
            Duration::from_secs(90)
        } else {
            opts.timeout
        };
        let resp = invoke_desktop_with_timeout(
            "accounts.manage",
            Some(json!({
                "action": sub,
                "provider": provider,
                "fromCockpit": from_cockpit,
                "files": files,
                "ids": ids,
                "all": all,
                "verify": verify,
                "offset": offset,
            })),
            ipc_timeout,
        )
        .await;
        if let Some(code) = desktop_or_fallback(resp, &format!("accounts {sub}"), opts) {
            return code;
        }
    }

    let paths = AppPaths::resolve();
    match manage_provider_accounts(
        &paths,
        &sub,
        provider.as_deref(),
        from_cockpit,
        &files,
        &ids,
        all,
        verify,
        offset,
        false,
    )
    .await
    {
        Ok(res) => emit_ok(opts.json, &format!("accounts {sub}"), json!(res), None),
        Err(e) => emit_err(opts.json, &format!("accounts {sub}"), e.code, &e.message, false, api_err_exit(e.code)),
    }
}

fn normalize_quota_provider_filter(raw: &str) -> Option<Option<&'static str>> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "all" => Some(None),
        "codex" | "openai" => Some(Some("codex")),
        "antigravity" | "agy" | "gemini" => Some(Some("antigravity")),
        "claude" | "anthropic" => Some(Some("claude")),
        "grok" => Some(Some("grok")),
        "xai" => Some(Some("xai")),
        "copilot" | "github-copilot" | "github_copilot" => Some(Some("copilot")),
        "cursor" => Some(Some("cursor")),
        "deepseek" => Some(Some("deepseek")),
        "opencode" => Some(Some("opencode")),
        "openrouter" => Some(Some("openrouter")),
        _ => None,
    }
}

fn read_quota_cache_captured_at(paths: &AppPaths) -> Value {
    const MAX_CACHE_BYTES: u64 = 16 * 1024 * 1024;
    let Ok(file) = fs::File::open(paths.quota_cache_path()) else {
        return Value::Null;
    };
    if file.metadata().is_ok_and(|m| m.len() > MAX_CACHE_BYTES) {
        return Value::Null;
    }
    let mut raw = String::new();
    if file.take(MAX_CACHE_BYTES.saturating_add(1)).read_to_string(&mut raw).is_err()
        || (raw.len() as u64) > MAX_CACHE_BYTES
    {
        return Value::Null;
    }
    serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|v| v.get("capturedAt").cloned())
        .unwrap_or(Value::Null)
}

fn build_accounts_quota_payload(paths: &AppPaths, provider_filter: Option<&str>) -> (Value, String) {
    let now = chrono::Utc::now();
    let settings = AppSettings::load_checked(paths).unwrap_or_default();
    let engine = zgs_core::providers::QuotaEngine::new(paths.clone());
    let snap = engine.load_cached();
    let cache_captured_at = read_quota_cache_captured_at(paths);

    let mut cards_json = Vec::new();
    let mut text_lines = Vec::new();
    for card in snap.cards {
        if provider_filter.is_some_and(|pf| !card.provider.eq_ignore_ascii_case(pf)) {
            continue;
        }
        let card = card.with_manual_subscription(&settings, now);
        let mut windows_json = Vec::with_capacity(card.windows.len());
        let mut win_parts = Vec::with_capacity(card.windows.len());
        for w in &card.windows {
            let rem = w.remaining_percent();
            let mut w_val = serde_json::to_value(w).unwrap_or_else(|_| json!({}));
            if let Some(obj) = w_val.as_object_mut() {
                obj.insert("remainingPercent".into(), json!(rem));
                obj.insert("previousReset".into(), json!(w.previous_reset));
            }
            windows_json.push(w_val);

            let rem_txt = rem
                .map(|r| format!("{r:.1}%"))
                .unwrap_or_else(|| "n/a".into());
            let prev_txt = w
                .previous_reset
                .as_ref()
                .map(|pr| format!(" (prev {:.1}%)", pr.remaining_percent))
                .unwrap_or_default();
            win_parts.push(format!("{}: {rem_txt}{prev_txt}", w.label));
        }
        let badge = card
            .badge
            .as_deref()
            .filter(|b| !b.is_empty())
            .map(|b| format!(" [{b}]"))
            .unwrap_or_default();
        let win_summary = if win_parts.is_empty() {
            card.error.clone().unwrap_or_else(|| "no windows".into())
        } else {
            win_parts.join(" | ")
        };
        text_lines.push(format!("[{}] {}{badge}  {win_summary}", card.provider, card.label));

        let mut card_val = serde_json::to_value(&card).unwrap_or_else(|_| json!({}));
        if let Some(obj) = card_val.as_object_mut() {
            obj.insert("windows".into(), Value::Array(windows_json));
        }
        cards_json.push(card_val);
    }

    let text = if text_lines.is_empty() {
        "No cached quota cards found for this data root.".to_string()
    } else {
        text_lines.join("\n")
    };
    let payload = json!({
        "provider": provider_filter.unwrap_or("all"),
        "dataDirectory": paths.data_dir,
        "cacheCapturedAt": cache_captured_at,
        "count": cards_json.len(),
        "cards": cards_json,
    });
    (payload, text)
}

fn cmd_accounts_quota(args: &[String], opts: &CliOpts) -> i32 {
    if args
        .first()
        .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "help" | "--help" | "-h"))
    {
        let lines = vec![
            "accounts quota [--provider <all|antigravity|codex|claude|grok|copilot|cursor|deepseek|...>]",
        ];
        return emit_ok(
            opts.json,
            "accounts quota help",
            json!(lines),
            Some(&lines.join("\n")),
        );
    }

    let mut provider_filter: Option<Option<&'static str>> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--provider" | "--platform" => {
                if provider_filter.is_some() {
                    return emit_err(
                        opts.json,
                        "accounts quota",
                        "invalid_arguments",
                        "Duplicate --provider option.",
                        false,
                        2,
                    );
                }
                i += 1;
                let Some(raw) = args.get(i) else {
                    return emit_err(
                        opts.json,
                        "accounts quota",
                        "invalid_arguments",
                        "Missing --provider value.",
                        false,
                        2,
                    );
                };
                let Some(norm) = normalize_quota_provider_filter(raw) else {
                    return emit_err(
                        opts.json,
                        "accounts quota",
                        "invalid_arguments",
                        &format!("Unsupported --provider value: {raw}"),
                        false,
                        2,
                    );
                };
                provider_filter = Some(norm);
            }
            other => {
                return emit_err(
                    opts.json,
                    "accounts quota",
                    "invalid_arguments",
                    &format!("Unknown option: {other}"),
                    false,
                    2,
                );
            }
        }
        i += 1;
    }

    let paths = AppPaths::resolve();
    let (payload, text) = build_accounts_quota_payload(&paths, provider_filter.flatten());
    emit_ok(opts.json, "accounts quota", payload, Some(&text))
}

async fn cmd_accounts_subscription(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "list".into());
    if matches!(sub.as_str(), "help" | "--help" | "-h") {
        let lines = vec![
            "accounts subscription list [--provider <id>]",
            "accounts subscription set --id <account-id> --until <YYYY-MM-DD|RFC3339> [--cycle none|monthly|yearly]",
            "accounts subscription clear (--id <account-id> | --all)",
        ];
        return emit_ok(
            opts.json,
            "accounts subscription help",
            json!(lines),
            Some(&lines.join("\n")),
        );
    }
    let cmd_name = format!("accounts subscription {sub}");
    if !matches!(sub.as_str(), "list" | "set" | "clear") {
        return emit_err(
            opts.json,
            &cmd_name,
            "invalid_arguments",
            "Use accounts subscription list|set|clear.",
            false,
            2,
        );
    }

    let mut id: Option<String> = None;
    let mut until: Option<String> = None;
    let mut cycle: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut all = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--id" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "Missing --id value.", false, 2);
                };
                id = Some(v.clone());
            }
            "--until" | "--date" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "Missing --until value.", false, 2);
                };
                until = Some(v.clone());
            }
            "--cycle" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "Missing --cycle value.", false, 2);
                };
                cycle = Some(v.clone());
            }
            "--provider" | "--platform" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "Missing --provider value.", false, 2);
                };
                provider = Some(v.clone());
            }
            "--all" => all = true,
            other => {
                return emit_err(opts.json, &cmd_name, "invalid_arguments", &format!("Unknown option: {other}"), false, 2);
            }
        }
        i += 1;
    }

    if sub == "list" && (id.is_some() || until.is_some() || cycle.is_some() || all) {
        return emit_err(opts.json, &cmd_name, "invalid_arguments", "Unexpected option for accounts subscription list.", false, 2);
    }
    if sub == "set" && (all || provider.is_some() || id.is_none() || until.is_none()) {
        return emit_err(opts.json, &cmd_name, "invalid_arguments", "accounts subscription set requires --id and --until.", false, 2);
    }
    if sub == "clear" && (until.is_some() || cycle.is_some() || provider.is_some() || (id.is_none() && !all) || (id.is_some() && all)) {
        return emit_err(opts.json, &cmd_name, "invalid_arguments", "accounts subscription clear requires either --id or --all.", false, 2);
    }

    if opts.profile == "desktop" {
        let resp = invoke_desktop(
            "accounts.subscription",
            Some(json!({
                "action": sub,
                "id": id,
                "until": until,
                "cycle": cycle,
                "provider": provider,
                "all": all,
            })),
            opts,
        )
        .await;
        if let Some(code) = desktop_or_fallback(resp, &cmd_name, opts) {
            return code;
        }
    }

    let paths = AppPaths::resolve();
    let mut settings = match AppSettings::load_checked(&paths) {
        Ok(s) => s,
        Err(e) => {
            return emit_err(opts.json, &cmd_name, "settings_unavailable", &e.to_string(), false, 4);
        }
    };
    let now = chrono::Utc::now();
    match apply_account_subscription_settings(
        &paths,
        &mut settings,
        &sub,
        id.as_deref(),
        until.as_deref(),
        cycle.as_deref(),
        all,
        provider.as_deref(),
        now,
    ) {
        Ok((mutated, result)) => {
            if mutated
                && let Err(e) = settings.save(&paths)
            {
                return emit_err(opts.json, &cmd_name, "settings_unavailable", &e.to_string(), false, 4);
            }
            emit_ok(opts.json, &cmd_name, result, None)
        }
        Err(e) => emit_err(opts.json, &cmd_name, e.code, &e.message, false, api_err_exit(e.code)),
    }
}

fn validate_mail_sync_flag(sub: &str, flag: &str) -> Result<(), String> {
    let allowed: &[&str] = match flag {
        "--id" => &["configure", "remove"],
        "--email"
        | "--password-stdin"
        | "--password-env"
        | "--host"
        | "--port"
        | "--mailbox"
        | "--proxy"
        | "--interval-minutes"
        | "--poll-minutes"
        | "--enable"
        | "--disable" => &["configure"],
        "--all" => &["remove"],
        "--dry-run" | "--force" | "--lookback-days" | "--fixture" | "--fixture-email" => &["run"],
        _ => return Err(format!("Unknown option: {flag}")),
    };
    if allowed.contains(&sub) {
        Ok(())
    } else {
        Err(format!("Option {flag} is not valid for accounts mail-sync {sub}."))
    }
}

async fn cmd_accounts_mail_sync(args: &[String], opts: &CliOpts) -> i32 {
    use std::io::Read;
    use zgs_core::mail_sync::{
        DEFAULT_LOOKBACK_DAYS, MailSyncConfigureInput, configure_mail_sync_account,
        mail_sync_status_json, remove_mail_sync_accounts, run_mail_sync,
        run_mail_sync_from_fixture,
    };

    let sub = args
        .first()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "status".into());
    if matches!(sub.as_str(), "help" | "--help" | "-h") {
        let lines = vec![
            "accounts mail-sync status",
            "accounts mail-sync configure [--id <imap-id>] [--email <addr>] [--password-stdin | --password-env <VAR>] [--host <imap-host>] [--port <993>] [--mailbox <auto|INBOX|...>] [--proxy <auto|direct|http://host:port>] [--interval-minutes <15-1440>] [--enable | --disable]",
            "accounts mail-sync remove (--id <imap-id> | --all)",
            "accounts mail-sync run [--dry-run] [--force] [--lookback-days <1-365>] [--fixture <dir>] [--fixture-email <addr>]",
        ];
        return emit_ok(
            opts.json,
            "accounts mail-sync help",
            json!(lines),
            Some(&lines.join("\n")),
        );
    }
    let cmd_name = format!("accounts mail-sync {sub}");
    if !matches!(sub.as_str(), "status" | "configure" | "remove" | "run") {
        return emit_err(
            opts.json,
            &cmd_name,
            "invalid_arguments",
            "Use accounts mail-sync status|configure|remove|run.",
            false,
            2,
        );
    }

    let mut id: Option<String> = None;
    let mut email: Option<String> = None;
    let mut password: Option<String> = None;
    let mut password_stdin = false;
    let mut password_env = false;
    let mut host: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut mailbox: Option<String> = None;
    let mut proxy: Option<String> = None;
    let mut enable_flag = false;
    let mut disable_flag = false;
    let mut poll_minutes: Option<i64> = None;
    let mut all = false;
    let mut dry_run = false;
    let mut force = false;
    let mut lookback_days = DEFAULT_LOOKBACK_DAYS;
    let mut fixture: Option<String> = None;
    let mut fixture_email: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        let flag = args[i].as_str();
        if let Err(msg) = validate_mail_sync_flag(&sub, flag) {
            return emit_err(opts.json, &cmd_name, "invalid_arguments", &msg, false, 2);
        }
        match flag {
            "--id" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "Missing --id value.", false, 2);
                };
                id = Some(v.clone());
            }
            "--email" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "Missing --email value.", false, 2);
                };
                email = Some(v.clone());
            }
            "--password-stdin" => {
                if password_stdin || password_env {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "Specify only one password source (--password-stdin or --password-env).", false, 2);
                }
                password_stdin = true;
            }
            "--password-env" => {
                if password_stdin || password_env {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "Specify only one password source (--password-stdin or --password-env).", false, 2);
                }
                i += 1;
                let Some(var) = args.get(i) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "Missing --password-env value.", false, 2);
                };
                let Ok(val) = std::env::var(var) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", &format!("Environment variable '{var}' is not set."), false, 2);
                };
                password = Some(val);
                password_env = true;
            }
            "--host" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "Missing --host value.", false, 2);
                };
                host = Some(v.clone());
            }
            "--port" => {
                i += 1;
                let Some(p) = args.get(i).and_then(|v| v.parse::<u16>().ok()).filter(|&p| p > 0) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "Invalid --port (expected 1..65535).", false, 2);
                };
                port = Some(p);
            }
            "--mailbox" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "Missing --mailbox value.", false, 2);
                };
                mailbox = Some(v.clone());
            }
            "--proxy" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "Missing --proxy value.", false, 2);
                };
                proxy = Some(v.clone());
            }
            "--interval-minutes" | "--poll-minutes" => {
                i += 1;
                let Some(m) = args.get(i).and_then(|v| v.parse::<i64>().ok()).filter(|m| (15..=1440).contains(m)) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "--interval-minutes must be 15..1440.", false, 2);
                };
                poll_minutes = Some(m);
            }
            "--enable" => enable_flag = true,
            "--disable" => disable_flag = true,
            "--all" => all = true,
            "--dry-run" => dry_run = true,
            "--force" => force = true,
            "--lookback-days" => {
                i += 1;
                let Some(d) = args.get(i).and_then(|v| v.parse::<i64>().ok()).filter(|d| (1..=365).contains(d)) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "--lookback-days must be 1..365.", false, 2);
                };
                lookback_days = d;
            }
            "--fixture" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "Missing --fixture directory.", false, 2);
                };
                fixture = Some(v.clone());
            }
            "--fixture-email" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return emit_err(opts.json, &cmd_name, "invalid_arguments", "Missing --fixture-email value.", false, 2);
                };
                fixture_email = Some(v.clone());
            }
            _ => unreachable!(),
        }
        i += 1;
    }

    if enable_flag && disable_flag {
        return emit_err(opts.json, &cmd_name, "invalid_arguments", "Cannot combine --enable and --disable.", false, 2);
    }
    let enabled = if enable_flag {
        Some(true)
    } else if disable_flag {
        Some(false)
    } else {
        None
    };
    if sub == "remove" && ((id.is_none() && !all) || (id.is_some() && all)) {
        return emit_err(opts.json, &cmd_name, "invalid_arguments", "accounts mail-sync remove requires either --id or --all.", false, 2);
    }
    if password_stdin {
        let mut buf = String::new();
        if let Err(e) = std::io::stdin().read_to_string(&mut buf) {
            return emit_err(opts.json, &cmd_name, "invalid_arguments", &format!("Failed reading password from stdin: {e}"), false, 2);
        }
        password = Some(buf.trim_end_matches(&['\r', '\n'][..]).to_string());
    }

    if opts.profile == "desktop" {
        let ipc_timeout = if !opts.timeout_explicit && sub == "run" {
            Duration::from_secs(90)
        } else {
            opts.timeout
        };
        let resp = invoke_desktop_with_timeout(
            "accounts.mailSync",
            Some(json!({
                "action": sub,
                "id": id,
                "email": email,
                "password": password,
                "host": host,
                "port": port,
                "mailbox": mailbox,
                "proxy": proxy,
                "enabled": enabled,
                "pollMinutes": poll_minutes,
                "all": all,
                "dryRun": dry_run,
                "force": force,
                "lookbackDays": lookback_days,
                "fixture": fixture,
                "fixtureEmail": fixture_email,
            })),
            ipc_timeout,
        )
        .await;
        if let Some(code) = desktop_or_fallback(resp, &cmd_name, opts) {
            return code;
        }
    }

    let paths = AppPaths::resolve();
    let mut settings = match AppSettings::load_checked(&paths) {
        Ok(s) => s,
        Err(e) => {
            return emit_err(opts.json, &cmd_name, "settings_unavailable", &e.to_string(), false, 4);
        }
    };
    let now = chrono::Utc::now();

    match sub.as_str() {
        "status" => emit_ok(opts.json, &cmd_name, mail_sync_status_json(&paths, &settings), None),
        "configure" => {
            let touch_vault = id.is_some()
                || email.is_some()
                || password.is_some()
                || host.is_some()
                || port.is_some()
                || mailbox.is_some()
                || proxy.is_some();
            let account_summary = if touch_vault {
                match configure_mail_sync_account(
                    &paths,
                    MailSyncConfigureInput {
                        id,
                        email,
                        password,
                        host,
                        port,
                        mailbox,
                        proxy,
                        account_enabled: None,
                    },
                    now,
                ) {
                    Ok(sum) => Some(sum),
                    Err(e) => {
                        return emit_err(opts.json, &cmd_name, e.code, &e.message, false, api_err_exit(e.code));
                    }
                }
            } else {
                None
            };
            let mut settings_mutated = false;
            if let Some(en) = enabled.or_else(|| account_summary.as_ref().map(|_| true))
                && settings.mail_sync_enabled != en
            {
                settings.mail_sync_enabled = en;
                settings_mutated = true;
            }
            if let Some(mins) = poll_minutes {
                let m = mins as i32;
                if settings.mail_sync_poll_minutes != m {
                    settings.mail_sync_poll_minutes = m;
                    settings_mutated = true;
                }
            }
            if settings_mutated
                && let Err(e) = settings.save(&paths)
            {
                return emit_err(opts.json, &cmd_name, "settings_unavailable", &e.to_string(), false, 4);
            }
            let status = mail_sync_status_json(&paths, &settings);
            emit_ok(
                opts.json,
                &cmd_name,
                json!({
                    "action": "configure",
                    "account": account_summary,
                    "status": status,
                }),
                None,
            )
        }
        "remove" => match remove_mail_sync_accounts(&paths, id.as_deref(), all) {
            Ok((removed, remaining)) => {
                if remaining == 0 && settings.mail_sync_enabled {
                    settings.mail_sync_enabled = false;
                    if let Err(e) = settings.save(&paths) {
                        return emit_err(opts.json, &cmd_name, "settings_unavailable", &e.to_string(), false, 4);
                    }
                }
                emit_ok(
                    opts.json,
                    &cmd_name,
                    json!({
                        "action": "remove",
                        "removed": removed,
                        "remaining": remaining,
                    }),
                    None,
                )
            }
            Err(e) => emit_err(opts.json, &cmd_name, e.code, &e.message, false, api_err_exit(e.code)),
        },
        "run" => {
            let outcome = if let Some(ref fdir) = fixture {
                run_mail_sync_from_fixture(
                    &paths,
                    &mut settings,
                    std::path::Path::new(fdir),
                    fixture_email.as_deref(),
                    dry_run,
                    force,
                    now,
                )
            } else {
                run_mail_sync(&paths, &mut settings, dry_run, force, lookback_days, now).await
            };
            match outcome {
                Ok((mutated, report)) => {
                    if mutated
                        && !dry_run
                        && let Err(e) = settings.save(&paths)
                    {
                        return emit_err(opts.json, &cmd_name, "settings_unavailable", &e.to_string(), false, 4);
                    }
                    emit_ok(opts.json, &cmd_name, json!(report), None)
                }
                Err(e) => emit_err(opts.json, &cmd_name, e.code, &e.message, false, api_err_exit(e.code)),
            }
        }
        _ => unreachable!(),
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
            "codex-accounts quota [--offset <n>] (includes previousReset, accountTodayTokens, 100% token/USD estimates, per-model pure-bucket averages, and same-plan baselines when recorded)",
            "codex-accounts strategy (recommended Codex account usage order)",
            "codex-accounts tiers [--set <free,plus,pro,other|all|none>]",
            "codex-accounts open",
        ];
        return emit_ok(opts.json, "codex-accounts help", json!(lines), Some(&lines.join("\n")));
    }
    if sub == "open" {
        if args.len() > 1 {
            return emit_err(opts.json, "codex-accounts open", "invalid_arguments", "codex-accounts open takes no arguments.", false, 2);
        }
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
        if args.len() > 1 {
            return emit_err(opts.json, "codex-accounts strategy", "invalid_arguments", "codex-accounts strategy takes no arguments.", false, 2);
        }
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

    if !matches!(sub.as_str(), "list" | "preview" | "import" | "sync" | "remove" | "quota") {
        return emit_err(
            opts.json,
            &format!("codex-accounts {sub}"),
            "invalid_arguments",
            "Use codex-accounts list|preview|import|sync|remove|quota|strategy|tiers|open.",
            false,
            2,
        );
    }

    let mut files = Vec::new();
    let mut ids = Vec::new();
    let mut all = false;
    let mut offset = 0usize;
    let mut offset_set = false;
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
                offset_set = true;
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
    if sub == "preview" && (!ids.is_empty() || all) {
        return emit_err(opts.json, "codex-accounts preview", "invalid_arguments", "Unexpected option for codex-accounts preview.", false, 2);
    }
    if sub == "remove" && (!files.is_empty() || all || offset_set) {
        return emit_err(opts.json, "codex-accounts remove", "invalid_arguments", "Unexpected option for codex-accounts remove.", false, 2);
    }
    if sub == "sync" && (!files.is_empty() || (all && !ids.is_empty())) {
        return emit_err(opts.json, "codex-accounts sync", "invalid_arguments", "Unexpected option for codex-accounts sync.", false, 2);
    }
    if sub == "import" && all && !ids.is_empty() {
        return emit_err(opts.json, "codex-accounts import", "invalid_arguments", "Cannot combine --all and --id for codex-accounts import.", false, 2);
    }

    if opts.profile == "desktop" {
        let resp = invoke_desktop(
            "codex.accounts.manage",
            Some(json!({"action": sub, "files": files, "ids": ids, "all": all, "offset": offset})),
            opts,
        )
        .await;
        if let Some(code) = desktop_or_fallback(resp, &format!("codex-accounts {sub}"), opts) {
            return code;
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
    if sub == "sync" && args.len() > 1 {
        return emit_err(opts.json, "cockpit-accounts sync", "invalid_arguments", "cockpit-accounts sync takes no arguments.", false, 2);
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
        let ipc_timeout = if !opts.timeout_explicit {
            Duration::from_secs(90)
        } else {
            opts.timeout
        };
        let resp = invoke_desktop_with_timeout(
            "cockpit.accounts.manage",
            Some(json!({"action": "sync"})),
            ipc_timeout,
        )
        .await;
        if let Some(code) = desktop_or_fallback(resp, "cockpit-accounts sync", opts) {
            return code;
        }
    }
    match sync_cockpit_accounts(&paths).await {
        Ok(res) => emit_ok(opts.json, "cockpit-accounts sync", res, None),
        Err(e) => emit_err(opts.json, "cockpit-accounts sync", e.code, &e.message, false, 4),
    }
}

async fn cmd_codex_usage(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    if matches!(sub.as_str(), "help" | "--help" | "-h") {
        let cmds = vec![
            "codex-usage summary",
            "codex-usage export --output <new.csv> [--range retained|today|1d|7d|30d|all] [--sort recent|date|tokens|name|state|started|input|output|cache|cache-hit|cost|speed|first] [--ascending] [--model <model>] [--project <name>] [--search <text>]",
        ];
        return emit_ok(opts.json, "codex-usage help", json!({ "title": "Codex Usage", "commands": cmds }), Some(&cmds.join("\n")));
    }
    if sub == "summary" {
        if args.len() > 1 {
            return emit_err(opts.json, "codex-usage summary", "invalid_arguments", "codex-usage summary takes no arguments.", false, 2);
        }
        let paths = AppPaths::resolve();
        let ledger = zgs_core::ledger::UnifiedTokenLedger::new(paths.clone());
        let summary = ledger.summary();
        let mut scanner = zgs_core::scanner::UnifiedConversationScanner::new();
        let scan = scanner.refresh_enabled(
            &paths,
            chrono::Utc::now(),
            AppSettings::load_checked(&paths).unwrap_or_default().usage_sources(),
        );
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
    let mut seen_flags: HashSet<&str> = HashSet::new();
    let mut i = 1;
    while i < args.len() {
        let key = args[i].as_str();
        if !matches!(
            key,
            "--output" | "--range" | "--model" | "--project" | "--search" | "--sort" | "--ascending"
        ) {
            return emit_err(opts.json, "codex-usage export", "invalid_arguments", &format!("Unknown option: {key}"), false, 2);
        }
        if !seen_flags.insert(key) {
            return emit_err(
                opts.json,
                "codex-usage export",
                "invalid_arguments",
                "Repeated export option.",
                false,
                2,
            );
        }
        if key == "--ascending" {
            ascending = true;
            i += 1;
            continue;
        }
        let Some(val) = args.get(i + 1).filter(|v| !v.trim().is_empty()) else {
            return emit_err(
                opts.json,
                "codex-usage export",
                "invalid_arguments",
                "Missing export option value.",
                false,
                2,
            );
        };
        if matches!(key, "--range" | "--sort") && val.starts_with("--") {
            return emit_err(
                opts.json,
                "codex-usage export",
                "invalid_arguments",
                "Missing export option value.",
                false,
                2,
            );
        }
        match key {
            "--output" => out_path = Some(val.clone()),
            "--range" => range = val.to_ascii_lowercase(),
            "--model" => model_f = Some(val.to_ascii_lowercase()),
            "--project" => project_f = Some(val.to_ascii_lowercase()),
            "--search" => search_f = Some(val.to_ascii_lowercase()),
            "--sort" => sort_by = val.to_ascii_lowercase(),
            _ => {}
        }
        i += 2;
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
    let Some(query) = zgs_core::history::Query::new(&range, &sort_by, ascending, model_f, project_f, search_f)
    else {
        return emit_err(
            opts.json,
            "codex-usage export",
            "invalid_arguments",
            "Unknown export range or sort column.",
            false,
            2,
        );
    };
    let paths = AppPaths::resolve();
    let settings = match AppSettings::load_checked(&paths) {
        Ok(s) => s,
        Err(e) => {
            return emit_err(opts.json, "codex-usage export", "settings_unavailable", &e.to_string(), false, 4);
        }
    };
    if !settings.usage_sources()[0] {
        return emit_err(
            opts.json,
            "codex-usage export",
            "data_unavailable",
            "Local usage disabled.",
            false,
            4,
        );
    }
    let now = chrono::Utc::now();
    let result = query.export(zgs_core::scanner::UnifiedConversationScanner::codex_history(&paths, now), now);
    if let Err(e) = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&out_path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, result.csv.as_bytes()))
    {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            return emit_err(
                opts.json,
                "codex-usage export",
                "file_exists",
                &format!("Refusing to overwrite existing file: {out_path}"),
                false,
                2,
            );
        }
        return emit_err(opts.json, "codex-usage export", "io_error", &e.to_string(), false, 4);
    }
    emit_ok(
        opts.json,
        "codex-usage export",
        json!({"output": out_path, "rows": result.rows,"scope":"codex","range":range,"sort":sort_by,"retention":"latest-turn-per-session","unpricedRows":result.unpriced}),
        None,
    )
}

async fn cmd_reset_forecast(args: &[String], opts: &CliOpts) -> i32 {
    let sub = args
        .first()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "status".into());
    let rest: &[String] = if args.len() > 1 { &args[1..] } else { &[] };
    match sub.as_str() {
        "help" | "-h" | "--help" => emit_ok(
            opts.json,
            "reset-forecast help",
            json!({
                "commands": [
                    "reset-forecast status",
                    "reset-forecast refresh",
                    "reset-forecast config [--mode auto|custom|public|off] [--url <https-url|none>] [--poll-minutes <1-60>] [--alerts on|off] [--enable|--disable]"
                ]
            }),
            Some(
                "reset-forecast status|refresh|config\n  config options:\n    --mode auto|custom|public|off\n    --url <https-url|http://127.0.0.1:...|none>\n    --poll-minutes <1-60>\n    --alerts on|off\n    --enable | --disable",
            ),
        ),
        "status" => {
            if !rest.is_empty() {
                return emit_err(
                    opts.json,
                    "reset-forecast status",
                    "invalid_arguments",
                    "reset-forecast status takes no arguments.",
                    false,
                    2,
                );
            }
            if opts.profile != "headless" {
                let resp = invoke_desktop("resetForecast.get", None, opts).await;
                if let Some(code) = desktop_or_fallback(resp, "reset-forecast status", opts) {
                    return code;
                }
            }
            let paths = AppPaths::resolve();
            let settings = match AppSettings::load_checked(&paths) {
                Ok(s) => s,
                Err(e) => {
                    return emit_err(
                        opts.json,
                        "reset-forecast status",
                        "settings_unavailable",
                        &e.to_string(),
                        false,
                        4,
                    );
                }
            };
            let snap = load_cached_reset_forecast(&paths, &settings);
            emit_ok(
                opts.json,
                "reset-forecast status",
                json!({
                    "enabled": settings.is_reset_forecast_enabled(),
                    "moduleEnabled": settings.is_module_enabled(MODULE_RESET_FORECAST, false),
                    "mode": settings.reset_forecast_mode,
                    "feedUrl": settings.reset_forecast_feed_url,
                    "pollMinutes": settings.reset_forecast_poll_minutes,
                    "alerts": settings.reset_forecast_alerts,
                    "snapshot": snap,
                }),
                None,
            )
        }
        "refresh" => {
            if !rest.is_empty() {
                return emit_err(
                    opts.json,
                    "reset-forecast refresh",
                    "invalid_arguments",
                    "reset-forecast refresh takes no arguments.",
                    false,
                    2,
                );
            }
            if opts.profile != "headless" {
                let eff_timeout = if opts.timeout_explicit {
                    opts.timeout
                } else {
                    opts.timeout.max(Duration::from_secs(20))
                };
                let resp = invoke_desktop_with_timeout("resetForecast.refresh", None, eff_timeout).await;
                if let Some(code) = desktop_or_fallback(resp, "reset-forecast refresh", opts) {
                    return code;
                }
            }
            let paths = AppPaths::resolve();
            let settings = match AppSettings::load_checked(&paths) {
                Ok(s) => s,
                Err(e) => {
                    return emit_err(
                        opts.json,
                        "reset-forecast refresh",
                        "settings_unavailable",
                        &e.to_string(),
                        false,
                        4,
                    );
                }
            };
            let zh = settings.locale.to_ascii_lowercase().starts_with("zh");
            let (snap, _) = refresh_reset_forecast(&paths, &settings, zh).await;
            emit_ok(
                opts.json,
                "reset-forecast refresh",
                json!({
                    "enabled": settings.is_reset_forecast_enabled(),
                    "mode": settings.reset_forecast_mode,
                    "feedUrl": settings.reset_forecast_feed_url,
                    "pollMinutes": settings.reset_forecast_poll_minutes,
                    "alerts": settings.reset_forecast_alerts,
                    "snapshot": snap,
                }),
                None,
            )
        }
        "config" => {
            let mut enabled: Option<bool> = None;
            let mut mode: Option<String> = None;
            let mut feed_url: Option<String> = None;
            let mut poll_minutes: Option<i64> = None;
            let mut alerts: Option<bool> = None;
            let mut i = 0usize;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--enable" => enabled = Some(true),
                    "--disable" => enabled = Some(false),
                    "--mode" => {
                        i += 1;
                        let Some(raw) = rest.get(i) else {
                            return emit_err(opts.json, "reset-forecast config", "invalid_arguments", "Missing value for --mode.", false, 2);
                        };
                        let Some(norm) = normalize_reset_forecast_mode(raw) else {
                            return emit_err(opts.json, "reset-forecast config", "invalid_arguments", "Expected --mode auto|custom|public|off.", false, 2);
                        };
                        mode = Some(norm.to_string());
                    }
                    "--url" => {
                        i += 1;
                        let Some(raw) = rest.get(i) else {
                            return emit_err(opts.json, "reset-forecast config", "invalid_arguments", "Missing value for --url.", false, 2);
                        };
                        let val = if raw.eq_ignore_ascii_case("none") || raw.eq_ignore_ascii_case("clear") {
                            String::new()
                        } else {
                            match validate_reset_forecast_url(raw) {
                                Ok(v) => v,
                                Err(e) => return emit_err(opts.json, "reset-forecast config", "invalid_arguments", e, false, 2),
                            }
                        };
                        feed_url = Some(val);
                    }
                    "--poll-minutes" => {
                        i += 1;
                        let Some(n) = rest.get(i).and_then(|v| v.parse::<i64>().ok()) else {
                            return emit_err(opts.json, "reset-forecast config", "invalid_arguments", "Expected integer 1..60 for --poll-minutes.", false, 2);
                        };
                        if !(1..=60).contains(&n) {
                            return emit_err(opts.json, "reset-forecast config", "invalid_arguments", "--poll-minutes must be between 1 and 60.", false, 2);
                        }
                        poll_minutes = Some(n);
                    }
                    "--alerts" => {
                        i += 1;
                        let Some(raw) = rest.get(i) else {
                            return emit_err(opts.json, "reset-forecast config", "invalid_arguments", "Missing value for --alerts.", false, 2);
                        };
                        alerts = match raw.to_ascii_lowercase().as_str() {
                            "on" | "true" | "1" => Some(true),
                            "off" | "false" | "0" => Some(false),
                            _ => return emit_err(opts.json, "reset-forecast config", "invalid_arguments", "Expected --alerts on|off.", false, 2),
                        };
                    }
                    other => {
                        return emit_err(
                            opts.json,
                            "reset-forecast config",
                            "invalid_arguments",
                            &format!("Unknown option for reset-forecast config: {other}"),
                            false,
                            2,
                        );
                    }
                }
                i += 1;
            }
            if enabled.is_none() && mode.is_none() && feed_url.is_none() && poll_minutes.is_none() && alerts.is_none() {
                // Read-only view of current config
                let paths = AppPaths::resolve();
                let settings = match AppSettings::load_checked(&paths) {
                    Ok(s) => s,
                    Err(e) => return emit_err(opts.json, "reset-forecast config", "settings_unavailable", &e.to_string(), false, 4),
                };
                return emit_ok(
                    opts.json,
                    "reset-forecast config",
                    json!({
                        "enabled": settings.is_reset_forecast_enabled(),
                        "moduleEnabled": settings.is_module_enabled(MODULE_RESET_FORECAST, false),
                        "mode": settings.reset_forecast_mode,
                        "feedUrl": settings.reset_forecast_feed_url,
                        "pollMinutes": settings.reset_forecast_poll_minutes,
                        "alerts": settings.reset_forecast_alerts,
                    }),
                    None,
                );
            }

            let mut payload = serde_json::Map::new();
            if let Some(v) = enabled { payload.insert("enabled".into(), json!(v)); }
            if let Some(v) = &mode { payload.insert("mode".into(), json!(v)); }
            if let Some(v) = &feed_url { payload.insert("feedUrl".into(), json!(v)); }
            if let Some(v) = poll_minutes { payload.insert("pollMinutes".into(), json!(v)); }
            if let Some(v) = alerts { payload.insert("alerts".into(), json!(v)); }

            if opts.profile != "headless" {
                let resp = invoke_desktop("resetForecast.configure", Some(Value::Object(payload)), opts).await;
                if let Some(code) = desktop_or_fallback(resp, "reset-forecast config", opts) {
                    return code;
                }
            }
            let paths = AppPaths::resolve();
            let mut settings = match AppSettings::load_checked(&paths) {
                Ok(s) => s,
                Err(e) => return emit_err(opts.json, "reset-forecast config", "settings_unavailable", &e.to_string(), false, 4),
            };
            if let Some(v) = enabled { settings.set_module_enabled(MODULE_RESET_FORECAST, v); }
            if let Some(v) = mode { settings.reset_forecast_mode = v; }
            if let Some(v) = feed_url { settings.reset_forecast_feed_url = v; }
            if let Some(v) = poll_minutes { settings.reset_forecast_poll_minutes = v as i32; }
            if let Some(v) = alerts { settings.reset_forecast_alerts = v; }
            let saved = match settings.save_merged(&paths) {
                Ok(s) => s,
                Err(e) => return emit_err(opts.json, "reset-forecast config", "settings_unavailable", &e.to_string(), false, 4),
            };
            emit_ok(
                opts.json,
                "reset-forecast config",
                json!({
                    "enabled": saved.is_reset_forecast_enabled(),
                    "moduleEnabled": saved.is_module_enabled(MODULE_RESET_FORECAST, false),
                    "mode": saved.reset_forecast_mode,
                    "feedUrl": saved.reset_forecast_feed_url,
                    "pollMinutes": saved.reset_forecast_poll_minutes,
                    "alerts": saved.reset_forecast_alerts,
                }),
                None,
            )
        }
        other => emit_err(
            opts.json,
            "reset-forecast",
            "invalid_arguments",
            &format!("Unknown reset-forecast subcommand: {other}. Expected status|refresh|config|help."),
            false,
            2,
        ),
    }
}

fn file_sha256(path: &str) -> Option<String> {
    const MAX_EXE_BYTES: u64 = 256 * 1024 * 1024;
    let file = fs::File::open(path).ok()?;
    if file.metadata().is_ok_and(|m| m.len() > MAX_EXE_BYTES) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_EXE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if (bytes.len() as u64) > MAX_EXE_BYTES {
        return None;
    }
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
            let n = (len as usize).min(buf.len());
            Some(String::from_utf16_lossy(&buf[..n]))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_global_stops_at_double_dash_and_validates_timeout_range() {
        let opts = parse_global(
            ["--json", "--timeout", "15", "codex-usage", "export", "--", "--search", "--json"]
                .into_iter()
                .map(String::from)
                .collect(),
        )
        .unwrap();
        assert!(opts.json);
        assert_eq!(opts.timeout, Duration::from_secs(15));
        assert_eq!(
            opts.args,
            vec!["codex-usage", "export", "--search", "--json"]
        );

        assert!(parse_global(vec!["--timeout".into(), "0".into()]).is_err());
        assert_eq!(
            parse_global(vec!["--timeout".into(), "0".into(), "help".into(), "--json".into()])
                .err()
                .map(|(_, as_json)| as_json),
            Some(true)
        );
        assert!(parse_global(vec!["--timeout".into(), "121".into()]).is_err());
    }

    #[test]
    fn parse_mini_move_rejects_invalid_revisions_and_unknown_flags() {
        assert_eq!(
            parse_mini_move_args(&["move".into(), "rate".into(), "router".into(), "--expected-ui-revision".into(), "3".into()]).unwrap(),
            ("rate".into(), Some("router".into()), 3)
        );
        assert!(parse_mini_move_args(&["move".into(), "rate".into(), "--expected-ui-revision".into(), "abc".into()]).is_err());
        assert!(parse_mini_move_args(&["move".into(), "rate".into(), "--expected-ui-revision".into(), "0".into()]).is_err());
        assert!(parse_mini_move_args(&["move".into(), "rate".into(), "--unknown".into()]).is_err());
        assert!(parse_mini_move_args(&["move".into(), "rate".into(), "a".into(), "b".into()]).is_err());
    }

    #[test]
    fn parse_mini_preview_args_handles_valid_and_invalid_inputs_without_panicking() {
        assert_eq!(parse_mini_preview_args(&[]), Some(json!({"action": "status"})));
        assert_eq!(
            parse_mini_preview_args(&["pin".into(), "quota".into(), "2".into()]),
            Some(json!({"action": "pin", "view": "quota", "account": 2}))
        );
        assert_eq!(
            parse_mini_preview_args(&["hover".into(), "120".into(), "80".into()]),
            Some(json!({"action": "hover", "x": 120, "y": 80}))
        );
        assert_eq!(
            parse_mini_preview_args(&["click".into(), "-1".into(), "213".into()]),
            Some(json!({"action": "click", "x": -1, "y": 213}))
        );
        assert_eq!(
            parse_mini_preview_args(&["scroll".into(), "-2".into()]),
            Some(json!({"action": "scroll", "rows": -2}))
        );
        assert_eq!(
            parse_mini_preview_args(&["hover".into(), "abc".into(), "10".into()]),
            None
        );
        assert_eq!(
            parse_mini_preview_args(&["click".into(), "10".into(), "bad".into()]),
            None
        );
        assert_eq!(
            parse_mini_preview_args(&["scroll".into(), "nope".into()]),
            None
        );
        assert_eq!(
            parse_mini_preview_args(&["pin".into(), "quota".into(), "not-a-num".into()]),
            None
        );
        assert_eq!(
            parse_mini_preview_args(&["pin".into(), "quota".into(), "-1".into()]),
            None
        );
        assert_eq!(
            parse_mini_preview_args(&["pin".into(), "quota".into(), "99999999999999999999999999".into()]),
            None
        );
    }

    #[test]
    fn parse_strict_provider_csv_rejects_invalid_and_empty_tokens() {
        assert_eq!(
            parse_strict_provider_csv("grok, codex, antigravity").unwrap(),
            vec!["grok", "codex", "agy"]
        );
        assert!(parse_strict_provider_csv("codex,bogus").is_err());
        assert!(parse_strict_provider_csv("codex,,agy").is_err());
        assert!(parse_strict_provider_csv("codex,").is_err());
    }

    #[test]
    fn router_project_key_and_merge_support_v6_repos_and_64_hex() {
        assert!(is_valid_router_project_key("all"));
        assert!(is_valid_router_project_key("ALL"));
        assert!(is_valid_router_project_key(&"a".repeat(64)));
        assert!(is_valid_router_project_key("ZGSProject_5"));
        assert!(is_valid_router_project_key("POB_Tools"));
        assert!(is_valid_router_project_key("zeroengine"));
        assert!(is_valid_router_project_key("project:POB"));
        assert!(is_valid_router_project_key("repo:ZGSProject_5"));
        assert!(is_valid_router_project_key("v6:my-repo.v2"));

        assert!(!is_valid_router_project_key(""));
        assert!(!is_valid_router_project_key("--flag"));
        assert!(!is_valid_router_project_key(".."));
        assert!(!is_valid_router_project_key("a/b"));
        assert!(!is_valid_router_project_key("foo bar"));
        assert!(!is_valid_router_project_key("project:../escape"));

        let dc = vec![json!({"key": "dc-pob-key", "name": "POB"})];
        let v6 = json!({
            "slots": [
                {"repoBranchKey": "POB:/main"},
                {"repoBranchKey": "ZGSProject_5:/main/feature"},
                {"repoBranchKey": "zeroengine:/main"}
            ],
            "active": [{"repoBranchKey": "POB_Tools:/main"}],
            "queued": []
        });
        let merged = merge_router_projects(Some(&dc), Some(&v6));
        let keys: Vec<&str> = merged.iter().filter_map(|v| v["key"].as_str()).collect();
        assert_eq!(keys, vec!["dc-pob-key", "POB_Tools", "zeroengine", "ZGSProject_5"]);
    }

    #[test]
    fn format_app_status_outcome_preserves_host_fields_and_propagates_non_absent_errors() {
        let paths = AppPaths::for_data_dir(std::path::PathBuf::from(r"C:\isolated\ztb"));
        let running = zgs_core::ipc::ApiResponseEnvelope {
            schema_version: 1,
            request_id: "r-ok".into(),
            ok: true,
            result: Some(json!({
                "apiMajor": 1,
                "apiMinor": 0,
                "productVersion": "3.0.0",
                "processId": 4242,
                "profile": "desktop",
                "runtime": "rust",
            })),
            error: None,
        };
        let (val, msg) = format_app_status_outcome(
            running,
            &paths,
            |pid| (pid == 4242).then(|| r"C:\app\ZGSTokenBar.exe".into()),
            |_| Some("deadbeef".into()),
        )
        .unwrap();
        assert_eq!(val["running"], true);
        assert_eq!(val["pid"], 4242);
        assert_eq!(val["processId"], 4242);
        assert_eq!(val["apiAvailable"], true);
        assert_eq!(val["productVersion"], "3.0.0");
        assert_eq!(val["dataDirectory"], r"C:\isolated\ztb");
        assert_eq!(val["executable"], r"C:\app\ZGSTokenBar.exe");
        assert_eq!(val["buildId"], "deadbeef");
        assert!(msg.unwrap().contains("4242"));

        let not_running = zgs_core::ipc::ApiResponseEnvelope {
            schema_version: 1,
            request_id: "r-off".into(),
            ok: false,
            result: None,
            error: Some(zgs_core::ipc::PluginError {
                code: "app_not_running".into(),
                message: "not running".into(),
                retryable: true,
                details: None,
            }),
        };
        let (stopped, _) = format_app_status_outcome(not_running, &paths, |_| None, |_| None).unwrap();
        assert_eq!(stopped["running"], false);
        assert_eq!(stopped["apiAvailable"], false);
        assert_eq!(stopped["pid"], Value::Null);
        assert_eq!(stopped["dataDirectory"], r"C:\isolated\ztb");

        let timeout_err = zgs_core::ipc::ApiResponseEnvelope {
            schema_version: 1,
            request_id: "r-to".into(),
            ok: false,
            result: None,
            error: Some(zgs_core::ipc::PluginError {
                code: "timeout".into(),
                message: "Pipe timed out".into(),
                retryable: true,
                details: None,
            }),
        };
        let err = format_app_status_outcome(timeout_err, &paths, |_| None, |_| None).unwrap_err();
        assert_eq!(err.code, "timeout");
        assert_eq!(err.exit, 3);
    }

    #[test]
    fn module_toggle_payload_includes_full_module_info_and_plugin_id() {
        let mut settings = AppSettings::default();
        assert!(settings.set_module_enabled("zgstokenbar.monitor.router", false));
        let payload = module_toggle_payload(&settings, "zgstokenbar.monitor.router", false);
        assert_eq!(payload["id"], "zgstokenbar.monitor.router");
        assert_eq!(payload["pluginId"], "zgstokenbar.monitor.router");
        assert_eq!(payload["enabled"], false);
        assert!(payload["displayName"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(payload["defaultEnabled"].is_boolean());
        assert!(payload["required"].is_boolean());
    }

    #[test]
    fn accounts_quota_reads_isolated_cache_with_previous_reset_and_filters_by_provider() {
        let dir = std::env::temp_dir().join(format!("zgs-cli-quota-test-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let captured = "2026-12-30T10:00:00Z";
        let prev_at = "2026-12-29T09:00:00Z";
        let reset_at = "2027-01-06T09:00:00Z";
        fs::write(
            dir.join("quota-cache.json"),
            serde_json::to_string(&json!({
                "capturedAt": captured,
                "cards": [
                    {
                        "key": "antigravity.demo1",
                        "provider": "antigravity",
                        "label": "a***1@gmail.com",
                        "badge": "Google AI Ultra",
                        "accent": "#739df5",
                        "active": true,
                        "selector": "antigravity.demo1",
                        "source": "agy-vault",
                        "capturedAt": captured,
                        "windows": [
                            {
                                "label": "Gemini Models · 7d",
                                "usedPercent": 12.5,
                                "resetsAt": reset_at,
                                "durationSeconds": 604800,
                                "previousReset": {
                                    "remainingPercent": 45.92,
                                    "capturedAt": prev_at
                                }
                            },
                            {
                                "label": "Claude and GPT models · 5h",
                                "usedPercent": 0.0,
                                "resetsAt": null,
                                "durationSeconds": 18000
                            }
                        ]
                    },
                    {
                        "key": "codex.demo1",
                        "provider": "codex",
                        "label": "c***1@example.com",
                        "badge": "pro",
                        "accent": "#10a37f",
                        "active": false,
                        "selector": "codex.demo1",
                        "source": "codex",
                        "capturedAt": captured,
                        "windows": [
                            {
                                "label": "7d",
                                "usedPercent": 20.0,
                                "resetsAt": reset_at,
                                "durationSeconds": 604800
                            }
                        ]
                    }
                ],
                "codexResetHistory": {
                    "codex.demo1\x007d\x006048000000000": {
                        "plan": "pro",
                        "capturedAt": captured,
                        "usedPercent": 20.0,
                        "previousReset": {
                            "remainingPercent": 18.0,
                            "capturedAt": prev_at
                        }
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let paths = AppPaths::for_data_dir(dir.clone());
        assert_eq!(normalize_quota_provider_filter("all"), Some(None));
        assert_eq!(normalize_quota_provider_filter("agy"), Some(Some("antigravity")));
        assert_eq!(normalize_quota_provider_filter("bogus"), None);

        let (all_payload, _) = build_accounts_quota_payload(&paths, None);
        assert_eq!(all_payload["provider"], "all");
        assert_eq!(all_payload["count"], 2);
        assert_eq!(all_payload["cacheCapturedAt"], captured);

        let (agy_payload, agy_text) = build_accounts_quota_payload(&paths, Some("antigravity"));
        assert_eq!(agy_payload["provider"], "antigravity");
        assert_eq!(agy_payload["count"], 1);
        let agy_card = &agy_payload["cards"][0];
        assert_eq!(agy_card["key"], "antigravity.demo1");
        assert_eq!(agy_card["windows"][0]["remainingPercent"], 87.5);
        assert_eq!(agy_card["windows"][0]["previousReset"]["remainingPercent"], 45.92);
        assert_eq!(agy_card["windows"][1]["previousReset"], Value::Null);
        assert!(agy_text.contains("prev 45.9%"));

        let (codex_payload, _) = build_accounts_quota_payload(&paths, Some("codex"));
        assert_eq!(codex_payload["count"], 1);
        assert_eq!(codex_payload["cards"][0]["windows"][0]["previousReset"]["remainingPercent"], 18.0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn accounts_quota_backfills_agy_previous_reset_from_rate_history_without_mutating_files() {
        let dir = std::env::temp_dir().join(format!(
            "zgs-cli-agy-backfill-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        let captured = "2026-12-30T10:00:00Z";
        let prev_7d_at = "2026-12-29T08:55:00Z";
        let prev_5h_at = "2026-12-30T04:50:00Z";

        let cache_bytes = serde_json::to_vec(&json!({
            "capturedAt": captured,
            "cards": [
                {
                    "key": "antigravity.bf01",
                    "provider": "antigravity",
                    "label": "b***1@gmail.com",
                    "badge": "Google AI Ultra",
                    "accent": "#739df5",
                    "active": true,
                    "selector": "antigravity.bf01",
                    "source": "agy-vault",
                    "capturedAt": captured,
                    "windows": [
                        {
                            "label": "Gemini Models · 7d",
                            "usedPercent": 8.0,
                            "resetsAt": "2027-01-05T09:00:00Z",
                            "durationSeconds": 604800
                        },
                        {
                            "label": "Claude and GPT models · 5h",
                            "usedPercent": 0.0,
                            "resetsAt": null,
                            "durationSeconds": 18000
                        }
                    ]
                }
            ]
        }))
        .unwrap();
        let rate_history_bytes = serde_json::to_vec(&json!({
            "version": 2,
            "series": {
                "antigravity.bf01\u{0000}Gemini · 7d": [
                    {
                        "capturedAt": prev_7d_at,
                        "usedPercent": 64.2,
                        "resetsAt": "2026-12-29T09:00:00Z"
                    },
                    {
                        "capturedAt": "2026-12-29T09:10:00Z",
                        "usedPercent": 0.0,
                        "resetsAt": "2027-01-05T09:00:00Z"
                    }
                ],
                "antigravity.bf01\u{0000}Claude/GPT · 5h": [
                    {
                        "capturedAt": prev_5h_at,
                        "usedPercent": 28.5,
                        "resetsAt": "2026-12-30T05:00:00Z"
                    },
                    {
                        "capturedAt": "2026-12-30T05:10:00Z",
                        "usedPercent": 0.0,
                        "resetsAt": null
                    }
                ]
            }
        }))
        .unwrap();

        let cache_path = dir.join("quota-cache.json");
        let rate_history_path = dir.join("quota-rate-history.json");
        fs::write(&cache_path, &cache_bytes).unwrap();
        fs::write(&rate_history_path, &rate_history_bytes).unwrap();

        let paths = AppPaths::for_data_dir(dir.clone());
        let (agy_payload, agy_text) = build_accounts_quota_payload(&paths, Some("antigravity"));
        assert_eq!(agy_payload["provider"], "antigravity");
        assert_eq!(agy_payload["count"], 1);
        let windows = agy_payload["cards"][0]["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0]["remainingPercent"], 92.0);
        assert_eq!(windows[0]["previousReset"]["remainingPercent"], 35.8);
        assert_eq!(windows[0]["previousReset"]["capturedAt"], prev_7d_at);
        assert_eq!(windows[1]["remainingPercent"], 100.0);
        assert_eq!(windows[1]["previousReset"]["remainingPercent"], 71.5);
        assert_eq!(windows[1]["previousReset"]["capturedAt"], prev_5h_at);
        assert!(agy_text.contains("prev 35.8%"));
        assert!(agy_text.contains("prev 71.5%"));

        // Strictly read-only: neither file may be rewritten by `accounts quota`.
        assert_eq!(fs::read(&cache_path).unwrap(), cache_bytes);
        assert_eq!(fs::read(&rate_history_path).unwrap(), rate_history_bytes);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn desktop_or_fallback_handles_missing_error_without_panicking() {
        let opts = CliOpts {
            json: true,
            profile: "desktop".into(),
            timeout: Duration::from_secs(5),
            timeout_explicit: false,
            args: Vec::new(),
        };
        let app_missing = zgs_core::ipc::ApiResponseEnvelope {
            schema_version: 1,
            request_id: "r1".into(),
            ok: false,
            result: None,
            error: Some(zgs_core::ipc::PluginError {
                code: "app_not_running".into(),
                message: "not running".into(),
                retryable: true,
                details: None,
            }),
        };
        assert_eq!(desktop_or_fallback(app_missing, "accounts list", &opts), None);

        let malformed = zgs_core::ipc::ApiResponseEnvelope {
            schema_version: 1,
            request_id: "r2".into(),
            ok: false,
            result: None,
            error: None,
        };
        assert_eq!(desktop_or_fallback(malformed, "accounts list", &opts), Some(4));
    }
}
