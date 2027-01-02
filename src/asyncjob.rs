//! /send 的异步通道:立即 202,后台线程跑 SSE 并落盘,结束后 hook 回调。
//! 设计要点(均经与本机实测对齐):tag 由调用方给,兼作幂等键;结束以 curl 退出为准;
//! 并发上限 4、同会话最小间隔 3s;流文件写进 rmcp 可见目录,2 小时 GC。

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::{svc, Job};

pub const BASE_DIR: &str = "/storage/rmcp/servers/mcp/doubao";
pub const STREAM_DIR: &str = "/storage/rmcp/servers/mcp/doubao/streams";
pub const HOOK_DIR: &str = "/storage/rmcp/servers/mcp/doubao/hooks";

const MAX_INFLIGHT: usize = 4;
const CONV_GAP_MS: u128 = 3000;
const DEDUPE_WIN_MS: u128 = 60_000;
const INLINE_MAX: usize = 128 * 1024;
const GC_SECS: u64 = 3600;
const KEEP_SECS: u64 = 7200;
const DIR_MAX_BYTES: u64 = 200 * 1024 * 1024;

#[derive(Clone)]
pub struct Rec {
    pub tag: String,
    pub conv: String,
    pub status: String, // queued|running|done|failed
    pub started_ms: u128,
    pub finished_ms: u128,
    pub message_id: String,
    pub chunks: u64,
    pub events: u64,
    pub bytes: u64,
    pub text_len: usize,
    pub file: String,
    pub hook: String,
    pub hook_ok: bool,
    pub hook_attempts: u32,
    pub ended: String,
    pub http_code: u16,
    pub err: String,
    pub meta: Value,
}

