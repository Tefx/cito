use super::Result;
use serde_json::Value;
use std::path::Path;
use std::time::{Duration, Instant};

use sqlite::*;
pub(crate) mod sqlite {
    #[link(name = "sqlite3")]
    extern "C" {
        pub(crate) fn sqlite3_open_v2(
            p: *const libc::c_char,
            db: *mut *mut libc::c_void,
            flags: libc::c_int,
            vfs: *const libc::c_char,
        ) -> libc::c_int;
        pub(crate) fn sqlite3_close(db: *mut libc::c_void) -> libc::c_int;
        pub(crate) fn sqlite3_busy_handler(
            db: *mut libc::c_void,
            callback: Option<unsafe extern "C" fn(*mut libc::c_void, libc::c_int) -> libc::c_int>,
            arg: *mut libc::c_void,
        ) -> libc::c_int;
        pub(crate) fn sqlite3_progress_handler(
            db: *mut libc::c_void,
            steps: libc::c_int,
            callback: Option<unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int>,
            arg: *mut libc::c_void,
        );
        pub(crate) fn sqlite3_exec(
            db: *mut libc::c_void,
            sql: *const libc::c_char,
            cb: Option<
                unsafe extern "C" fn(
                    *mut libc::c_void,
                    libc::c_int,
                    *mut *mut libc::c_char,
                    *mut *mut libc::c_char,
                ) -> libc::c_int,
            >,
            arg: *mut libc::c_void,
            err: *mut *mut libc::c_char,
        ) -> libc::c_int;
        pub(crate) fn sqlite3_prepare_v2(
            db: *mut libc::c_void,
            sql: *const libc::c_char,
            n: libc::c_int,
            stmt: *mut *mut libc::c_void,
            tail: *mut *const libc::c_char,
        ) -> libc::c_int;
        pub(crate) fn sqlite3_bind_text(
            stmt: *mut libc::c_void,
            index: libc::c_int,
            text: *const libc::c_char,
            length: libc::c_int,
            destructor: Option<unsafe extern "C" fn(*mut libc::c_void)>,
        ) -> libc::c_int;
        pub(crate) fn sqlite3_errcode(db: *mut libc::c_void) -> libc::c_int;
        pub(crate) fn sqlite3_step(stmt: *mut libc::c_void) -> libc::c_int;
        pub(crate) fn sqlite3_finalize(stmt: *mut libc::c_void) -> libc::c_int;
        pub(crate) fn sqlite3_column_count(stmt: *mut libc::c_void) -> libc::c_int;
        pub(crate) fn sqlite3_column_name(
            stmt: *mut libc::c_void,
            i: libc::c_int,
        ) -> *const libc::c_char;
        pub(crate) fn sqlite3_column_type(stmt: *mut libc::c_void, i: libc::c_int) -> libc::c_int;
        pub(crate) fn sqlite3_column_text(stmt: *mut libc::c_void, i: libc::c_int) -> *const u8;
        pub(crate) fn sqlite3_column_bytes(stmt: *mut libc::c_void, i: libc::c_int) -> libc::c_int;
    }
}

