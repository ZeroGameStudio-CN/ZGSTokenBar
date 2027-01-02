//! Read-only probe for Antigravity (`conversations/<conv_id>.db`) model metadata.
//!
//! Antigravity only writes `"model"` to `transcript.jsonl` once the first `PLANNER_RESPONSE`
//! settles, which can take 30–90 seconds during first-turn thinking. Meanwhile, its per-conversation
//! SQLite database already records the numeric model enum in `steps.metadata` (field 11, for
//! `step_type = 15`) and `trajectory_metadata_blob` (`10.11.1.1`) as soon as generation begins.
//!
//! Loads Windows' built-in `winsqlite3.dll` strictly from `System32` at runtime (zero extra crate
//! dependencies) and only ever opens databases with `SQLITE_OPEN_READONLY`.

use std::ffi::{CString, c_char, c_int, c_void};
use std::path::Path;
use std::sync::OnceLock;
use chrono::{DateTime, Utc};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{PCSTR, w};

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_NULL: c_int = 5;
const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;
const SQLITE_OPEN_URI: c_int = 0x0000_0040;
const BUSY_TIMEOUT_MS: c_int = 50;

type FarProc = unsafe extern "system" fn() -> isize;
type OpenV2Fn =
    unsafe extern "system" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type BusyTimeoutFn = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type PrepareV2Fn = unsafe extern "system" fn(
    *mut c_void,
    *const c_char,
    c_int,
    *mut *mut c_void,
    *mut *const c_char,
) -> c_int;
type StepFn = unsafe extern "system" fn(*mut c_void) -> c_int;
type ColumnTypeFn = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type ColumnInt64Fn = unsafe extern "system" fn(*mut c_void, c_int) -> i64;
type ColumnTextFn = unsafe extern "system" fn(*mut c_void, c_int) -> *const u8;
type ColumnBlobFn = unsafe extern "system" fn(*mut c_void, c_int) -> *const c_void;
type ColumnBytesFn = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type FinalizeFn = unsafe extern "system" fn(*mut c_void) -> c_int;
type CloseV2Fn = unsafe extern "system" fn(*mut c_void) -> c_int;

pub(crate) type TextRow = Vec<Option<String>>;
pub(crate) type MultiTextQueryResults = Vec<Option<Vec<TextRow>>>;
pub(crate) type StepTimingBatch = (Vec<(i64, AgyStepTiming)>, Vec<(i64, DateTime<Utc>)>);

struct WinSqlite {
    open_v2: OpenV2Fn,
    busy_timeout: BusyTimeoutFn,
    prepare_v2: PrepareV2Fn,
    step: StepFn,
    column_type: ColumnTypeFn,
    column_int64: ColumnInt64Fn,
    column_text: ColumnTextFn,
    column_blob: ColumnBlobFn,
    column_bytes: ColumnBytesFn,
    finalize: FinalizeFn,
    close_v2: CloseV2Fn,
}

// Function pointers from a process-lifetime System32 DLL are immutable and thread-safe.
unsafe impl Send for WinSqlite {}
unsafe impl Sync for WinSqlite {}

static WIN_SQLITE: OnceLock<Option<WinSqlite>> = OnceLock::new();

fn sqlite() -> Option<&'static WinSqlite> {
    WIN_SQLITE
        .get_or_init(|| unsafe {
            let module =
                LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    let ptr = GetProcAddress(module, PCSTR(concat!($name, "\0").as_ptr()))?;
                    std::mem::transmute::<FarProc, $ty>(ptr)
                }};
            }
            Some(WinSqlite {
                open_v2: sym!("sqlite3_open_v2", OpenV2Fn),
                busy_timeout: sym!("sqlite3_busy_timeout", BusyTimeoutFn),
                prepare_v2: sym!("sqlite3_prepare_v2", PrepareV2Fn),
                step: sym!("sqlite3_step", StepFn),
                column_type: sym!("sqlite3_column_type", ColumnTypeFn),
                column_int64: sym!("sqlite3_column_int64", ColumnInt64Fn),
                column_text: sym!("sqlite3_column_text", ColumnTextFn),
                column_blob: sym!("sqlite3_column_blob", ColumnBlobFn),
                column_bytes: sym!("sqlite3_column_bytes", ColumnBytesFn),
                finalize: sym!("sqlite3_finalize", FinalizeFn),
                close_v2: sym!("sqlite3_close_v2", CloseV2Fn),
            })
        })
        .as_ref()
}

struct ReadonlyDb {
    api: &'static WinSqlite,
    raw: *mut c_void,
}

impl Drop for ReadonlyDb {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                (self.api.close_v2)(self.raw);
            }
        }
    }
}

struct StmtGuard {
    api: &'static WinSqlite,
    raw: *mut c_void,
}

impl Drop for StmtGuard {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                (self.api.finalize)(self.raw);
            }
        }
    }
}