pub struct Hub {
    jobs: Mutex<HashMap<String, Rec>>,
    conv_last: Mutex<HashMap<String, Instant>>,
    inflight: Mutex<usize>,
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

fn sanitize_tag(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect()
}

/// 只允许内网/本机回调,避免这个接口被拿来打外网
fn hook_allowed(u: &str) -> bool {
    let rest = match u.strip_prefix("http://") {
        Some(r) => r,
        None => return false,
    };
    let host = rest.split(['/', ':']).next().unwrap_or("");
    host == "localhost"
        || host == "127.0.0.1"
        || host.starts_with("192.168.")
        || host.starts_with("10.")
        || host.starts_with("172.1")
        || host.starts_with("172.2")
        || host.starts_with("172.3")
}

impl Rec {
    fn to_json(&self) -> Value {
        json!({
            "tag": self.tag,
            "conversation_id": self.conv,
            "status": self.status,
            "started_ms": self.started_ms,
            "finished_ms": self.finished_ms,
            "message_id": self.message_id,
            "chunks": self.chunks,
            "events": self.events,
            "bytes": self.bytes,
            "text_len": self.text_len,
            "file": self.file,
            "hook": self.hook,
            "hook_ok": self.hook_ok,
            "hook_attempts": self.hook_attempts,
            "ended": self.ended,
            "http_code": self.http_code,
            "err": self.err,
            "meta": self.meta,
        })
    }
}

impl Hub {
    pub fn new() -> Arc<Hub> {
        let _ = fs::create_dir_all(STREAM_DIR);
        let _ = fs::create_dir_all(HOOK_DIR);
        let h = Arc::new(Hub {
            jobs: Mutex::new(HashMap::new()),
            conv_last: Mutex::new(HashMap::new()),
            inflight: Mutex::new(0),
        });
        let h2 = h.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(GC_SECS));
            h2.gc();
        });
        h
    }

    /// 提交一单异步发送。返回 (http code, body)
    pub fn submit(self: &Arc<Self>, req: &Value, tx: &Sender<Job>) -> (u16, Value) {
        let text = req.get("text").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        if text.is_empty() {
            return (400, json!({"ok": false, "err": "missing text"}));
        }
        let conv = req.get("conversation_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let hook = req.get("hook").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        if hook.is_empty() {
            return (400, json!({"ok": false, "err": "hook required for async"}));
        }
        if !hook_allowed(&hook) {
            return (400, json!({"ok": false, "err": "hook host not allowed (private only)"}));
        }
        let raw_tag = req.get("tag").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let tag = if raw_tag.trim().is_empty() { sanitize_tag(&svc::uuid4()) } else { sanitize_tag(&raw_tag) };
        if tag.is_empty() {
            return (400, json!({"ok": false, "err": "bad tag"}));
        }
        let tmo = req.get("timeout").and_then(|x| x.as_u64()).unwrap_or(180);
        let meta = req.get("meta").cloned().unwrap_or(Value::Null);
        // 选设备：selected_device_id 只改 body（让这条消息落到那台设备执行），不是 300 派活
        let sel_dev = ["selected_device_id", "selected_device", "select_device_id", "selectdeviceid"]
            .iter()
            .find_map(|k| req.get(*k).and_then(|x| x.as_str()).map(|s| s.trim().to_string()))
            .unwrap_or_default();
        let sel_app = req
            .get("selected_app_id")
            .map(|x| {
                x.as_str()
                    .map(|s| s.trim().to_string())
                    .or_else(|| x.as_i64().map(|n| n.to_string()))
                    .unwrap_or_default()
            })
            .unwrap_or_default();

        {
            let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(r) = jobs.get(&tag) {
                if now_ms().saturating_sub(r.started_ms) < DEDUPE_WIN_MS {
                    return (
                        202,
                        json!({"ok": true, "tag": tag, "dedupe": true, "state": r.status}),
                    );
                }
            }
        }
        {
            let cl = self.conv_last.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(t) = cl.get(&conv) {
                let el = t.elapsed().as_millis();
                if el < CONV_GAP_MS {
                    return (
                        429,
                        json!({"ok": false, "err": "rate", "retry_ms": (CONV_GAP_MS - el) as u64}),
                    );
                }
            }
        }
        {
            let mut n = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
            if *n >= MAX_INFLIGHT {
                return (429, json!({"ok": false, "err": "busy", "inflight": *n, "max": MAX_INFLIGHT}));
            }
            *n += 1;
        }
        self.conv_last.lock().unwrap_or_else(|e| e.into_inner()).insert(conv.clone(), Instant::now());

        let rec = Rec {
            tag: tag.clone(),
            conv: conv.clone(),
            status: "queued".into(),
            started_ms: now_ms(),
            finished_ms: 0,
            message_id: String::new(),
            chunks: 0,
            events: 0,
            bytes: 0,
            text_len: 0,
            file: format!("doubao/streams/{tag}.ndjson"),
            hook: hook.clone(),
            hook_ok: false,
            hook_attempts: 0,
            ended: String::new(),
            http_code: 0,
            err: String::new(),
            meta: meta.clone(),
        };
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).insert(tag.clone(), rec);

        let hub = self.clone();
        let tx = tx.clone();
        let tag_thread = tag.clone();
        std::thread::spawn(move || {
            hub.run(tag_thread, conv, text, hook, tmo, meta, sel_dev, sel_app, tx);
            let mut n = hub.inflight.lock().unwrap_or_else(|e| e.into_inner());
            *n = n.saturating_sub(1);
        });

        (202, json!({"ok": true, "tag": tag, "queued": true}))
    }

    fn run(
        &self,
        tag: String,
        conv: String,
        text: String,
        hook: String,
        tmo: u64,
        meta: Value,
        sel_dev: String,
        sel_app: String,
        tx: Sender<Job>,
    ) {
        self.patch(&tag, |r| r.status = "running".into());

        let (b, _mid) = svc::body_of_ex(&conv, &text, &sel_dev, &sel_app);
        let url = svc::completion_url(&svc::uuid4());
        let cookie = match svc::cookie_header() {
            Ok(c) => c,
            Err(e) => return self.fail(&tag, &format!("cookie: {e}"), &hook),
        };

        let (rtx, rrx) = std::sync::mpsc::channel();
        if tx.send(Job { req: svc::sign_payload(&url, &b, &cookie), resp: rtx }).is_err() {
            return self.fail(&tag, "js thread gone", &hook);
        }
        let surl = match rrx.recv_timeout(Duration::from_secs(180)) {
            Ok(Ok((out, _ms))) => {
                let parsed: Value = serde_json::from_str(&out).unwrap_or(json!({}));
                match parsed.get("url").and_then(|x| x.as_str()) {
                    Some(u) if u.contains("a_bogus=") => u.to_string(),
                    _ => return self.fail(&tag, "sign: no a_bogus", &hook),
                }
            }
            Ok(Err(e)) => return self.fail(&tag, &format!("sign: {e}"), &hook),
            Err(_) => return self.fail(&tag, "sign: timeout", &hook),
        };

        let path = format!("{STREAM_DIR}/{tag}.ndjson");
        let mut f = match fs::OpenOptions::new().create(true).truncate(true).write(true).open(&path) {
            Ok(f) => f,
            Err(e) => return self.fail(&tag, &format!("open stream: {e}"), &hook),
        };
        let mut bytes: u64 = 0;
        let mut sink = |ev: &str, data: &str| {
            let line = format!("{{\"ev\":{},\"data\":{}}}\n", json!(ev), data);
            let _ = f.write_all(line.as_bytes());
            let _ = f.flush();
            bytes += line.len() as u64;
        };
        let res = svc::send_sse_sink(&surl, &b, tmo, &mut sink);
        drop(f);

        let ok = res.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
        let mid = res.get("message_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let chunks = res.get("chunks").and_then(|x| x.as_u64()).unwrap_or(0);
        let events = res.get("events").and_then(|x| x.as_u64()).unwrap_or(0);
        let last_event = res.get("last_event").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let http_code = res.get("http_code").and_then(|x| x.as_u64()).unwrap_or(0) as u16;
        let full_text = res.get("text").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let tlen = full_text.chars().count();
        let err = res.get("err").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let ended = if last_event == "SSE_REPLY_END" { "reply_end" } else { "closed" };

        self.patch(&tag, |r| {
            r.status = if ok { "done".into() } else { "failed".into() };
            r.finished_ms = now_ms();
            r.message_id = mid.clone();
            r.chunks = chunks;
            r.events = events;
            r.bytes = bytes;
            r.text_len = tlen;
            r.hook_attempts = 0;
            r.ended = ended.to_string();
            r.http_code = http_code;
            r.err = err.clone();
        });

        let mut payload = json!({
            "tag": tag,
            "conversation_id": conv,
            "message_id": mid,
            "ok": ok,
            "http_code": http_code,
            "ended": ended,
            "chunks": chunks,
            "events": events,
            "bytes": bytes,
            "text_len": tlen,
            "file": format!("doubao/streams/{tag}.ndjson"),
            "err": err,
            "meta": meta,
        });
        if tlen > 0 && full_text.len() <= INLINE_MAX {
            payload["text"] = json!(full_text);
        } else if tlen > 0 {
            payload["text_truncated"] = json!(true);
        }

        let pl_path = format!("{HOOK_DIR}/{tag}.hook.json");
        let _ = fs::write(&pl_path, payload.to_string());
        for (i, delay) in [1u64, 5, 15].iter().enumerate() {
            if i > 0 {
                std::thread::sleep(Duration::from_secs(*delay));
            }
            self.patch(&tag, |r| r.hook_attempts += 1);
            if post_hook(&hook, &pl_path) {
                let _ = fs::remove_file(&pl_path);
                self.patch(&tag, |r| r.hook_ok = true);
                return;
            }
        }
        eprintln!("[rt-poc] hook failed after 3 attempts: {tag} -> {hook}");
    }

    fn fail(&self, tag: &str, msg: &str, _hook: &str) {
        eprintln!("[rt-poc] async failed: {tag}: {msg}");
        self.patch(tag, |r| {
            r.status = "failed".into();
            r.finished_ms = now_ms();
            r.err = msg.to_string();
        });
    }

    fn patch<F: FnOnce(&mut Rec)>(&self, tag: &str, f: F) {
        if let Some(r) = self.jobs.lock().unwrap_or_else(|e| e.into_inner()).get_mut(tag) {
            f(r);
        }
    }

    pub fn get(&self, tag: &str) -> Option<Value> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).get(tag).map(|r| r.to_json())
    }

    pub fn list(&self, n: usize) -> Value {
        let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let mut v: Vec<&Rec> = jobs.values().collect();
        v.sort_by(|a, b| b.started_ms.cmp(&a.started_ms));
        json!(v.iter().take(n).map(|r| r.to_json()).collect::<Vec<_>>())
    }

    /// 2 小时 GC:流文件、挂起 hook、内存记录一起清;目录超 200MB 删最老
    fn gc(&self) {
        let now = SystemTime::now();
        let mut entries: Vec<(SystemTime, u64, std::path::PathBuf)> = Vec::new();
        let mut total: u64 = 0;
        for dir in [STREAM_DIR, HOOK_DIR] {
            if let Ok(rd) = fs::read_dir(dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    let md = match e.metadata() {
                        Ok(m) => m,
                        Err(_) => continue,
                    };
                    let mt = md.modified().unwrap_or(now);
                    let sz = md.len();
                    total += sz;
                    let age = now.duration_since(mt).unwrap_or_default().as_secs();
                    if age > KEEP_SECS {
                        let _ = fs::remove_file(&p);
                        total = total.saturating_sub(sz);
                    } else {
                        entries.push((mt, sz, p));
                    }
                }
            }
        }
        if total > DIR_MAX_BYTES {
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (_, sz, p) in entries {
                if total <= DIR_MAX_BYTES {
                    break;
                }
                let _ = fs::remove_file(&p);
                total = total.saturating_sub(sz);
            }
        }
        let cutoff = now_ms().saturating_sub((KEEP_SECS as u128) * 1000);
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, r| r.started_ms >= cutoff);
    }
}

fn post_hook(hook: &str, payload_path: &str) -> bool {
    let out = std::process::Command::new("curl")
        .args([
            "-s",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "--max-time",
            "20",
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "--data-binary",
            &format!("@{payload_path}"),
            hook,
        ])
        .output();
    match out {
        Ok(o) => {
            let code = String::from_utf8_lossy(&o.stdout).trim().to_string();
            code.starts_with('2')
        }
        Err(e) => {
            eprintln!("[rt-poc] hook curl: {e}");
            false
        }
    }
}
