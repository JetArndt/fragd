#![allow(clippy::not_unsafe_ptr_arg_deref)] // C ABI boundary: callers are C/C++ with a pointer contract.
//! C ABI exposing the FRAGD engine to the C bridge / C++ desktop host.
//! On Android the same library also exports JNI entry points (see `android.rs`).
//!
//! Ownership rules:
//! - `fragd_create` returns an opaque handle; release it with `fragd_destroy`.
//! - Strings returned by `fragd_command` must be released with `fragd_string_free`.
//! - The event callback is invoked from a background thread with short-lived
//!   JSON strings; the callback must copy anything it keeps.
//! - All JSON is UTF-8.

use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use fragd_core::{EngineConfig, EngineHandle, UiCommand};
use serde_json::Value;

pub type FragdEventCallback =
    Option<unsafe extern "C" fn(user_data: *mut c_void, event_json: *const c_char)>;

struct CallbackCtx {
    func: unsafe extern "C" fn(*mut c_void, *const c_char),
    user_data: usize,
}

// The native bridge callback is required to be thread-safe. Raw pointer is only
// passed back to the owner-provided callback.
unsafe impl Send for CallbackCtx {}
unsafe impl Sync for CallbackCtx {}

pub struct FragdHandle {
    engine: EngineHandle,
}

fn into_c_string(text: String) -> *mut c_char {
    match CString::new(text) {
        Ok(value) => value.into_raw(),
        Err(_) => CString::new("{\"ok\":false,\"error\":\"internal string error\"}")
            .map(|value| value.into_raw())
            .unwrap_or(std::ptr::null_mut()),
    }
}

fn error_json(message: &str) -> String {
    serde_json::json!({ "ok": false, "error": message }).to_string()
}

fn read_c_str<'a>(ptr: *const c_char, what: &str) -> Result<&'a str, String> {
    if ptr.is_null() {
        return Err(format!("{what} is null"));
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .map_err(|_| format!("{what} is not valid UTF-8"))
}

/// Create an engine instance. Returns null if the configuration or data
/// directory is invalid. The identity is loaded or created synchronously.
#[no_mangle]
pub extern "C" fn fragd_create(
    config_json: *const c_char,
    callback: FragdEventCallback,
    user_data: *mut c_void,
) -> *mut FragdHandle {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let raw = read_c_str(config_json, "config JSON")?;
        let config: EngineConfig =
            serde_json::from_str(raw).map_err(|e| format!("invalid engine configuration: {e}"))?;
        let event = CString::new("{\"type\":\"changed\"}").expect("static string");
        let ctx = callback.map(|func| CallbackCtx {
            func,
            user_data: user_data as usize,
        });
        let on_change = Arc::new(move || {
            if let Some(ctx) = &ctx {
                let event_ptr = event.as_ptr();
                unsafe {
                    (ctx.func)(ctx.user_data as *mut c_void, event_ptr);
                }
            }
        });
        let engine = EngineHandle::spawn(config, on_change).map_err(|e| e.to_string())?;
        Ok::<FragdHandle, String>(FragdHandle { engine })
    }));

    match result {
        Ok(Ok(handle)) => Box::into_raw(Box::new(handle)),
        _ => std::ptr::null_mut(),
    }
}

/// Execute a UI command. Returns an allocated JSON string, freed with
/// `fragd_string_free`. `get_state` is answered immediately from the latest
/// immutable snapshot; other commands are validated and queued.
#[no_mangle]
pub extern "C" fn fragd_command(
    handle: *mut FragdHandle,
    command_json: *const c_char,
) -> *mut c_char {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return error_json("engine handle is null");
        }
        let handle = unsafe { &*handle };
        let raw = match read_c_str(command_json, "command JSON") {
            Ok(raw) => raw,
            Err(message) => return error_json(&message),
        };
        let value: Value = match serde_json::from_str(raw) {
            Ok(value) => value,
            Err(_) => return error_json("command is not valid JSON"),
        };
        if value.get("cmd").and_then(Value::as_str) == Some("get_state") {
            let snapshot = handle.engine.snapshot();
            return format!("{{\"ok\":true,\"state\":{snapshot}}}");
        }
        let command: UiCommand = match serde_json::from_value(value) {
            Ok(command) => command,
            Err(e) => return error_json(&format!("invalid command: {e}")),
        };
        match handle.engine.send(command) {
            Ok(()) => "{\"ok\":true}".to_string(),
            Err(e) => error_json(&e.to_string()),
        }
    }));
    match result {
        Ok(text) => into_c_string(text),
        Err(_) => into_c_string(error_json("internal engine error")),
    }
}