fn sqlite_file_uri(path: &Path, immutable: bool) -> Option<CString> {
    let abs = std::path::absolute(path).ok();
    let raw = abs.as_deref().unwrap_or(path).to_str()?;
    let normalized = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!("//{}", rest.replace('\\', "/"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.replace('\\', "/")
    } else {
        raw.replace('\\', "/")
    };

    let mut encoded = String::with_capacity(normalized.len() + 32);
    if normalized.starts_with("//") {
        encoded.push_str("file:");
    } else {
        encoded.push_str("file:///");
    }
    for ch in normalized.chars() {
        match ch {
            '%' => encoded.push_str("%25"),
            '?' => encoded.push_str("%3F"),
            '#' => encoded.push_str("%23"),
            _ => encoded.push(ch),
        }
    }
    if immutable {
        encoded.push_str("?mode=ro&immutable=1");
    } else {
        encoded.push_str("?mode=ro");
    }
    CString::new(encoded).ok()
}

fn has_live_wal_sidecars(db_path: &Path) -> bool {
    let mut wal = db_path.as_os_str().to_os_string();
    wal.push("-wal");
    if std::fs::metadata(Path::new(&wal)).is_ok_and(|m| m.len() > 0) {
        return true;
    }
    let mut shm = db_path.as_os_str().to_os_string();
    shm.push("-shm");
    if Path::new(&shm).exists() {
        return true;
    }
    let mut journal = db_path.as_os_str().to_os_string();
    journal.push("-journal");
    std::fs::metadata(Path::new(&journal)).is_ok_and(|m| m.len() > 0)
}

impl ReadonlyDb {
    fn open(path: &Path) -> Option<Self> {
        if !path.is_file() {
            return None;
        }
        let api = sqlite()?;
        // If no active WAL/SHM sidecar exists (cleanly closed WAL or non-WAL DB), open with
        // `immutable=1` directly so SQLite never creates stray 0-byte `-wal` / 32 KiB `-shm`
        // files in AGY's conversations directory (and works even in read-only directories).
        // When a live `-wal` or `-shm` is present, open with plain `mode=ro` to see all
        // committed WAL frames.
        let immutable = !has_live_wal_sidecars(path);
        Self::open_with_mode(api, path, immutable)
    }

    fn open_with_mode(api: &'static WinSqlite, path: &Path, immutable: bool) -> Option<Self> {
        let uri = sqlite_file_uri(path, immutable)?;
        let mut raw: *mut c_void = std::ptr::null_mut();
        let rc = unsafe {
            (api.open_v2)(
                uri.as_ptr(),
                &mut raw,
                SQLITE_OPEN_READONLY | SQLITE_OPEN_URI,
                std::ptr::null(),
            )
        };
        if rc != SQLITE_OK || raw.is_null() {
            if !raw.is_null() {
                unsafe {
                    (api.close_v2)(raw);
                }
            }
            return None;
        }
        unsafe {
            (api.busy_timeout)(raw, BUSY_TIMEOUT_MS);
        }
        Some(Self { api, raw })
    }

    fn prepare(&self, sql: &str) -> Option<StmtGuard> {
        let csql = CString::new(sql).ok()?;
        let mut stmt: *mut c_void = std::ptr::null_mut();
        let rc = unsafe {
            (self.api.prepare_v2)(self.raw, csql.as_ptr(), -1, &mut stmt, std::ptr::null_mut())
        };
        if rc != SQLITE_OK || stmt.is_null() {
            return None;
        }
        Some(StmtGuard { api: self.api, raw: stmt })
    }
}

impl StmtGuard {
    fn step_row(&mut self) -> bool {
        unsafe { (self.api.step)(self.raw) == SQLITE_ROW }
    }

    fn step_checked(&mut self) -> Result<bool, c_int> {
        let rc = unsafe { (self.api.step)(self.raw) };
        match rc {
            SQLITE_ROW => Ok(true),
            SQLITE_DONE => Ok(false),
            other => Err(other),
        }
    }

    fn col_i64(&self, col: c_int) -> i64 {
        unsafe { (self.api.column_int64)(self.raw, col) }
    }

    fn col_blob(&self, col: c_int) -> &[u8] {
        unsafe {
            // SQLite requires calling sqlite3_column_blob before sqlite3_column_bytes.
            let ptr = (self.api.column_blob)(self.raw, col);
            let len = (self.api.column_bytes)(self.raw, col);
            if ptr.is_null() || len <= 0 {
                return &[];
            }
            std::slice::from_raw_parts(ptr as *const u8, len as usize)
        }
    }

    fn col_text(&self, col: c_int) -> Option<String> {
        unsafe {
            if (self.api.column_type)(self.raw, col) == SQLITE_NULL {
                return None;
            }
            // SQLite requires calling sqlite3_column_text before sqlite3_column_bytes.
            let ptr = (self.api.column_text)(self.raw, col);
            let len = (self.api.column_bytes)(self.raw, col);
            if ptr.is_null() || len < 0 {
                return None;
            }
            let slice = std::slice::from_raw_parts(ptr, len as usize);
            std::str::from_utf8(slice).ok().map(str::to_string)
        }
    }
}

/// Execute a read-only SQLite query against `db_path` (using `immutable=1` when no live WAL/SHM
/// sidecars exist so zero sidecar files are ever created) and return `col_count` UTF-8 columns per row.
pub(crate) fn query_readonly_text_rows(
    db_path: &Path,
    sql: &str,
    col_count: usize,
) -> Option<Vec<TextRow>> {
    let db = ReadonlyDb::open(db_path)?;
    query_stmt_text_rows(&db, sql, col_count)
}

/// Execute multiple read-only SQLite queries over a single database handle, avoiding
/// redundant file opens and WAL/SHM checks per poll tick.
pub(crate) fn query_readonly_multi_text_rows(
    db_path: &Path,
    queries: &[(&str, usize)],
) -> Option<MultiTextQueryResults> {
    let db = ReadonlyDb::open(db_path)?;
    let mut results = Vec::with_capacity(queries.len());
    for &(sql, col_count) in queries {
        results.push(query_stmt_text_rows(&db, sql, col_count));
    }
    Some(results)
}

fn query_stmt_text_rows(
    db: &ReadonlyDb,
    sql: &str,
    col_count: usize,
) -> Option<Vec<TextRow>> {
    let mut stmt = db.prepare(sql)?;
    let mut rows = Vec::new();
    loop {
        match stmt.step_checked() {
            Ok(true) => {
                let mut row = Vec::with_capacity(col_count);
                for c in 0..col_count {
                    row.push(stmt.col_text(c as c_int));
                }
                rows.push(row);
            }
            Ok(false) => break,
            Err(_) => return None,
        }
    }
    Some(rows)
}

// ─────────────────────── Minimal Safe Protobuf Wire Parser ───────────────────────

enum PbVal<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Skip,
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() && shift < 64 {
        let b = buf[*pos];
        *pos += 1;
        if shift == 63 && b > 1 {
            return None;
        }
        val |= ((b & 0x7f) as u64) << shift;
        if (b & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
    }
    None
}

fn next_pb_field<'a>(buf: &'a [u8], pos: &mut usize) -> Option<(u32, PbVal<'a>)> {
    if *pos >= buf.len() {
        return None;
    }
    let key = read_varint(buf, pos)?;
    let field_num = u32::try_from(key >> 3).ok()?;
    if field_num == 0 {
        return None;
    }
    let wire_type = (key & 7) as u8;
    match wire_type {
        0 => Some((field_num, PbVal::Varint(read_varint(buf, pos)?))),
        1 => {
            if buf.len().saturating_sub(*pos) < 8 {
                return None;
            }
            *pos += 8;
            Some((field_num, PbVal::Skip))
        }
        2 => {
            let len = usize::try_from(read_varint(buf, pos)?).ok()?;
            if buf.len().saturating_sub(*pos) < len {
                return None;
            }
            let slice = &buf[*pos..*pos + len];
            *pos += len;
            Some((field_num, PbVal::Bytes(slice)))
        }
        5 => {
            if buf.len().saturating_sub(*pos) < 4 {
                return None;
            }
            *pos += 4;
            Some((field_num, PbVal::Skip))
        }
        _ => None,
    }
}

