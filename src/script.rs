//! 脚本路由底座：一个 HTTP 入口，把 route 映射到 domains/*.js 里的 handle(req)。
//!
//! 业务逻辑全在 JS；这里只负责：解析请求 → 注入 __host 原语 → 调 handle() → 回收。
//! 每个请求一份 runtime（脚本几 KB，初始化几毫秒），互不阻塞。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::raw::{c_char, c_int, c_void};
use std::time::Duration;

const DEF_PORT: u16 = 8920;
// 脚本目录：默认 <RT_HOME>/domains
fn def_domains() -> String {
    std::env::var("RT_DOMAINS")
        .unwrap_or_else(|_| crate::platform::home().join("domains").to_string_lossy().into_owned())
}

#[repr(C)]
pub struct Ctx {
    stream: TcpStream,
    wrote: usize,
}

extern "C" {
    fn qs2_new(
        src: *const c_char,
        src_len: usize,
        conn: *mut c_void,
        write_cb: Option<extern "C" fn(*mut c_void, *const c_void, usize) -> c_int>,
        err: *mut *mut c_char,
    ) -> *mut c_void;
    fn qs2_call(q: *mut c_void, arg: *const c_char, arg_len: usize, err: *mut *mut c_char) -> c_int;
    fn qs2_free(q: *mut c_void);
    fn qs_free_str(s: *mut c_char);
}

extern "C" fn write_cb(conn: *mut c_void, buf: *const c_void, n: usize) -> c_int {
    let ctx = unsafe { &mut *(conn as *mut Ctx) };
    let slice = unsafe { std::slice::from_raw_parts(buf as *const u8, n) };
    match ctx.stream.write_all(slice) {
        Ok(_) => {
            ctx.wrote += n;
            0
        }
        Err(_) => -1,
    }
}

fn env_or(k: &str, d: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| d.to_string())
}

fn domains_dir() -> String {
    env_or("RT_DOMAINS", &def_domains())
}

fn port() -> u16 {
    std::env::var("RT_SCRIPT_PORT")
        .ok()
        .or_else(|| std::env::var("RT_TTS_PORT").ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEF_PORT)
}

/// 路由表：path → 脚本名。以后加业务就加一行 + 一个 js 文件。
fn script_for(path: &str) -> Option<&'static str> {
    match path {
        "/tts" => Some("tts.js"),
        "/health" => Some("health.js"),
        _ => None,
    }
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let h = (b[i + 1] as char).to_digit(16);
                let l = (b[i + 2] as char).to_digit(16);
                match (h, l) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 3;
                    }
                    _ => {
                        out.push(b[i]);
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_json(q: &str) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for kv in q.split('&') {
        if kv.is_empty() {
            continue;
        }
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        map.insert(pct_decode(k), serde_json::Value::String(pct_decode(v)));
    }
    serde_json::Value::Object(map)
}

fn take_err(p: *mut c_char) -> String {
    unsafe {
        if p.is_null() {
            return String::new();
        }
        let s = std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned();
        qs_free_str(p);
        s
    }
}

fn run_script(stream: TcpStream, path: &str, query: &str) -> u64 {
    let Some(name) = script_for(path) else {
        let mut s = stream;
        let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: 39\r\nConnection: close\r\n\r\n{\"ok\":false,\"error\":\"no script\"}");
        return 0;
    };
    let file = format!("{}/{}", domains_dir(), name);
    let src = match std::fs::read_to_string(&file) {
        Ok(s) => s,
        Err(e) => {
            let mut s = stream;
            let body = format!("{{\"ok\":false,\"error\":\"read {file}: {e}\"}}");
            let _ = s.write_all(
                format!(
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            );
            return 0;
        }
    };

    let mut ctx = Ctx { stream, wrote: 0 };
    let mut err: *mut c_char = std::ptr::null_mut();
    let q = unsafe {
        qs2_new(
            src.as_ptr() as *const c_char,
            src.len(),
            &mut ctx as *mut Ctx as *mut c_void,
            Some(write_cb),
            &mut err,
        )
    };
    if q.is_null() {
        let e = take_err(err);
        eprintln!("[script] {name} 加载失败: {e}");
        let _ = ctx.stream.write_all(
            format!(
                "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                e.len() + 20,
                format!("{{\"ok\":false,\"err\":\"{e}\"}}")
            )
            .as_bytes(),
        );
        return 0;
    }

    let arg = serde_json::json!({ "path": path, "query": query_json(query) }).to_string();
    let rc = unsafe {
        qs2_call(
            q,
            arg.as_ptr() as *const c_char,
            arg.len(),
            &mut err,
        )
    };
    if rc != 0 {
        let e = take_err(err);
        eprintln!("[script] {name} 抛异常: {e}");
        if ctx.wrote == 0 {
            let body = format!("{{\"ok\":false,\"err\":\"{e}\"}}");
            let _ = ctx.stream.write_all(
                format!(
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            );
        }
    }
    let wrote = ctx.wrote as u64;
    unsafe { qs2_free(q) };
    wrote
}

fn handle(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => return,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 8192 {
                    break;
                }
            }
            Err(_) => return,
        }
    }
    let head = String::from_utf8_lossy(&buf).into_owned();
    let first = head.lines().next().unwrap_or("").to_string();
    let mut parts = first.split_whitespace();
    let _method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let (path, q) = target.split_once('?').unwrap_or((target, ""));

    let wrote = run_script(stream, path, q);
    if wrote == 0 {
        // run_script 内部已写过错误响应，这里不再补
    }
}

pub fn start() {
    let p = port();
    std::thread::spawn(move || match TcpListener::bind(("0.0.0.0", p)) {
        Ok(listener) => {
            eprintln!("[script] listening 0.0.0.0:{p} domains={}", domains_dir());
            for conn in listener.incoming() {
                if let Ok(stream) = conn {
                    std::thread::spawn(move || handle(stream));
                }
            }
        }
        Err(e) => eprintln!("[script] bind {p} 失败: {e}"),
    });
}
