//! 一次性 QuickJS 签名：建 → 签 → 释放。
//! 与 bin/sign.rs 的常驻线程不同，这里给 `rt-poc send` 这类一次性调用用，签完即销毁，内存不常驻。
use std::os::raw::c_char;

const SDK: &str = include_str!(concat!(env!("OUT_DIR"), "/bdms-sdk.js"));
const ENTRY: &str = include_str!(concat!(env!("OUT_DIR"), "/entry.js"));

extern "C" {
    fn qs_new(
        sdk: *const c_char,
        sdk_len: usize,
        entry: *const c_char,
        entry_len: usize,
        err: *mut *mut c_char,
    ) -> *mut std::ffi::c_void;
    fn qs_sign(
        q: *mut std::ffi::c_void,
        input: *const c_char,
        len: usize,
        err: *mut *mut c_char,
        out_ms: *mut i64,
    ) -> *mut c_char;
    fn qs_free_str(s: *mut c_char);
    fn qs_free(q: *mut std::ffi::c_void);
}

fn take(p: *mut c_char) -> String {
    unsafe {
        if p.is_null() {
            return String::new();
        }
        let s = std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned();
        qs_free_str(p);
        s
    }
}

/// 返回带 a_bogus 的完整 url
pub fn sign_url(url: &str, body: &str, cookie: &str) -> Result<String, String> {
    let req = serde_json::json!({"url": url, "body": body, "cookie": cookie}).to_string();
    let mut err: *mut c_char = std::ptr::null_mut();
    let q = unsafe {
        qs_new(
            SDK.as_ptr() as *const _,
            SDK.len(),
            ENTRY.as_ptr() as *const _,
            ENTRY.len(),
            &mut err,
        )
    };
    if q.is_null() {
        return Err(format!("init: {}", take(err)));
    }
    let mut e2: *mut c_char = std::ptr::null_mut();
    let mut ms: i64 = 0;
    let out = unsafe { qs_sign(q, req.as_ptr() as *const _, req.len(), &mut e2, &mut ms) };
    if out.is_null() {
        unsafe { qs_free(q) };
        return Err(format!("sign: {}", take(e2)));
    }
    let s = take(out);
    unsafe { qs_free(q) };
    let v: serde_json::Value = serde_json::from_str(&s).map_err(|e| e.to_string())?;
    if v.get("ok").and_then(|x| x.as_bool()) == Some(true) {
        Ok(v.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string())
    } else {
        Err(format!("sign fail: {}", s.chars().take(200).collect::<String>()))
    }
}
