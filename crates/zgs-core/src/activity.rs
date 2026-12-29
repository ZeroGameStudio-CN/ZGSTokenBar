use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use serde_json::Value;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows_core::BOOL;

use crate::paths::{
    AppPaths, appdata_roaming, codex_account_selector, hash_usage_identity, normalize_cmp,
    normalize_identity_hash, read_to_string_bounded, user_home,
};
use crate::providers::QuotaCard;

const MIN_VISIBLE_WINDOW_W: i32 = 48;
const MIN_VISIBLE_WINDOW_H: i32 = 24;
const MAX_JSON_BYTES: u64 = 1024 * 1024;
const MAX_CMDLINE_BYTES: u32 = 65_536;
const RECENT_SESSION_WINDOW: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessEntry {
    pub pid: u32,
    pub parent_pid: u32,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageActivitySnapshot {
    /// Provider-level client activity:
    /// - `Some(true)`: active client process observed (visible top-level window for GUI apps).
    /// - `Some(false)`: probe succeeded and no client process is running.
    /// - `None`: process probe failed / unknown.
    pub provider_active: BTreeMap<String, Option<bool>>,
    /// Active Antigravity account identity hashes (`sha256(email.lowercase)[..16]`)
    /// observed from visible Antigravity desktop windows (`--user-data-dir`) and/or `agy` CLI.
    pub active_antigravity_identities: Option<HashSet<String>>,
    /// Active Codex account selectors (`codex.<sha10>`).
    pub active_codex_selectors: Option<HashSet<String>>,
    /// Only homes with a confirmed local binding can contribute per-account samples.
    pub home_selectors: HashMap<String, String>,
    /// Active Codex account identity hashes (`sha256(email.lowercase)[..16]`).
    pub active_codex_identities: HashSet<String>,
    /// Active Grok local identity hash when `grok` client is running.
    pub active_grok_identities: HashSet<String>,
}

struct ProviderProcessSpec {
    provider: &'static str,
    all_names: &'static [&'static str],
    desktop_only: &'static [&'static str],
}

const PROVIDER_SPECS: &[ProviderProcessSpec] = &[
    ProviderProcessSpec {
        provider: "antigravity",
        all_names: &["antigravity", "agy"],
        desktop_only: &["antigravity"],
    },
    ProviderProcessSpec {
        provider: "claude",
        all_names: &["claude", "claude-code", "claude_desktop"],
        desktop_only: &["claude_desktop"],
    },
    ProviderProcessSpec {
        provider: "codex",
        all_names: &["chatgpt", "codex", "codex-cli"],
        desktop_only: &["chatgpt"],
    },
    ProviderProcessSpec {
        provider: "copilot",
        all_names: &[
            "copilot",
            "github-copilot",
            "code",
            "code - insiders",
            "devenv",
            "rider",
            "rider64",
        ],
        desktop_only: &["code", "code - insiders", "devenv", "rider", "rider64"],
    },
    ProviderProcessSpec {
        provider: "cursor",
        all_names: &["cursor", "cursor-agent"],
        desktop_only: &["cursor"],
    },
    ProviderProcessSpec {
        provider: "grok",
        all_names: &["grok", "grok bot", "grokbot"],
        desktop_only: &["grok bot", "grokbot"],
    },
];

impl UsageActivitySnapshot {
    /// Returns whether a quota card is actively in use right now (and therefore stays visible
    /// when the dock's account area is collapsed instead of folding into `+N`).
    pub fn is_card_in_use(&self, card: &QuotaCard) -> bool {
        let prov = card.provider.as_str();
        match self.provider_active.get(prov).copied().flatten() {
            Some(false) => return false,
            None => {
                // Unknown probe state (or balance-only provider without process signal):
                // - Balance-only providers like DeepSeek stay in overflow when collapsed.
                // - Known providers fall back to `card.active` if process snapshot failed.
                if !PROVIDER_SPECS.iter().any(|s| s.provider == prov) {
                    return false;
                }
                return card.active;
            }
            Some(true) => {}
        }

        match prov {
            "antigravity" => {
                if let Some(active_ids) = &self.active_antigravity_identities {
                    if !active_ids.is_empty() {
                        return card
                            .identity_hash
                            .as_deref()
                            .and_then(normalize_identity_hash)
                            .is_some_and(|h| active_ids.contains(&h));
                    }
                }
                !matches!(card.source.as_str(), "cockpit-cache" | "agy-vault" | "vault")
            }
            "codex" => {
                let has_explicit = self
                    .active_codex_selectors
                    .as_ref()
                    .is_some_and(|s| !s.is_empty())
                    || !self.active_codex_identities.is_empty();
                if has_explicit {
                    let sel_match = self.active_codex_selectors.as_ref().is_some_and(|sels| {
                        card.selector
                            .as_deref()
                            .is_some_and(|sel| sels.contains(sel))
                    });
                    let id_match = card
                        .identity_hash
                        .as_deref()
                        .and_then(normalize_identity_hash)
                        .is_some_and(|h| self.active_codex_identities.contains(&h));
                    sel_match || id_match
                } else {
                    card.active
                }
            }
            "grok" => {
                if matches!(card.source.as_str(), "cockpit-cache" | "vault") {
                    card.identity_hash
                        .as_deref()
                        .and_then(normalize_identity_hash)
                        .is_some_and(|h| self.active_grok_identities.contains(&h))
                } else {
                    true
                }
            }
            "claude" | "copilot" | "cursor" => {
                !matches!(card.source.as_str(), "cockpit-cache" | "vault")
            }
            _ => false,
        }
    }
}

/// Capture a single read-only OS process + visible-window snapshot and resolve active providers
/// and active per-account identities (Antigravity & Codex).
pub fn detect_usage_activity(paths: &AppPaths) -> UsageActivitySnapshot {
    let observer_pid = std::process::id();
    let Some(processes) = read_process_entries() else {
        return UsageActivitySnapshot {
            provider_active: PROVIDER_SPECS
                .iter()
                .map(|s| (s.provider.to_string(), None))
                .collect(),
            ..Default::default()
        };
    };
    let visible_pids = read_visible_window_pids();
    detect_from_snapshot(
        paths,
        &processes,
        observer_pid,
        visible_pids.as_ref(),
        &try_read_process_command_line,
        SystemTime::now(),
    )
}

