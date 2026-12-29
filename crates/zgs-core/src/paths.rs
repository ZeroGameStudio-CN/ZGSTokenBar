use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

/// .NET DateTime ticks at Unix epoch (1970-01-01T00:00:00Z).
pub const DOTNET_EPOCH_TICKS: i64 = 621_355_968_000_000_000;
pub const TICKS_PER_SECOND: i64 = 10_000_000;
pub const TICKS_PER_NANOSECOND_DIV: i64 = 100;

pub fn datetime_to_dotnet_ticks(dt: DateTime<Utc>) -> i64 {
    DOTNET_EPOCH_TICKS
        .saturating_add(dt.timestamp().saturating_mul(TICKS_PER_SECOND))
        .saturating_add((dt.timestamp_subsec_nanos() as i64) / TICKS_PER_NANOSECOND_DIV)
}

pub fn system_time_to_dotnet_ticks(st: std::time::SystemTime) -> i64 {
    let dt: DateTime<Utc> = st.into();
    datetime_to_dotnet_ticks(dt)
}

pub fn dotnet_ticks_to_datetime(ticks: i64) -> Option<DateTime<Utc>> {
    let since_unix = ticks.checked_sub(DOTNET_EPOCH_TICKS)?;
    let secs = since_unix.div_euclid(TICKS_PER_SECOND);
    let nanos = (since_unix.rem_euclid(TICKS_PER_SECOND) as u32) * 100;
    DateTime::from_timestamp(secs, nanos)
}

pub fn sha256_hex(input: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input);
    hex::encode(hasher.finalize())
}

pub fn user_home() -> PathBuf {
    crate::env_hygiene::resolve_user_home()
}

pub fn appdata_roaming() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join("AppData").join("Roaming"))
}

pub fn appdata_local() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join("AppData").join("Local"))
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub isolated_data_root: bool,
    pub cockpit_dir: PathBuf,
    pub codex_home: PathBuf,
    pub agy_dir: PathBuf,
    pub cockpit_agy_root: PathBuf,
    pub claude_dir: PathBuf,
    pub grok_dir: PathBuf,
    pub bridge_registry: PathBuf,
}

