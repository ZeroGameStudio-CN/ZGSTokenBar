use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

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

/// Query the true OS Roaming AppData folder via Win32 `SHGetKnownFolderPath(FOLDERID_RoamingAppData)`,
/// immune to process `$APPDATA` overrides from sandboxes or test harnesses.
#[cfg(windows)]
pub fn os_roaming_appdata_dir() -> Option<PathBuf> {
    static CACHED: OnceLock<Option<PathBuf>> = OnceLock::new();
    CACHED.get_or_init(query_win32_roaming_appdata_dir).clone()
}

#[cfg(not(windows))]
pub fn os_roaming_appdata_dir() -> Option<PathBuf> {
    None
}

#[cfg(windows)]
fn query_win32_roaming_appdata_dir() -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::core::GUID;

    // FOLDERID_RoamingAppData = {3EB685DB-65F9-4CF6-A03A-E3EF65729F3D}
    const FOLDERID_ROAMING_APPDATA: GUID =
        GUID::from_u128(0x3EB685DB_65F9_4CF6_A03A_E3EF65729F3D);

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHGetKnownFolderPath(
            rfid: *const GUID,
            dw_flags: u32,
            h_token: *mut core::ffi::c_void,
            ppsz_path: *mut *mut u16,
        ) -> i32;
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoTaskMemFree(pv: *const core::ffi::c_void);
    }

    unsafe {
        let mut raw: *mut u16 = std::ptr::null_mut();
        let hr = SHGetKnownFolderPath(
            &FOLDERID_ROAMING_APPDATA,
            0,
            std::ptr::null_mut(),
            &mut raw,
        );
        let result = if hr >= 0 && !raw.is_null() {
            let mut len = 0usize;
            while len < 32_768 && *raw.add(len) != 0 {
                len += 1;
            }
            if len > 0 {
                Some(PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(raw, len))))
            } else {
                None
            }
        } else {
            None
        };
        if !raw.is_null() {
            CoTaskMemFree(raw.cast());
        }
        result
    }
}

fn resolve_data_root(
    env_override: Option<&str>,
    env_roaming: &Path,
    os_roaming: Option<&Path>,
) -> (PathBuf, bool) {
    let env_default_data = env_roaming.join("ZGSTokenBar");
    let data_dir = match env_override.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => PathBuf::from(v),
        None => env_default_data.clone(),
    };
    let production_data = os_roaming
        .map(|p| p.join("ZGSTokenBar"))
        .unwrap_or(env_default_data);
    let same = normalize_abs_cmp(&data_dir) == normalize_abs_cmp(&production_data);
    (data_dir, !same)
}