pub fn detect_from_snapshot<F>(
    paths: &AppPaths,
    processes: &[ProcessEntry],
    observer_pid: u32,
    visible_window_pids: Option<&HashSet<u32>>,
    read_cmdline: &F,
    now: SystemTime,
) -> UsageActivitySnapshot
where
    F: Fn(u32) -> Option<String>,
{
    let by_id: HashMap<u32, &ProcessEntry> = processes.iter().map(|p| (p.pid, p)).collect();
    let visible_trees = visible_window_pids.map(|pids| collect_visible_process_tree(&by_id, pids));

    let provider_active = compute_provider_activity(
        processes,
        &by_id,
        observer_pid,
        visible_trees.as_ref(),
    );

    let default_agy_dir = appdata_roaming().join("Antigravity");
    let active_antigravity_identities = Some(compute_active_antigravity_identities(
        processes,
        &by_id,
        observer_pid,
        visible_trees.as_ref(),
        read_cmdline,
        &default_agy_dir,
        || antigravity_signed_in_account(paths),
    ));

    let (active_codex_selectors, active_codex_identities, home_selectors) =
        if provider_active.get("codex").copied().flatten() == Some(true) {
            let (sels, ids, homes) = compute_active_codex_accounts(
                paths,
                processes,
                &by_id,
                observer_pid,
                visible_trees.as_ref(),
                read_cmdline,
                now,
            );
            (Some(sels), ids, homes)
        } else {
            (Some(HashSet::new()), HashSet::new(), HashMap::new())
        };

    let mut active_grok_identities = HashSet::new();
    if provider_active.get("grok").copied().flatten() == Some(true) {
        if let Some(h) = read_local_grok_identity_hash(paths) {
            active_grok_identities.insert(h);
        }
    }

    UsageActivitySnapshot {
        provider_active,
        active_antigravity_identities,
        active_codex_selectors,
        active_codex_identities,
        home_selectors,
        active_grok_identities,
    }
}

fn compute_provider_activity(
    processes: &[ProcessEntry],
    by_id: &HashMap<u32, &ProcessEntry>,
    observer_pid: u32,
    visible_trees: Option<&HashSet<u32>>,
) -> BTreeMap<String, Option<bool>> {
    let mut all_names: HashSet<String> = HashSet::new();
    let mut visible_desktop_names: HashSet<String> = HashSet::new();

    for proc in processes {
        if is_descendant_of(proc.pid, observer_pid, by_id) {
            continue;
        }
        let lower = proc.name.to_ascii_lowercase();
        all_names.insert(lower.clone());
        if visible_trees.is_none_or(|vt| vt.contains(&proc.pid)) {
            visible_desktop_names.insert(lower);
        }
    }

    let mut out = BTreeMap::new();
    for spec in PROVIDER_SPECS {
        let mut active = false;
        for &name in spec.all_names {
            if spec.desktop_only.contains(&name) {
                if visible_desktop_names.contains(name) {
                    active = true;
                    break;
                }
            } else if all_names.contains(name) {
                active = true;
                break;
            }
        }
        out.insert(spec.provider.to_string(), Some(active));
    }
    out
}

fn compute_active_antigravity_identities<F, G>(
    processes: &[ProcessEntry],
    by_id: &HashMap<u32, &ProcessEntry>,
    observer_pid: u32,
    visible_trees: Option<&HashSet<u32>>,
    read_cmdline: &F,
    default_user_data_dir: &Path,
    read_cli_account: G,
) -> HashSet<String>
where
    F: Fn(u32) -> Option<String>,
    G: FnOnce() -> Option<String>,
{
    let mut user_data_dirs: HashSet<String> = HashSet::new();
    let mut cli_running = false;

    for proc in processes {
        if is_descendant_of(proc.pid, observer_pid, by_id) {
            continue;
        }
        if proc.name.eq_ignore_ascii_case("agy") {
            cli_running = true;
            continue;
        }
        if !proc.name.eq_ignore_ascii_case("antigravity") {
            continue;
        }
        if visible_trees.is_some_and(|vt| !vt.contains(&proc.pid)) {
            continue;
        }
        let Some(cmdline) = read_cmdline(proc.pid) else {
            continue;
        };
        if cmdline.trim().is_empty() || contains_ascii_ci(&cmdline, "--type=") {
            continue;
        }
        let dir = extract_user_data_dir(&cmdline)
            .unwrap_or_else(|| default_user_data_dir.to_string_lossy().to_string());
        if !dir.trim().is_empty() {
            user_data_dirs.insert(dir.to_ascii_lowercase());
        }
    }

    let mut active_hashes = HashSet::new();
    for dir in user_data_dirs {
        if let Some(h) = read_agy_storage_identity_hash(Path::new(&dir)) {
            active_hashes.insert(h);
        }
    }
    if cli_running {
        if let Some(email) = read_cli_account() {
            if let Some(h) = hash_usage_identity(Some(&email))
                .as_deref()
                .and_then(normalize_identity_hash)
            {
                active_hashes.insert(h);
            }
        }
    }
    active_hashes
}

