//! Minimal read-only binding to Windows' built-in `winsqlite3.dll` for reading agy conversation databases (U3).
//! Loaded dynamically from System32 so no extra crate or bundled SQLite is needed.
#![deny(unsafe_op_in_unsafe_fn)]
#![warn(clippy::undocumented_unsafe_blocks)]

use std::ffi::{c_char, c_void, CString, OsString};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::OnceLock;

use windows_sys::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH};

use crate::{proc, wide_z};

const SQLITE_OK: i32 = 0;
const SQLITE_ERROR: i32 = 1;
const SQLITE_BUSY: i32 = 5;
const SQLITE_LOCKED: i32 = 6;
const SQLITE_ROW: i32 = 100;
const SQLITE_DONE: i32 = 101;

const SQLITE_OPEN_READONLY: i32 = 0x0000_0001;
const SQLITE_OPEN_URI: i32 = 0x0000_0040;
const SQLITE_OPEN_NOMUTEX: i32 = 0x0000_8000;
const BUSY_TIMEOUT_MS: i32 = 100;

type OpenV2Fn = unsafe extern "system" fn(*const c_char, *mut *mut c_void, i32, *const c_char) -> i32;
type CloseV2Fn = unsafe extern "system" fn(*mut c_void) -> i32;
type BusyTimeoutFn = unsafe extern "system" fn(*mut c_void, i32) -> i32;
type PrepareV2Fn =
    unsafe extern "system" fn(*mut c_void, *const c_char, i32, *mut *mut c_void, *mut *const c_char) -> i32;
type StepFn = unsafe extern "system" fn(*mut c_void) -> i32;
type ColumnInt64Fn = unsafe extern "system" fn(*mut c_void, i32) -> i64;
type ColumnBlobFn = unsafe extern "system" fn(*mut c_void, i32) -> *const c_void;
type ColumnBytesFn = unsafe extern "system" fn(*mut c_void, i32) -> i32;
type FinalizeFn = unsafe extern "system" fn(*mut c_void) -> i32;

struct Api {
    open_v2: OpenV2Fn,
    close_v2: CloseV2Fn,
    busy_timeout: BusyTimeoutFn,
    prepare_v2: PrepareV2Fn,
    step: StepFn,
    column_int64: ColumnInt64Fn,
    column_blob: ColumnBlobFn,
    column_bytes: ColumnBytesFn,
    finalize: FinalizeFn,
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(load_api).as_ref()
}

fn load_api() -> Option<Api> {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let dll = root.join("System32").join("winsqlite3.dll");
    let wide = wide_z(dll.as_os_str());
    // SAFETY: `wide` is a NUL-terminated UTF-16 path that outlives the call; no file handle is passed.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if module.is_null() {
        return None;
    }
    // SAFETY: `module` is the loaded winsqlite3.dll (never unloaded); each export matches SQLite's documented C ABI.
    unsafe {
        Some(Api {
            open_v2: std::mem::transmute::<unsafe extern "system" fn() -> isize, OpenV2Fn>(proc(
                module,
                c"sqlite3_open_v2",
            )?),
            close_v2: std::mem::transmute::<unsafe extern "system" fn() -> isize, CloseV2Fn>(proc(
                module,
                c"sqlite3_close_v2",
            )?),
            busy_timeout: std::mem::transmute::<unsafe extern "system" fn() -> isize, BusyTimeoutFn>(proc(
                module,
                c"sqlite3_busy_timeout",
            )?),
            prepare_v2: std::mem::transmute::<unsafe extern "system" fn() -> isize, PrepareV2Fn>(proc(
                module,
                c"sqlite3_prepare_v2",
            )?),
            step: std::mem::transmute::<unsafe extern "system" fn() -> isize, StepFn>(proc(module, c"sqlite3_step")?),
            column_int64: std::mem::transmute::<unsafe extern "system" fn() -> isize, ColumnInt64Fn>(proc(
                module,
                c"sqlite3_column_int64",
            )?),
            column_blob: std::mem::transmute::<unsafe extern "system" fn() -> isize, ColumnBlobFn>(proc(
                module,
                c"sqlite3_column_blob",
            )?),
            column_bytes: std::mem::transmute::<unsafe extern "system" fn() -> isize, ColumnBytesFn>(proc(
                module,
                c"sqlite3_column_bytes",
            )?),
            finalize: std::mem::transmute::<unsafe extern "system" fn() -> isize, FinalizeFn>(proc(
                module,
                c"sqlite3_finalize",
            )?),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqliteError {
    /// Database is locked or busy; the caller should retry next time without advancing cursors.
    Busy,
    /// `winsqlite3.dll` is not available on this host.
    Unavailable,
    Other(String),
}

struct DbGuard {
    api: &'static Api,
    handle: *mut c_void,
}

impl Drop for DbGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was returned by `sqlite3_open_v2` and is closed once here.
            unsafe { (self.api.close_v2)(self.handle) };
        }
    }
}