impl AppPaths {
    pub fn resolve() -> Self {
        let default_data = appdata_roaming().join("ZGSTokenBar");
        let (data_dir, isolated_data_root) = match std::env::var("ZGSTOKENBAR_DATA_DIRECTORY") {
            Ok(v) if !v.trim().is_empty() => {
                let p = PathBuf::from(v.trim());
                let same = normalize_cmp(&p) == normalize_cmp(&default_data);
                (p, !same)
            }
            _ => (default_data, false),
        };
        let home = user_home();
        let cockpit_dir = env_path("COCKPIT_TOOLS_DATA_DIR")
            .unwrap_or_else(|| home.join(".antigravity_cockpit"));
        let codex_home = env_path("CODEX_HOME").unwrap_or_else(|| home.join(".codex"));
        let explicit_agy = env_path("ANTIGRAVITY_DATA_DIR");
        let agy_dir = explicit_agy
            .clone()
            .unwrap_or_else(|| home.join(".gemini").join("antigravity"));
        let local_appdata = appdata_local();
        let cockpit_agy_root = env_path("COCKPIT_ANTIGRAVITY_ROOT").unwrap_or_else(|| {
            if isolated_data_root && explicit_agy.is_some() {
                if let Some(real_prof) = crate::env_hygiene::os_user_profile_dir() {
                    let host_local = real_prof.join("AppData").join("Local");
                    if normalize_cmp(&local_appdata) == normalize_cmp(&host_local) {
                        return data_dir.join("cockpit-tools-antigravity");
                    }
                }
            }
            local_appdata.join("CockpitTools-Antigravity")
        });
        let claude_dir = env_path("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude"));
        let grok_dir = env_path("GROK_HOME").unwrap_or_else(|| home.join(".grok"));
        let bridge_registry = local_appdata
            .join("ZGS")
            .join("codex-home-bridge")
            .join("instances.json");
        Self {
            data_dir,
            isolated_data_root,
            cockpit_dir,
            codex_home,
            agy_dir,
            cockpit_agy_root,
            claude_dir,
            grok_dir,
            bridge_registry,
        }
    }

    pub fn for_data_dir(data_dir: PathBuf) -> Self {
        let mut p = Self::resolve();
        p.cockpit_agy_root = data_dir.join("cockpit-tools-antigravity");
        p.data_dir = data_dir;
        p.isolated_data_root = true;
        p
    }

    pub fn settings_path(&self) -> PathBuf {
        self.data_dir.join("settings.json")
    }

    pub fn codex_ledger_path(&self) -> PathBuf {
        self.data_dir.join("codex-token-usage-index.json")
    }

    pub fn external_ledger_path(&self) -> PathBuf {
        self.data_dir.join("provider-token-ledger-v1.json")
    }

    pub fn quota_cache_path(&self) -> PathBuf {
        self.data_dir.join("quota-cache.json")
    }

    pub fn quota_rate_history_path(&self) -> PathBuf {
        self.data_dir.join("quota-rate-history.json")
    }

    pub fn codex_quota_token_history_path(&self) -> PathBuf {
        self.data_dir.join("codex-quota-token-history.json")
    }

    pub fn codex_quota_calibration_cache_path(&self) -> PathBuf {
        self.data_dir.join("codex-quota-calibration-v1.json")
    }

    pub fn network_history_path(&self) -> PathBuf {
        self.data_dir.join("network-traffic-history.json")
    }

    pub fn codex_imports_path(&self) -> PathBuf {
        self.data_dir.join("codex-imports.v1.dpapi")
    }

    pub fn provider_accounts_path(&self) -> PathBuf {
        self.data_dir.join("provider-accounts.v1.dpapi")
    }

    pub fn cockpit_accounts_path(&self) -> PathBuf {
        self.data_dir.join("cockpit-accounts.json")
    }

    /// Discover all active Codex homes: default + bridge instances + Cockpit instances.
    pub fn discover_codex_homes(&self) -> Vec<PathBuf> {
        let mut homes = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut push = |p: PathBuf| {
            let key = normalize_cmp(&p);
            if !key.is_empty() && seen.insert(key) {
                homes.push(p);
            }
        };
        push(self.codex_home.clone());
        if let Ok(raw) = fs::read_to_string(&self.bridge_registry) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(arr) = val.get("instances").and_then(|v| v.as_array()) {
                    for item in arr {
                        if let Some(h) = item.get("codexHome").and_then(|v| v.as_str()) {
                            if !h.trim().is_empty() {
                                push(PathBuf::from(h.trim()));
                            }
                        }
                    }
                }
            }
        }
        let registry_db = self.cockpit_dir.join("instance_registry.sqlite");
        if let Some(rows) = crate::agy_db::query_readonly_text_rows(
            &registry_db,
            "SELECT user_data_dir, profile FROM instance_profiles WHERE registry = 'codex_instances.json' ORDER BY position ASC",
            2,
        ) {
            for row in rows {
                if let Some(h) = row.first().and_then(|v| v.as_deref())
                    && !h.trim().is_empty()
                {
                    push(PathBuf::from(h.trim()));
                }
                if let Some(prof_raw) = row.get(1).and_then(|v| v.as_deref())
                    && let Ok(item) = serde_json::from_str::<serde_json::Value>(prof_raw)
                {
                    for key in ["user_data_dir", "userDataDir", "codexHome", "codex_home"] {
                        if let Some(h) = item.get(key).and_then(|v| v.as_str())
                            && !h.trim().is_empty()
                        {
                            push(PathBuf::from(h.trim()));
                        }
                    }
                }
            }
        }
        let cockpit_instances = self.cockpit_dir.join("codex_instances.json");
        if let Ok(raw) = fs::read_to_string(&cockpit_instances) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(arr) = val.get("instances").and_then(|v| v.as_array()) {
                    for item in arr {
                        for key in ["user_data_dir", "userDataDir", "codexHome", "codex_home"] {
                            if let Some(h) = item.get(key).and_then(|v| v.as_str()) {
                                if !h.trim().is_empty() {
                                    push(PathBuf::from(h.trim()));
                                }
                            }
                        }
                    }
                }
            }
        }
        homes
    }

    /// Discover all Antigravity data roots (`~/.gemini/antigravity` plus isolated
    /// `%LOCALAPPDATA%\CockpitTools-Antigravity\<instance-uuid>\.gemini\antigravity` instances).
    pub fn discover_agy_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut push = |p: PathBuf| {
            let key = normalize_cmp(&p);
            if !key.is_empty() && seen.insert(key) {
                dirs.push(p);
            }
        };
        push(self.agy_dir.clone());
        if let Ok(entries) = fs::read_dir(&self.cockpit_agy_root) {
            let mut subdirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            subdirs.sort();
            for sub in subdirs {
                let cand = sub.join(".gemini").join("antigravity");
                if cand.is_dir() {
                    push(cand);
                }
            }
        }
        dirs
    }
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