fn compute_active_codex_accounts<F>(
    paths: &AppPaths,
    processes: &[ProcessEntry],
    by_id: &HashMap<u32, &ProcessEntry>,
    observer_pid: u32,
    visible_trees: Option<&HashSet<u32>>,
    read_cmdline: &F,
    now: SystemTime,
) -> (HashSet<String>, HashSet<String>, HashMap<String, String>)
where
    F: Fn(u32) -> Option<String>,
{
    let mut active_selectors = HashSet::new();
    let mut active_identities = HashSet::new();

    // Collect running non-descendant Codex/ChatGPT processes & command lines once.
    let mut codex_procs: HashMap<u32, &ProcessEntry> = HashMap::new();
    let mut cmdlines: Vec<String> = Vec::new();
    for proc in processes {
        if is_descendant_of(proc.pid, observer_pid, by_id) {
            continue;
        }
        let is_cli = proc.name.eq_ignore_ascii_case("codex")
            || proc.name.eq_ignore_ascii_case("codex-cli");
        let is_gui = proc.name.eq_ignore_ascii_case("chatgpt")
            && visible_trees.is_none_or(|vt| vt.contains(&proc.pid));
        if is_cli || is_gui {
            codex_procs.insert(proc.pid, proc);
            if let Some(cmd) = read_cmdline(proc.pid) {
                if !cmd.trim().is_empty() {
                    cmdlines.push(cmd);
                }
            }
        }
    }

    // 1) Load Cockpit codex_accounts.sqlite / codex_accounts.json lazily ONLY if an active
    //    instance fails to resolve directly from its live auth.json.
    let mut cockpit_email_by_id: Option<HashMap<String, String>> = None;
    let mut lookup_cockpit_email = |bind_id: &str| -> Option<String> {
        let map = cockpit_email_by_id
            .get_or_insert_with(|| read_cockpit_codex_email_map(&paths.cockpit_dir));
        map.get(bind_id).cloned()
    };

    // Memoize per-home recent session scans and auth.json reads within this snapshot so no home
    // is stat-walked or JSON-parsed more than once per tick.
    let mut recent_activity_cache: HashMap<String, bool> = HashMap::new();
    let mut check_recent_activity = |home: &Path, norm: &str| -> bool {
        if let Some(&cached) = recent_activity_cache.get(norm) {
            return cached;
        }
        let active = has_recent_session_activity(home, now, RECENT_SESSION_WINDOW);
        recent_activity_cache.insert(norm.to_string(), active);
        active
    };

    let mut auth_cache: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    let mut resolve_home_auth = |home: &Path,
                                 selectors: &mut HashSet<String>,
                                 identities: &mut HashSet<String>|
     -> bool {
        let key = normalize_cmp(home);
        let (sel, id) = auth_cache
            .entry(key)
            .or_insert_with(|| read_auth_identity_pair(&home.join("auth.json")));
        let mut found = false;
        if let Some(s) = sel {
            selectors.insert(s.clone());
            found = true;
        }
        if let Some(h) = id {
            identities.insert(h.clone());
            found = true;
        }
        found
    };

    // 2) Inspect Cockpit instance_registry.sqlite (single open!) + codex_instances.json once,
    //    collecting both instance bindings and discovered Cockpit home paths for step 3.
    let mut cockpit_home_dirs: Vec<PathBuf> = Vec::new();
    if let Some((instances, default_settings, extra_dirs)) =
        read_cockpit_codex_instances(&paths.cockpit_dir)
    {
        cockpit_home_dirs = extra_dirs;
        let mut active_managed_pids: HashSet<u32> = HashSet::new();

        for inst in &instances {
            let bind_id = inst.bind_account_id.as_deref();
            let last_pid = inst.last_pid;
            let user_dir = inst.user_data_dir.as_deref();

            let pid_alive = last_pid.is_some_and(|p| codex_procs.contains_key(&p));
            if pid_alive {
                if let Some(p) = last_pid {
                    active_managed_pids.insert(p);
                }
            }
            let dir_active = !pid_alive
                && user_dir.is_some_and(|d| {
                    let norm = normalize_dir_str(d);
                    cmdlines.iter().any(|c| contains_path_boundary(c, &norm))
                        || check_recent_activity(Path::new(&norm), &norm)
                });

            if pid_alive || dir_active {
                // Prefer the instance's actual auth.json over Cockpit's bindAccountId
                // because bindAccountId goes stale when accounts are switched in place.
                let resolved_from_auth = user_dir.is_some_and(|d| {
                    resolve_home_auth(Path::new(d), &mut active_selectors, &mut active_identities)
                });
                if !resolved_from_auth {
                    if let Some(bid) = bind_id {
                        if let Some(h) = lookup_cockpit_email(bid) {
                            active_identities.insert(h);
                        }
                    }
                }
            }
        }

        if let Some(def) = default_settings {
            let default_bind = def.bind_account_id;
            let def_pid = def.last_pid;
            let def_pid_alive = def_pid.is_some_and(|p| codex_procs.contains_key(&p));
            let active_root_count = codex_procs
                .values()
                .filter(|p| !codex_procs.contains_key(&p.parent_pid))
                .count();
            let extra_unmanaged_root = active_root_count > active_managed_pids.len();

            if def_pid_alive || extra_unmanaged_root {
                let is_api_key = default_bind
                    .as_deref()
                    .is_some_and(|b| b.to_ascii_lowercase().starts_with("codex_apikey_"));
                if !is_api_key {
                    let resolved_from_auth = resolve_home_auth(
                        &paths.codex_home,
                        &mut active_selectors,
                        &mut active_identities,
                    );
                    if !resolved_from_auth {
                        if let Some(bid) = default_bind.as_deref() {
                            if let Some(h) = lookup_cockpit_email(bid) {
                                active_identities.insert(h);
                            }
                        }
                    }
                }
            }
        }
    }

    // 3) Inspect all discovered Codex homes (default + bridge + already-read Cockpit instances)
    //    for live cmdline or recent rollout writes within 5 minutes — without re-opening SQLite!
    let mut discovered_homes = Vec::new();
    let mut seen_homes = HashSet::new();
    let mut push_home = |p: PathBuf| {
        let key = normalize_cmp(&p);
        if !key.is_empty() && seen_homes.insert(key) {
            discovered_homes.push(p);
        }
    };
    push_home(paths.codex_home.clone());
    for h in paths.discover_bridge_codex_homes() {
        push_home(h);
    }
    for h in cockpit_home_dirs {
        push_home(h);
    }

    let mut homes = HashMap::new();
    for home in discovered_homes {
        let norm = normalize_dir_str(&home.to_string_lossy());
        if norm.is_empty() {
            continue;
        }
        let matched = cmdlines.iter().any(|c| contains_path_boundary(c, &norm))
            || check_recent_activity(&home, &norm);
        if matched {
            let mut local = HashSet::new();
            resolve_home_auth(&home, &mut local, &mut active_identities);
            if let Some(sel) = local.into_iter().next() {
                homes.insert(home.to_string_lossy().into_owned(), sel.clone());
                active_selectors.insert(sel);
            }
        }
    }

    // 4) If Codex/ChatGPT is running but neither Cockpit instances nor recent rollouts
    //    matched yet (e.g. freshly launched default CLI), treat default ~/.codex as active.
    if !codex_procs.is_empty() && active_selectors.is_empty() && active_identities.is_empty() {
        resolve_home_auth(
            &paths.codex_home,
            &mut active_selectors,
            &mut active_identities,
        );
    }

    (active_selectors, active_identities, homes)
}

struct CockpitInstanceBinding {
    bind_account_id: Option<String>,
    last_pid: Option<u32>,
    user_data_dir: Option<String>,
}

struct CockpitDefaultBinding {
    bind_account_id: Option<String>,
    last_pid: Option<u32>,
}