impl AppPaths {
    pub fn resolve() -> Self {
        let env_override = std::env::var("ZGSTOKENBAR_DATA_DIRECTORY").ok();
        let env_roaming = appdata_roaming();
        let os_roaming = os_roaming_appdata_dir();
        let (data_dir, isolated_data_root) =
            resolve_data_root(env_override.as_deref(), &env_roaming, os_roaming.as_deref());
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
            if isolated_data_root
                && explicit_agy.is_some()
                && let Some(real_prof) = crate::env_hygiene::os_user_profile_dir()
            {
                let host_local = real_prof.join("AppData").join("Local");
                if normalize_abs_cmp(&local_appdata) == normalize_abs_cmp(&host_local) {
                    return data_dir.join("cockpit-tools-antigravity");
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

    pub fn reset_forecast_cache_path(&self) -> PathBuf {
        self.data_dir.join("reset-forecast-cache.json")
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

    pub fn mail_sync_vault_path(&self) -> PathBuf {
        self.data_dir.join("mail-sync.v1.dpapi")
    }

    pub fn mail_sync_state_path(&self) -> PathBuf {
        self.data_dir.join("mail-sync-state.json")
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
        for h in self.discover_bridge_codex_homes() {
            push(h);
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
        for h in read_codex_homes_from_instances_json(&self.cockpit_dir.join("codex_instances.json")) {
            push(h);
        }
        homes
    }

    pub(crate) fn discover_bridge_codex_homes(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(raw) = read_to_string_bounded(&self.bridge_registry, 4 * 1024 * 1024)
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
            && let Some(arr) = val.get("instances").and_then(|v| v.as_array())
        {
            for item in arr {
                if let Some(h) = item.get("codexHome").and_then(|v| v.as_str())
                    && !h.trim().is_empty()
                {
                    out.push(PathBuf::from(h.trim()));
                }
            }
        }
        out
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
                .filter(|e| e.file_type().is_ok_and(|ft| !ft.is_symlink() && ft.is_dir()))
                .map(|e| e.path())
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

pub(crate) fn read_codex_homes_from_instances_json(path: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(raw) = read_to_string_bounded(path, 4 * 1024 * 1024)
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
        && let Some(arr) = val.get("instances").and_then(|v| v.as_array())
    {
        for item in arr {
            for key in ["user_data_dir", "userDataDir", "codexHome", "codex_home"] {
                if let Some(h) = item.get(key).and_then(|v| v.as_str())
                    && !h.trim().is_empty()
                {
                    out.push(PathBuf::from(h.trim()));
                }
            }
        }
    }
    out
}

/// Read up to `max_bytes` from `path` using fallible allocation so oversized or
/// concurrently growing files never abort the process under memory pressure.
pub(crate) fn read_bytes_bounded(path: &Path, max_bytes: usize) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let hint = file.metadata().ok().map(|m| m.len());
    if let Some(len) = hint
        && len > max_bytes as u64
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file exceeds {max_bytes}-byte limit"),
        ));
    }
    let mut out = Vec::new();
    if let Some(len) = hint {
        let cap = (len as usize).min(max_bytes).min(256 * 1024);
        if out.try_reserve_exact(cap).is_err() {
            return Err(io::Error::new(io::ErrorKind::OutOfMemory, "allocation failed"));
        }
    }
    let mut limited = file.take((max_bytes as u64).saturating_add(1));
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let n = match limited.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if out.len().saturating_add(n) > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("file exceeds {max_bytes}-byte limit"),
            ));
        }
        if out.try_reserve(n).is_err() {
            return Err(io::Error::new(io::ErrorKind::OutOfMemory, "allocation failed"));
        }
        out.extend_from_slice(&chunk[..n]);
    }
    Ok(out)
}

pub(crate) fn read_to_string_bounded(path: &Path, max_bytes: usize) -> io::Result<String> {
    let bytes = read_bytes_bounded(path, max_bytes)?;
    String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Outcome of reading a single `\n`-delimited line with a hard byte ceiling and
/// fallible (`try_reserve`) growth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BoundedLine {
    Eof,
    /// Line stored in `buf` (`bytes_read == buf.len()`).
    Line { bytes_read: usize, ended_nl: bool },
    /// Line exceeded `max_bytes` or allocation failed; all bytes through `\n`
    /// (or EOF) were consumed so byte offsets stay exact without aborting.
    Skipped { bytes_read: usize, ended_nl: bool },
}

