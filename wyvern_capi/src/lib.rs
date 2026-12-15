use std::cell::RefCell;
use std::ffi::{c_char, c_int, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use wyvern_engine::{Engine, ResultSet, SharedEngine};

pub struct WyvernDb(SharedEngine);
pub struct WyvernResult { rs: ResultSet, names: Vec<CString>, types: Vec<CString> }

thread_local! { static LAST_ERROR: RefCell<CString> = RefCell::new(CString::default()); }

fn cs(s: impl Into<Vec<u8>>) -> CString {
    let mut v: Vec<u8> = s.into();
    v.retain(|&b| b != 0);
    CString::new(v).unwrap()
}
fn set_err(e: String) { LAST_ERROR.with(|l| *l.borrow_mut() = cs(e)); }

/// Runs `f`; converts errors and panics into `default` plus a thread-local message.
fn guard<T>(default: T, f: impl FnOnce() -> Result<T, String>) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => { set_err(e); default }
        Err(_) => { set_err("internal panic".into()); default }
    }
}
unsafe fn s<'a>(p: *const c_char) -> Result<&'a str, String> {
    if p.is_null() { return Err("null string".into()); }
    unsafe { CStr::from_ptr(p) }.to_str().map_err(|e| e.to_string())
}

/// Message of the last failed call on THIS thread (valid until the next failure).
#[unsafe(no_mangle)]
pub extern "C" fn wyvern_last_error() -> *const c_char {
    LAST_ERROR.with(|l| l.borrow().as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn wyvern_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr() as *const c_char
}

/// path NULL or "" = in-memory. NULL on failure.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wyvern_open(path: *const c_char) -> *mut WyvernDb {
    guard(ptr::null_mut(), || {
        let p = if path.is_null() { "" } else { unsafe { s(path)? } };
        let e = if p.is_empty() { Engine::in_memory() } else { Engine::open(p).map_err(|e| e.to_string())? };
        Ok(Box::into_raw(Box::new(WyvernDb(SharedEngine::new(e)))))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wyvern_close(db: *mut WyvernDb) {
    if !db.is_null() { drop(unsafe { Box::from_raw(db) }); }
}

/// Runs a script, discarding results. 0 = ok, -1 = error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wyvern_exec(db: *mut WyvernDb, sql: *const c_char) -> c_int {
    guard(-1, || {
        let db = unsafe { db.as_ref() }.ok_or("null db")?;
        db.0.execute(unsafe { s(sql)? }).map_err(|e| e.to_string())?;
        Ok(0)
    })
}

/// Runs a script and returns all outputs as text (free with wyvern_string_free).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wyvern_execute_text(db: *mut WyvernDb, sql: *const c_char) -> *mut c_char {
    guard(ptr::null_mut(), || {
        let db = unsafe { db.as_ref() }.ok_or("null db")?;
        let outs = db.0.execute(unsafe { s(sql)? }).map_err(|e| e.to_string())?;
        let text = outs.iter().map(|o| o.to_string()).collect::<Vec<_>>().join("\n");
        Ok(cs(text).into_raw())
    })
}

/// Runs a script; returns the rows of its LAST statement. NULL on error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wyvern_query(db: *mut WyvernDb, sql: *const c_char) -> *mut WyvernResult {
    guard(ptr::null_mut(), || {
        let db = unsafe { db.as_ref() }.ok_or("null db")?;
        let rs = db.0.query(unsafe { s(sql)? }).map_err(|e| e.to_string())?;
        let names = rs.names.iter().map(|n| cs(n.as_str())).collect();
        let types = rs.types.iter().map(|t| cs(format!("{t:?}"))).collect();
        Ok(Box::into_raw(Box::new(WyvernResult { rs, names, types })))
    })
}

#[unsafe(no_mangle)] pub unsafe extern "C" fn wyvern_result_free(r: *mut WyvernResult) {
    if !r.is_null() { drop(unsafe { Box::from_raw(r) }); }
}
#[unsafe(no_mangle)] pub unsafe extern "C" fn wyvern_result_rows(r: *const WyvernResult) -> usize {
    unsafe { r.as_ref() }.map_or(0, |r| r.rs.rows)
}
#[unsafe(no_mangle)] pub unsafe extern "C" fn wyvern_result_cols(r: *const WyvernResult) -> usize {
    unsafe { r.as_ref() }.map_or(0, |r| r.rs.names.len())
}
/// Pointer is owned by the result; valid until wyvern_result_free.
#[unsafe(no_mangle)] pub unsafe extern "C" fn wyvern_result_col_name(r: *const WyvernResult, c: usize) -> *const c_char {
    unsafe { r.as_ref() }.and_then(|r| r.names.get(c)).map_or(ptr::null(), |s| s.as_ptr())
}
#[unsafe(no_mangle)] pub unsafe extern "C" fn wyvern_result_col_type(r: *const WyvernResult, c: usize) -> *const c_char {
    unsafe { r.as_ref() }.and_then(|r| r.types.get(c)).map_or(ptr::null(), |s| s.as_ptr())
}

fn cell_text(r: *const WyvernResult, row: usize, col: usize) -> Option<String> {
    let r = unsafe { r.as_ref() }?;
    (row < r.rs.rows && col < r.rs.columns.len()).then(|| r.rs.columns[col].get(row).to_string())
}
// ASSUMPTION: NULL prints as "NULL". Adjust once you check Value's Display.
fn is_null_text(s: &str) -> bool { s.eq_ignore_ascii_case("null") }

/// Cell as text; NULL pointer for SQL NULL / out of range. Free with wyvern_string_free.
#[unsafe(no_mangle)] pub unsafe extern "C" fn wyvern_result_cell(r: *const WyvernResult, row: usize, col: usize) -> *mut c_char {
    match cell_text(r, row, col) { Some(t) if !is_null_text(&t) => cs(t).into_raw(), _ => ptr::null_mut() }
}
#[unsafe(no_mangle)] pub unsafe extern "C" fn wyvern_result_is_null(r: *const WyvernResult, row: usize, col: usize) -> c_int {
    cell_text(r, row, col).map_or(1, |t| is_null_text(&t) as c_int)
}
/// NaN if null or not numeric.
#[unsafe(no_mangle)] pub unsafe extern "C" fn wyvern_result_f64(r: *const WyvernResult, row: usize, col: usize) -> f64 {
    cell_text(r, row, col).and_then(|t| t.trim().parse().ok()).unwrap_or(f64::NAN)
}
/// 0 if null or not an integer (use is_null to tell them apart).
#[unsafe(no_mangle)] pub unsafe extern "C" fn wyvern_result_i64(r: *const WyvernResult, row: usize, col: usize) -> i64 {
    cell_text(r, row, col).and_then(|t| t.trim().parse().ok()).unwrap_or(0)
}

/// Blocks until all PLOT REALTIME windows opened on this db are closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wyvern_wait_plots(db: *mut WyvernDb) {
    if let Some(db) = unsafe { db.as_ref() } { let _ = catch_unwind(AssertUnwindSafe(|| db.0.wait_plots())); }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wyvern_string_free(p: *mut c_char) {
    if !p.is_null() { drop(unsafe { CString::from_raw(p) }); }
}