/// Millisecond-precision lifecycle timestamps extracted from an AGY `steps.metadata`
/// protobuf blob (`step_type = 15`, `status = 3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AgyStepTiming {
    pub start: DateTime<Utc>,
    pub first_token: Option<DateTime<Utc>>,
    pub end: DateTime<Utc>,
}

fn extract_pb_timestamp(buf: &[u8]) -> Option<DateTime<Utc>> {
    let mut pos = 0;
    let mut secs: Option<u64> = None;
    let mut nanos: u64 = 0;
    while pos < buf.len() {
        let (field, val) = next_pb_field(buf, &mut pos)?;
        if let PbVal::Varint(v) = val {
            match field {
                1 => secs = Some(v),
                2 => nanos = v,
                _ => {}
            }
        }
    }
    let sec = secs?;
    // Plausible UTC epoch range: 2020-01-01 .. 2100-01-01.
    if !(1_577_836_800..=4_102_444_800).contains(&sec) || nanos >= 1_000_000_000 {
        return None;
    }
    DateTime::from_timestamp(sec as i64, nanos as u32)
}

/// Extract model enum ID from a `steps.metadata` protobuf blob (field 11, varint > 0).
pub(crate) fn extract_step_metadata_model_enum(meta: &[u8]) -> Option<u64> {
    let mut pos = 0;
    while let Some((field, val)) = next_pb_field(meta, &mut pos) {
        if field == 11
            && let PbVal::Varint(v) = val
            && v > 0
        {
            return Some(v);
        }
    }
    None
}

/// Extract authoritative `(start=f1, first_token=f6, end=f7|f8)` timestamps from a completed
/// `PLANNER_RESPONSE` (`step_type = 15`, `status = 3`) `steps.metadata` protobuf blob.
pub(crate) fn extract_step_metadata_timing(meta: &[u8]) -> Option<AgyStepTiming> {
    let mut pos = 0;
    let mut f1: Option<DateTime<Utc>> = None;
    let mut f6: Option<DateTime<Utc>> = None;
    let mut f7: Option<DateTime<Utc>> = None;
    let mut f8: Option<DateTime<Utc>> = None;
    while let Some((field, val)) = next_pb_field(meta, &mut pos) {
        if let PbVal::Bytes(b) = val {
            match field {
                1 => f1 = extract_pb_timestamp(b),
                6 => f6 = extract_pb_timestamp(b),
                7 => f7 = extract_pb_timestamp(b),
                8 => f8 = extract_pb_timestamp(b),
                _ => {}
            }
        }
    }
    let start = f1?;
    let end = f7.filter(|&t| t >= start).or_else(|| f8.filter(|&t| t >= start))?;
    let first_token = f6.filter(|&ft| ft >= start && ft <= end);
    Some(AgyStepTiming { start, first_token, end })
}

/// Extract the exact completion timestamp (`f8`, falling back to `f7`) from a terminal
/// non-planner tool step (`step_type != 15`, `status IN (3, 6, 7)`) `steps.metadata` blob.
pub(crate) fn extract_step_metadata_completed_at(meta: &[u8]) -> Option<DateTime<Utc>> {
    let mut pos = 0;
    let mut f7: Option<DateTime<Utc>> = None;
    let mut f8: Option<DateTime<Utc>> = None;
    while let Some((field, val)) = next_pb_field(meta, &mut pos) {
        if let PbVal::Bytes(b) = val {
            match field {
                7 => f7 = extract_pb_timestamp(b),
                8 => f8 = extract_pb_timestamp(b),
                _ => {}
            }
        }
    }
    f8.or(f7)
}