struct StmtGuard {
    api: &'static Api,
    handle: *mut c_void,
}

impl Drop for StmtGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was returned by `sqlite3_prepare_v2` and is finalized once here.
            unsafe { (self.api.finalize)(self.handle) };
        }
    }
}

fn is_busy(rc: i32) -> bool {
    rc == SQLITE_BUSY || rc == SQLITE_LOCKED
}

fn has_wal_sidecar(path: &Path) -> bool {
    let mut wal = OsString::from(path.as_os_str());
    wal.push("-wal");
    Path::new(&wal).exists()
}

fn immutable_uri(path: &str) -> String {
    use std::fmt::Write;
    let mut uri = String::from("file:/");
    let normalized = path.replace('\\', "/");
    let trimmed = normalized.trim_start_matches('/');
    for byte in trimmed.bytes() {
        match byte {
            b'?' => uri.push_str("%3F"),
            b'#' => uri.push_str("%23"),
            b'%' => uri.push_str("%25"),
            b' ' => uri.push_str("%20"),
            0x80..=0xFF => {
                let _ = write!(uri, "%{byte:02X}");
            }
            _ => uri.push(byte as char),
        }
    }
    uri.push_str("?mode=ro&immutable=1");
    uri
}

/// # Safety
/// `stmt` must be a valid prepared statement currently positioned on a `SQLITE_ROW`.
unsafe fn with_blob(api: &Api, stmt: *mut c_void, col: i32, f: impl FnOnce(&[u8])) {
    // SAFETY: caller guarantees `stmt` is positioned on a row; SQLite keeps the buffer valid until the next step/finalize.
    let ptr = unsafe { (api.column_blob)(stmt, col) } as *const u8;
    // SAFETY: same as above.
    let len = unsafe { (api.column_bytes)(stmt, col) };
    if ptr.is_null() || len <= 0 {
        f(&[]);
        return;
    }
    // SAFETY: `ptr` is non-null and valid for `len` bytes per SQLite's contract.
    let slice = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    f(slice);
}

