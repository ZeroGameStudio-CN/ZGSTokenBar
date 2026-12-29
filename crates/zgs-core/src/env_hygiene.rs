use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Sanitization plan for spawning an external `agy.exe` CLI subprocess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyCliEnvPlan {
    pub remove_keys: Vec<String>,
    pub set_vars: Vec<(String, String)>,
}

/// Query the real Windows user profile directory from the OS user token
/// (`GetUserProfileDirectoryW`), which is immune to `USERPROFILE` environment
/// variable overrides from isolated agent launchers (such as Cockpit Tools).
pub fn os_user_profile_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(p) = win32_user_profile_dir() {
            return Some(p);
        }
    }
    homedrive_homepath_fallback()
}

#[cfg(windows)]
fn win32_user_profile_dir() -> Option<PathBuf> {
    static CACHED: OnceLock<Option<PathBuf>> = OnceLock::new();
    CACHED.get_or_init(query_win32_user_profile_dir).clone()
}

#[cfg(windows)]
fn query_win32_user_profile_dir() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::TOKEN_QUERY;
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    #[link(name = "userenv")]
    unsafe extern "system" {
        fn GetUserProfileDirectoryW(
            h_token: *mut core::ffi::c_void,
            lp_profile_dir: *mut u16,
            lpcch_size: *mut u32,
        ) -> i32;
    }

    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return None;
        }
        let mut len: u32 = 0;
        let _ = GetUserProfileDirectoryW(token.0, std::ptr::null_mut(), &mut len);
        let result = if len > 1 && len <= 32_768 {
            let mut buf = vec![0u16; len as usize];
            if GetUserProfileDirectoryW(token.0, buf.as_mut_ptr(), &mut len) != 0 {
                let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                if nul > 0 {
                    Some(PathBuf::from(OsString::from_wide(&buf[..nul])))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        let _ = CloseHandle(token);
        result
    }
}

fn homedrive_homepath_fallback() -> Option<PathBuf> {
    let drive = std::env::var("HOMEDRIVE").ok()?;
    let path = std::env::var("HOMEPATH").ok()?;
    let drive = drive.trim();
    let path = path.trim();
    if drive.is_empty() || path.is_empty() {
        return None;
    }
    let combined = PathBuf::from(format!("{drive}{path}"));
    if has_known_isolated_agent_segment(&combined) {
        return None;
    }
    Some(combined)
}

fn normalize_path_key(raw: &str) -> String {
    let mut s = raw.trim().replace('/', "\\").to_ascii_lowercase();
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    s
}

fn has_known_isolated_agent_segment(path: &Path) -> bool {
    let norm = normalize_path_key(&path.to_string_lossy());
    let parts: Vec<&str> = norm.split('\\').filter(|p| !p.is_empty()).collect();
    if parts.contains(&"cockpittools-antigravity") {
        return true;
    }
    parts.windows(2).any(|w| {
        matches!(w[0], ".cockpit_tools" | ".antigravity_cockpit") && w[1] == "instances"
    })
}

fn lookup_env_ci<'a>(vars: &'a BTreeMap<String, (String, String)>, upper_key: &str) -> Option<&'a str> {
    vars.get(upper_key)
        .map(|(_, v)| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

/// Detect whether `candidate` is an isolated Antigravity/CockpitTools agent home
/// rather than the user's real profile or an explicit test temp home.
pub fn is_isolated_agent_home(
    candidate: &Path,
    os_profile_dir: Option<&Path>,
    vars: &BTreeMap<String, (String, String)>,
) -> bool {
    let cand_norm = normalize_path_key(&candidate.to_string_lossy());
    if cand_norm.is_empty() {
        return false;
    }
    if let Some(real) = os_profile_dir {
        if cand_norm == normalize_path_key(&real.to_string_lossy()) {
            return false;
        }
    }
    if has_known_isolated_agent_segment(candidate) {
        return true;
    }
    // Dynamic correlation: another launcher isolated USERPROFILE and pointed
    // ANTIGRAVITY_GEMINI_DIR or ANTIGRAVITY_APP_DATA_DIR into `<candidate>\.gemini`.
    if os_profile_dir.is_some() {
        let gemini_prefix = format!("{cand_norm}\\.gemini");
        for key in ["ANTIGRAVITY_GEMINI_DIR", "ANTIGRAVITY_APP_DATA_DIR"] {
            if let Some(val) = lookup_env_ci(vars, key) {
                let v_norm = normalize_path_key(val);
                if v_norm == gemini_prefix
                    || v_norm
                        .strip_prefix(&gemini_prefix)
                        .is_some_and(|rest| rest.starts_with('\\'))
                {
                    return true;
                }
            }
        }
    }
    false
}

fn is_agy_child_strip_var(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    upper.starts_with("ANTIGRAVITY_") || upper.starts_with("AGY_") || upper.starts_with("JETSKI_")
}

fn is_detached_app_strip_var(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    if upper == "ANTIGRAVITY_DATA_DIR" {
        // Explicit ZGSTokenBar data-root override used by tests and custom setups.
        return false;
    }
    upper.starts_with("ANTIGRAVITY_") || upper.starts_with("AGY_") || upper.starts_with("JETSKI_")
}

fn is_antigravity_shim_path_entry(entry: &str, explicit_shim_dir_norm: Option<&str>) -> bool {
    let norm = normalize_path_key(entry);
    if norm.is_empty() {
        return false;
    }
    if let Some(shim) = explicit_shim_dir_norm {
        if !shim.is_empty() && norm == shim {
            return true;
        }
    }
    norm.contains("\\plugin_cli_shims\\agy-plugin-cli-")
}

fn strip_antigravity_shims_from_path(raw_path: &str, explicit_shim_dir: Option<&str>) -> Option<String> {
    let explicit_norm = explicit_shim_dir.map(normalize_path_key);
    let mut changed = false;
    let mut kept = Vec::new();
    for entry in raw_path.split(';') {
        if is_antigravity_shim_path_entry(entry, explicit_norm.as_deref()) {
            changed = true;
            continue;
        }
        kept.push(entry);
    }
    if changed {
        Some(kept.join(";"))
    } else {
        None
    }
}

fn is_polluted_gemini_home(val: &str, polluted_home_norms: &[String]) -> bool {
    let norm = normalize_path_key(val);
    if norm.is_empty() {
        return false;
    }
    if has_known_isolated_agent_segment(Path::new(val)) {
        return true;
    }
    polluted_home_norms.iter().any(|home| {
        norm == *home
            || norm
                .strip_prefix(home.as_str())
                .is_some_and(|rest| rest.starts_with('\\'))
    })
}

fn collect_env_map<I, K, V>(iter: I) -> BTreeMap<String, (String, String)>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<String>,
    V: Into<String>,
{
    let mut vars = BTreeMap::new();
    for (k, v) in iter {
        let k = k.into();
        let v = v.into();
        vars.insert(k.to_ascii_uppercase(), (k, v));
    }
    vars
}

/// Resolve the effective user home directory, recovering the real Windows user
/// profile if `USERPROFILE` / `HOME` was redirected into an isolated
/// CockpitTools/Antigravity agent directory.
pub fn resolve_user_home() -> PathBuf {
    let vars = collect_env_map(std::env::vars());
    let os_profile = os_user_profile_dir();
    resolve_user_home_from_env(&vars, os_profile.as_deref())
}

pub fn resolve_user_home_from_env(
    vars: &BTreeMap<String, (String, String)>,
    os_profile_dir: Option<&Path>,
) -> PathBuf {
    let raw = lookup_env_ci(vars, "USERPROFILE").or_else(|| lookup_env_ci(vars, "HOME"));
    match raw {
        Some(val) => {
            let candidate = PathBuf::from(val);
            if is_isolated_agent_home(&candidate, os_profile_dir, vars) {
                if let Some(real) = os_profile_dir {
                    return real.to_path_buf();
                }
            }
            candidate
        }
        None => os_profile_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(".")),
    }
}

