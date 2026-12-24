//! JNI entry points for the Android WebView host.
//!
//! Kotlin's `FragdNative` object calls these directly; the C bridge used by the
//! desktop host is not involved. Every returned string is a fresh Java string.

use std::collections::VecDeque;
use std::ptr;
use std::sync::{Arc, Mutex};

use fragd_core::{EngineConfig, EngineHandle, UiCommand};
use jni::objects::{JObject, JString};
use jni::sys::{jlong, jstring};
use jni::JNIEnv;
use serde_json::Value;

use crate::pending_requests_tsv;

struct AndroidHandle {
    engine: EngineHandle,
    events: Arc<Mutex<VecDeque<String>>>,
}

fn error_json(message: &str) -> String {
    serde_json::json!({ "ok": false, "error": message }).to_string()
}

impl AndroidHandle {
    fn command(&self, raw: &str) -> String {
        let value: Value = match serde_json::from_str(raw) {
            Ok(value) => value,
            Err(_) => return error_json("command is not valid JSON"),
        };
        if value.get("cmd").and_then(Value::as_str) == Some("get_state") {
            let snapshot = self.engine.snapshot();
            return format!("{{\"ok\":true,\"state\":{snapshot}}}");
        }
        let command: UiCommand = match serde_json::from_value(value) {
            Ok(command) => command,
            Err(e) => return error_json(&format!("invalid command: {e}")),
        };
        match self.engine.send(command) {
            Ok(()) => "{\"ok\":true}".to_string(),
            Err(e) => error_json(&e.to_string()),
        }
    }

    fn poll(&self) -> String {
        let drained: Vec<String> = match self.events.lock() {
            Ok(mut queue) => queue.drain(..).collect(),
            Err(_) => Vec::new(),
        };
        serde_json::to_string(&drained).unwrap_or_else(|_| "[]".to_string())
    }

    fn pending(&self) -> String {
        pending_requests_tsv(&self.engine.snapshot())
    }
}

fn read_jstring(env: &mut JNIEnv, value: &JString) -> Option<String> {
    env.get_string(value).ok().map(|text| text.into())
}

fn to_jstring(env: &mut JNIEnv, value: String) -> jstring {
    env.new_string(value)
        .map(|text| text.into_raw())
        .unwrap_or(ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_org_fragd_app_FragdNative_nativeCreate(
    mut env: JNIEnv,
    _this: JObject,
    config_json: JString,
) -> jlong {
    let Some(raw) = read_jstring(&mut env, &config_json) else {
        return 0;
    };
    let config: EngineConfig = match serde_json::from_str(&raw) {
        Ok(config) => config,
        Err(_) => return 0,
    };
    let events: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let queue = events.clone();
    let on_change = Arc::new(move || {
        if let Ok(mut pending) = queue.lock() {
            if pending.len() >= 4096 {
                pending.pop_front();
            }
            pending.push_back("{\"type\":\"changed\"}".to_string());
        }
    });
    match EngineHandle::spawn(config, on_change) {
        Ok(engine) => Box::into_raw(Box::new(AndroidHandle { engine, events })) as jlong,
        Err(_) => 0,
    }
}

#[no_mangle]
pub extern "system" fn Java_org_fragd_app_FragdNative_nativeCommand(
    mut env: JNIEnv,
    _this: JObject,
    handle: jlong,
    command: JString,
) -> jstring {
    if handle == 0 {
        return to_jstring(&mut env, error_json("engine is not running"));
    }
    let Some(raw) = read_jstring(&mut env, &command) else {
        return to_jstring(&mut env, error_json("command is not valid UTF-8"));
    };
    let handle = unsafe { &*(handle as *const AndroidHandle) };
    let reply = handle.command(&raw);
    to_jstring(&mut env, reply)
}

#[no_mangle]
pub extern "system" fn Java_org_fragd_app_FragdNative_nativePoll(
    mut env: JNIEnv,
    _this: JObject,
    handle: jlong,
) -> jstring {
    if handle == 0 {
        return to_jstring(&mut env, "[]".to_string());
    }
    let handle = unsafe { &*(handle as *const AndroidHandle) };
    let reply = handle.poll();
    to_jstring(&mut env, reply)
}

#[no_mangle]
pub extern "system" fn Java_org_fragd_app_FragdNative_nativePendingRequests(
    mut env: JNIEnv,
    _this: JObject,
    handle: jlong,
) -> jstring {
    if handle == 0 {
        return to_jstring(&mut env, String::new());
    }
    let handle = unsafe { &*(handle as *const AndroidHandle) };
    let reply = handle.pending();
    to_jstring(&mut env, reply)
}

#[no_mangle]
pub extern "system" fn Java_org_fragd_app_FragdNative_nativeDestroy(
    _env: JNIEnv,
    _this: JObject,
    handle: jlong,
) {
    if handle != 0 {
        unsafe {
            drop(Box::from_raw(handle as *mut AndroidHandle));
        }
    }
}