/// Reads an agy conversation database read-only without creating `-wal`/`-shm` files when quiescent.
/// Reads `steps` in descending `idx` order first (stopping early when `on_step` returns `false`), then if
/// `need_gen_meta()` returns `true`, reads `gen_metadata` in descending `idx` order (at most 200 rows, stopping
/// early when `on_gen_meta` returns `false`).
pub fn read_agy_db(
    path: &Path,
    on_step: &mut dyn FnMut(i64, &[u8]) -> bool,
    need_gen_meta: &mut dyn FnMut() -> bool,
    on_gen_meta: &mut dyn FnMut(&[u8]) -> bool,
) -> Result<(), SqliteError> {
    let api = api().ok_or(SqliteError::Unavailable)?;
    let path_str = path
        .to_str()
        .ok_or_else(|| SqliteError::Other("non-UTF-8 path".into()))?;
    // When no `-wal` sidecar is present, open with `immutable=1` so SQLite never creates `-wal`/`-shm` files.
    let (target, flags) = if has_wal_sidecar(path) {
        (path_str.to_owned(), SQLITE_OPEN_READONLY | SQLITE_OPEN_NOMUTEX)
    } else {
        (
            immutable_uri(path_str),
            SQLITE_OPEN_READONLY | SQLITE_OPEN_URI | SQLITE_OPEN_NOMUTEX,
        )
    };
    let c_target = CString::new(target).map_err(|_| SqliteError::Other("path contains NUL".into()))?;
    let mut raw_db: *mut c_void = ptr::null_mut();
    // SAFETY: `c_target` is NUL-terminated; `raw_db` receives the handle (which may be non-null even on error).
    let rc = unsafe { (api.open_v2)(c_target.as_ptr(), &mut raw_db, flags, ptr::null()) };
    let db = DbGuard { api, handle: raw_db };
    if rc != SQLITE_OK {
        return Err(if is_busy(rc) {
            SqliteError::Busy
        } else {
            SqliteError::Other(format!("sqlite3_open_v2 failed ({rc})"))
        });
    }
    // SAFETY: `db.handle` is a valid open SQLite connection.
    unsafe { (api.busy_timeout)(db.handle, BUSY_TIMEOUT_MS) };

    read_steps(api, db.handle, on_step)?;
    if need_gen_meta() {
        read_gen_metadata(api, db.handle, on_gen_meta)?;
    }
    Ok(())
}

fn read_gen_metadata(
    api: &'static Api,
    db: *mut c_void,
    on_gen_meta: &mut dyn FnMut(&[u8]) -> bool,
) -> Result<(), SqliteError> {
    let sql = c"SELECT data FROM gen_metadata ORDER BY idx DESC LIMIT 200";
    let mut raw_stmt: *mut c_void = ptr::null_mut();
    // SAFETY: `db` is open; `sql` is a static NUL-terminated string.
    let rc = unsafe { (api.prepare_v2)(db, sql.as_ptr(), -1, &mut raw_stmt, ptr::null_mut()) };
    if rc == SQLITE_ERROR {
        return Ok(());
    }
    let stmt = StmtGuard { api, handle: raw_stmt };
    if rc != SQLITE_OK {
        return Err(if is_busy(rc) {
            SqliteError::Busy
        } else {
            SqliteError::Other(format!("prepare gen_metadata failed ({rc})"))
        });
    }
    loop {
        // SAFETY: `stmt.handle` is a valid prepared statement.
        let step_rc = unsafe { (api.step)(stmt.handle) };
        match step_rc {
            SQLITE_ROW => {
                let mut keep_going = true;
                // SAFETY: `stmt.handle` is positioned on a row.
                unsafe {
                    with_blob(api, stmt.handle, 0, |data| {
                        if !data.is_empty() {
                            keep_going = on_gen_meta(data);
                        }
                    });
                }
                if !keep_going {
                    return Ok(());
                }
            }
            SQLITE_DONE => return Ok(()),
            rc if is_busy(rc) => return Err(SqliteError::Busy),
            rc => return Err(SqliteError::Other(format!("step gen_metadata failed ({rc})"))),
        }
    }
}