fn extract_config_blob_model_enum(config_blob: &[u8]) -> Option<u64> {
    let mut pos = 0;
    while let Some((f, v)) = next_pb_field(config_blob, &mut pos) {
        if f == 11
            && let PbVal::Bytes(f11) = v
        {
            let mut p2 = 0;
            while let Some((f2, v2)) = next_pb_field(f11, &mut p2) {
                if f2 == 1
                    && let PbVal::Bytes(f1) = v2
                {
                    let mut p3 = 0;
                    while let Some((f3, v3)) = next_pb_field(f1, &mut p3) {
                        if f3 == 1
                            && let PbVal::Varint(enum_id) = v3
                            && enum_id > 0
                        {
                            return Some(enum_id);
                        }
                    }
                }
            }
        }
    }
    None
}

/// Extract the selected model enum ID from `trajectory_metadata_blob.data`
/// (`tmb.10.11.1.1` or `tmb.4.7.11.1.1`, varint > 0).
pub(crate) fn extract_tmb_model_enum(tmb: &[u8]) -> Option<u64> {
    let mut pos = 0;
    let mut fallback = None;
    while let Some((field, val)) = next_pb_field(tmb, &mut pos) {
        if field == 10
            && let PbVal::Bytes(b) = val
            && let Some(id) = extract_config_blob_model_enum(b)
        {
            return Some(id);
        }
        if field == 4
            && fallback.is_none()
            && let PbVal::Bytes(b4) = val
        {
            let mut p4 = 0;
            while let Some((f4, v4)) = next_pb_field(b4, &mut p4) {
                if f4 == 7
                    && let PbVal::Bytes(b7) = v4
                    && let Some(id) = extract_config_blob_model_enum(b7)
                {
                    fallback = Some(id);
                    break;
                }
            }
        }
    }
    fallback
}

/// Read the latest active/planner model enum ID for an AGY conversation DB.
/// Prefers the latest `steps` (`step_type = 15`) `metadata` field 11, falling back
/// to `trajectory_metadata_blob` (`10.11.1.1`) when the first planner step has not
/// been inserted yet.
pub(crate) fn read_conversation_model_enum(db_path: &Path) -> Option<u64> {
    let db = ReadonlyDb::open(db_path)?;
    if let Some(mut stmt) = db.prepare(
        "SELECT metadata FROM steps WHERE step_type = 15 AND metadata IS NOT NULL ORDER BY idx DESC LIMIT 8",
    ) {
        while stmt.step_row() {
            if let Some(enum_id) = extract_step_metadata_model_enum(stmt.col_blob(0)) {
                return Some(enum_id);
            }
        }
    }
    if let Some(mut stmt) = db.prepare("SELECT data FROM trajectory_metadata_blob WHERE id = 'main' LIMIT 1")
        && stmt.step_row()
        && let Some(enum_id) = extract_tmb_model_enum(stmt.col_blob(0))
    {
        return Some(enum_id);
    }
    None
}

/// Read `(step_index, model_enum)` pairs for specific `PLANNER_RESPONSE` step indices
/// from a donor AGY conversation DB so `enum_id -> model_name` can be learned dynamically.
/// Returns `None` on open/prepare/`SQLITE_BUSY` errors so callers do not cache transient misses.
pub(crate) fn read_step_model_enums(db_path: &Path, step_indices: &[i64]) -> Option<Vec<(i64, u64)>> {
    let mut ids: Vec<i64> = step_indices.iter().copied().filter(|&i| i >= 0).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Some(Vec::new());
    }
    let db = ReadonlyDb::open(db_path)?;
    let mut sql = String::from(
        "SELECT idx, metadata FROM steps WHERE step_type = 15 AND metadata IS NOT NULL AND idx IN (",
    );
    for (i, id) in ids.iter().enumerate() {
        if i > 0 {
            sql.push(',');
        }
        sql.push_str(&id.to_string());
    }
    sql.push(')');
    let mut stmt = db.prepare(&sql)?;
    let mut out = Vec::new();
    loop {
        match stmt.step_checked() {
            Ok(true) => {
                let idx = stmt.col_i64(0);
                if let Some(enum_id) = extract_step_metadata_model_enum(stmt.col_blob(1)) {
                    out.push((idx, enum_id));
                }
            }
            Ok(false) => break,
            Err(_) => return None,
        }
    }
    Some(out)
}

/// Batch-read authoritative millisecond completion timings for completed (`status = 3`)
/// `PLANNER_RESPONSE` steps (`step_type = 15`) and terminal tool steps (`step_type != 15`,
/// `status IN (3, 6, 7)` covering DONE/CANCELED/ERROR) from an AGY conversation DB in a
/// single read-only SQLite open. Returns `None` on open/prepare/busy errors so callers can
/// distinguish transient SQLite contention from genuinely uncommitted rows.
pub(crate) fn read_step_timings(
    db_path: &Path,
    planner_indices: &[i64],
    tool_indices: &[i64],
) -> Option<StepTimingBatch> {
    let mut ids: Vec<i64> = planner_indices
        .iter()
        .chain(tool_indices.iter())
        .copied()
        .filter(|&i| i >= 0)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Some((Vec::new(), Vec::new()));
    }
    let db = ReadonlyDb::open(db_path)?;
    let mut sql = String::from(
        "SELECT idx, step_type, metadata FROM steps WHERE metadata IS NOT NULL AND ((step_type = 15 AND status = 3) OR (step_type != 15 AND status IN (3, 6, 7))) AND idx IN (",
    );
    for (i, id) in ids.iter().enumerate() {
        if i > 0 {
            sql.push(',');
        }
        sql.push_str(&id.to_string());
    }
    sql.push(')');
    let mut stmt = db.prepare(&sql)?;
    let mut planner_out = Vec::new();
    let mut tool_out = Vec::new();
    loop {
        match stmt.step_checked() {
            Ok(true) => {
                let idx = stmt.col_i64(0);
                let step_type = stmt.col_i64(1);
                let blob = stmt.col_blob(2);
                if step_type == 15 {
                    if planner_indices.contains(&idx)
                        && let Some(timing) = extract_step_metadata_timing(blob)
                    {
                        planner_out.push((idx, timing));
                    }
                } else if tool_indices.contains(&idx)
                    && let Some(completed_at) = extract_step_metadata_completed_at(blob)
                {
                    tool_out.push((idx, completed_at));
                }
            }
            Ok(false) => break,
            Err(_) => return None,
        }
    }
    Some((planner_out, tool_out))
}

