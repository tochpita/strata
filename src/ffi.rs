//! A C ABI over JSON, shared by the WebAssembly module (web app) and the shared library (Python package).
//!
//! ```text
//! ptr = strata_alloc(n)                      // copy the file into ptr[0..n]
//! h = strata_open(db, db_len, wal, wal_len)  // 0 on error: see strata_error()
//! out = strata_query(h, req, req_len)        // JSON, strata_result_len() bytes; NULL on error
//! strata_close(h); strata_free(ptr, n)
//! ```
//!
//! Requests are tab-separated: `header`, `schema`, `rows\t<table>`, `pagemap`, `layout\t<page>`, `carve`,
//! `history`, `walframes`, `diff\t<other handle>`, `varint\t<hex bytes>`.

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Mutex;

use crate::format::{err, Result};
use crate::{json, Db};

struct State {
    dbs: HashMap<u32, Db>,
    next: u32,
    result: Vec<u8>,
    error: Vec<u8>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let st = g.get_or_insert_with(|| State { dbs: HashMap::new(), next: 1, result: Vec::new(), error: Vec::new() });
    f(st)
}

/// Allocate `len` bytes for the caller to fill (free with `strata_free`).
#[no_mangle]
pub extern "C" fn strata_alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len.max(1));
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// # Safety
/// `p` must come from `strata_alloc(len)` with the same `len`.
#[no_mangle]
pub unsafe extern "C" fn strata_free(p: *mut u8, len: usize) {
    if !p.is_null() {
        drop(Vec::from_raw_parts(p, 0, len.max(1)));
    }
}

unsafe fn slice<'a>(p: *const u8, len: usize) -> &'a [u8] {
    if p.is_null() || len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(p, len)
    }
}

fn set_error(msg: String) {
    with_state(|s| s.error = msg.into_bytes());
}

/// Open a database (and optionally its WAL). Returns a handle, or 0 on error.
///
/// # Safety
/// The pointers must be valid for the given lengths (`wal` may be null).
#[no_mangle]
pub unsafe extern "C" fn strata_open(db: *const u8, db_len: usize, wal: *const u8, wal_len: usize) -> u32 {
    let bytes = slice(db, db_len).to_vec();
    let wal_bytes = if wal_len > 0 { Some(slice(wal, wal_len).to_vec()) } else { None };
    match catch_unwind(|| Db::open(bytes, wal_bytes)) {
        Ok(Ok(d)) => with_state(|s| {
            let h = s.next;
            s.next += 1;
            s.dbs.insert(h, d);
            h
        }),
        Ok(Err(e)) => {
            set_error(e.0);
            0
        }
        Err(_) => {
            set_error("Internal error while opening the database.".into());
            0
        }
    }
}

#[no_mangle]
pub extern "C" fn strata_close(h: u32) {
    with_state(|s| s.dbs.remove(&h));
}

fn run(s: &State, h: u32, req: &str) -> Result<String> {
    let mut parts = req.split('\t');
    let cmd = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("");
    if cmd == "varint" {
        let bytes: Vec<u8> = (0..arg.len() / 2).filter_map(|i| u8::from_str_radix(arg.get(2 * i..2 * i + 2)?, 16).ok()).collect();
        return match crate::format::varint(&bytes, 0) {
            Some((v, n)) => Ok(format!("[{},{}]", json::values(&[crate::Value::Int(v)]).trim_matches(|c| c == '[' || c == ']'), n)),
            None => err("Truncated varint."),
        };
    }
    let db = match s.dbs.get(&h) {
        Some(d) => d,
        None => return err("No such database handle."),
    };
    Ok(match cmd {
        "header" => json::header(&db.header, db.wal.as_ref()),
        "schema" => json::schema(db),
        "rows" => json::rows(db, arg)?,
        "pagemap" => json::page_map(db.page_map()),
        "layout" => json::layout(&db.layout(arg.parse().unwrap_or(0))?),
        "carve" => json::carved(&db.carve()),
        "history" => json::history(&db.history()?),
        "walframes" => db.wal.as_ref().map(json::wal_frames).unwrap_or_else(|| "[]".into()),
        "diff" => {
            let other = match s.dbs.get(&arg.parse().unwrap_or(0)) {
                Some(d) => d,
                None => return err("No such database handle to compare with."),
            };
            json::diff(&crate::diff::diff(db, other)?)
        }
        _ => return err(format!("Unknown request {cmd:?}.")),
    })
}

/// Run a request. Returns a pointer to the UTF-8 JSON result (valid until the next call), or null on
/// error (see `strata_error`).
///
/// # Safety
/// `req` must be valid for `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn strata_query(h: u32, req: *const u8, len: usize) -> *const u8 {
    let req = String::from_utf8_lossy(slice(req, len)).into_owned();
    with_state(|s| {
        let out = catch_unwind(AssertUnwindSafe(|| run(s, h, &req)));
        match out {
            Ok(Ok(json)) => {
                s.result = json.into_bytes();
                s.result.as_ptr()
            }
            Ok(Err(e)) => {
                s.error = e.0.into_bytes();
                std::ptr::null()
            }
            Err(_) => {
                s.error = b"Internal error.".to_vec();
                std::ptr::null()
            }
        }
    })
}

#[no_mangle]
pub extern "C" fn strata_result_len() -> usize {
    with_state(|s| s.result.len())
}

/// The last error message (UTF-8, `strata_error_len()` bytes).
#[no_mangle]
pub extern "C" fn strata_error() -> *const u8 {
    with_state(|s| s.error.as_ptr())
}

#[no_mangle]
pub extern "C" fn strata_error_len() -> usize {
    with_state(|s| s.error.len())
}

/// Pointer to the bytes of page `n` (page_size bytes, WAL applied), or null. Valid while the database is open.
#[no_mangle]
pub extern "C" fn strata_page(h: u32, n: u32) -> *const u8 {
    with_state(|s| s.dbs.get(&h).and_then(|d| d.page(n).ok()).map_or(std::ptr::null(), |p| p.as_ptr()))
}