/// Sanitize a process environment map before relaunching `ZGSTokenBar.exe`
/// outside an agent host Job Object (non-isolated desktop mode).
pub fn sanitize_detached_app_env(vars: &mut BTreeMap<String, (String, String)>) {
    let os_profile = os_user_profile_dir();
    sanitize_detached_app_env_with_profile(vars, os_profile.as_deref());
}

pub fn sanitize_detached_app_env_with_profile(
    vars: &mut BTreeMap<String, (String, String)>,
    os_profile_dir: Option<&Path>,
) {
    let explicit_shim_dir = lookup_env_ci(vars, "ANTIGRAVITY_PLUGIN_SHIM_DIR").map(str::to_string);
    let mut polluted_home_norms = Vec::new();

    if let Some(real) = os_profile_dir {
        let real_str = real.to_string_lossy().to_string();
        if let Some(up) = lookup_env_ci(vars, "USERPROFILE").map(str::to_string) {
            if is_isolated_agent_home(Path::new(&up), Some(real), vars) {
                polluted_home_norms.push(normalize_path_key(&up));
                let orig_key = vars
                    .get("USERPROFILE")
                    .map(|(k, _)| k.clone())
                    .unwrap_or_else(|| "USERPROFILE".to_string());
                vars.insert("USERPROFILE".to_string(), (orig_key, real_str.clone()));
            }
        }
        if let Some(home) = lookup_env_ci(vars, "HOME").map(str::to_string) {
            let home_norm = normalize_path_key(&home);
            if polluted_home_norms.contains(&home_norm)
                || is_isolated_agent_home(Path::new(&home), Some(real), vars)
            {
                let orig_key = vars
                    .get("HOME")
                    .map(|(k, _)| k.clone())
                    .unwrap_or_else(|| "HOME".to_string());
                vars.insert("HOME".to_string(), (orig_key, real_str));
            }
        }
    }

    if let Some((path_key, path_val)) = vars.get("PATH").cloned() {
        if let Some(cleaned) =
            strip_antigravity_shims_from_path(&path_val, explicit_shim_dir.as_deref())
        {
            vars.insert("PATH".to_string(), (path_key, cleaned));
        }
    }

    if let Some(gemini_home) = lookup_env_ci(vars, "GEMINI_HOME_DIR") {
        if is_polluted_gemini_home(gemini_home, &polluted_home_norms) {
            vars.remove("GEMINI_HOME_DIR");
        }
    }

    vars.retain(|_, (k, _)| !is_detached_app_strip_var(k));
}