#[cfg(test)]
pub(crate) mod test_helpers {
    use super::*;

    const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
    const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;

    type ExecFn = unsafe extern "system" fn(
        *mut c_void,
        *const c_char,
        *const c_void,
        *mut c_void,
        *mut *mut c_char,
    ) -> c_int;
    type BindInt64Fn = unsafe extern "system" fn(*mut c_void, c_int, i64) -> c_int;
    type BindBlobFn = unsafe extern "system" fn(
        *mut c_void,
        c_int,
        *const c_void,
        c_int,
        isize,
    ) -> c_int;

    pub(crate) fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    pub(crate) fn encode_pb_varint(field: u32, v: u64, out: &mut Vec<u8>) {
        encode_varint((field as u64) << 3, out);
        encode_varint(v, out);
    }

    pub(crate) fn encode_pb_bytes(field: u32, payload: &[u8], out: &mut Vec<u8>) {
        encode_varint(((field as u64) << 3) | 2, out);
        encode_varint(payload.len() as u64, out);
        out.extend_from_slice(payload);
    }

    pub(crate) fn encode_pb_timestamp(field: u32, ts: DateTime<Utc>, out: &mut Vec<u8>) {
        let mut inner = Vec::new();
        encode_pb_varint(1, ts.timestamp().max(0) as u64, &mut inner);
        let nanos = ts.timestamp_subsec_nanos() as u64;
        if nanos > 0 {
            encode_pb_varint(2, nanos, &mut inner);
        }
        encode_pb_bytes(field, &inner, out);
    }

    pub(crate) fn step_meta_with_timing(
        enum_id: u64,
        start: DateTime<Utc>,
        first_token: Option<DateTime<Utc>>,
        end: DateTime<Utc>,
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        encode_pb_timestamp(1, start, &mut buf);
        encode_pb_varint(3, 2, &mut buf);
        if let Some(ft) = first_token {
            encode_pb_timestamp(6, ft, &mut buf);
        }
        encode_pb_timestamp(7, end, &mut buf);
        encode_pb_timestamp(8, end, &mut buf);
        if enum_id > 0 {
            encode_pb_varint(11, enum_id, &mut buf);
        }
        buf
    }

    pub(crate) fn tool_meta_with_completed_at(
        created: DateTime<Utc>,
        completed: DateTime<Utc>,
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        encode_pb_timestamp(1, created, &mut buf);
        encode_pb_timestamp(8, completed, &mut buf);
        buf
    }

    pub(crate) fn step_meta_with_enum(enum_id: u64) -> Vec<u8> {
        let mut buf = Vec::new();
        encode_pb_bytes(1, b"\x08\x01", &mut buf);
        encode_pb_varint(3, 2, &mut buf);
        encode_pb_varint(11, enum_id, &mut buf);
        buf
    }

    pub(crate) fn tmb_with_enum(enum_id: u64) -> Vec<u8> {
        let mut inner = Vec::new();
        encode_pb_varint(1, enum_id, &mut inner);
        let mut f11 = Vec::new();
        encode_pb_bytes(1, &inner, &mut f11);
        let mut f10 = Vec::new();
        encode_pb_bytes(11, &f11, &mut f10);
        let mut root = Vec::new();
        encode_pb_bytes(10, &f10, &mut root);
        root
    }