fn read_steps(
    api: &'static Api,
    db: *mut c_void,
    on_step: &mut dyn FnMut(i64, &[u8]) -> bool,
) -> Result<(), SqliteError> {
    let sql = c"SELECT idx, metadata FROM steps ORDER BY idx DESC";
    let mut raw_stmt: *mut c_void = ptr::null_mut();
    // SAFETY: `db` is open; `sql` is a static NUL-terminated string.
    let rc = unsafe { (api.prepare_v2)(db, sql.as_ptr(), -1, &mut raw_stmt, ptr::null_mut()) };
    if rc == SQLITE_ERROR {
        return Ok(());
    }
    let stmt = StmtGuard { api, handle: raw_stmt };
    if rc != SQLITE_OK {
        return Err(if is_busy(rc) {
            SqliteError::Busy
        } else {
            SqliteError::Other(format!("prepare steps failed ({rc})"))
        });
    }
    loop {
        // SAFETY: `stmt.handle` is a valid prepared statement.
        let step_rc = unsafe { (api.step)(stmt.handle) };
        match step_rc {
            SQLITE_ROW => {
                // SAFETY: `stmt.handle` is positioned on a row.
                let idx = unsafe { (api.column_int64)(stmt.handle, 0) };
                let mut keep_going = true;
                // SAFETY: `stmt.handle` is positioned on a row.
                unsafe {
                    with_blob(api, stmt.handle, 1, |meta| {
                        keep_going = on_step(idx, meta);
                    });
                }
                if !keep_going {
                    return Ok(());
                }
            }
            SQLITE_DONE => return Ok(()),
            rc if is_busy(rc) => return Err(SqliteError::Busy),
            rc => return Err(SqliteError::Other(format!("step steps failed ({rc})"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_int;

    const SQLITE_OPEN_READWRITE: i32 = 0x0000_0002;
    const SQLITE_OPEN_CREATE: i32 = 0x0000_0004;

    type ExecFn =
        unsafe extern "system" fn(*mut c_void, *const c_char, *const c_void, *mut c_void, *mut *mut c_char) -> c_int;

    fn create_test_db(path: &Path) {
        let root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let wide = wide_z(root.join("System32").join("winsqlite3.dll").as_os_str());
        // SAFETY: `wide` is NUL-terminated.
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        assert!(!module.is_null(), "winsqlite3.dll must be present on Windows");
        let api = api().expect("winsqlite3 api");
        // SAFETY: `sqlite3_exec` is a standard export of winsqlite3.dll.
        let exec: ExecFn = unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, ExecFn>(
                proc(module, c"sqlite3_exec").expect("sqlite3_exec"),
            )
        };
        let c_path = CString::new(path.to_str().unwrap()).unwrap();
        let mut raw_db: *mut c_void = ptr::null_mut();
        // SAFETY: valid CString and out-pointer.
        let rc = unsafe {
            (api.open_v2)(
                c_path.as_ptr(),
                &mut raw_db,
                SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE,
                ptr::null(),
            )
        };
        let db = DbGuard { api, handle: raw_db };
        assert_eq!(rc, SQLITE_OK);
        let ddl = c"CREATE TABLE gen_metadata (idx INTEGER, data BLOB); \
            CREATE TABLE steps (idx INTEGER, metadata BLOB); \
            INSERT INTO gen_metadata (idx, data) VALUES (1, X'0A020801'), (2, X'0A020802'), (3, X'0A020803'); \
            INSERT INTO steps (idx, metadata) VALUES (1, X'0A0101'), (2, X'0A0102'), (3, X'0A0103');";
        // SAFETY: `db.handle` is open and `ddl` is NUL-terminated.
        let rc = unsafe { exec(db.handle, ddl.as_ptr(), ptr::null(), ptr::null_mut(), ptr::null_mut()) };
        assert_eq!(rc, SQLITE_OK);
    }

    #[test]
    fn reads_steps_then_gen_metadata_descending_with_early_stop_and_utf8_path() {
        let dir = std::env::temp_dir().join(format!("reframe-conpty-caf\u{00E9}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("conv.db");
        create_test_db(&db_path);

        let mut metas = Vec::new();
        let mut steps = Vec::new();
        read_agy_db(
            &db_path,
            &mut |idx, blob| {
                steps.push((idx, blob.to_vec()));
                idx > 2 // stop after reading 3 and 2
            },
            &mut || true,
            &mut |blob| {
                metas.push(blob.to_vec());
                metas.len() < 2 // stop after reading idx 3 and 2
            },
        )
        .unwrap();

        assert_eq!(steps, vec![(3, vec![0x0A, 0x01, 0x03]), (2, vec![0x0A, 0x01, 0x02])]);
        assert_eq!(metas, vec![vec![0x0A, 0x02, 0x08, 0x03], vec![0x0A, 0x02, 0x08, 0x02]]);
        assert!(!has_wal_sidecar(&db_path));

        // When need_gen_meta returns false, gen_metadata is never read.
        let mut metas_skipped = 0usize;
        read_agy_db(&db_path, &mut |_, _| false, &mut || false, &mut |_| {
            metas_skipped += 1;
            true
        })
        .unwrap();
        assert_eq!(metas_skipped, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