/// Compute exact env removals and overrides needed to run `agy.exe` cleanly
/// without inheriting host Antigravity/CockpitTools isolation state.
pub fn compute_agy_cli_env_plan(
    vars: &BTreeMap<String, (String, String)>,
    os_profile_dir: Option<&Path>,
) -> AgyCliEnvPlan {
    let explicit_shim_dir = lookup_env_ci(vars, "ANTIGRAVITY_PLUGIN_SHIM_DIR").map(str::to_string);
    let mut remove_keys = Vec::new();
    let mut set_vars = Vec::new();
    let mut polluted_home_norms = Vec::new();

    for (_, (k, _)) in vars {
        if is_agy_child_strip_var(k) {
            remove_keys.push(k.clone());
        }
    }

    if let Some(real) = os_profile_dir {
        let real_str = real.to_string_lossy().to_string();
        if let Some(up) = lookup_env_ci(vars, "USERPROFILE") {
            if is_isolated_agent_home(Path::new(up), Some(real), vars) {
                polluted_home_norms.push(normalize_path_key(up));
                let orig_key = vars
                    .get("USERPROFILE")
                    .map(|(k, _)| k.clone())
                    .unwrap_or_else(|| "USERPROFILE".to_string());
                set_vars.push((orig_key, real_str.clone()));
            }
        }
        if let Some(home) = lookup_env_ci(vars, "HOME") {
            let home_norm = normalize_path_key(home);
            if polluted_home_norms.contains(&home_norm)
                || is_isolated_agent_home(Path::new(home), Some(real), vars)
            {
                let orig_key = vars
                    .get("HOME")
                    .map(|(k, _)| k.clone())
                    .unwrap_or_else(|| "HOME".to_string());
                set_vars.push((orig_key, real_str));
            }
        }
    }

    if let Some((gemini_key, gemini_val)) = vars.get("GEMINI_HOME_DIR") {
        if is_polluted_gemini_home(gemini_val, &polluted_home_norms) {
            remove_keys.push(gemini_key.clone());
        }
    }

    if let Some((path_key, path_val)) = vars.get("PATH") {
        if let Some(cleaned) =
            strip_antigravity_shims_from_path(path_val, explicit_shim_dir.as_deref())
        {
            set_vars.push((path_key.clone(), cleaned));
        }
    }

    AgyCliEnvPlan {
        remove_keys,
        set_vars,
    }
}