    /// Create a temporary AGY-shaped SQLite database with explicit per-step status (`3` = DONE, `8` = RUNNING).
    pub(crate) fn create_agy_test_db_with_status(
        path: &Path,
        wal_mode: bool,
        steps: &[(i64, i64, i64, &[u8])],
        tmb: Option<&[u8]>,
    ) -> bool {
        let Some(api) = sqlite() else { return false };
        let (exec_fn, bind_i64, bind_blob) = unsafe {
            let Ok(module) =
                LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            else {
                return false;
            };
            let Some(e) = GetProcAddress(module, PCSTR(c"sqlite3_exec".as_ptr().cast())) else {
                return false;
            };
            let Some(bi) = GetProcAddress(module, PCSTR(c"sqlite3_bind_int64".as_ptr().cast())) else {
                return false;
            };
            let Some(bb) = GetProcAddress(module, PCSTR(c"sqlite3_bind_blob".as_ptr().cast())) else {
                return false;
            };
            (
                std::mem::transmute::<FarProc, ExecFn>(e),
                std::mem::transmute::<FarProc, BindInt64Fn>(bi),
                std::mem::transmute::<FarProc, BindBlobFn>(bb),
            )
        };
        let cpath = CString::new(path.to_str().unwrap()).unwrap();
        let mut raw: *mut c_void = std::ptr::null_mut();
        let rc = unsafe {
            (api.open_v2)(
                cpath.as_ptr(),
                &mut raw,
                SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE,
                std::ptr::null(),
            )
        };
        if rc != SQLITE_OK || raw.is_null() {
            if !raw.is_null() {
                unsafe {
                    (api.close_v2)(raw);
                }
            }
            return false;
        }
        let db = ReadonlyDb { api, raw };
        let setup = if wal_mode {
            "PRAGMA journal_mode=WAL;
             CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER NOT NULL, status INTEGER NOT NULL DEFAULT 0, metadata BLOB);
             CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);"
        } else {
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER NOT NULL, status INTEGER NOT NULL DEFAULT 0, metadata BLOB);
             CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);"
        };
        let csetup = CString::new(setup).unwrap();
        let rc = unsafe {
            exec_fn(db.raw, csetup.as_ptr(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut())
        };
        assert_eq!(rc, SQLITE_OK, "sqlite3_exec setup failed");
        for &(idx, step_type, status, meta) in steps {
            let stmt = db
                .prepare("INSERT INTO steps (idx, step_type, status, metadata) VALUES (?1, ?2, ?3, ?4)")
                .expect("prepare step insert");
            unsafe {
                assert_eq!(bind_i64(stmt.raw, 1, idx), SQLITE_OK);
                assert_eq!(bind_i64(stmt.raw, 2, step_type), SQLITE_OK);
                assert_eq!(bind_i64(stmt.raw, 3, status), SQLITE_OK);
                assert_eq!(
                    bind_blob(stmt.raw, 4, meta.as_ptr() as *const c_void, meta.len() as c_int, -1),
                    SQLITE_OK
                );
                assert_ne!((api.step)(stmt.raw), SQLITE_ROW);
            }
        }
        if let Some(blob) = tmb {
            let stmt = db
                .prepare("INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)")
                .expect("prepare tmb insert");
            unsafe {
                assert_eq!(
                    bind_blob(stmt.raw, 1, blob.as_ptr() as *const c_void, blob.len() as c_int, -1),
                    SQLITE_OK
                );
                assert_ne!((api.step)(stmt.raw), SQLITE_ROW);
            }
        }
        true
    }

    /// Create a temporary AGY-shaped SQLite database for tests using `winsqlite3.dll`.
    /// Returns `false` only if `winsqlite3.dll` is unavailable on the host.
    pub(crate) fn create_agy_test_db(
        path: &Path,
        wal_mode: bool,
        steps: &[(i64, i64, &[u8])],
        tmb: Option<&[u8]>,
    ) -> bool {
        create_agy_test_db_keep_open(path, wal_mode, false, steps, tmb).is_some()
    }

    pub(crate) struct LiveTestDb {
        _inner: ReadonlyDb,
    }

    pub(crate) fn create_agy_test_db_keep_open(
        path: &Path,
        wal_mode: bool,
        disable_autocheckpoint: bool,
        steps: &[(i64, i64, &[u8])],
        tmb: Option<&[u8]>,
    ) -> Option<LiveTestDb> {
        let api = sqlite()?;
        let (exec_fn, bind_i64, bind_blob) = unsafe {
            let module =
                LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let e = GetProcAddress(module, PCSTR(c"sqlite3_exec".as_ptr().cast()))?;
            let bi = GetProcAddress(module, PCSTR(c"sqlite3_bind_int64".as_ptr().cast()))?;
            let bb = GetProcAddress(module, PCSTR(c"sqlite3_bind_blob".as_ptr().cast()))?;
            (
                std::mem::transmute::<FarProc, ExecFn>(e),
                std::mem::transmute::<FarProc, BindInt64Fn>(bi),
                std::mem::transmute::<FarProc, BindBlobFn>(bb),
            )
        };

        let cpath = CString::new(path.to_str().unwrap()).unwrap();
        let mut raw: *mut c_void = std::ptr::null_mut();
        let rc = unsafe {
            (api.open_v2)(
                cpath.as_ptr(),
                &mut raw,
                SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE,
                std::ptr::null(),
            )
        };
        if rc != SQLITE_OK || raw.is_null() {
            if !raw.is_null() {
                unsafe {
                    (api.close_v2)(raw);
                }
            }
            return None;
        }
        let db = ReadonlyDb { api, raw };

        let setup = match (wal_mode, disable_autocheckpoint) {
            (true, true) => {
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER NOT NULL, status INTEGER NOT NULL DEFAULT 0, metadata BLOB);
                 CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);"
            }
            (true, false) => {
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER NOT NULL, status INTEGER NOT NULL DEFAULT 0, metadata BLOB);
                 CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);"
            }
            (false, _) => {
                "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER NOT NULL, status INTEGER NOT NULL DEFAULT 0, metadata BLOB);
                 CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);"
            }
        };
        let csetup = CString::new(setup).unwrap();
        let rc = unsafe {
            exec_fn(db.raw, csetup.as_ptr(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut())
        };
        assert_eq!(rc, SQLITE_OK, "sqlite3_exec setup failed");

        for &(idx, step_type, meta) in steps {
            let stmt = db
                .prepare("INSERT INTO steps (idx, step_type, status, metadata) VALUES (?1, ?2, 8, ?3)")
                .expect("prepare step insert");
            unsafe {
                assert_eq!(bind_i64(stmt.raw, 1, idx), SQLITE_OK);
                assert_eq!(bind_i64(stmt.raw, 2, step_type), SQLITE_OK);
                // SQLITE_TRANSIENT = -1
                assert_eq!(
                    bind_blob(stmt.raw, 3, meta.as_ptr() as *const c_void, meta.len() as c_int, -1),
                    SQLITE_OK
                );
                assert_ne!((api.step)(stmt.raw), SQLITE_ROW);
            }
        }
        if let Some(blob) = tmb {
            let stmt = db
                .prepare("INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)")
                .expect("prepare tmb insert");
            unsafe {
                assert_eq!(
                    bind_blob(stmt.raw, 1, blob.as_ptr() as *const c_void, blob.len() as c_int, -1),
                    SQLITE_OK
                );
                assert_ne!((api.step)(stmt.raw), SQLITE_ROW);
            }
        }
        Some(LiveTestDb { _inner: db })
    }

    /// Create an arbitrary SQLite fixture database for read-only integration tests.
    pub(crate) fn create_sqlite_fixture_db(path: &Path, wal_mode: bool, sql_batch: &str) -> bool {
        let Some(api) = sqlite() else { return false };
        let exec_fn = unsafe {
            let Ok(module) =
                LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            else {
                return false;
            };
            let Some(e) = GetProcAddress(module, PCSTR(c"sqlite3_exec".as_ptr().cast())) else {
                return false;
            };
            std::mem::transmute::<FarProc, ExecFn>(e)
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let cpath = CString::new(path.to_str().unwrap()).unwrap();
        let mut raw: *mut c_void = std::ptr::null_mut();
        let rc = unsafe {
            (api.open_v2)(
                cpath.as_ptr(),
                &mut raw,
                SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE,
                std::ptr::null(),
            )
        };
        if rc != SQLITE_OK || raw.is_null() {
            if !raw.is_null() {
                unsafe {
                    (api.close_v2)(raw);
                }
            }
            return false;
        }
        let db = ReadonlyDb { api, raw };
        let full_sql = if wal_mode {
            format!("PRAGMA journal_mode=WAL;\n{sql_batch}")
        } else {
            sql_batch.to_string()
        };
        let csql = CString::new(full_sql).unwrap();
        let rc = unsafe {
            exec_fn(
                db.raw,
                csql.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        rc == SQLITE_OK
    }

    pub(crate) fn open_exclusive_lock_db(path: &Path) -> Option<LiveTestDb> {
        let api = sqlite()?;
        let exec_fn = unsafe {
            let module =
                LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let e = GetProcAddress(module, PCSTR(c"sqlite3_exec".as_ptr().cast()))?;
            std::mem::transmute::<FarProc, ExecFn>(e)
        };
        let cpath = CString::new(path.to_str()?).ok()?;
        let mut raw: *mut c_void = std::ptr::null_mut();
        let rc = unsafe {
            (api.open_v2)(cpath.as_ptr(), &mut raw, SQLITE_OPEN_READWRITE, std::ptr::null())
        };
        if rc != SQLITE_OK || raw.is_null() {
            if !raw.is_null() {
                unsafe {
                    (api.close_v2)(raw);
                }
            }
            return None;
        }
        let db = ReadonlyDb { api, raw };
        // Start an uncommitted exclusive write so SQLite creates a live rollback journal
        // and holds an EXCLUSIVE OS lock (forcing `ReadonlyDb::open` into `mode=ro` -> SQLITE_BUSY).
        let rc = unsafe {
            exec_fn(
                db.raw,
                c"BEGIN EXCLUSIVE; INSERT INTO steps (idx, step_type, status, metadata) VALUES (9999, 0, 0, X'00');"
                    .as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if rc != SQLITE_OK {
            return None;
        }
        Some(LiveTestDb { _inner: db })
    }
}

#[cfg(test)]
mod tests {
    use super::test_helpers::*;
    use super::*;

    #[test]
    fn protobuf_extractors_handle_valid_malformed_and_missing_fields() {
        let meta = step_meta_with_enum(1535);
        assert_eq!(extract_step_metadata_model_enum(&meta), Some(1535));
        assert_eq!(extract_step_metadata_model_enum(&[]), None);
        // Zero enum is ignored
        assert_eq!(extract_step_metadata_model_enum(&step_meta_with_enum(0)), None);
        // Truncated varint / invalid wire type never panics
        assert_eq!(extract_step_metadata_model_enum(&[0x58, 0x80, 0x80]), None);
        assert_eq!(extract_step_metadata_model_enum(&[0x0b, 0xff]), None);

        let tmb = tmb_with_enum(1427);
        assert_eq!(extract_tmb_model_enum(&tmb), Some(1427));
        assert_eq!(extract_tmb_model_enum(&[]), None);
        assert_eq!(extract_tmb_model_enum(&[0x52, 0x7f, 0x00]), None);
    }

    #[test]
    fn winsqlite3_reads_steps_tmb_wal_and_non_ascii_paths_read_only() {
        let tmp = std::env::temp_dir()
            .join(format!("zgs-agy-db-测试 空间-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();

        let db1 = tmp.join("conv-1.db");
        let m1 = step_meta_with_enum(1535);
        let m2 = step_meta_with_enum(1427);
        let tmb = tmb_with_enum(1530);
        assert!(
            create_agy_test_db(&db1, true, &[(1, 15, &m1), (5, 15, &m2)], Some(&tmb)),
            "winsqlite3.dll must be available on Windows test host"
        );
        // Latest planner step wins over earlier step and over tmb
        assert_eq!(read_conversation_model_enum(&db1), Some(1427));
        assert_eq!(read_step_model_enums(&db1, &[1, 5, 99, -1]), Some(vec![(1, 1535), (5, 1427)]));
        // Reading a cleanly closed WAL DB MUST NOT create stray `-wal` or `-shm` sidecar files!
        assert!(!tmp.join("conv-1.db-wal").exists(), "closed WAL read must not create -wal");
        assert!(!tmp.join("conv-1.db-shm").exists(), "closed WAL read must not create -shm");

        // Live WAL DB with uncheckpointed rows (open writer handle) MUST still be readable!
        let db_live = tmp.join("conv-live-wal.db");
        let _writer = create_agy_test_db_keep_open(&db_live, true, true, &[(1, 15, &m1)], None)
            .expect("create live WAL DB");
        assert!(has_live_wal_sidecars(&db_live));
        assert_eq!(read_conversation_model_enum(&db_live), Some(1535));
        drop(_writer);

        // Relative path URI is normalized to an absolute file:/// URI
        let rel_uri = sqlite_file_uri(Path::new("relative\\sub#1.db"), true).unwrap();
        let rel_str = rel_uri.to_str().unwrap();
        assert!(rel_str.starts_with("file:///") && rel_str.contains("sub%231.db?mode=ro&immutable=1"));

        // When no step_type=15 row exists yet, falls back to trajectory_metadata_blob
        let db2 = tmp.join("conv-tmb-only.db");
        assert!(create_agy_test_db(&db2, false, &[(0, 14, b"\x08\x01")], Some(&tmb)));
        assert_eq!(read_conversation_model_enum(&db2), Some(1530));

        // Corrupt / missing files return None gracefully
        let bad = tmp.join("corrupt.db");
        std::fs::write(&bad, b"not a sqlite file").unwrap();
        assert_eq!(read_conversation_model_enum(&bad), None);
        assert_eq!(read_conversation_model_enum(&tmp.join("missing.db")), None);

        // Millisecond step timing extraction (`status = 3` DONE only; ignores `status = 8` RUNNING)
        let db3 = tmp.join("conv-timing.db");
        let t_start = DateTime::from_timestamp(1_798_600_000, 125_000_000).unwrap();
        let t_ft = DateTime::from_timestamp(1_798_600_006, 625_000_000).unwrap();
        let t_end = DateTime::from_timestamp(1_798_600_045, 375_000_000).unwrap();
        let t_tool_done = DateTime::from_timestamp(1_798_600_052, 500_000_000).unwrap();
        let planner_done = step_meta_with_timing(1535, t_start, Some(t_ft), t_end);
        let planner_running = step_meta_with_timing(1535, t_start, Some(t_ft), t_end);
        let tool_done = tool_meta_with_completed_at(t_ft, t_tool_done);
        let t_tool_err = DateTime::from_timestamp(1_798_600_060, 250_000_000).unwrap();
        let tool_err = tool_meta_with_completed_at(t_ft, t_tool_err);
        assert!(create_agy_test_db_with_status(
            &db3,
            true,
            &[
                (10, 15, 3, &planner_done),
                (11, 132, 3, &tool_done),
                (12, 15, 8, &planner_running),
                (13, 132, 7, &tool_err),
            ],
            None,
        ));
        let (pt, tt) = read_step_timings(&db3, &[10, 12], &[11, 13]).expect("read_step_timings");
        assert_eq!(
            pt,
            vec![(10, AgyStepTiming { start: t_start, first_token: Some(t_ft), end: t_end })]
        );
        assert_eq!(tt, vec![(11, t_tool_done), (13, t_tool_err)]);
        assert!(!tmp.join("conv-timing.db-wal").exists(), "closed WAL timing read must not create -wal");
        assert!(!tmp.join("conv-timing.db-shm").exists(), "closed WAL timing read must not create -shm");

        // Inverted timestamps are rejected cleanly, corrupt f7 < start falls back to valid f8,
        // and truncated protobuf timestamps are rejected.
        let inverted = step_meta_with_timing(1535, t_end, None, t_start);
        assert_eq!(extract_step_metadata_timing(&inverted), None);
        let mut corrupt_f7_valid_f8 = Vec::new();
        encode_pb_timestamp(1, t_start, &mut corrupt_f7_valid_f8);
        encode_pb_timestamp(7, t_start - chrono::Duration::seconds(5), &mut corrupt_f7_valid_f8);
        encode_pb_timestamp(8, t_end, &mut corrupt_f7_valid_f8);
        assert_eq!(
            extract_step_metadata_timing(&corrupt_f7_valid_f8),
            Some(AgyStepTiming { start: t_start, first_token: None, end: t_end })
        );
        assert_eq!(extract_pb_timestamp(&[0x08, 0x80, 0x80, 0x80, 0x80, 0x06, 0x10, 0x80]), None);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sqlite_busy_returns_none_for_step_model_enums_and_text_rows() {
        let tmp = std::env::temp_dir()
            .join(format!("zgs-agy-db-busy-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("locked.db");
        let meta = step_meta_with_enum(1535);
        assert!(create_agy_test_db(&db_path, false, &[(1, 15, &meta)], None));

        // Hold an exclusive transaction so read-only readers hit SQLITE_BUSY.
        let lock = open_exclusive_lock_db(&db_path).expect("acquire exclusive SQLite lock");
        assert_eq!(read_step_model_enums(&db_path, &[1]), None);
        assert_eq!(
            query_readonly_text_rows(&db_path, "SELECT CAST(idx AS TEXT) FROM steps", 1),
            None
        );
        drop(lock);

        // Once unlocked, both readers succeed cleanly.
        assert_eq!(read_step_model_enums(&db_path, &[1]), Some(vec![(1, 1535)]));
        assert_eq!(
            query_readonly_text_rows(&db_path, "SELECT CAST(idx AS TEXT) FROM steps", 1),
            Some(vec![vec![Some("1".to_string())]])
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