pub(crate) fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
    idle_cap: usize,
) -> io::Result<BoundedLine> {
    buf.clear();
    if buf.capacity() > idle_cap {
        if idle_cap == 0 {
            *buf = Vec::new();
        } else {
            buf.shrink_to(idle_cap);
        }
    }
    let mut discarding = false;
    let mut bytes_read = 0usize;
    let mut ended_nl = false;
    loop {
        let chunk = match reader.fill_buf() {
            Ok([]) => break,
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let nl = chunk.iter().position(|&b| b == b'\n');
        let take = nl.map_or(chunk.len(), |i| i + 1);
        bytes_read = bytes_read.saturating_add(take);
        if !discarding {
            if buf.len().checked_add(take).is_none_or(|n| n > max_bytes)
                || buf.try_reserve(take).is_err()
            {
                discarding = true;
                *buf = Vec::new();
            } else {
                buf.extend_from_slice(&chunk[..take]);
            }
        }
        reader.consume(take);
        if nl.is_some() {
            ended_nl = true;
            break;
        }
    }
    if bytes_read == 0 {
        Ok(BoundedLine::Eof)
    } else if discarding {
        Ok(BoundedLine::Skipped { bytes_read, ended_nl })
    } else {
        Ok(BoundedLine::Line { bytes_read, ended_nl })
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

fn strip_verbatim_prefix(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| s.strip_prefix(r"\\?\unc\"))
    {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        p.to_path_buf()
    }
}

fn lexical_normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.has_root() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Normalize a path via `std::path::absolute()` (stripping Windows `\\?\` verbatim prefixes
/// and collapsing `.` / `..` segments) for reliable canonical path comparison.
pub(crate) fn normalize_abs_cmp(p: &Path) -> String {
    let stripped = strip_verbatim_prefix(p);
    let abs = std::path::absolute(&stripped).unwrap_or(stripped);
    let abs_stripped = strip_verbatim_prefix(&abs);
    let norm = lexical_normalize(&abs_stripped);
    normalize_cmp(&norm)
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
                && try_lock_exclusive(&file)
            {
                return Ok(Self { _file: file });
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

const ORPHAN_TMP_MAX_AGE: Duration = Duration::from_secs(10 * 60);

/// Remove stale orphan temporary files matching `.<target>.<32-lower-hex>.tmp`
/// older than `max_age` in `target`'s parent directory. Never touches active locks,
/// symlinks, directories, or user files.
pub(crate) fn cleanup_stale_atomic_tmps(target: &Path, max_age: Duration) -> usize {
    let Some(parent) = target.parent() else {
        return 0;
    };
    let Some(target_name) = target.file_name().and_then(|n| n.to_str()) else {
        return 0;
    };
    if target_name.is_empty() {
        return 0;
    }
    let Some(cutoff) = SystemTime::now().checked_sub(max_age) else {
        return 0;
    };
    let prefix = format!(".{target_name}.");
    let Ok(entries) = fs::read_dir(parent) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_file() {
            continue;
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        let Some(rest) = name.strip_prefix(&prefix).and_then(|s| s.strip_suffix(".tmp")) else {
            continue;
        };
        if rest.len() != 32 || !rest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            continue;
        }
        if entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|mt| mt < cutoff)
            && fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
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
    } else {
        let _ = cleanup_stale_atomic_tmps(path, ORPHAN_TMP_MAX_AGE);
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

    #[test]
    fn cleanup_stale_atomic_tmps_removes_only_aged_matching_hex_files() {
        let root = std::env::temp_dir().join(format!("zgs-orphan-tmp-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&root).unwrap();
        let target = root.join("codex-token-usage-index.json");
        fs::write(&target, b"{}").unwrap();

        let old_time = SystemTime::now() - Duration::from_secs(20 * 60);
        let stale_match = root.join(".codex-token-usage-index.json.0123456789abcdef0123456789abcdef.tmp");
        let fresh_match = root.join(".codex-token-usage-index.json.fedcba9876543210fedcba9876543210.tmp");
        let lock_file = root.join(".codex-token-usage-index.json.wmt.lock");
        let bad_hex = root.join(".codex-token-usage-index.json.1111111111111111ABCDEF1111111111.tmp");
        let non_hex = root.join(".codex-token-usage-index.json.zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz.tmp");
        let short_hex = root.join(".codex-token-usage-index.json.01234567.tmp");
        let other_target = root.join(".other.json.0123456789abcdef0123456789abcdef.tmp");
        let dir_match = root.join(".codex-token-usage-index.json.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.tmp");

        for p in [&stale_match, &fresh_match, &lock_file, &bad_hex, &non_hex, &short_hex, &other_target] {
            fs::write(p, b"x").unwrap();
        }
        fs::create_dir(&dir_match).unwrap();
        for p in [&stale_match, &lock_file, &bad_hex, &non_hex, &short_hex, &other_target] {
            OpenOptions::new().write(true).open(p).unwrap().set_modified(old_time).unwrap();
        }

        // Trigger via atomic_write_unlocked (which runs cleanup_stale_atomic_tmps automatically)
        atomic_write_unlocked(&target, b"{\"ok\":true}").unwrap();

        assert!(!stale_match.exists(), "aged matching .tmp must be cleaned up");
        assert!(fresh_match.exists(), "fresh matching .tmp must not be removed");
        assert!(lock_file.exists(), "lock file must never be removed");
        assert!(bad_hex.exists(), "non-lowercase-hex file must not be removed");
        assert!(non_hex.exists(), "non-hex file must not be removed");
        assert!(short_hex.exists(), "non-32-hex file must not be removed");
        assert!(other_target.exists(), "other target's .tmp must not be removed");
        assert!(dir_match.is_dir(), "directory must never be removed");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn read_bounded_line_skips_overlong_lines_preserving_exact_byte_offsets() {
        let mut input = Vec::new();
        input.extend_from_slice(b"first\n");
        input.extend_from_slice(&vec![b'A'; 500]);
        input.push(b'\n');
        input.extend_from_slice(b"third\n");
        input.extend_from_slice(&vec![b'B'; 300]); // trailing overlong without newline

        let mut reader = io::BufReader::with_capacity(64, input.as_slice());
        let mut buf = Vec::new();

        assert_eq!(
            read_bounded_line(&mut reader, &mut buf, 128, 64).unwrap(),
            BoundedLine::Line { bytes_read: 6, ended_nl: true }
        );
        assert_eq!(buf, b"first\n");

        assert_eq!(
            read_bounded_line(&mut reader, &mut buf, 128, 64).unwrap(),
            BoundedLine::Skipped { bytes_read: 501, ended_nl: true }
        );
        assert!(buf.is_empty());
        assert_eq!(buf.capacity(), 0);

        assert_eq!(
            read_bounded_line(&mut reader, &mut buf, 128, 64).unwrap(),
            BoundedLine::Line { bytes_read: 6, ended_nl: true }
        );
        assert_eq!(buf, b"third\n");

        assert_eq!(
            read_bounded_line(&mut reader, &mut buf, 128, 64).unwrap(),
            BoundedLine::Skipped { bytes_read: 300, ended_nl: false }
        );
        assert_eq!(read_bounded_line(&mut reader, &mut buf, 128, 64).unwrap(), BoundedLine::Eof);
    }

    #[test]
    fn resolve_data_root_isolates_overridden_appdata_and_canonicalizes_real_root() {
        let os_roaming = Path::new(r"C:\Users\alice\AppData\Roaming");

        // Normal desktop launch: matches OS Roaming AppData -> not isolated.
        let (dir, iso) = resolve_data_root(None, os_roaming, Some(os_roaming));
        assert_eq!(dir, PathBuf::from(r"C:\Users\alice\AppData\Roaming\ZGSTokenBar"));
        assert!(!iso);

        // Sandbox overrides $APPDATA without ZGSTOKENBAR_DATA_DIRECTORY -> MUST be isolated!
        let sandbox_roaming = Path::new(r"C:\Temp\sandbox\Roaming");
        let (dir, iso) = resolve_data_root(None, sandbox_roaming, Some(os_roaming));
        assert_eq!(dir, PathBuf::from(r"C:\Temp\sandbox\Roaming\ZGSTokenBar"));
        assert!(iso);

        // Sandbox overrides $APPDATA and sets ZGSTOKENBAR_DATA_DIRECTORY=%APPDATA%\ZGSTokenBar -> isolated!
        let (_, iso) = resolve_data_root(
            Some(r"C:\Temp\sandbox\Roaming\ZGSTokenBar"),
            sandbox_roaming,
            Some(os_roaming),
        );
        assert!(iso);

        // Non-canonical paths targeting the real OS Roaming AppData -> NOT isolated!
        for raw in [
            r"\\?\C:\Users\alice\AppData\Roaming\ZGSTokenBar\",
            r"C:/Users/alice/AppData/Roaming/./other/../ZGSTokenBar/.",
            r"\\?\C:\Users\ALICE\AppData\Roaming\foo\..\ZGSTokenBar",
        ] {
            let (_, iso) = resolve_data_root(Some(raw), os_roaming, Some(os_roaming));
            assert!(!iso, "expected non-canonical production path `{raw}` not to be isolated");
        }

        // Fallback when Win32 SHGetKnownFolderPath is unavailable: compares against env_roaming.
        let (_, iso_same) = resolve_data_root(
            Some(r"\\?\C:\Temp\sandbox\Roaming\.\ZGSTokenBar"),
            sandbox_roaming,
            None,
        );
        assert!(!iso_same);
        let (_, iso_diff) = resolve_data_root(
            Some(r"C:\Temp\other\ZGSTokenBar"),
            sandbox_roaming,
            None,
        );
        assert!(iso_diff);
    }

    #[cfg(windows)]
    #[test]
    fn os_roaming_appdata_dir_returns_existing_directory() {
        let dir = os_roaming_appdata_dir().expect("SHGetKnownFolderPath(FOLDERID_RoamingAppData) must succeed");
        assert!(dir.is_dir(), "expected existing directory: {}", dir.display());
    }
}