#[cfg(target_os = "android")]
mod android;

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn pending_requests_tsv(snapshot: &Value) -> String {
    let mut out = String::new();
    let Some(list) = snapshot.get("transfers").and_then(Value::as_array) else {
        return out;
    };
    for transfer in list {
        if transfer.get("direction").and_then(Value::as_str) != Some("receive")
            || transfer.get("state").and_then(Value::as_str) != Some("incoming")
        {
            continue;
        }
        let id = transfer.get("id").and_then(Value::as_str).unwrap_or("");
        if id.is_empty() {
            continue;
        }
        let from = transfer
            .get("peer_code")
            .and_then(Value::as_str)
            .unwrap_or("");
        let name = transfer
            .get("peer_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .replace(['\t', '\n', '\r'], " ");
        let total = transfer
            .get("total_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let files = transfer
            .get("files")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("{id}\t{from}\t{name}\t{total}\t{}\n", files.len()));
        for file in &files {
            let file_name = file
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .replace(['\t', '\n', '\r'], " ");
            let file_size = file.get("size").and_then(Value::as_u64).unwrap_or(0);
            out.push_str(&format!("{file_name}\t{file_size}\n"));
        }
    }
    out
}

/// Describe incoming requests that are waiting for local approval.
///
/// Returns a TAB/newline separated UTF-8 string for native notification UI
/// (one block per pending request, separated by a blank line):
///
/// `id \t from_code \t sender_name \t total_bytes \t file_count \n`
/// `file_name \t file_size \n` ... for each file.
///
/// Sender names and file names are validated to contain no control characters,
/// so they cannot break the record format. Empty string when nothing is pending.
/// The result must be released with `fragd_string_free`.
#[no_mangle]
pub extern "C" fn fragd_pending_requests(handle: *mut FragdHandle) -> *mut c_char {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return String::new();
        }
        let handle = unsafe { &*handle };
        let snapshot = handle.engine.snapshot();
        let mut out = String::new();
        let Some(list) = snapshot.get("transfers").and_then(Value::as_array) else {
            return out;
        };
        for transfer in list {
            if transfer.get("direction").and_then(Value::as_str) != Some("receive")
                || transfer.get("state").and_then(Value::as_str) != Some("incoming")
            {
                continue;
            }
            let id = transfer.get("id").and_then(Value::as_str).unwrap_or("");
            if id.is_empty() {
                continue;
            }
            let from = transfer
                .get("peer_code")
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = transfer
                .get("peer_name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .replace(['\t', '\n', '\r'], " ");
            let total = transfer
                .get("total_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let files = transfer
                .get("files")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&format!("{id}\t{from}\t{name}\t{total}\t{}\n", files.len()));
            for file in &files {
                let file_name = file
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .replace(['\t', '\n', '\r'], " ");
                let file_size = file.get("size").and_then(Value::as_u64).unwrap_or(0);
                out.push_str(&format!("{file_name}\t{file_size}\n"));
            }
        }
        out
    }));
    match result {
        Ok(text) => into_c_string(text),
        Err(_) => into_c_string(String::new()),
    }
}

/// Release a string returned by `fragd_command` or `fragd_pending_requests`.
#[no_mangle]
pub extern "C" fn fragd_string_free(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe {
            let _ = CString::from_raw(ptr);
        }
    }
}

/// Stop the engine (best effort) and free the handle.
#[no_mangle]
pub extern "C" fn fragd_destroy(handle: *mut FragdHandle) {
    if !handle.is_null() {
        let _ = std::panic::catch_unwind(AssertUnwindSafe(|| unsafe {
            drop(Box::from_raw(handle));
        }));
    }
}

#[no_mangle]
pub extern "C" fn fragd_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr() as *const c_char
}