/// One read-only connection and one shared deadline per discovery tick.
/// The handle stays on its creating thread; Drop closes it after all callbacks return.
pub struct ReadOnlySqlite {
    db: std::cell::Cell<*mut libc::c_void>,
    uri: std::ffi::CString,
    wal_fallback_attempted: std::cell::Cell<bool>,
    deadline: std::time::Instant,
}
unsafe extern "C" fn sqlite_deadline(arg: *mut libc::c_void) -> libc::c_int {
    // SAFETY: rows_params supplies an aligned pointer to its borrowed Instant
    // for synchronous SQLite calls and unregisters the callback before returning.
    let deadline = unsafe { &*arg.cast::<Instant>() };
    i32::from(Instant::now() >= *deadline)
}
unsafe extern "C" fn sqlite_busy_deadline(
    arg: *mut libc::c_void,
    count: libc::c_int,
) -> libc::c_int {
    // SAFETY: rows_params supplies an aligned pointer to its borrowed Instant
    // for synchronous SQLite calls and unregisters the callback before returning.
    let deadline = unsafe { &*arg.cast::<Instant>() };
    // SQLite can reset the retry count when it enters a new lock phase.
    // Only the backoff, not the deadline, depends on that count.
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return 0;
    }
    let step_ms = match count {
        0 => 1,
        1 => 2,
        2 => 5,
        3 => 10,
        4 => 15,
        5 => 25,
        _ => 50,
    };
    std::thread::sleep(remaining.min(Duration::from_millis(step_ms)));
    1
}
fn sqlite_diagnostic(rc: i32) -> String {
    match rc & 255 {
        5 | 6 => "Session database is busy",
        9 => "Session database deadline exceeded",
        10 | 14 => "Session database is unavailable; check its location and permissions",
        11 | 26 => "Session database is invalid",
        1 => "Session database schema is unavailable",
        _ => "Session database query failed",
    }
    .into()
}
pub(crate) fn sqlite_file_uri(absolute: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    // The next slash starts the path, even when the path itself starts with //.
    let mut uri = String::from("file://");
    for byte in absolute.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            uri.push(*byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

impl ReadOnlySqlite {
    pub fn open(path: &Path, budget: Duration) -> Result<Self> {
        let deadline = std::time::Instant::now() + budget;
        if !path
            .try_exists()
            .map_err(|_| "Cannot inspect session database")?
        {
            return Err("Session database was not found".into());
        }
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|_| "Cannot locate session database")?
                .join(path)
        };
        let path = std::ffi::CString::new(sqlite_file_uri(&absolute))
            .map_err(|_| "Invalid session database path")?;
        {
            let mut db = std::ptr::null_mut();
            // SAFETY: path is a live C string, the output pointer is valid, and
            // every failed open is closed before retrying. Flags request read-only.
            let rc = unsafe { sqlite3_open_v2(path.as_ptr(), &mut db, 1 | 0x40, std::ptr::null()) };
            if rc == 0 {
                let reader = Self {
                    db: std::cell::Cell::new(db),
                    wal_fallback_attempted: std::cell::Cell::new(false),
                    uri: path,
                    deadline,
                };
                // Force WAL initialization here as well as at query time.
                reader.rows("PRAGMA schema_version")?;
                return Ok(reader);
            }
            if !db.is_null() {
                unsafe {
                    sqlite3_close(db);
                }
            }
            if rc & 255 == 14 {
                // Some SQLite builds initialize WAL during open; others defer it
                // until the first statement. Both use the same lockful fallback.
                let reader = Self {
                    db: std::cell::Cell::new(std::ptr::null_mut()),
                    wal_fallback_attempted: std::cell::Cell::new(false),
                    uri: path,
                    deadline,
                };
                reader.prepare_wal_reader()?;
                reader.rows("PRAGMA schema_version")?;
                return Ok(reader);
            }
            Err(sqlite_diagnostic(rc))
        }
    }
    /// Text (including opaque IDs) must be valid UTF-8. A decoding error
    /// rejects the entire result instead of returning partially decoded rows.
    pub fn rows(&self, sql: &str) -> Result<Vec<Value>> {
        self.rows_params(sql, &[])
    }
    pub fn rows_params(&self, sql: &str, params: &[&str]) -> Result<Vec<Value>> {
        let sql = std::ffi::CString::new(sql).map_err(|_| "Invalid session query")?;
        if params.iter().any(|text| text.len() > i32::MAX as usize) {
            return Err("Session query parameter is too large".into());
        }
        loop {
            if Instant::now() >= self.deadline {
                return Err("Session database deadline exceeded".into());
            }
            let mut rows: Vec<Value> = Vec::new();
            let mut invalid_utf8 = false;
            let deadline = std::ptr::from_ref(&self.deadline).cast_mut().cast();
            // SAFETY: this owns the connection; SQL and statement remain live
            // until finalize. Column bytes are copied before the next step.
            // Both synchronous callbacks only read the aligned, borrowed deadline
            // and are cleared before the connection can be replaced or moved.
            let rc = unsafe {
                sqlite3_busy_handler(self.db.get(), Some(sqlite_busy_deadline), deadline);
                sqlite3_progress_handler(self.db.get(), 1000, Some(sqlite_deadline), deadline);
                let mut stmt = std::ptr::null_mut();
                let mut rc = sqlite3_prepare_v2(
                    self.db.get(),
                    sql.as_ptr(),
                    -1,
                    &mut stmt,
                    std::ptr::null_mut(),
                );
                if rc == 0 && !stmt.is_null() {
                    for (index, text) in params.iter().enumerate() {
                        // SQLITE_STATIC: borrowed parameter bytes stay live until
                        // this statement is finalized, including every step/retry.
                        rc = sqlite3_bind_text(
                            stmt,
                            (index + 1) as i32,
                            text.as_ptr().cast(),
                            text.len() as i32,
                            None,
                        );
                        if rc != 0 {
                            break;
                        }
                    }
                }
                if rc == 0 && !stmt.is_null() {
                    'step: loop {
                        rc = sqlite3_step(stmt);
                        if rc != 100 {
                            break;
                        }
                        let mut row = serde_json::Map::new();
                        for i in 0..sqlite3_column_count(stmt) {
                            let key = sqlite3_column_name(stmt, i);
                            if key.is_null() {
                                rc = 7; // SQLITE_NOMEM: SQLite could not allocate a name.
                                break 'step;
                            }
                            let Ok(key) = std::ffi::CStr::from_ptr(key).to_str() else {
                                invalid_utf8 = true;
                                break 'step;
                            };
                            let value = if sqlite3_column_type(stmt, i) == 5 {
                                Value::Null
                            } else {
                                let p = sqlite3_column_text(stmt, i);
                                if p.is_null() {
                                    rc = sqlite3_errcode(self.db.get());
                                    if matches!(rc, 0 | 100 | 101) {
                                        rc = 1; // A non-NULL value could not be read.
                                    }
                                    break 'step;
                                }
                                let bytes = std::slice::from_raw_parts(
                                    p,
                                    sqlite3_column_bytes(stmt, i) as usize,
                                );
                                let Ok(text) = std::str::from_utf8(bytes) else {
                                    invalid_utf8 = true;
                                    break 'step;
                                };
                                Value::String(text.to_owned())
                            };
                            row.insert(key.to_owned(), value);
                        }
                        rows.push(Value::Object(row));
                    }
                    if rc == 101 {
                        rc = 0;
                    }
                }
                if !stmt.is_null() {
                    sqlite3_finalize(stmt);
                }
                sqlite3_busy_handler(self.db.get(), None, std::ptr::null_mut());
                sqlite3_progress_handler(self.db.get(), 0, None, std::ptr::null_mut());
                rc
            };
            if invalid_utf8 {
                return Err("Session database query returned invalid UTF-8".into());
            }
            if rc == 0 {
                return Ok(rows);
            }
            if rc & 255 == 14 {
                self.prepare_wal_reader()?;
            } else {
                return Err(sqlite_diagnostic(rc));
            }
        }
    }
    fn prepare_wal_reader(&self) -> Result<()> {
        if self.wal_fallback_attempted.replace(true) {
            return Err(sqlite_diagnostic(14));
        }
        let mut db = std::ptr::null_mut();
        // SAFETY: the URI and output pointer live through open. No CREATE flag:
        // SQLite may initialize WAL/SHM locking, but must not create a missing DB.
        let rc = unsafe { sqlite3_open_v2(self.uri.as_ptr(), &mut db, 2 | 0x40, std::ptr::null()) };
        if rc != 0 {
            if !db.is_null() {
                unsafe {
                    sqlite3_close(db);
                }
            }
            return Err(sqlite_diagnostic(rc));
        }
        // A read/write-capable handle is needed to initialize a missing SHM.
        // query_only prohibits database changes while retaining SQLite WAL locks;
        // immutable/nolock would incorrectly ignore committed WAL frames.
        let rc = unsafe {
            sqlite3_exec(
                db,
                c"PRAGMA query_only=ON".as_ptr(),
                None,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if rc != 0 {
            unsafe {
                sqlite3_close(db);
            }
            return Err(sqlite_diagnostic(rc));
        }
        let previous = self.db.replace(db);
        // SAFETY: no statements or callbacks from rows_params remain on the old handle.
        if !previous.is_null() {
            unsafe {
                sqlite3_close(previous);
            }
        }
        Ok(())
    }
}
impl Drop for ReadOnlySqlite {
    fn drop(&mut self) {
        // SAFETY: this uniquely owns the handle when present; no statements escape rows().
        if !self.db.get().is_null() {
            unsafe {
                sqlite3_close(self.db.get());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::database::Database;
    use serde_json::json;

    #[test]
    fn opaque_ids_reject_invalid_text_and_blob_bytes_without_partial_rows() {
        let dir = std::env::temp_dir().join(crate::support::random_uuid_v4());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("sessions.sqlite");
        let writer = Database::open(&path).unwrap();
        writer
            .execute("CREATE TABLE sample_sessions (id)", &[])
            .unwrap();
        let id = " id\0α\u{fffd} ";
        writer
            .execute("INSERT INTO sample_sessions VALUES(?)", &[json!(id)])
            .unwrap();
        writer
            .execute(
                "INSERT INTO sample_sessions VALUES(CAST(X'20FF' AS TEXT)), (X'20FE')",
                &[],
            )
            .unwrap();
        let reader = ReadOnlySqlite::open(&path, Duration::from_secs(2)).unwrap();
        for sql in [
            "SELECT id FROM sample_sessions ORDER BY rowid",
            "SELECT id FROM sample_sessions WHERE typeof(id) = 'blob'",
        ] {
            assert_eq!(
                reader.rows(sql).unwrap_err(),
                "Session database query returned invalid UTF-8"
            );
        }
        assert_eq!(
            reader
                .rows_params("SELECT id FROM sample_sessions WHERE id = ?", &[id])
                .unwrap(),
            [json!({"id": id})],
        );
        assert_eq!(
            reader.rows("SELECT NULL AS missing, X'' AS empty").unwrap(),
            [json!({"missing":null,"empty":""})]
        );
        drop(reader);
        drop(writer);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