fn read_cockpit_codex_instances(
    cockpit_dir: &Path,
) -> Option<(
    Vec<CockpitInstanceBinding>,
    Option<CockpitDefaultBinding>,
    Vec<PathBuf>,
)> {
    let registry_db = cockpit_dir.join("instance_registry.sqlite");
    let multi = crate::agy_db::query_readonly_multi_text_rows(
        &registry_db,
        &[
            (
                "SELECT user_data_dir, account_id, profile FROM instance_profiles WHERE registry = 'codex_instances.json' ORDER BY position ASC",
                3,
            ),
            (
                "SELECT state FROM instance_registry WHERE registry = 'codex_instances.json' LIMIT 1",
                1,
            ),
        ],
    );
    let (prof_rows, state_rows) = match multi {
        Some(mut res) if res.len() == 2 => {
            let state = res.pop().flatten();
            let prof = res.pop().flatten();
            (prof, state)
        }
        _ => (None, None),
    };

    let has_sqlite_data = prof_rows.as_ref().is_some_and(|r| !r.is_empty())
        || state_rows.as_ref().is_some_and(|r| !r.is_empty());

    let json_root = read_bounded_json(&cockpit_dir.join("codex_instances.json"));
    let mut extra_dirs: Vec<PathBuf> = Vec::new();

    if has_sqlite_data {
        let mut instances = Vec::new();
        for row in prof_rows.unwrap_or_default() {
            let col_dir = row
                .first()
                .and_then(|v| v.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            if let Some(ref d) = col_dir {
                extra_dirs.push(PathBuf::from(d));
            }
            let col_aid = row
                .get(1)
                .and_then(|v| v.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let prof_json = row
                .get(2)
                .and_then(|v| v.as_deref())
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
            if let Some(ref item) = prof_json {
                for key in ["user_data_dir", "userDataDir", "codexHome", "codex_home"] {
                    if let Some(h) = item.get(key).and_then(|v| v.as_str())
                        && !h.trim().is_empty()
                    {
                        extra_dirs.push(PathBuf::from(h.trim()));
                    }
                }
            }
            let bind_account_id = col_aid.or_else(|| {
                prof_json
                    .as_ref()
                    .and_then(|v| v.get("bindAccountId"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            });
            let user_data_dir = col_dir.or_else(|| {
                prof_json
                    .as_ref()
                    .and_then(|v| v.get("userDataDir").or_else(|| v.get("user_data_dir")))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            });
            let last_pid = prof_json
                .as_ref()
                .and_then(|v| parse_pid_field(v.get("lastPid")));
            instances.push(CockpitInstanceBinding {
                bind_account_id,
                last_pid,
                user_data_dir,
            });
        }
        let mut default_binding = state_rows
            .unwrap_or_default()
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().next().flatten())
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|st| {
                let def = st
                    .get("defaultSettings")
                    .or_else(|| st.get("defaults"))?
                    .as_object()?;
                Some(CockpitDefaultBinding {
                    bind_account_id: def
                        .get("bindAccountId")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from),
                    last_pid: parse_pid_field(def.get("lastPid")),
                })
            });
        if let Some(ref root) = json_root {
            if default_binding.is_none()
                && let Some(def) = root.get("defaultSettings").and_then(|v| v.as_object())
            {
                default_binding = Some(CockpitDefaultBinding {
                    bind_account_id: def
                        .get("bindAccountId")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from),
                    last_pid: parse_pid_field(def.get("lastPid")),
                });
            }
            if let Some(arr) = root.get("instances").and_then(|v| v.as_array()) {
                for item in arr {
                    for key in ["user_data_dir", "userDataDir", "codexHome", "codex_home"] {
                        if let Some(h) = item.get(key).and_then(|v| v.as_str())
                            && !h.trim().is_empty()
                        {
                            extra_dirs.push(PathBuf::from(h.trim()));
                        }
                    }
                }
            }
        }
        return Some((instances, default_binding, extra_dirs));
    }

    let root = json_root?;
    let mut instances = Vec::new();
    if let Some(arr) = root.get("instances").and_then(|v| v.as_array()) {
        for inst in arr {
            for key in ["user_data_dir", "userDataDir", "codexHome", "codex_home"] {
                if let Some(h) = inst.get(key).and_then(|v| v.as_str())
                    && !h.trim().is_empty()
                {
                    extra_dirs.push(PathBuf::from(h.trim()));
                }
            }
            instances.push(CockpitInstanceBinding {
                bind_account_id: inst
                    .get("bindAccountId")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                last_pid: parse_pid_field(inst.get("lastPid")),
                user_data_dir: inst
                    .get("userDataDir")
                    .or_else(|| inst.get("user_data_dir"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
            });
        }
    }
    let default_binding = root
        .get("defaultSettings")
        .and_then(|v| v.as_object())
        .map(|def| CockpitDefaultBinding {
            bind_account_id: def
                .get("bindAccountId")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from),
            last_pid: parse_pid_field(def.get("lastPid")),
        });
    Some((instances, default_binding, extra_dirs))
}

fn read_cockpit_codex_email_map(cockpit_dir: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(rows) = crate::agy_db::query_readonly_text_rows(
        &cockpit_dir.join("codex_accounts.sqlite"),
        "SELECT account_id, email FROM summaries WHERE source = 0 ORDER BY position ASC",
        2,
    ) {
        for row in rows {
            let Some(id) = row.first().and_then(|v| v.as_deref()).filter(|s| !s.trim().is_empty())
            else {
                continue;
            };
            let email = row.get(1).and_then(|v| v.as_deref());
            if let Some(h) = hash_usage_identity(email)
                .as_deref()
                .and_then(normalize_identity_hash)
            {
                map.insert(id.trim().to_string(), h);
            }
        }
    }
    if let Some(root) = read_bounded_json(&cockpit_dir.join("codex_accounts.json"))
        && let Some(arr) = root.get("accounts").and_then(|v| v.as_array())
    {
        for item in arr {
            let Some(id) = item.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            let email = item.get("email").and_then(|v| v.as_str());
            if let Some(h) = hash_usage_identity(email)
                .as_deref()
                .and_then(normalize_identity_hash)
            {
                map.entry(id.to_string()).or_insert(h);
            }
        }
    }
    map
}

fn read_auth_identity_pair(auth_path: &Path) -> (Option<String>, Option<String>) {
    let Some(root) = read_bounded_json(auth_path) else {
        return (None, None);
    };
    let tokens = root.get("tokens").unwrap_or(&root);
    let access_token = tokens
        .get("access_token")
        .or_else(|| root.get("access_token"))
        .and_then(|v| v.as_str());
    let id_token = tokens
        .get("id_token")
        .or_else(|| root.get("id_token"))
        .and_then(|v| v.as_str());

    let account_id = tokens
        .get("account_id")
        .or_else(|| root.get("account_id"))
        .and_then(|v| v.as_str())
        .map(String::from)
        .or_else(|| jwt_openai_account_id(id_token))
        .or_else(|| jwt_openai_account_id(access_token));
    let selector = account_id
        .filter(|s| !s.trim().is_empty())
        .map(|aid| codex_account_selector(aid.trim()));

    let email = tokens
        .get("email")
        .or_else(|| root.get("email"))
        .and_then(|v| v.as_str())
        .map(String::from)
        .or_else(|| jwt_claim_string(id_token, "email"))
        .or_else(|| jwt_claim_string(access_token, "email"));
    let identity = hash_usage_identity(email.as_deref())
        .as_deref()
        .and_then(normalize_identity_hash);
    (selector, identity)
}

fn read_local_grok_identity_hash(paths: &AppPaths) -> Option<String> {
    let root = read_bounded_json(&paths.grok_dir.join("auth.json"))?;
    let email = find_email_recursive(&root)?;
    hash_usage_identity(Some(&email))
        .as_deref()
        .and_then(normalize_identity_hash)
}

fn find_email_recursive(val: &Value) -> Option<String> {
    match val {
        Value::Object(map) => {
            if let Some(s) = map.get("email").and_then(|v| v.as_str()) {
                if s.contains('@') {
                    return Some(s.trim().to_string());
                }
            }
            for (k, v) in map {
                if k.contains('@') {
                    return Some(k.trim().to_string());
                }
                if let Some(found) = find_email_recursive(v) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

/// Resolve the signed-in Google email for `agy` CLI / default Antigravity app.
pub fn antigravity_signed_in_account(paths: &AppPaths) -> Option<String> {
    let home = user_home();
    let mut token_cand: Option<(String, SystemTime)> = None;
    for path in [
        home.join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token"),
        home.join(".gemini").join("jetski-standalone-oauth-token"),
        paths.agy_dir.join("antigravity-oauth-token"),
    ] {
        let Some(root) = read_bounded_json(&path) else {
            continue;
        };
        let nested = root.get("token").unwrap_or(&root);
        let id_token = root
            .get("id_token")
            .or_else(|| root.get("idToken"))
            .or_else(|| nested.get("id_token"))
            .or_else(|| nested.get("idToken"))
            .and_then(|v| v.as_str());
        let Some(email) = jwt_claim_string(id_token, "email").filter(|e| e.contains('@')) else {
            continue;
        };
        let mtime = fs::metadata(&path)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if token_cand.as_ref().is_none_or(|(_, t)| mtime > *t) {
            token_cand = Some((email, mtime));
        }
    }

    let app_storage_path = appdata_roaming()
        .join("Antigravity")
        .join("app_storage.json");
    let app_cand = read_agy_storage_email(&app_storage_path).map(|email| {
        let mtime = fs::metadata(&app_storage_path)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        (email, mtime)
    });

    match (token_cand, app_cand) {
        (Some((te, tt)), Some((ae, at))) => Some(if at > tt { ae } else { te }),
        (Some((te, _)), None) => Some(te),
        (None, Some((ae, _))) => Some(ae),
        (None, None) => None,
    }
}

pub fn read_agy_storage_identity_hash(user_data_dir: &Path) -> Option<String> {
    let email = read_agy_storage_email(&user_data_dir.join("app_storage.json"))?;
    hash_usage_identity(Some(&email))
        .as_deref()
        .and_then(normalize_identity_hash)
}

fn read_agy_storage_email(storage_path: &Path) -> Option<String> {
    let root = read_bounded_json(storage_path)?;
    let raw = root
        .get("agy.onboarding.lastLoginUsername")
        .and_then(|v| v.as_str())?;
    let email = normalize_stored_email(raw)?;
    email.contains('@').then_some(email)
}

fn normalize_stored_email(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    if s.len() > 1 && s.starts_with('"') && s.ends_with('"') {
        s = s[1..s.len() - 1].trim();
    }
    (!s.is_empty()).then(|| s.to_string())
}

pub fn extract_user_data_dir(cmdline: &str) -> Option<String> {
    const FLAG: &str = "--user-data-dir";
    let lower = cmdline.to_ascii_lowercase();
    let bytes = cmdline.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find(FLAG) {
        let idx = search_from + rel;
        if idx > 0 {
            let prev = bytes[idx - 1];
            if !prev.is_ascii_whitespace() && prev != b'"' {
                search_from = idx + FLAG.len();
                continue;
            }
        }
        let mut after = idx + FLAG.len();
        if after >= bytes.len() {
            return None;
        }
        let sep = bytes[after];
        if sep == b'=' {
            after += 1;
        } else if sep.is_ascii_whitespace() {
            while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                after += 1;
            }
        } else {
            search_from = after;
            continue;
        }
        if after >= bytes.len() {
            return None;
        }
        if bytes[after] == b'"' {
            let start = after + 1;
            let rest = &cmdline[start..];
            let end = rest.find('"').unwrap_or(rest.len());
            let val = rest[..end].trim();
            return (!val.is_empty()).then(|| val.to_string());
        }
        let rest = &cmdline[after..];
        let end = rest
            .find(|c: char| c.is_whitespace())
            .unwrap_or(rest.len());
        let val = rest[..end].trim();
        return (!val.is_empty()).then(|| val.to_string());
    }
    None
}

pub fn contains_path_boundary(cmdline: &str, normalized_home: &str) -> bool {
    if cmdline.is_empty() || normalized_home.is_empty() {
        return false;
    }
    let cmd_l = cmdline.to_ascii_lowercase();
    let home_l = normalized_home.to_ascii_lowercase();
    let bytes = cmd_l.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = cmd_l[from..].find(&home_l) {
        let found = from + rel;
        let valid_before = found == 0 || {
            let b = bytes[found - 1];
            b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'=')
        };
        let after = found + home_l.len();
        let valid_after = after == bytes.len() || {
            let a = bytes[after];
            a.is_ascii_whitespace() || matches!(a, b'"' | b'\'' | b'\\' | b'/' | b';' | b',')
        };
        if valid_before && valid_after {
            return true;
        }
        let step = cmd_l[found..].chars().next().map_or(1, char::len_utf8);
        from = found + step;
    }
    false
}

fn has_recent_session_activity(home: &Path, now: SystemTime, window: Duration) -> bool {
    let sessions = home.join("sessions");
    if !sessions.is_dir() {
        return false;
    }
    let cutoff = now.checked_sub(window).unwrap_or(SystemTime::UNIX_EPOCH);
    if has_fresh_jsonl(&sessions, cutoff) {
        return true;
    }
    for y in newest_subdirs(&sessions, 2) {
        if has_fresh_jsonl(&y, cutoff) {
            return true;
        }
        for m in newest_subdirs(&y, 2) {
            if has_fresh_jsonl(&m, cutoff) {
                return true;
            }
            for d in newest_subdirs(&m, 2) {
                if has_fresh_jsonl(&d, cutoff) {
                    return true;
                }
            }
        }
    }
    false
}

fn newest_subdirs(dir: &Path, take: usize) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<(String, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let ft = e.file_type().ok()?;
            if ft.is_symlink() || !ft.is_dir() {
                return None;
            }
            Some((e.file_name().to_string_lossy().into_owned(), e.path()))
        })
        .collect();
    dirs.sort_by(|a, b| b.0.cmp(&a.0));
    dirs.into_iter().take(take).map(|(_, p)| p).collect()
}

fn has_fresh_jsonl(dir: &Path, cutoff: SystemTime) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_file() {
            continue;
        }
        let name = e.file_name();
        if Path::new(&name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"))
            && e.metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|mt| mt >= cutoff)
        {
            return true;
        }
    }
    false
}