/// Apply a precomputed sanitization plan to a `tokio::process::Command`.
pub fn apply_agy_cli_env_plan(cmd: &mut tokio::process::Command, plan: &AgyCliEnvPlan) {
    for key in &plan.remove_keys {
        cmd.env_remove(key);
    }
    for (key, val) in &plan.set_vars {
        cmd.env(key, val);
    }
}

/// Apply host-agent environment hygiene directly to a `tokio::process::Command`
/// before spawning `agy.exe`.
pub fn configure_agy_cli_command(cmd: &mut tokio::process::Command) {
    let vars = collect_env_map(
        std::env::vars_os()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())),
    );
    let os_profile = os_user_profile_dir();
    let plan = compute_agy_cli_env_plan(&vars, os_profile.as_deref());
    apply_agy_cli_env_plan(cmd, &plan);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map_of(pairs: &[(&str, &str)]) -> BTreeMap<String, (String, String)> {
        collect_env_map(pairs.iter().map(|(k, v)| (*k, *v)))
    }

    fn val<'a>(vars: &'a BTreeMap<String, (String, String)>, key: &str) -> Option<&'a str> {
        vars.get(&key.to_ascii_uppercase()).map(|(_, v)| v.as_str())
    }

    #[test]
    fn detached_app_strips_antigravity_isolation_and_restores_userprofile() {
        let isolated = r"C:\Users\alice\AppData\Local\CockpitTools-Antigravity\61ca0e02-7e95-466f-933b-d0adad38e265";
        let shim = format!(r"{isolated}\.gemini\antigravity\plugin_cli_shims\agy-plugin-cli-1574601909");
        let path_val = format!(r"C:\Program Files\PowerShell\7;{shim};C:\Windows\System32");
        let mut vars = map_of(&[
            ("USERPROFILE", isolated),
            ("HOME", isolated),
            ("APPDATA", r"C:\Users\alice\AppData\Roaming"),
            ("LOCALAPPDATA", r"C:\Users\alice\AppData\Local"),
            ("HTTP_PROXY", "127.0.0.1:7897"),
            ("ANTIGRAVITY_AGENT", "1"),
            ("ANTIGRAVITY_CREDENTIAL_SCOPE", "u6cc1bf3a255af9d7"),
            ("ANTIGRAVITY_GEMINI_DIR", &format!(r"{isolated}\.gemini")),
            ("ANTIGRAVITY_APP_DATA_DIR", &format!(r"{isolated}/.gemini/antigravity")),
            ("ANTIGRAVITY_PLUGIN_SHIM_DIR", &shim),
            ("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1"),
            ("AGY_BROWSER_ACTIVE_PORT_FILE", r"C:\tmp\DevToolsActivePort"),
            ("JETSKI_APP_DATA_DIR", r"C:\Users\alice\.gemini\antigravity"),
            ("PATH", &path_val),
        ]);

        sanitize_detached_app_env_with_profile(&mut vars, Some(Path::new(r"C:\Users\alice")));

        assert_eq!(val(&vars, "USERPROFILE"), Some(r"C:\Users\alice"));
        assert_eq!(val(&vars, "HOME"), Some(r"C:\Users\alice"));
        assert_eq!(val(&vars, "APPDATA"), Some(r"C:\Users\alice\AppData\Roaming"));
        assert_eq!(val(&vars, "HTTP_PROXY"), Some("127.0.0.1:7897"));
        assert_eq!(
            val(&vars, "PATH"),
            Some(r"C:\Program Files\PowerShell\7;C:\Windows\System32")
        );
        for stripped in [
            "ANTIGRAVITY_AGENT",
            "ANTIGRAVITY_CREDENTIAL_SCOPE",
            "ANTIGRAVITY_GEMINI_DIR",
            "ANTIGRAVITY_APP_DATA_DIR",
            "ANTIGRAVITY_PLUGIN_SHIM_DIR",
            "AGY_CLI_FORCE_FILE_TOKEN_STORAGE",
            "AGY_BROWSER_ACTIVE_PORT_FILE",
            "JETSKI_APP_DATA_DIR",
        ] {
            assert!(val(&vars, stripped).is_none(), "{stripped} should be stripped");
        }
    }

    #[test]
    fn detached_app_preserves_explicit_antigravity_data_dir_but_agy_child_strips_it() {
        let vars = map_of(&[
            ("USERPROFILE", r"C:\Users\alice"),
            ("ANTIGRAVITY_DATA_DIR", r"D:\custom\agy-data"),
            ("ANTIGRAVITY_CREDENTIAL_SCOPE", "u6cc1bf3a255af9d7"),
            ("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1"),
        ]);

        let mut app_vars = vars.clone();
        sanitize_detached_app_env_with_profile(&mut app_vars, Some(Path::new(r"C:\Users\alice")));
        assert_eq!(val(&app_vars, "ANTIGRAVITY_DATA_DIR"), Some(r"D:\custom\agy-data"));
        assert!(val(&app_vars, "ANTIGRAVITY_CREDENTIAL_SCOPE").is_none());
        assert!(val(&app_vars, "AGY_CLI_FORCE_FILE_TOKEN_STORAGE").is_none());

        let plan = compute_agy_cli_env_plan(&vars, Some(Path::new(r"C:\Users\alice")));
        assert!(plan.remove_keys.iter().any(|k| k == "ANTIGRAVITY_DATA_DIR"));
        assert!(plan.remove_keys.iter().any(|k| k == "ANTIGRAVITY_CREDENTIAL_SCOPE"));
        assert!(plan.remove_keys.iter().any(|k| k == "AGY_CLI_FORCE_FILE_TOKEN_STORAGE"));
        assert!(plan.set_vars.is_empty());
    }

    #[test]
    fn preserves_intentional_test_userprofile_inside_agent_shell() {
        let mut vars = map_of(&[
            ("USERPROFILE", r"C:\Users\alice\AppData\Local\Temp\ztb-test-123"),
            ("ANTIGRAVITY_AGENT", "1"),
            ("ANTIGRAVITY_GEMINI_DIR", r"C:\Users\alice\.gemini"),
            ("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1"),
        ]);

        sanitize_detached_app_env_with_profile(&mut vars, Some(Path::new(r"C:\Users\alice")));

        assert_eq!(
            val(&vars, "USERPROFILE"),
            Some(r"C:\Users\alice\AppData\Local\Temp\ztb-test-123")
        );
        assert!(val(&vars, "ANTIGRAVITY_AGENT").is_none());
        assert!(val(&vars, "AGY_CLI_FORCE_FILE_TOKEN_STORAGE").is_none());
        assert!(val(&vars, "HOME").is_none());
    }

    #[test]
    fn dynamic_correlation_recovers_nonstandard_isolated_launcher_home() {
        let vars = map_of(&[
            ("USERPROFILE", r"D:\sandbox\custom-antigravity-iso"),
            ("ANTIGRAVITY_GEMINI_DIR", r"D:/sandbox/custom-antigravity-iso/.gemini"),
            ("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "true"),
        ]);

        let plan = compute_agy_cli_env_plan(&vars, Some(Path::new(r"C:\Users\alice")));
        assert!(plan
            .set_vars
            .iter()
            .any(|(k, v)| k == "USERPROFILE" && v == r"C:\Users\alice"));
        assert!(plan.remove_keys.iter().any(|k| k == "ANTIGRAVITY_GEMINI_DIR"));
        assert!(plan
            .remove_keys
            .iter()
            .any(|k| k == "AGY_CLI_FORCE_FILE_TOKEN_STORAGE"));
    }

    #[test]
    fn resolve_user_home_recovers_polluted_profile_and_keeps_normal() {
        let real = Path::new(r"C:\Users\alice");
        let polluted = map_of(&[(
            "USERPROFILE",
            r"C:\Users\alice\AppData\Local\CockpitTools-Antigravity\abc-123",
        )]);
        assert_eq!(resolve_user_home_from_env(&polluted, Some(real)), real);

        let normal_test = map_of(&[("USERPROFILE", r"D:\temp\isolated-test-home")]);
        assert_eq!(
            resolve_user_home_from_env(&normal_test, Some(real)),
            PathBuf::from(r"D:\temp\isolated-test-home")
        );
    }

    #[cfg(windows)]
    #[test]
    fn os_user_profile_dir_returns_existing_profile() {
        let dir = os_user_profile_dir().expect("Windows user profile dir should resolve");
        assert!(dir.is_dir(), "expected existing directory: {}", dir.display());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn apply_agy_cli_env_plan_sanitizes_spawned_child_env() {
        let isolated = r"C:\Users\alice\AppData\Local\CockpitTools-Antigravity\61ca0e02-7e95-466f-933b-d0adad38e265";
        let polluted = map_of(&[
            ("USERPROFILE", isolated),
            ("ANTIGRAVITY_CREDENTIAL_SCOPE", "u6cc1bf3a255af9d7"),
            ("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1"),
            ("GEMINI_HOME_DIR", &format!(r"{isolated}\.gemini")),
        ]);
        let plan = compute_agy_cli_env_plan(&polluted, Some(Path::new(r"C:\Users\alice")));

        let mut cmd = tokio::process::Command::new("cmd.exe");
        cmd.args(["/d", "/s", "/v:off", "/c", "set"])
            .env("USERPROFILE", isolated)
            .env("ANTIGRAVITY_CREDENTIAL_SCOPE", "u6cc1bf3a255af9d7")
            .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
            .env("GEMINI_HOME_DIR", format!(r"{isolated}\.gemini"))
            .creation_flags(0x0800_0000);
        apply_agy_cli_env_plan(&mut cmd, &plan);

        let out = cmd.output().await.expect("spawn cmd.exe");
        assert!(out.status.success());
        let env_map: BTreeMap<String, String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|line| {
                let (k, v) = line.trim_end_matches('\r').split_once('=')?;
                Some((k.to_ascii_uppercase(), v.to_string()))
            })
            .collect();
        assert_eq!(env_map.get("USERPROFILE").map(String::as_str), Some(r"C:\Users\alice"));
        assert!(!env_map.contains_key("ANTIGRAVITY_CREDENTIAL_SCOPE"));
        assert!(!env_map.contains_key("AGY_CLI_FORCE_FILE_TOKEN_STORAGE"));
        assert!(!env_map.contains_key("GEMINI_HOME_DIR"));
    }
}