pub fn normalize_cmp(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    s.trim_end_matches('\\').to_ascii_lowercase()
}

/// Cross-process lock file matching existing `.wmt.lock` convention.
pub struct FileLock {
    _file: File,
}

impl FileLock {
    pub fn acquire(target: &Path, timeout: Duration) -> io::Result<Self> {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let file_name = target
            .file_name()
            .map(|n| format!(".{}.wmt.lock", n.to_string_lossy()))
            .unwrap_or_else(|| ".lock.wmt.lock".to_string());
        let lock_path = target.with_file_name(file_name);
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(file) = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&lock_path)
            {
                if try_lock_exclusive(&file) {
                    return Ok(Self { _file: file });
                }
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!("Timed out acquiring lock for {}", target.display()),
                ));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

fn try_lock_exclusive(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx};
    use windows::Win32::System::IO::OVERLAPPED;

    let handle = HANDLE(file.as_raw_handle());
    let mut overlapped = OVERLAPPED::default();
    unsafe {
        LockFileEx(
            handle,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            Some(0),
            1,
            0,
            &mut overlapped,
        )
        .is_ok()
    }
}

/// Atomically write bytes to `path` while holding its cross-process lock.
pub fn atomic_write_locked(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let _lock = FileLock::acquire(path, Duration::from_secs(5))?;
    atomic_write_unlocked(path, bytes)
}

/// Atomically write bytes to `path` assuming caller already holds lock (or single writer).
pub fn atomic_write_unlocked(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_write_with(path, |file| file.write_all(bytes))
}

/// The caller owns the lock. Stream large ledgers straight to the temporary
/// file, and publish only after the writer and disk sync have both succeeded.
pub(crate) fn atomic_write_with(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        uuid::Uuid::new_v4().simple()
    );
    let tmp_path = path.with_file_name(tmp_name);
    let mut f = OpenOptions::new().create_new(true).write(true).open(&tmp_path)?;
    let written = write(&mut f).and_then(|()| f.sync_all());
    drop(f);
    let result = written.and_then(|()| replace_file(&tmp_path, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

fn replace_file(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW};
    use windows::core::PCWSTR;

    let src_w: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut last_err = None;
    for attempt in 0..6 {
        let res = unsafe {
            MoveFileExW(
                PCWSTR(src_w.as_ptr()),
                PCWSTR(dst_w.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
            .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
        };
        match res {
            Ok(()) => return Ok(()),
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) && attempt < 5 => {
                last_err = Some(e);
                thread::sleep(Duration::from_millis(20 * (attempt + 1)));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("MoveFileExW failed")))
}

pub fn mask_email(email: &str) -> String {
    let trimmed = email.trim();
    let Some((local, domain)) = trimmed.split_once('@') else {
        return trimmed.to_string();
    };
    let chars: Vec<char> = local.chars().collect();
    let masked_local = match chars.len() {
        0 => "***".to_string(),
        1 => format!("{}***", chars[0]),
        2 => format!("{}***", chars[0]),
        _ => format!("{}***{}", chars[0], chars[chars.len() - 1]),
    };
    format!("{masked_local}@{domain}")
}

pub fn hash_usage_identity(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(sha256_hex(trimmed.to_ascii_lowercase().as_bytes()).to_ascii_uppercase())
}

/// Canonical 16-char lowercase prefix so full 64-char uppercase .NET `identityHash`
/// values (in `cockpit-accounts.json`) and 16-char hashes always compare equal.
pub fn normalize_identity_hash(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_ascii_lowercase().chars().take(16).collect())
}

pub fn codex_account_selector(account_id: &str) -> String {
    let h = sha256_hex(format!("interactive:{account_id}").as_bytes());
    format!("codex.{}", &h[..10])
}

pub fn provider_account_selector(provider: &str, seed: &str) -> String {
    let p = provider.trim().to_ascii_lowercase();
    let h = sha256_hex(format!("{p}:{}", seed.trim().to_ascii_lowercase()).as_bytes());
    format!("{p}.{}", &h[..10])
}

pub fn stable_card_key(seed: &str) -> String {
    let h = sha256_hex(seed.as_bytes());
    format!("codex.{}", &h[..10])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_stream_never_publishes_a_partial_file() {
        let root = std::env::temp_dir().join(format!("zgs-atomic-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let path = root.join("ledger.json");
        fs::write(&path, b"original").unwrap();
        let result = atomic_write_with(&path, |file| {
            file.write_all(b"partial")?;
            Err(io::Error::other("fixture"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