pub fn collect_visible_process_tree(
    by_id: &HashMap<u32, &ProcessEntry>,
    visible_pids: &HashSet<u32>,
) -> HashSet<u32> {
    let mut trees = HashSet::new();
    for &pid in visible_pids {
        let owner_name = by_id.get(&pid).map(|e| e.name.as_str());
        let mut current = pid;
        for _ in 0..64 {
            if current == 0 {
                break;
            }
            let Some(entry) = by_id.get(&current) else {
                trees.insert(current);
                break;
            };
            if let Some(on) = owner_name {
                if !entry.name.eq_ignore_ascii_case(on) {
                    break;
                }
            }
            if !trees.insert(current) {
                break;
            }
            current = entry.parent_pid;
        }
    }
    trees
}

pub fn is_descendant_of(
    mut pid: u32,
    ancestor: u32,
    by_id: &HashMap<u32, &ProcessEntry>,
) -> bool {
    if ancestor == 0 {
        return false;
    }
    let mut seen = HashSet::new();
    while pid != 0 && seen.insert(pid) {
        let Some(entry) = by_id.get(&pid) else {
            break;
        };
        if pid == ancestor || entry.parent_pid == ancestor {
            return true;
        }
        pid = entry.parent_pid;
    }
    false
}

pub fn jwt_claim_string(token: Option<&str>, claim: &str) -> Option<String> {
    let payload = decode_jwt_payload(token?)?;
    payload
        .get(claim)
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn jwt_openai_account_id(token: Option<&str>) -> Option<String> {
    let payload = decode_jwt_payload(token?)?;
    payload
        .get("https://api.openai.com/auth")
        .and_then(|v| v.get("chatgpt_account_id"))
        .or_else(|| payload.get("chatgpt_account_id"))
        .or_else(|| payload.get("https://api.openai.com/auth.chatgpt_account_id"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn decode_jwt_payload(token: &str) -> Option<Value> {
    let mut parts = token.split('.');
    let _header = parts.next()?;
    let payload_b64 = parts.next()?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn read_bounded_json(path: &Path) -> Option<Value> {
    let raw = read_to_string_bounded(path, MAX_JSON_BYTES as usize).ok()?;
    if raw.is_empty() {
        return None;
    }
    serde_json::from_str(&raw).ok()
}

fn parse_pid_field(val: Option<&Value>) -> Option<u32> {
    let v = val?;
    if let Some(n) = v.as_u64() {
        return u32::try_from(n).ok().filter(|&p| p > 0);
    }
    if let Some(s) = v.as_str() {
        return s.trim().parse::<u32>().ok().filter(|&p| p > 0);
    }
    None
}

fn normalize_dir_str(raw: &str) -> String {
    raw.trim()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_string()
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    haystack
        .to_ascii_lowercase()
        .contains(&needle.to_ascii_lowercase())
}

// ═══════════════════════════════════════════════════════════════════════
// READ-ONLY WIN32 PROCESS / WINDOW / COMMAND-LINE SNAPSHOTS
// ═══════════════════════════════════════════════════════════════════════

fn read_process_entries() -> Option<Vec<ProcessEntry>> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut out = Vec::with_capacity(256);
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe = String::from_utf16_lossy(&entry.szExeFile[..end]);
                let stem = Path::new(&exe)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&exe)
                    .to_string();
                out.push(ProcessEntry {
                    pid: entry.th32ProcessID,
                    parent_pid: entry.th32ParentProcessID,
                    name: stem,
                });
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        Some(out)
    }
}

fn read_visible_window_pids() -> Option<HashSet<u32>> {
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            if GetWindow(hwnd, GW_OWNER).is_ok_and(|h| !h.0.is_null()) {
                return BOOL(1);
            }
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            if (ex & (WS_EX_TOOLWINDOW.0 as isize)) != 0 {
                return BOOL(1);
            }
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                return BOOL(1);
            }
            if rect.right - rect.left < MIN_VISIBLE_WINDOW_W
                || rect.bottom - rect.top < MIN_VISIBLE_WINDOW_H
            {
                return BOOL(1);
            }
            let mut pid = 0u32;
            let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != 0 {
                let set = &mut *(lparam.0 as *mut HashSet<u32>);
                set.insert(pid);
            }
            BOOL(1)
        }
    }

    let mut pids: HashSet<u32> = HashSet::new();
    let ok = unsafe { EnumWindows(Some(enum_cb), LPARAM(&mut pids as *mut _ as isize)).is_ok() };
    ok.then_some(pids)
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(
        process_handle: isize,
        process_information_class: u32,
        process_information: *mut std::ffi::c_void,
        process_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

pub fn try_read_process_command_line(pid: u32) -> Option<String> {
    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut needed = 0u32;
        let _ = NtQueryInformationProcess(
            handle.0 as isize,
            PROCESS_COMMAND_LINE_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
        if needed == 0 || needed > MAX_CMDLINE_BYTES {
            let _ = CloseHandle(handle);
            return None;
        }
        let words = (needed as usize).div_ceil(8);
        let mut buf: Vec<u64> = Vec::new();
        if buf.try_reserve_exact(words).is_err() {
            let _ = CloseHandle(handle);
            return None;
        }
        buf.resize(words, 0);
        let mut written = 0u32;
        let status = NtQueryInformationProcess(
            handle.0 as isize,
            PROCESS_COMMAND_LINE_INFORMATION,
            buf.as_mut_ptr() as *mut std::ffi::c_void,
            needed,
            &mut written,
        );
        let _ = CloseHandle(handle);
        if status != 0 {
            return None;
        }
        let us = &*(buf.as_ptr() as *const UnicodeString);
        if us.buffer.is_null() || us.length == 0 {
            return None;
        }
        let buf_start = buf.as_ptr() as usize;
        let buf_end = buf_start + buf.len() * 8;
        let str_start = us.buffer as usize;
        let byte_len = (us.length as usize) & !1;
        if str_start < buf_start
            || !str_start.is_multiple_of(2)
            || str_start.checked_add(byte_len).is_none_or(|e| e > buf_end)
        {
            return None;
        }
        let slice = std::slice::from_raw_parts(us.buffer, byte_len / 2);
        Some(String::from_utf16_lossy(slice))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_card(key: &str, provider: &str, source: &str, active: bool, selector: Option<&str>, id_hash: Option<&str>) -> QuotaCard {
        QuotaCard {
            key: key.into(),
            provider: provider.into(),
            label: provider.into(),
            badge: None,
            accent: "#739df5".into(),
            active,
            account_hint: None,
            selector: selector.map(String::from),
            identity_hash: id_hash.map(String::from),
            source: source.into(),
            windows: Vec::new(),
            balance_text: None,
            credits_balance: None,
            subscription_active_until: None,
            benefits: Default::default(),
            reset_cards: None,
            account_today_tokens: None,
            account_today_date: None,
            account_today_source: None,
            account_lifetime_tokens: None,
            captured_at: None,
            attempted_at: None,
            error: None,
        }
    }

    #[test]
    fn extract_user_data_dir_handles_equals_space_and_quotes() {
        assert_eq!(
            extract_user_data_dir(r#""Antigravity.exe" --user-data-dir="C:\Users\me\A B" --foo"#),
            Some(r#"C:\Users\me\A B"#.into())
        );
        assert_eq!(
            extract_user_data_dir(r#"Antigravity.exe --user-data-dir C:\data\agy1"#),
            Some(r#"C:\data\agy1"#.into())
        );
        assert_eq!(
            extract_user_data_dir(r#"Antigravity.exe --type=renderer --user-data-dir=C:\x"#),
            Some(r#"C:\x"#.into())
        );
        assert_eq!(extract_user_data_dir(r#"Antigravity.exe --other"#), None);
        // UTF-8 multibyte chars ending in 0xA0 / 0x85 must not falsely act as whitespace boundaries
        assert!(!contains_path_boundary("前缀\u{4E20}c:\\codex", r"c:\codex"));
        assert!(contains_path_boundary(r#"codex.exe "c:\codex""#, r"c:\codex"));
    }

    #[test]
    fn tray_only_gui_is_inactive_while_visible_gui_and_cli_are_active() {
        let tmp = std::env::temp_dir().join(format!("zgs-act-test-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&tmp).unwrap();
        let agy_dir = tmp.join("agy-profile-1");
        fs::create_dir_all(&agy_dir).unwrap();
        fs::write(
            agy_dir.join("app_storage.json"),
            r#"{"agy.onboarding.lastLoginUsername":"\"active@example.com\""}"#,
        )
        .unwrap();

        let paths = AppPaths::for_data_dir(tmp.join("data"));
        let procs = vec![
            ProcessEntry { pid: 100, parent_pid: 1, name: "ZGSTokenBar".into() },
            // Descendant of observer must be ignored!
            ProcessEntry { pid: 101, parent_pid: 100, name: "grok".into() },
            // Tray-only Antigravity (not in visible_pids)
            ProcessEntry { pid: 200, parent_pid: 1, name: "Antigravity".into() },
            // Visible Antigravity browser + child window
            ProcessEntry { pid: 300, parent_pid: 1, name: "Antigravity".into() },
            ProcessEntry { pid: 301, parent_pid: 300, name: "Antigravity".into() },
            // Running Claude CLI
            ProcessEntry { pid: 400, parent_pid: 1, name: "claude".into() },
        ];
        let visible: HashSet<u32> = [301].into_iter().collect();
        let agy_dir_str = agy_dir.to_string_lossy().to_string();
        let snap = detect_from_snapshot(
            &paths,
            &procs,
            100,
            Some(&visible),
            &|pid| match pid {
                300 => Some(format!(r#""Antigravity.exe" --user-data-dir="{agy_dir_str}""#)),
                301 => Some(format!(r#""Antigravity.exe" --type=renderer --user-data-dir="{agy_dir_str}""#)),
                _ => None,
            },
            SystemTime::now(),
        );

        assert_eq!(snap.provider_active.get("antigravity"), Some(&Some(true)));
        assert_eq!(snap.provider_active.get("claude"), Some(&Some(true)));
        assert_eq!(snap.provider_active.get("grok"), Some(&Some(false)));
        assert_eq!(snap.provider_active.get("codex"), Some(&Some(false)));

        let active_hash_full = hash_usage_identity(Some("active@example.com")).unwrap();
        assert_eq!(active_hash_full.len(), 64, "matches .NET full uppercase SHA-256 format");
        let idle_hash_full = hash_usage_identity(Some("idle@example.com")).unwrap();

        let agy_active = mk_card("cockpit:antigravity:1", "antigravity", "cockpit-cache", false, None, Some(&active_hash_full));
        let agy_idle = mk_card("cockpit:antigravity:2", "antigravity", "cockpit-cache", false, None, Some(&idle_hash_full));
        let claude_local = mk_card("claude.account", "claude", "oauth", true, None, None);
        let grok_local = mk_card("grok.local", "grok", "api", true, None, None);

        assert!(snap.is_card_in_use(&agy_active));
        assert!(!snap.is_card_in_use(&agy_idle));
        assert!(snap.is_card_in_use(&claude_local));
        assert!(!snap.is_card_in_use(&grok_local));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_live_auth_json_overrides_stale_cockpit_bind_account_id() {
        let tmp = std::env::temp_dir().join(format!("zgs-codex-act-{}", uuid::Uuid::new_v4().simple()));
        let cockpit_dir = tmp.join("cockpit");
        let codex_home = tmp.join("codex-home");
        let inst_dir = tmp.join("inst-1");
        fs::create_dir_all(&cockpit_dir).unwrap();
        fs::create_dir_all(&codex_home).unwrap();
        fs::create_dir_all(&inst_dir).unwrap();

        fs::write(
            cockpit_dir.join("codex_accounts.json"),
            r#"{"accounts":[
                {"id":"stale_def","email":"stale_def@example.com"},
                {"id":"stale_inst","email":"stale_inst@example.com"},
                {"id":"real_acc","email":"real@example.com"}
            ]}"#,
        )
        .unwrap();
        let inst_str = inst_dir.to_string_lossy().replace('\\', "\\\\");
        fs::write(
            cockpit_dir.join("codex_instances.json"),
            format!(
                r#"{{"defaultSettings":{{"bindAccountId":"stale_def","lastPid":99999}},"instances":[{{"bindAccountId":"stale_inst","lastPid":88888,"userDataDir":"{inst_str}"}}]}}"#
            ),
        )
        .unwrap();
        // Both ~/.codex and inst-1 actually switched to real_acc!
        let auth_json = r#"{"tokens":{"account_id":"acct_real","email":"real@example.com","access_token":"tok"}}"#;
        fs::write(codex_home.join("auth.json"), auth_json).unwrap();
        fs::write(inst_dir.join("auth.json"), auth_json).unwrap();

        let mut paths = AppPaths::for_data_dir(tmp.join("data"));
        paths.cockpit_dir = cockpit_dir;
        paths.codex_home = codex_home;
        paths.bridge_registry = tmp.join("missing-bridge.json");

        let procs = vec![
            ProcessEntry { pid: 100, parent_pid: 1, name: "ZGSTokenBar".into() },
            ProcessEntry { pid: 500, parent_pid: 1, name: "codex".into() },
        ];
        let inst_raw = inst_dir.to_string_lossy().to_string();
        let snap = detect_from_snapshot(
            &paths,
            &procs,
            100,
            Some(&HashSet::new()),
            &|pid| (pid == 500).then(|| format!(r#"codex.exe --home "{inst_raw}""#)),
            SystemTime::now(),
        );

        let real_sel = codex_account_selector("acct_real");
        let real_card = mk_card("codex.real", "codex", "local", true, Some(&real_sel), hash_usage_identity(Some("real@example.com")).as_deref());
        let stale_def_card = mk_card("codex.staledef", "codex", "cockpit", false, Some("codex.0001"), hash_usage_identity(Some("stale_def@example.com")).as_deref());
        let stale_inst_card = mk_card("codex.staleinst", "codex", "cockpit", false, Some("codex.0002"), hash_usage_identity(Some("stale_inst@example.com")).as_deref());

        assert!(snap.is_card_in_use(&real_card));
        assert!(!snap.is_card_in_use(&stale_def_card), "stale defaultSettings.bindAccountId must not mark idle card in-use");
        assert!(!snap.is_card_in_use(&stale_inst_card), "stale instance bindAccountId must not mark idle card in-use");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cockpit_sqlite_instance_registry_and_accounts_keep_idle_gui_window_in_use() {
        let tmp = std::env::temp_dir().join(format!("zgs-sqlite-act-{}", uuid::Uuid::new_v4().simple()));
        let cockpit_dir = tmp.join("cockpit");
        let codex_home = tmp.join("codex-default");
        let pro2_dir = tmp.join("codex-pro2");
        fs::create_dir_all(&cockpit_dir).unwrap();
        fs::create_dir_all(&codex_home).unwrap();
        fs::create_dir_all(&pro2_dir).unwrap();

        // Stale legacy JSON has a dead PID 32844 and wrong account binding.
        let pro2_escaped = pro2_dir.to_string_lossy().replace('\\', "\\\\");
        fs::write(
            cockpit_dir.join("codex_instances.json"),
            format!(
                r#"{{"defaultSettings":{{"bindAccountId":"codex_old","lastPid":11111}},"instances":[{{"bindAccountId":"codex_old","lastPid":32844,"userDataDir":"{pro2_escaped}"}}]}}"#
            ),
        )
        .unwrap();

        // Authoritative SQLite tables record live PID 60940 for pro2 and current email summaries.
        let reg_db = cockpit_dir.join("instance_registry.sqlite");
        let prof_json = serde_json::json!({
            "id": "inst-pro2",
            "name": "pro2",
            "bindAccountId": "codex_pro2",
            "lastPid": 60940,
            "userDataDir": pro2_dir.to_string_lossy(),
        })
        .to_string()
        .replace('\'', "''");
        let state_json = serde_json::json!({
            "active": true,
            "defaults": {
                "bindAccountId": "codex_def",
                "lastPid": 60900
            }
        })
        .to_string()
        .replace('\'', "''");
        let pro2_sql_dir = pro2_dir.to_string_lossy().replace('\'', "''");
        assert!(crate::agy_db::test_helpers::create_sqlite_fixture_db(
            &reg_db,
            true,
            &format!(
                "CREATE TABLE instance_registry (registry TEXT PRIMARY KEY, active INTEGER NOT NULL, state TEXT NOT NULL);
                 CREATE TABLE instance_profiles (registry TEXT NOT NULL, position INTEGER NOT NULL, instance_id TEXT NOT NULL, user_data_dir TEXT NOT NULL, account_id TEXT, profile TEXT NOT NULL, PRIMARY KEY(registry, position));
                 INSERT INTO instance_registry VALUES ('codex_instances.json', 1, '{state_json}');
                 INSERT INTO instance_profiles VALUES ('codex_instances.json', 0, 'inst-pro2', '{pro2_sql_dir}', 'codex_pro2', '{prof_json}');"
            ),
        ));

        let acc_db = cockpit_dir.join("codex_accounts.sqlite");
        assert!(crate::agy_db::test_helpers::create_sqlite_fixture_db(
            &acc_db,
            true,
            "CREATE TABLE summaries (source INTEGER NOT NULL, position INTEGER NOT NULL, account_id TEXT NOT NULL, email TEXT NOT NULL, name TEXT, created_at INTEGER NOT NULL, last_used INTEGER NOT NULL, plan_type TEXT, PRIMARY KEY(source, position));
             INSERT INTO summaries VALUES (0, 0, 'codex_def', 'def@example.com', 'Def', 1, 2, 'chatgptpro');
             INSERT INTO summaries VALUES (0, 1, 'codex_pro2', 'pro2@example.com', 'Pro2', 1, 2, 'chatgptpro');
             INSERT INTO summaries VALUES (0, 2, 'codex_idle', 'idle@example.com', 'Idle', 1, 2, 'chatgptpro');",
        ));

        let mut paths = AppPaths::for_data_dir(tmp.join("data"));
        paths.cockpit_dir = cockpit_dir.clone();
        paths.codex_home = codex_home;
        paths.bridge_registry = tmp.join("missing-bridge.json");

        // `discover_codex_homes` finds `pro2_dir` from SQLite even if absent from JSON.
        assert!(
            paths
                .discover_codex_homes()
                .iter()
                .any(|p| crate::paths::normalize_cmp(p) == crate::paths::normalize_cmp(&pro2_dir))
        );

        // ChatGPT.exe GUI windows (PIDs 60900 and 60940) are open and idle (>5m without session writes,
        // and cmdline only has `--user-data-dir=...codex-app-data`, NOT `CODEX_HOME`).
        let procs = vec![
            ProcessEntry { pid: 100, parent_pid: 1, name: "ZGSTokenBar".into() },
            ProcessEntry { pid: 60900, parent_pid: 1, name: "ChatGPT".into() },
            ProcessEntry { pid: 60940, parent_pid: 1, name: "ChatGPT".into() },
        ];
        let visible: HashSet<u32> = [60900, 60940].into_iter().collect();
        let snap = detect_from_snapshot(
            &paths,
            &procs,
            100,
            Some(&visible),
            &|pid| match pid {
                60900 | 60940 => Some(r#""ChatGPT.exe" --user-data-dir="C:\Users\alice\AppData\Local\codex-app-data\h1""#.into()),
                _ => None,
            },
            SystemTime::now(),
        );

        // Closed WAL DB reads MUST NOT leave -wal or -shm sidecar files behind.
        assert!(!cockpit_dir.join("instance_registry.sqlite-wal").exists());
        assert!(!cockpit_dir.join("instance_registry.sqlite-shm").exists());
        assert!(!cockpit_dir.join("codex_accounts.sqlite-wal").exists());

        let def_card = mk_card("codex.def", "codex", "cockpit", false, None, hash_usage_identity(Some("def@example.com")).as_deref());
        let pro2_card = mk_card("codex.pro2", "codex", "cockpit", false, None, hash_usage_identity(Some("pro2@example.com")).as_deref());
        let idle_card = mk_card("codex.idle", "codex", "cockpit", false, None, hash_usage_identity(Some("idle@example.com")).as_deref());

        assert!(snap.is_card_in_use(&def_card));
        assert!(snap.is_card_in_use(&pro2_card), "pro2 live PID 60940 from SQLite must stay in-use");
        assert!(!snap.is_card_in_use(&idle_card));

        let _ = fs::remove_dir_all(&tmp);
    }
}
