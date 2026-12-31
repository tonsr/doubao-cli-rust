#![recursion_limit = "256"]
//! P1 PoC：Rust 单进程 + 内嵌 QuickJS，闲置 60s 自动卸载 JSRuntime
//! 只验证：路由形态 / 签名结果一致性 / 三段 RSS（空闲、签名中、卸载后）

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use rtpoc::{
    asyncjob, bridge, devlink, imgup, pbbp2, platform, script, svc, wss, Job,
};

const SDK: &str = include_str!(concat!(env!("OUT_DIR"), "/bdms-sdk.js"));
const ENTRY: &str = include_str!(concat!(env!("OUT_DIR"), "/entry.js"));
const IDLE_SECS: u64 = 60;
const LISTEN_DEFAULT: &str = "127.0.0.1:8399";

#[derive(Default, Clone)]
struct Stats {
    loaded: bool,
    init_ms: u128,
    signs: u64,
    rss_loaded: u64,
}

type Shared = Arc<Mutex<Stats>>;

fn rss_kb() -> u64 {
    platform::rss_kb()
}

fn trim() {
    platform::trim()
}

extern "C" {
    fn qs_new(
        sdk: *const std::os::raw::c_char,
        sdk_len: usize,
        entry: *const std::os::raw::c_char,
        entry_len: usize,
        err: *mut *mut std::os::raw::c_char,
    ) -> *mut std::os::raw::c_void;
    fn qs_sign(
        q: *mut std::os::raw::c_void,
        input: *const std::os::raw::c_char,
        input_len: usize,
        err: *mut *mut std::os::raw::c_char,
        out_ms: *mut std::os::raw::c_long,
    ) -> *mut std::os::raw::c_char;
    fn qs_free(q: *mut std::os::raw::c_void);
    fn qs_free_str(s: *mut std::os::raw::c_char);
}

struct JsHandle(*mut std::os::raw::c_void);
unsafe impl Send for JsHandle {}

impl Drop for JsHandle {
    fn drop(&mut self) {
        // 只有走这里才会真正释放 QuickJS runtime；卸载/出错统一收口
        if !self.0.is_null() {
            unsafe { qs_free(self.0) };
            self.0 = std::ptr::null_mut();
        }
    }
}

fn take_err(p: *mut std::os::raw::c_char) -> String {
    unsafe {
        if p.is_null() {
            return String::new();
        }
        let s = std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned();
        qs_free_str(p);
        s
    }
}

fn spawn_js(state: Shared) -> Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    std::thread::Builder::new().stack_size(8 * 1024 * 1024).spawn(move || {
        let mut handle: Option<JsHandle> = None;
        loop {
            match rx.recv_timeout(Duration::from_secs(IDLE_SECS)) {
                Ok(job) => {
                    if handle.is_none() {
                        let t0 = Instant::now();
                        let mut err: *mut std::os::raw::c_char = std::ptr::null_mut();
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
                            let e = take_err(err);
                            let _ = job.resp.send(Err(format!("init: {e}")));
                            continue;
                        }
                        let ms = t0.elapsed().as_millis();
                        handle = Some(JsHandle(q));
                        let rss = rss_kb();
                        let mut s = state.lock().unwrap();
                        s.loaded = true;
                        s.init_ms = ms;
                        s.rss_loaded = rss;
                        drop(s);
                        eprintln!("[js] runtime 加载完成 {}ms rss={}KB", ms, rss);
                    }

                    let t0 = Instant::now();
                    let mut err: *mut std::os::raw::c_char = std::ptr::null_mut();
                    let mut out_ms: std::os::raw::c_long = 0;
                    let res = unsafe {
                        qs_sign(
                            handle.as_ref().unwrap().0,
                            job.req.as_ptr() as *const _,
                            job.req.len(),
&mut err,
&mut out_ms,
                        )
                    };
                    let ms = t0.elapsed().as_millis();
                    if res.is_null() {
                        let e = take_err(err);
                        // 上下文已被引擎释放，句柄交给 Drop 收口（qs_free 幂等防重）
                        drop(handle.take());
                        let mut s = state.lock().unwrap();
                        s.loaded = false;
                        drop(s);
                        trim();
                        let _ = job.resp.send(Err(format!("sign: {e}")));
                        continue;
                    }
                    let out = unsafe {
                        let s = std::ffi::CStr::from_ptr(res).to_string_lossy().to_string();
                        qs_free_str(res);
                        s
                    };
                    state.lock().unwrap().signs += 1;
                    let _ = job.resp.send(Ok((out, ms)));
                }
                Err(RecvTimeoutError::Timeout) => {
                    if handle.take().is_some() {
                        trim();
                        let mut s = state.lock().unwrap();
                        s.loaded = false;
                        s.init_ms = 0;
                        drop(s);
                        eprintln!("[js] 闲置 {}s → runtime 已卸载, rss={}KB", IDLE_SECS, rss_kb());
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    tx
}

/// 百分号解码（/img?u= 用）
fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let h = (b[i + 1] as char).to_digit(16);
            let l = (b[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (h, l) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        if b[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(b[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// 文件名用的小哈希（不引 crate）
fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn respond(stream: &mut TcpStream, code: &str, body: &Value) {
    let payload = body.to_string();
    let out = format!(
        "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        payload.len(),
        payload
    );
    let _ = stream.write_all(out.as_bytes());
}

fn write_chunk(s: &mut TcpStream, data: &[u8]) -> std::io::Result<()> {
    if data.is_empty() {
        return s.write_all(b"0\r\n\r\n");
    }
    let h = format!("{:x}\r\n", data.len());
    s.write_all(h.as_bytes())?;
    s.write_all(data)?;
    s.write_all(b"\r\n")
}

/// 终端显示宽度：CJK/全角按 2 列，其余 1 列
#[allow(dead_code)]
fn disp_width(s: &str) -> usize {
    s.chars().map(|c| if (c as u32) >= 0x2E80 { 2 } else { 1 }).sum()
}

/// 截到指定显示列数，超了给省略号。防止状态行换行——换行后 ESC[2K 只能擦掉最后一行。
fn fit_cols(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut w = 0usize;
    for c in s.chars() {
        let cw = if (c as u32) >= 0x2E80 { 2 } else { 1 };
        if w + cw > max {
            out.push('…');
            break;
        }
        out.push(c);
        w += cw;
    }
    out
}

/// /chat 的流式增量
enum ChatMsg {
    Delta(String),
    /// 非正文帧（思考/元数据）：只为保活 + 带一个状态标题
    Tick(Option<String>),
    /// 累计统计：(搜索次数, 思考段数)
    Stat(u32, u32),
    /// 累计出现的图片 URL（内容图，已过滤图标）
    Img(Vec<String>),
    End(Value),
}

fn inject_status_cached() -> (String, String) {
    // 一次语音会来好几条 /inject/status，两次 adb dumpsys 每次 150-250ms，
    // 缓存 2 秒足够（默认 IME 和前台不会在 2 秒内换）
    static CACHE: Mutex<Option<(Instant, String, String)>> = Mutex::new(None);
    if let Ok(g) = CACHE.lock() {
        if let Some((t, ime, top)) = &*g {
            if t.elapsed().as_millis() < 5000 {
                return (ime.clone(), top.clone());
            }
        }
    }
    let ime = adb_sh("settings get secure default_input_method");
    let win = adb_sh("dumpsys window");
    let top: Vec<&str> = win
        .lines()
        .filter(|l| l.contains("mResumedActivity") || l.contains("mFocusedApp"))
        .collect();
    let top = top.join(" | ");
    if let Ok(mut g) = CACHE.lock() {
        *g = Some((Instant::now(), ime.clone(), top.clone()));
    }
    (ime, top)
}

/// TV 壳每 250ms 拉一次注入槽，顺手把「当前是否在会话页」带上来。
/// 存 (epoch 秒, "chat"|"list")；10 秒没更新就当未知（TV 没在跑）。
static TV_UI: Mutex<(i64, String)> = Mutex::new((0, String::new()));

/// 每个会话最近一条发送的原始参数，专供 /resume 断流续拉（web 的 recovery_option 路线）。
#[derive(Clone)]
struct Recall {
    mid: String,
    bid: String,
    create_ms: i64,
    text: String,
    uniq: String,
    at: Instant,
}
static RECALL: Mutex<Vec<(String, Recall)>> = Mutex::new(Vec::new());

/// prepare_upload 签发的 STS 缓存（含 __exp 秒级过期，提前 5 分钟刷新）
static STS: Mutex<Option<Value>> = Mutex::new(None);

fn tv_ui_set(v: &str) {
    if let Ok(mut g) = TV_UI.lock() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        g.0 = now;
        g.1 = v.to_string();
    }
}

fn tv_chat() -> bool {
    if let Ok(g) = TV_UI.lock() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        return now - g.0 < 10 && g.1 == "chat";
    }
    false
}

fn served_view_cached() -> String {
    // 当前 IME 服务的 view 是谁：只有 EditText 才算「可编辑焦点」。
    // 前台没有输入框时 mServedView 会是消息区 TextView 甚至 null —— 这时不该注入。
    static C2: Mutex<Option<(Instant, String)>> = Mutex::new(None);
    if let Ok(g) = C2.lock() {
        if let Some((t, v)) = &*g {
            if t.elapsed().as_millis() < 2000 {
                return v.clone();
            }
        }
    }
    let im = adb_sh("dumpsys input_method");
    let mut view = String::new();
    for l in im.lines() {
        if let Some(p) = l.trim().strip_prefix("mServedView=") {
            view = p.trim().to_string();
        }
    }
    if let Ok(mut g) = C2.lock() {
        *g = Some((Instant::now(), view.clone()));
    }
    view
}

/// 不走缓存地重读一次 mServedView（/inject 的重试窗口用）
fn served_view_now() -> String {
    let im = adb_sh("dumpsys input_method");
    let mut view = String::new();
    for l in im.lines() {
        if let Some(p) = l.trim().strip_prefix("mServedView=") {
            view = p.trim().to_string();
        }
    }
    view
}

fn adb_sh(cmd: &str) -> String {
    let out = std::process::Command::new("podman")
        .args(["exec", "adb", "adb", "-s", "192.168.1.53:5555", "shell", cmd])
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).to_string(),
        Err(_) => String::new(),
    }
}

fn pipe_base64(s: &str) -> String {
    use std::io::Write;
    let child = std::process::Command::new("base64")
        .arg("-w0")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn();
    match child {
        Ok(mut c) => {
            if let Some(si) = c.stdin.as_mut() {
                let _ = si.write_all(s.as_bytes());
            }
            match c.wait_with_output() {
                Ok(o) => String::from_utf8_lossy(&o.stdout).trim().to_string(),
                Err(_) => String::new(),
            }
        }
        Err(_) => String::new(),
    }
}

fn handle(
    mut stream: TcpStream,
    tx: Sender<Job>,
    state: Shared,
    hub: Arc<asyncjob::Hub>,
    inj: Arc<Mutex<(u64, String)>>,
) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    // 读 header
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => return,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => return,
        }
    }
    let head_end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.lines();
    let req_line = lines.next().unwrap_or("").to_string();
    let mut clen = 0usize;
    let mut hdr_token = String::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                clen = v.trim().parse().unwrap_or(0);
            }
            if k.eq_ignore_ascii_case("x-token") {
                hdr_token = v.trim().to_string();
            }
        }
    }
    let mut body = buf[head_end..].to_vec();
    while body.len() < clen {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&tmp[..n]),
            Err(_) => break,
        }
    }
    let path = req_line.split_whitespace().nth(1).unwrap_or("/").to_string();
    let is_post = req_line.starts_with("POST");

    // 运行时开关：api 未开启时除 /health 外一律 503，改开关不用重启进程
    if !path.starts_with("/health") && !platform::ctl_api_on() {
        respond(
&mut stream,
            "503 Service Unavailable",
&json!({"ok": false, "err": "API 未开启：设备上执行 `rt-poc-sign api on`"}),
        );
        return;
    }

    // 可选鉴权：设了 RT_TOKEN 才校验，否则保持原来的裸奔行为（不影响老客户端）
    let need = std::env::var("RT_TOKEN").unwrap_or_default();
    if !need.is_empty()
&& !path.starts_with("/health")
&& !path.starts_with("/rss")
    {
        let qtok = path
            .split_once('?')
            .map(|x| x.1)
            .unwrap_or("")
            .split('&')
            .find_map(|kv| kv.strip_prefix("token="))
            .unwrap_or("");
        if hdr_token != need && qtok != need {
            respond(
&mut stream,
                "401 Unauthorized",
&json!({"ok": false, "err": "需要 X-Token（或 ?token=）"}),
            );
            return;
        }
    }

    if path.starts_with("/health") || path.starts_with("/rss") {
        let s = state.lock().unwrap().clone();
        respond(
&mut stream,
            "200 OK",
&json!({
                "ok": true,
                "loaded": s.loaded,
                "signs": s.signs,
                "init_ms": s.init_ms,
                "rss_kb": rss_kb(),
                "rss_loaded_kb": s.rss_loaded,
                "engine": "qjs",
                "send": "curl",
            }),
        );
        return;
    }

    // TV 端“往输入框里塞一句话但不发送”的通道：语音兜底(xiri-fake)推、TV 前台时拉
    if is_post && path.starts_with("/tv/push") {
        let v: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
        let t = v
            .get("text")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if t.is_empty() {
            respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": "text 为空"}));
            return;
        }
        let seq = {
            let mut g = inj.lock().unwrap();
            g.0 += 1;
            g.1 = t.clone();
            g.0
        };
        eprintln!("[tv/push] seq={seq} chars={}", t.chars().count());
        respond(&mut stream, "200 OK", &json!({"ok": true, "seq": seq}));
        return;
    }

    // 哑输入法注入：commitText 到当前有焦点的输入框，绝不发送（由 RMCP/xiri 拦截后调）
    if is_post && path.starts_with("/inject") {
        let v: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
        let t = v.get("text").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let clr = v.get("clear").and_then(|x| x.as_bool()).unwrap_or(false);
        if t.is_empty() && !clr {
            respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": "text 为空"}));
            return;
        }
        let ime = adb_sh("settings get secure default_input_method");
        if !ime.contains("com.zxtt.dumbime") {
            eprintln!("[inject] skip, default ime = {}", ime.trim());
            respond(
&mut stream,
                "200 OK",
&json!({"ok": false, "handled": false, "via": "none",
                        "reason": format!("默认输入法不是哑IME: {}", ime.trim())}),
            );
            return;
        }
        // 没有可编辑输入框就别注入（否则哑 IME 要么被拒、要么把字丢在消息区）
        // 语音常常在“刚进会话、焦点还没落到输入框”的瞬间到达，所以最多重取 3 次，
        // 共约 0.9s 的宽容窗口；真的没有输入框（桌面/影视页）才放弃。
        let mut view = served_view_cached();
        let mut tries = 0;
        while !(view.contains("EditText") || view.contains("AutoCompleteTextView")) && tries < 3 {
            // 让 TV 壳自己把焦点连接重建一次（clearFocus + requestFocus），
            // 否则哑 IME 的 mServedView 可能一直停在旧窗口的 DecorView 上。
            let top = adb_sh("dumpsys activity activities | grep ResumedActivity | head -1");
            if top.contains("com.zxtt.tvdoubao") {
                adb_sh("am broadcast -a com.zxtt.tvdoubao.REFOCUS >/dev/null 2>&1");
            }
            std::thread::sleep(std::time::Duration::from_millis(320));
            view = served_view_now();
            tries += 1;
        }
        if !(view.contains("EditText") || view.contains("AutoCompleteTextView")) {
            eprintln!("[inject] no-editable view={}", view);
            respond(
&mut stream,
                "200 OK",
&json!({"ok": false, "handled": false, "via": "none",
                        "reason": format!("当前无可编辑输入框: {}", view)}),
            );
            return;
        }
        // 中文用 base64 过 adb shell，绕开编码问题
        let b64 = if t.is_empty() { String::new() } else { pipe_base64(&t) };
        if !t.is_empty() && b64.is_empty() {
            respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "err": "base64 失败"}));
            return;
        }
        let mut args: Vec<String> = vec![
            "exec".into(), "adb".into(), "adb".into(),
            "-s".into(), "192.168.1.53:5555".into(),
            "shell".into(), "am".into(), "broadcast".into(),
            "-a".into(), "com.zxtt.dumbime.INJECT".into(),
            "-p".into(), "com.zxtt.dumbime".into(),
            "--es".into(), "text_b64".into(), b64,
        ];
        if clr {
            args.push("--ez".into());
            args.push("clear".into());
            args.push("true".into());
        }
        let out = std::process::Command::new("podman").args(&args).output();
        let ok = out.as_ref().map(|o| o.status.success()).unwrap_or(false);
        let note = match out {
            Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_string(),
            Err(e) => e.to_string(),
        };
        eprintln!("[inject] len={} clear={} ok={} {}", t.chars().count(), clr, ok, note);
        respond(
&mut stream,
            "200 OK",
&json!({"ok": ok, "handled": ok, "via": "ime", "len": t.chars().count()}),
        );
        return;
    }
    // 图片代理：TV 只拉内网地址，签名 URL 由宿主去取；落盘缓存，避免每次重下
    if path.starts_with("/img") {
        let qs = path.split_once('?').map(|x| x.1).unwrap_or("");
        let raw = qs
            .split('&')
            .find_map(|kv| kv.strip_prefix("u="))
            .unwrap_or("");
        let u = pct_decode(raw);
        if !svc::img_url_ok(&u) {
            respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": "url 不接受"}));
            return;
        }
        let dir = std::env::var("RT_IMGCACHE")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{}/imgcache", platform::paths().home));
        let _ = std::fs::create_dir_all(&dir);
        let png = u.to_ascii_lowercase().contains(".png");
        let fp = format!("{}/{}.{}", dir, fnv1a(&u), if png { "png" } else { "jpg" });
        let mut bytes: Option<Vec<u8>> = None;
        if let Ok(md) = std::fs::metadata(&fp) {
            if md.len() > 512 {
                bytes = std::fs::read(&fp).ok();
            }
        }
        if bytes.is_none() {
            let tmp = format!("{}.part", fp);
            let ok = std::process::Command::new("curl")
                .args(["-sS", "-m", "15", "-L", "-A", "Mozilla/5.0", "-o", &tmp, &u])
                .status()
                .map(|x| x.success())
                .unwrap_or(false);
            if ok {
                if let Ok(md) = std::fs::metadata(&tmp) {
                    if md.len() > 512 {
                        let _ = std::fs::rename(&tmp, &fp);
                    }
                }
            }
            let _ = std::fs::remove_file(&tmp);
            bytes = std::fs::read(&fp).ok();
        }
        match bytes {
            Some(b) => {
                eprintln!("[img] {} bytes {}", b.len(), &u[..u.len().min(60)]);
                let ct = if png { "image/png" } else { "image/jpeg" };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: max-age=604800\r\nConnection: close\r\n\r\n",
                    ct,
                    b.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&b);
            }
            None => respond(&mut stream, "404 Not Found", &json!({"ok": false, "err": "拉取失败"})),
        }
        return;
    }

    if path.starts_with("/inject/status") {
        let (ime, top) = inject_status_cached();
        respond(
&mut stream,
            "200 OK",
&json!({
                "ok": true,
                "ime": ime.trim(),
                "dumb": ime.contains("com.zxtt.dumbime"),
                "top": top,
                "tv_chat": tv_chat(),
                "view": served_view_cached(),
            }),
        );
        return;
    }
    if path.starts_with("/tv/pull") {
        let qs: &str = path.split_once('?').map(|x| x.1).unwrap_or("");
        let since: u64 = qs
            .split('&')
            .find_map(|kv| kv.strip_prefix("since="))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let (seq, text) = {
            let g = inj.lock().unwrap();
            (g.0, g.1.clone())
        };
        if let Some(ui) = qs.split('&').find_map(|kv| kv.strip_prefix("ui=")) {
            tv_ui_set(ui);
        }
        let fresh = seq > since;
        respond(
&mut stream,
            "200 OK",
&json!({"ok": true, "seq": seq, "text": if fresh { text } else { String::new() }}),
        );
        return;
    }

    if path.starts_with("/sessions") {
        let t = std::time::Instant::now();
        let qs = path.split_once('?').map(|x| x.1).unwrap_or("");
        let mut cursor = String::new();
        let mut limit = 20usize;
        let mut raw = false;
        for kv in qs.split('&') {
            if let Some((k, v)) = kv.split_once('=') {
                if k == "raw" {
                    raw = v == "1";
                } else if k == "cursor" {
                    cursor = v.to_string();
                } else if k == "limit" {
                    limit = v.parse().unwrap_or(20);
                }
            }
        }
        let mut v = svc::sessions(Some(cursor.as_str()), 20, limit, raw);
        if let Some(o) = v.as_object_mut() {
            o.insert("ms".into(), json!(t.elapsed().as_millis() as u64));
        }
        let code = if v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) {
            "200 OK"
        } else {
            "502 Bad Gateway"
        };
        respond(&mut stream, code, &v);
        return;
    }

    if path.starts_with("/history") {
        let t = std::time::Instant::now();
        let qs = path.split_once('?').map(|x| x.1).unwrap_or("");
        let mut conv = String::new();
        let mut anchor = "9007199254740991".to_string();
        let mut direction: i64 = 1;
        let mut limit: usize = 20;
        let mut raw = false;
        let mut tmo: u64 = 25;
        for kv in qs.split('&') {
            if kv.is_empty() {
                continue;
            }
            let (k, v) = match kv.split_once('=') {
                Some(x) => x,
                None => continue,
            };
            match k {
                "conversation_id" => conv = v.to_string(),
                "anchor_index" | "cursor" => {
                    if !v.is_empty() {
                        anchor = v.to_string();
                    }
                }
                "direction" => direction = v.parse().unwrap_or(1),
                "limit" => limit = v.parse().unwrap_or(20),
                "raw" => raw = v == "1" || v == "true",
                "timeout" => tmo = v.parse().unwrap_or(25),
                _ => {}
            }
        }
        if conv.chars().filter(|c| c.is_ascii_digit()).count() < 10 {
            respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": "need conversation_id"}));
            return;
        }
        let mut v = svc::history(&conv, &anchor, direction, limit, tmo, raw);
        if let Some(o) = v.as_object_mut() {
            o.insert("ms".into(), json!(t.elapsed().as_millis() as u64));
        }
        let code = if v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) {
            "200 OK"
        } else {
            "502 Bad Gateway"
        };
        respond(&mut stream, code, &v);
        return;
    }

    if path.starts_with("/jobs") {
        let tag = path.trim_start_matches("/jobs").trim_start_matches('/').trim().to_string();
        if tag.is_empty() {
            respond(&mut stream, "200 OK", &json!({"ok": true, "jobs": hub.list(20)}));
        } else {
            match hub.get(&tag) {
                Some(v) => respond(&mut stream, "200 OK", &v),
                None => respond(&mut stream, "404 Not Found", &json!({"ok": false, "err": "unknown tag"})),
            }
        }
        return;
    }

    if is_post && (path.starts_with("/chat") || path.starts_with("/resume")) {
        let req: Value = match serde_json::from_slice::<Value>(&body) {
            Ok(v) => v,
            Err(e) => {
                respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": format!("bad json: {e}")}));
                return;
            }
        };
        let is_resume = path.starts_with("/resume");
        let text = req.get("text").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        let conv = req.get("conversation_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let tmo = req.get("timeout").and_then(|x| x.as_u64()).unwrap_or(260);
        let idle = req.get("idle").and_then(|x| x.as_u64()).unwrap_or(180).max(5);
        // 思考阶段一个字都不吐,光靠 45s 空闲判断会把长思考直接掐断。
        // progress=true 时:收到任意帧就保活,并且每 3s 在终端原地刷一行「状态 · 秒数」。
        let progress = req.get("progress").and_then(|x| x.as_bool()).unwrap_or(false);
        // /resume: web 同款续流——用原 messages + recovery_option 重发同一 completion,
        // 上游不重新生成,而是把这条回答从头重放;所以断线后拿全文,只要一条记录。
        let (b, _mid) = if is_resume {
            let rec = {
                RECALL.lock().unwrap().iter().rev().find(|(k, _)| k == &conv).map(|(_, r)| r.clone())
            };
            match rec {
                Some(r) => {
                    eprintln!("[resume] conv={} mid={} create_ms={}", conv, r.mid, r.create_ms);
                    (svc::body_recall(&conv, &r.text, &r.mid, &r.bid, r.create_ms, &r.uniq), r.mid)
                }
                None => {
                    respond(&mut stream, "404 Not Found", &json!({"ok": false, "err": "no recall record for this conversation"}));
                    return;
                }
            }
        } else {
            if text.is_empty() {
                respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": "missing text"}));
                return;
            }
            let (b0, m0) = svc::body_of(&conv, &text);
            if let Ok(v0) = serde_json::from_str::<Value>(&b0) {
                let bid = v0["messages"][0]["content_block"][0]["block_id"].as_str().unwrap_or("").to_string();
                let cms = v0["option"]["create_time_ms"].as_i64().unwrap_or(0);
                let uniq = v0["option"]["unique_key"].as_str().unwrap_or("").to_string();
                let mut g = RECALL.lock().unwrap();
                // 只留最近 2 小时内的记录,免得常驻内存无限长;同会话只留最新一条
                g.retain(|(k, r)| k != &conv && r.at.elapsed() < Duration::from_secs(7200));
                g.push((conv.clone(), Recall { mid: m0.clone(), bid, create_ms: cms, text: text.clone(), uniq, at: Instant::now() }));
            }
            (b0, m0)
        };
        let url = svc::completion_url(&svc::uuid4());
        let cookie = match svc::cookie_header() {
            Ok(c) => c,
            Err(e) => {
                respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "stage": "cookie", "err": e}));
                return;
            }
        };
        let (rtx, rrx) = mpsc::channel();
        if tx.send(Job { req: svc::sign_payload(&url, &b, &cookie), resp: rtx }).is_err() {
            respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "err": "js thread gone"}));
            return;
        }
        let signed = match rrx.recv_timeout(Duration::from_secs(180)) {
            Ok(Ok((out, ms))) => {
                let parsed: Value = serde_json::from_str(&out).unwrap_or(json!({}));
                match parsed.get("url").and_then(|x| x.as_str()) {
                    Some(u) if u.contains("a_bogus=") => (u.to_string(), ms),
                    _ => {
                        respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "stage": "sign", "err": "no a_bogus"}));
                        return;
                    }
                }
            }
            Ok(Err(e)) => {
                respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "stage": "sign", "err": e}));
                return;
            }
            Err(_) => {
                respond(&mut stream, "504 Gateway Timeout", &json!({"ok": false, "stage": "sign", "err": "timeout"}));
                return;
            }
        };
        let (surl, sign_ms) = signed;
        let _ = stream.set_nodelay(true);
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nTransfer-Encoding: chunked\r\n\
Cache-Control: no-cache\r\nX-Accel-Buffering: no\r\nConnection: close\r\n\r\n";
        if stream.write_all(head.as_bytes()).is_err() {
            return;
        }
        let (dtx, drx) = mpsc::channel::<ChatMsg>();
        let dump_path = std::env::var("RT_CHAT_DUMP").ok().filter(|p| !p.is_empty());
        std::thread::spawn(move || {
            let mut think_ids = std::collections::HashSet::new();
            let mut search_ids = std::collections::HashSet::new();
            let mut last_stat = (u32::MAX, u32::MAX);
            let mut seen_imgs: Vec<String> = Vec::new();
            let mut last_img_n = 0usize;
            let mut sink = |ev: &str, data: &str| {
                if let Some(p) = &dump_path {
                    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                        let _ = writeln!(f, "{{\"ev\":\"{ev}\",\"data\":{data}}}");
                    }
                }
                let st = svc::mark_blocks(data, &mut think_ids, &mut search_ids);
                if st != last_stat {
                    last_stat = st;
                    let _ = dtx.send(ChatMsg::Stat(st.0, st.1));
                }
                // 图片：一帧可能带好几张，累计到 6 张就停（盒子内存有限）
                for u in svc::images_in(data) {
                    if seen_imgs.len() >= 6 {
                        break;
                    }
                    if !seen_imgs.contains(&u) {
                        seen_imgs.push(u);
                    }
                }
                if seen_imgs.len() != last_img_n {
                    last_img_n = seen_imgs.len();
                    let _ = dtx.send(ChatMsg::Img(seen_imgs.clone()));
                }
                match svc::delta_of(ev, data) {
                    Some(d) => {
                        let _ = dtx.send(ChatMsg::Delta(d));
                    }
                    None => {
                        let _ = dtx.send(ChatMsg::Tick(svc::thinking_of(data)));
                    }
                }
            };
            let res = svc::send_sse_sink(&surl, &b, tmo, &mut sink);
            let _ = dtx.send(ChatMsg::End(res));
        });
        let mut total = String::new();
        let t_chat = Instant::now();
        // 调试用：RT_CHAT_CUT_SECS=N 让 /chat 在 N 秒后主动断开，模拟断流验证客户端接回
        let cut_secs = std::env::var("RT_CHAT_CUT_SECS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        let mut last_any = Instant::now();
        let mut last_status = Instant::now();
        let mut label = String::new();
        let mut task_seq = 0u32;
        let mut status_shown = false;
        let mut first_status = true;
        loop {
            if !is_resume && cut_secs > 0 && t_chat.elapsed().as_secs() >= cut_secs {
                eprintln!("[chat] RT_CHAT_CUT_SECS={} 触发模拟断流，chars={}", cut_secs, total.chars().count());
                // 告诉客户端「这是被断的，不是正常结束」，客户端据此走 /resume 接回
                let _ = write_chunk(&mut stream, format!("\u{1e}{}\n", json!({"cut": 1})).as_bytes());
                break;
            }
            match drx.recv_timeout(Duration::from_secs(2)) {
                Ok(ChatMsg::Delta(s)) => {
                    last_any = Instant::now();
                    if status_shown {
                        // 清掉「思考 12s」那行,正文从行首接着写
                        if write_chunk(&mut stream, b"\r\x1b[2K").is_err() {
                            break;
                        }
                        status_shown = false;
                    }
                    total.push_str(&s);
                    if write_chunk(&mut stream, s.as_bytes()).is_err() {
                        break;
                    }
                }
                Ok(ChatMsg::Tick(t)) => {
                    last_any = Instant::now();
                    if let Some(x) = t {
                        if !x.is_empty() && x != label {
                            label = x;
                            // 把「当前任务名」作为结构化行吐给客户端：\x1e{"task":"..","step":N}\n
                            task_seq += 1;
                            let meta = json!({"task": label, "step": task_seq}).to_string();
                            let _ = write_chunk(&mut stream, format!("\u{1e}{}\n", meta).as_bytes());
                        }
                    }
                    // 上游思考帧很密(几十毫秒一帧),recv 永不超时 -> 原来只在 Err 分支画状态行导致整段不刷
                    // 改成收到 Tick 也按节奏画：首次 1s 内给反馈,之后每 3s 刷新
                    let gap = if first_status { 1 } else { 3 };
                    if progress && total.is_empty() && last_status.elapsed() >= Duration::from_secs(gap) {
                        let lb = fit_cols(if label.is_empty() { "等候回复" } else { label.as_str() }, 14);
                        let st = format!("\r\x1b[2K[{} · {}s]", lb, t_chat.elapsed().as_secs());
                        if write_chunk(&mut stream, st.as_bytes()).is_err() {
                            break;
                        }
                        last_status = Instant::now();
                        status_shown = true;
                        first_status = false;
                    }
                }
                Ok(ChatMsg::Img(list)) => {
                    last_any = Instant::now();
                    // 图片行：\x1e{"img":["url",...]}\n
                    let meta = json!({ "img": list }).to_string();
                    if write_chunk(&mut stream, format!("\u{1e}{}\n", meta).as_bytes()).is_err() {
                        break;
                    }
                }
                Ok(ChatMsg::Stat(se, th)) => {
                    last_any = Instant::now();
                    // 统计行：\x1e{"think":N,"search":M}\n（字数由客户端自己按收到文本算）
                    let meta = json!({"think": th, "search": se}).to_string();
                    if write_chunk(&mut stream, format!("\u{1e}{}\n", meta).as_bytes()).is_err() {
                        break;
                    }
                }
                Ok(ChatMsg::End(v)) => {
                    if status_shown {
                        let _ = write_chunk(&mut stream, b"\r\x1b[2K");
                    }
                    let ok = v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
                    let note = if ok {
                        "\n".to_string()
                    } else {
                        format!(
                            "\n[rt-poc] 上游出错: {} {}\n",
                            v.get("err").and_then(|x| x.as_str()).unwrap_or(""),
                            v.get("error_code").map(|x| x.to_string()).unwrap_or_default()
                        )
                    };
                    let _ = write_chunk(&mut stream, note.as_bytes());
                    eprintln!(
                        "[chat] conv={} sign={}ms chunks={} bad_frames={} chars={} total={}ms",
                        conv,
                        sign_ms,
                        v.get("chunks").map(|x| x.to_string()).unwrap_or_default(),
                        v.get("bad_frames").map(|x| x.to_string()).unwrap_or_default(),
                        total.chars().count(),
                        v.get("total_ms").map(|x| x.to_string()).unwrap_or_default()
                    );
                    break;
                }
                Err(_) => {
                    if last_any.elapsed() >= Duration::from_secs(idle) {
                        let msg = format!("\n[rt-poc] 空闲 {}s 无任何帧,已断开\n", idle);
                        let _ = write_chunk(&mut stream, msg.as_bytes());
                        break;
                    }
                    let gap = if first_status { 1 } else { 3 };
                    if progress && last_status.elapsed() >= Duration::from_secs(gap) {
                        // 先擦整行再画：状态长度变了也不会留尾巴；标签限宽 14 列,保证不换行
                        let lb = fit_cols(if label.is_empty() { "等候回复" } else { label.as_str() }, 14);
                        let st = format!("\r\x1b[2K[{} · {}s]", lb, t_chat.elapsed().as_secs());
                        if write_chunk(&mut stream, st.as_bytes()).is_err() {
                            break;
                        }
                        last_status = Instant::now();
                        status_shown = true;
                        first_status = false;
                    }
                }
            }
        }
        if total.is_empty() {
            eprintln!("[chat] conv={} 无正文就结束（客户端断开或上游无输出）", conv);
        }
        let _ = write_chunk(&mut stream, b"");
        return;
    }

    if is_post && path.starts_with("/upload") {
        let t0 = std::time::Instant::now();
        let req: Value = match serde_json::from_slice::<Value>(&body) {
            Ok(v) => v,
            Err(e) => {
                respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": format!("bad json: {e}")}));
                return;
            }
        };
        let (bytes, fname) = if let Some(p) = req.get("path").and_then(|x| x.as_str()) {
            match std::fs::read(p) {
                Ok(b) => (b, p.rsplit('/').next().unwrap_or("image.png").to_string()),
                Err(e) => {
                    respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": format!("read {p}: {e}")}));
                    return;
                }
            }
        } else if let Some(s) = req.get("b64").and_then(|x| x.as_str()) {
            (imgup::b64d(s), "image.png".to_string())
        } else {
            respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": "missing path/b64"}));
            return;
        };
        if bytes.is_empty() {
            respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": "empty file"}));
            return;
        }
        let cookie = match svc::cookie_header() {
            Ok(c) => c,
            Err(e) => {
                respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "stage": "cookie", "err": e}));
                return;
            }
        };
        // ---- 1. STS（缓存 50 分钟）----
        let cached = {
            let g = STS.lock().unwrap();
            match &*g {
                Some(v) if v.get("__exp").and_then(|x| x.as_i64()).unwrap_or(0) > imgup::now_secs() + 300 => Some(v.clone()),
                _ => None,
            }
        };
        let sts = if let Some(v) = cached {
            v
        } else {
            let tab = svc::uuid4();
            let purl = svc::prepare_upload_url(&tab);
            let pb = json!({"tenant_id":"5","scene_id":"5","resource_type":2}).to_string();
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Job { req: svc::sign_payload(&purl, &pb, &cookie), resp: rtx }).is_err() {
                respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "stage": "sign_channel", "err": "js thread gone"}));
                return;
            }
            let signed = match rrx.recv_timeout(Duration::from_secs(60)) {
                Ok(Ok((out, _ms))) => {
                    let pv: Value = serde_json::from_str(&out).unwrap_or(json!({}));
                    match pv.get("url").and_then(|x| x.as_str()) {
                        Some(u) if u.contains("a_bogus=") => u.to_string(),
                        _ => {
                            respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "stage": "sign_sts", "err": "no a_bogus: entry.js 白名单要加 /alice/resource/prepare_upload", "raw": out.chars().take(200).collect::<String>()}));
                            return;
                        }
                    }
                }
                _ => {
                    respond(&mut stream, "504 Gateway Timeout", &json!({"ok": false, "stage": "sign_sts", "err": "timeout"}));
                    return;
                }
            };
            let hdrs = vec![
                ("Content-Type".to_string(), "application/json".to_string()),
                ("Referer".to_string(), "https://www.doubao.com/chat/".to_string()),
                ("Cookie".to_string(), cookie.clone()),
                ("User-Agent".to_string(), svc::UA.to_string()),
                ("agw-js-conv".to_string(), "str".to_string()),
            ];
            let (code, txt) = match imgup::curl(&signed, "POST", &hdrs, Some(pb.as_bytes()), 30) {
                Ok(x) => x,
                Err(e) => {
                    respond(&mut stream, "502 Bad Gateway", &json!({"ok": false, "stage": "prepare_upload", "err": e}));
                    return;
                }
            };
            let mut pv: Value = serde_json::from_str(&txt).unwrap_or(json!({}));
            if code != 200 || pv.get("code").and_then(|x| x.as_i64()).unwrap_or(-1) != 0 {
                respond(&mut stream, "502 Bad Gateway", &json!({"ok": false, "stage": "prepare_upload", "http": code, "resp": txt.chars().take(400).collect::<String>()}));
                return;
            }
            if let Some(o) = pv.as_object_mut() {
                o.insert("__exp".into(), json!(imgup::now_secs() + 3000));
            }
            *STS.lock().unwrap() = Some(pv.clone());
            pv
        };
        let (service_id, ak, sk, token, _exp) = match imgup::sts_of(&sts) {
            Some(x) => x,
            None => {
                respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "stage": "sts_parse", "resp": sts.to_string().chars().take(300).collect::<String>()}));
                return;
            }
        };
        // ---- 2. ApplyImageUpload ----
        let ext = format!(".{}", fname.rsplit('.').next().unwrap_or("png"));
        let rnd0 = svc::uuid4();
        let apply = imgup::apply_url(&service_id, bytes.len(), &ext, &rnd0[..8]);
        let (amz, ymd) = imgup::utc_stamps();
        let auth = imgup::sigv4("GET", &apply, b"", &ak, &sk, &token, &amz, &ymd, false);
        let hdrs = vec![
            ("Authorization".to_string(), auth),
            ("x-amz-security-token".to_string(), token.clone()),
            ("x-amz-date".to_string(), amz.clone()),
            ("Referer".to_string(), "https://www.doubao.com/chat/".to_string()),
            ("Cookie".to_string(), cookie.clone()),
            ("User-Agent".to_string(), svc::UA.to_string()),
        ];
        let (ac, at) = match imgup::curl(&apply, "GET", &hdrs, None, 30) {
            Ok(x) => x,
            Err(e) => {
                respond(&mut stream, "502 Bad Gateway", &json!({"ok": false, "stage": "apply", "err": e}));
                return;
            }
        };
        let av: Value = serde_json::from_str(&at).unwrap_or(json!({}));
        let ua_v = av.get("Result").and_then(|x| x.get("UploadAddress")).cloned().unwrap_or(json!({}));
        let host = ua_v
            .get("UploadHost")
            .and_then(|x| x.as_str())
            .or_else(|| {
                ua_v.get("UploadHosts")
                    .and_then(|x| x.as_array())
                    .and_then(|a| a.get(0))
                    .and_then(|x| x.as_str())
            })
            .unwrap_or("")
            .to_string();
        let si = ua_v.get("StoreInfos").and_then(|x| x.as_array()).and_then(|a| a.get(0)).cloned().unwrap_or(json!({}));
        let store_uri = si.get("StoreUri").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let up_auth = si.get("Auth").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let session_key = av
            .pointer("/Result/SessionKey")
            .and_then(|x| x.as_str())
            .or_else(|| av.pointer("/Result/UploadAddress/SessionKey").and_then(|x| x.as_str()))
            .or_else(|| ua_v.get("SessionKey").and_then(|x| x.as_str()))
            .unwrap_or("")
            .to_string();
        if host.is_empty() || store_uri.is_empty() || up_auth.is_empty() || session_key.is_empty() {
            respond(&mut stream, "502 Bad Gateway", &json!({"ok": false, "stage": "apply_fields", "http": ac, "have": {"host": !host.is_empty(), "store": !store_uri.is_empty(), "auth": !up_auth.is_empty(), "session": !session_key.is_empty()}, "ua_keys": ua_v.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()), "resp": at.chars().take(3000).collect::<String>()}));
            return;
        }
        // ---- 3. 上传字节 ----
        let put_url = format!("https://{host}/upload/v1/{store_uri}");
        let crc = format!("{:08x}", imgup::crc32(&bytes));
        let storage_u = std::env::var("RT_STORAGE_U").unwrap_or_else(|_| "1548543031262910".to_string());
        let hdrs = vec![
            ("Authorization".to_string(), up_auth),
            ("Content-CRC32".to_string(), crc.clone()),
            ("Content-Type".to_string(), "application/octet-stream".to_string()),
            ("X-Storage-U".to_string(), storage_u),
            ("Content-Disposition".to_string(), "attachment; filename=\"undefined\"".to_string()),
        ];
        let (_pc, pt) = match imgup::curl(&put_url, "POST", &hdrs, Some(&bytes), 120) {
            Ok(x) => x,
            Err(e) => {
                respond(&mut stream, "502 Bad Gateway", &json!({"ok": false, "stage": "upload", "err": e}));
                return;
            }
        };
        if !pt.contains("2000") {
            respond(&mut stream, "502 Bad Gateway", &json!({"ok": false, "stage": "upload", "resp": pt.chars().take(300).collect::<String>()}));
            return;
        }
        // ---- 4. CommitImageUpload ----
        let cb = imgup::commit_body(&session_key);
        let curl_url = imgup::commit_url(&service_id);
        let (amz2, ymd2) = imgup::utc_stamps();
        let sha = imgup::hex(&imgup::sha256(cb.as_bytes()));
        let auth2 = imgup::sigv4("POST", &curl_url, cb.as_bytes(), &ak, &sk, &token, &amz2, &ymd2, true);
        let hdrs = vec![
            ("Authorization".to_string(), auth2),
            ("x-amz-security-token".to_string(), token.clone()),
            ("x-amz-date".to_string(), amz2.clone()),
            ("x-amz-content-sha256".to_string(), sha),
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Cookie".to_string(), cookie.clone()),
            ("User-Agent".to_string(), svc::UA.to_string()),
        ];
        let (cc, ct) = match imgup::curl(&curl_url, "POST", &hdrs, Some(cb.as_bytes()), 30) {
            Ok(x) => x,
            Err(e) => {
                respond(&mut stream, "502 Bad Gateway", &json!({"ok": false, "stage": "commit", "err": e}));
                return;
            }
        };
        let cv: Value = serde_json::from_str(&ct).unwrap_or(json!({}));
        let status = cv.pointer("/Result/Results/0/UriStatus").and_then(|x| x.as_i64()).unwrap_or(0);
        if status != 2000 {
            respond(&mut stream, "502 Bad Gateway", &json!({"ok": false, "stage": "commit", "http": cc, "resp": ct.chars().take(600).collect::<String>()}));
            return;
        }
        let md5: String = cv
            .pointer("/Result/PluginResult/0/ImageMd5")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let plug = cv
            .pointer("/Result/PluginResult")
            .and_then(|x| x.as_array())
            .and_then(|a| a.get(0))
            .cloned()
            .unwrap_or(json!({}));
        // ---- 5. 附件预处理（identifier 必须与 /send 的 attachment 一致）----
        let identifier = svc::uuid4();
        let mid = svc::uuid4();
        let pre_gen = format!(
            "{}{:03}",
            imgup::now_secs(),
            (imgup::crc32(bytes.as_slice()) % 1000) as u64
        );
        let pbody = svc::prehandle_body(&fname, &store_uri, md5.as_str(), bytes.len() as u64, &identifier, &mid, &pre_gen);
        let purl = svc::prehandle_url(&svc::uuid4());
        let mut pre_ok = false;
        let mut pre_resp = String::new();
        let (prtx, prrx) = mpsc::channel();
        if tx.send(Job { req: svc::sign_payload(&purl, &pbody, &cookie), resp: prtx }).is_ok() {
            if let Ok(Ok((surl, _))) = prrx.recv_timeout(Duration::from_secs(60)) {
                let pv: Value = serde_json::from_str(&surl).unwrap_or(json!({}));
                if let Some(u) = pv.get("url").and_then(|x| x.as_str()) {
                    if u.contains("a_bogus=") {
                        let hdrs = vec![
                            ("Content-Type".to_string(), "application/json".to_string()),
                            ("Referer".to_string(), "https://www.doubao.com/chat/".to_string()),
                            ("Cookie".to_string(), cookie.clone()),
                            ("User-Agent".to_string(), svc::UA.to_string()),
                            ("agw-js-conv".to_string(), "str".to_string()),
                        ];
                        if let Ok((_pc2, pt2)) = imgup::curl(u, "POST", &hdrs, Some(pbody.as_bytes()), 30) {
                            pre_resp = pt2.chars().take(300).collect::<String>();
                            pre_ok = pbody.len() > 0 && pt2.contains("\"code\":0");
                        }
                    }
                }
            }
        }
        let _ = (&mid, &pre_gen);
        respond(
&mut stream,
            "200 OK",
&json!({
                "ok": true,
                "identifier": identifier,
                "pre_handle": pre_ok,
                "pre_resp": pre_resp,
                "uri": store_uri,
                "name": fname,
                "width": plug.get("ImageWidth").cloned().unwrap_or(json!(0)),
                "height": plug.get("ImageHeight").cloned().unwrap_or(json!(0)),
                "format": plug.get("ImageFormat").cloned().unwrap_or(json!("png")),
                "md5": plug.get("ImageMd5").cloned().unwrap_or(json!("")),
                "size": plug.get("ImageSize").cloned().unwrap_or(json!(bytes.len())),
                "service_id": service_id,
                "upload_host": host,
                "total_ms": t0.elapsed().as_millis() as u64
            }),
        );
        return;
    }

    if is_post && path.starts_with("/send") {
        let t0 = std::time::Instant::now();
        let req: Value = match serde_json::from_slice::<Value>(&body) {
            Ok(v) => v,
            Err(e) => {
                respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": format!("bad json: {e}")}));
                return;
            }
        };
        if req.get("async").and_then(|x| x.as_bool()).unwrap_or(false) {
            let (code, v) = hub.submit(&req, &tx);
            let line = match code {
                202 => "202 Accepted",
                400 => "400 Bad Request",
                429 => "429 Too Many Requests",
                404 => "404 Not Found",
                _ => "200 OK",
            };
            respond(&mut stream, line, &v);
            return;
        }
        let text = req.get("text").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        let imgs: Vec<Value> = req.get("images").and_then(|x| x.as_array()).cloned().unwrap_or_default();
        if text.is_empty() && imgs.is_empty() {
            respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": "missing text/images"}));
            return;
        }
        let conv = req.get("conversation_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let tmo = req.get("timeout").and_then(|x| x.as_u64()).unwrap_or(150);
        let (b, _mid) = svc::body_of_imgs(&conv, &text, &imgs);
        let url = svc::completion_url(&svc::uuid4());
        let cookie = match svc::cookie_header() {
            Ok(c) => c,
            Err(e) => {
                respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "stage": "cookie", "err": e}));
                return;
            }
        };
        let (rtx, rrx) = mpsc::channel();
        if tx.send(Job { req: svc::sign_payload(&url, &b, &cookie), resp: rtx }).is_err() {
            respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "err": "js thread gone"}));
            return;
        }
        let signed = match rrx.recv_timeout(Duration::from_secs(180)) {
            Ok(Ok((out, ms))) => {
                let parsed: Value = serde_json::from_str(&out).unwrap_or(json!({}));
                match parsed.get("url").and_then(|x| x.as_str()) {
                    Some(u) if u.contains("a_bogus=") => (u.to_string(), ms),
                    _ => {
                        respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "stage": "sign", "err": "no a_bogus", "raw": out.chars().take(200).collect::<String>()}));
                        return;
                    }
                }
            }
            Ok(Err(e)) => {
                respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "stage": "sign", "err": e}));
                return;
            }
            Err(_) => {
                respond(&mut stream, "504 Gateway Timeout", &json!({"ok": false, "stage": "sign", "err": "timeout"}));
                return;
            }
        };
        let (surl, sign_ms) = signed;
        let mut res = svc::send_sse(&surl, &b, tmo);
        // 空 cid 发出去后，把 /resume 用的记录挂到服务端新建的会话 id 上
        if conv.is_empty() {
            if let Some(nc) = res.get("conversation_id").and_then(|x| x.as_str()).map(|s| s.to_string()) {
                if !nc.is_empty() {
                    let mut g = RECALL.lock().unwrap();
                    for e in g.iter_mut() {
                        if e.0.is_empty() {
                            e.0 = nc.clone();
                        }
                    }
                }
            }
        }
        if let Some(o) = res.as_object_mut() {
            o.insert("sign_ms".into(), json!(sign_ms));
            o.insert("total_ms".into(), json!(t0.elapsed().as_millis() as u64));
        }
        respond(&mut stream, "200 OK", &res);
        return;
    }

    if is_post && path.starts_with("/file_url") {
        let req: Value = match serde_json::from_slice::<Value>(&body) {
            Ok(v) => v,
            Err(e) => {
                respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": format!("bad json: {e}")}));
                return;
            }
        };
        let uri = req.get("uri").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if uri.is_empty() {
            respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": "missing uri"}));
            return;
        }
        let cookie = match svc::cookie_header() {
            Ok(c) => c,
            Err(e) => {
                respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "stage": "cookie", "err": e}));
                return;
            }
        };
        let u = svc::file_url_url(&svc::uuid4());
        let b = svc::file_url_body(&uri);
        let (rtx, rrx) = mpsc::channel();
        if tx.send(Job { req: svc::sign_payload(&u, &b, &cookie), resp: rtx }).is_err() {
            respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "err": "js thread gone"}));
            return;
        }
        match rrx.recv_timeout(Duration::from_secs(60)) {
            Ok(Ok((out, _ms))) => {
                let v: Value = serde_json::from_str(&out).unwrap_or(json!({}));
                let surl = v.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string();
                if !surl.contains("a_bogus=") {
                    respond(&mut stream, "200 OK", &json!({"ok": false, "err": "sign failed", "raw": out.chars().take(200).collect::<String>()}));
                    return;
                }
                let hdrs: Vec<(String, String)> = vec![
                    ("Content-Type".to_string(), "application/json".to_string()),
                    ("Cookie".to_string(), cookie.clone()),
                    ("User-Agent".to_string(), svc::UA.to_string()),
                    ("Referer".to_string(), "https://www.doubao.com/chat/".to_string()),
                    ("agw-js-conv".to_string(), "str".to_string()),
                ];
                match imgup::curl(&surl, "POST", &hdrs, Some(b.as_bytes()), 30) {
                    Ok((_c, t)) => {
                        let r: Value = serde_json::from_str(&t).unwrap_or(json!({}));
                        let main = r.pointer("/data/file_urls/0/main_url").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        if main.is_empty() {
                            respond(&mut stream, "200 OK", &json!({"ok": false, "err": "no main_url", "raw": t.chars().take(300).collect::<String>()}));
                        } else {
                            respond(&mut stream, "200 OK", &json!({"ok": true, "uri": uri, "url": main}));
                        }
                    }
                    Err(e) => respond(&mut stream, "200 OK", &json!({"ok": false, "err": e})),
                }
            }
            Ok(Err(e)) => respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "stage": "sign", "err": e})),
            Err(_) => respond(&mut stream, "504 Gateway Timeout", &json!({"ok": false, "err": "sign timeout"})),
        }
        return;
    }

    if is_post && path.starts_with("/sign") {
        let req: Value = match serde_json::from_slice::<Value>(&body) {
            Ok(v) => v,
            Err(e) => {
                respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": format!("bad json: {e}")}));
                return;
            }
        };
        // 两种口径: 直传 {url,body,cookie}(老 POC 口) 或 {text,conversation_id}(lp-svc 口)
        let (signed_req, echo) = if let Some(text) = req.get("text").and_then(|x| x.as_str()).map(|s| s.trim().to_string()) {
            if text.is_empty() {
                respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": "missing text"}));
                return;
            }
            let conv = req.get("conversation_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let (b, _mid) = svc::body_of(&conv, &text);
            let url = svc::completion_url(&svc::uuid4());
            let cookie = match svc::cookie_header() {
                Ok(c) => c,
                Err(e) => {
                    respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "stage": "cookie", "err": e}));
                    return;
                }
            };
            (svc::sign_payload(&url, &b, &cookie), Some((url, b, conv)))
        } else {
            if req.get("url").is_none() {
                respond(&mut stream, "400 Bad Request", &json!({"ok": false, "err": "missing url/body/cookie"}));
                return;
            }
            let mut v = req.clone();
            if v.get("cookie").is_none() {
                v["cookie"] = json!("");
            }
            if v.get("body").is_none() {
                v["body"] = json!("");
            }
            (v.to_string(), None)
        };
        let (rtx, rrx) = mpsc::channel();
        if tx.send(Job { req: signed_req, resp: rtx }).is_err() {
            respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "err": "js thread gone"}));
            return;
        }
        match rrx.recv_timeout(Duration::from_secs(60)) {
            Ok(Ok((out, ms))) => {
                let mut parsed: Value = serde_json::from_str(&out).unwrap_or(json!({}));
                if let Some(o) = parsed.as_object_mut() {
                    o.insert("sign_ms".into(), json!(ms));
                    o.insert("rss_kb".into(), json!(rss_kb()));
                    if let Some((url0, b, conv)) = echo {
                        o.insert("body".into(), json!(b));
                        o.insert("user_agent".into(), json!(svc::UA));
                        o.insert("conversation_id".into(), json!(conv));
                        let _ = url0;
                    }
                }
                respond(&mut stream, "200 OK", &parsed);
            }
            Ok(Err(e)) => respond(&mut stream, "500 Internal Server Error", &json!({"ok": false, "err": e})),
            Err(_) => respond(&mut stream, "504 Gateway Timeout", &json!({"ok": false, "err": "timeout"})),
        }
        return;
    }

    respond(&mut stream, "404 Not Found", &json!({"ok": false, "err": "not found"}));
}

/// RT_HOME 不在运行中实例的目录时给个显眼提示：控制文件语义是"改运行实例所在目录"，
/// 敲错 RT_HOME 会静默写到别处（Android 默认 /data/local/tmp、Unix 默认 /root）。
/// 控制口令的目标目录：优先 RT_HOME；未设置时若当前目录下已有 devlink/dev.txt
/// 就当那是实例目录（.53 上习惯 cd 到实例目录再敲），否则退回平台默认。
fn ctl_dir() -> std::path::PathBuf {
    if std::env::var("RT_HOME").map(|v| !v.trim().is_empty()).unwrap_or(false) {
        return platform::devlink_dir();
    }
    if let Ok(cwd) = std::env::current_dir() {
        let d = cwd.join("devlink");
        if d.join("dev.txt").exists() {
            return d;
        }
    }
    platform::devlink_dir()
}

fn ctl_dev(d: &std::path::Path) -> String {
    std::fs::read_to_string(d.join("dev.txt"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn ctl_write(d: &std::path::Path, name: &str, on: bool) -> bool {
    let _ = std::fs::create_dir_all(d);
    let p = d.join(name);
    if on {
        std::fs::write(&p, b"1").is_ok()
    } else {
        std::fs::remove_file(&p).is_ok() || !p.exists()
    }
}

fn ctl_exists(d: &std::path::Path, name: &str) -> bool {
    d.join(name).exists()
}

fn warn_home(d: &std::path::Path) -> String {
    if d.join("dev.txt").exists() {
        String::new()
    } else {
        " !!! 该目录下没有 dev.txt，不像运行中实例的 RT_HOME；请 cd 到实例目录或带 RT_HOME=<实例目录>".to_string()
    }
}


// ==================== 新环境安装：rt-poc-sign --install ====================
//
// 思路（已实测）：device_id 不需要预注册。devlink/ck.txt 里有一份有效账号
// cookie 时，report_device 直接回 code 0，服务端就把该 id 登记进账号设备表，
// WS 随即连上。所以自举只需要：一份 ck + 一个 16 位数字 id + apiq 模板。
// 不需要官方 CLI、不需要 device_register/x-argus、不需要云电脑代注册。

/// 16 位数字 id 合法性：纯数字、长度 10..=20
fn valid_dev_id(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty() && s.len() >= 10 && s.len() <= 20 && s.chars().all(|c| c.is_ascii_digit())
}

fn env_nonempty(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn env_flag(k: &str) -> bool {
    std::env::var(k)
        .map(|x| x == "1" || x.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// 16 位数字 device_id（纳秒时间戳前 16 位，实践上不冲突）
fn rand_id16() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut t: String = n.to_string().chars().take(16).collect();
    while t.len() < 16 {
        t.push('0');
    }
    t
}

/// 32 位小写 hex pc_uuid
fn rand_hex32() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut x = n ^ ((std::process::id() as u64) << 32) ^ 0x9E37_79B9_7F4A_7C15;
    let mut s = String::new();
    for _ in 0..4 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        s.push_str(&format!("{:08x}", (x & 0xffff_ffff) as u32));
    }
    s
}

/// devlink 用的握手参数模板（device_id 会被 apiq_with_dev 自动替换）
fn default_apiq(id: &str) -> String {
    format!(
        "device_platform=web&os=linux&os_version=6.12.120&os_arch=aarch64&doubao_device_platform=desktop&aid=1072024&real_aid=1072024&pkg_type=inhouse_version&device_id={id}&pc_version=2.42.1&doubao_pc_version=2.42.1&region=CN&sys_region=CN&samantha_web=1&web_platform=desktop&version_code=20800&language=zh&use-olympus-account=1&runtime=web&runtime_version=3.51.0&client_platform=pc_client&chromium_version=147.0.7727.149&fp=verify_{id}"
    )
}

/// 从日志文件 offset 之后读新增内容
fn tail_since(path: &str, off: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return String::new(),
    };
    if f.seek(SeekFrom::Start(off)).is_err() {
        return String::new();
    }
    let mut buf = String::new();
    let _ = f.read_to_string(&mut buf);
    buf
}


#[allow(dead_code)]
/// 从回复正文里抓 "KEY=值"（允许被 markdown 包裹）
fn pick(t: &str, key: &str) -> Option<String> {
    let i = t.find(key)?;
    let rest = &t[i + key.len()..];
    let v: String = rest
        .trim_start_matches('`')
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != '`' && *c != '<' && *c != '，' && *c != ',')
        .collect();
    let v = v.trim_matches('"').trim().to_string();
    if v.is_empty() {
        None
    } else {
        Some(v)
    }
}

/// 复用 /send 的签名链路发一条纯文本，返回 send_sse 的完整结果
fn send_text(tx: &Sender<Job>, text: &str, tmo: u64) -> Result<Value, String> {
    let (b, _mid) = svc::body_of_imgs("", text, &[]);
    let url = svc::completion_url(&svc::uuid4());
    let cookie = svc::cookie_header()?;
    let (rtx, rrx) = mpsc::channel();
    tx.send(Job { req: svc::sign_payload(&url, &b, &cookie), resp: rtx })
        .map_err(|_| "签名线程已退出".to_string())?;
    let signed = match rrx.recv_timeout(Duration::from_secs(180)) {
        Ok(Ok((out, ms))) => {
            let parsed: Value = serde_json::from_str(&out).unwrap_or(json!({}));
            match parsed.get("url").and_then(|x| x.as_str()) {
                Some(u) if u.contains("a_bogus=") => (u.to_string(), ms),
                _ => {
                    return Err(format!(
                        "签名无 a_bogus: {}",
                        out.chars().take(160).collect::<String>()
                    ))
                }
            }
        }
        Ok(Err(e)) => return Err(format!("签名失败: {e}")),
        Err(_) => return Err("签名超时".into()),
    };
    let (surl, _ms) = signed;
    Ok(svc::send_sse(&surl, &b, tmo))
}

/// 只取与本机 RT_HOME 相同的实例（不同目录=不同身份，不算冲突）
#[cfg(unix)]
fn other_instances_same_home(home: &str) -> Vec<u32> {
    let mut v: Vec<u32> = Vec::new();
    for pid in other_instances() {
        if let Ok(e) = std::fs::read(format!("/proc/{pid}/environ")) {
            for kv in String::from_utf8_lossy(&e).split('\0') {
                if kv.starts_with("RT_HOME=") && kv[8..].trim() == home.trim() {
                    v.push(pid);
                }
            }
        }
    }
    v
}

#[cfg(not(unix))]
fn other_instances_same_home(_home: &str) -> Vec<u32> {
    Vec::new()
}

/// 扫 /proc 找其它 rt-poc 实例（避免 --install 拉起第二份抢 8399 和 device_id）
#[cfg(unix)]
fn other_instances() -> Vec<u32> {
    let mut v: Vec<u32> = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            let Ok(pid) = n.parse::<u32>() else { continue };
            if pid == std::process::id() {
                continue;
            }
            if let Ok(c) = std::fs::read(format!("/proc/{pid}/cmdline")) {
                if String::from_utf8_lossy(&c).contains("rt-poc-sign") {
                    v.push(pid);
                }
            }
        }
    }
    v
}

#[cfg(not(unix))]
fn other_instances() -> Vec<u32> {
    Vec::new()
}

fn install_prompt_ck(pcu: &str, devid: &str, devname: &str, cookie: &str) -> String {
    let mut v: Vec<String> = Vec::new();
    v.push(
        "帮一台新装的自研执行器产一份 ck（账号 cookie 串）。全程在你能访问的机器上用官方 \
         doubao-cli 完成，禁止装 podman / 容器 / 另外的 CLI 发行版。"
            .into(),
    );
    v.push("目标机参数（照抄，不要改）：".into());
    v.push(format!("PC_UUID={pcu}"));
    v.push(format!("DEVICE_ID={devid}"));
    v.push(format!("DEV_NAME={devname}"));
    v.push(String::new());
    v.push("步骤：".into());
    v.push("1. 有官方 doubao-cli 就直接用；没有就 npm 全局装 @bytedance/doubao-cli。".into());
    v.push(
        "2. 把下面这份账号 cookie 注入成它的登录态（按它实际读 cookie 的位置写，或直接构造它的 \
         cookies 文件），不要再让任何人扫码。"
            .into(),
    );
    v.push(format!("COOKIE: {cookie}"));
    v.push("3. 把它的设备身份改成上面这组 PC_UUID / DEVICE_ID / DEV_NAME。".into());
    v.push("4. 跑一次设备启动或注册，取服务端 Set-Cookie 下发的完整 cookie 串——这就是 ck。".into());
    v.push(
        "5. 成功：只回一行 `RT_CK=<完整 cookie 串，单行 a=1; b=2 形式>`；顺手拿到握手参数模板就再回一行 \
         `RT_APIQ=<模板，单行>`。"
            .into(),
    );
    v.push("6. 任何一步失败：只回一行 `RT_FAIL=<一句话原因>`，不要贴日志。".into());
    v.push(String::new());
    v.push(
        "约束：这份 cookie 只用于本次，不要回显、不要写进任何日志或文件、不要留在会话里，用完就丢；\
         不要复用任何已存在的 device_id。"
            .into(),
    );
    v.join("\n")
}

/// 没有 ck 时：把用户 cookie 交给云电脑（装官方 CLI → 注入 → 改 pc_uuid → 产 ck）
fn ask_cloud_ck(
    tx: &Sender<Job>,
    pcu: &str,
    devid: &str,
    devname: &str,
    cookie: &str,
) -> Result<(String, Option<String>), String> {
    let tmo = std::env::var("RT_INSTALL_TIMEOUT")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(600);
    println!("[install] 新建会话，请云电脑装 doubao-cli + 注入 cookie + 改 pc_uuid 产 ck（最长等 {tmo}s）…");
    let res = send_text(tx, &install_prompt_ck(pcu, devid, devname, cookie), tmo)?;
    let text = res.get("text").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let conv = res.get("conversation_id").and_then(|x| x.as_str()).unwrap_or("");
    println!("[install] 会话 {} 回 {} 字", conv, text.chars().count());
    if let Some(f) = pick(&text, "RT_FAIL=") {
        return Err(f.chars().take(200).collect::<String>());
    }
    let ck = match pick(&text, "RT_CK=") {
        Some(v) if v.len() >= 100 => v,
        _ => {
            return Err(format!(
                "回复里没有合法 RT_CK（尾部：{}）",
                text.chars().rev().take(300).collect::<String>().chars().rev().collect::<String>()
            ))
        }
    };
    let apiq = pick(&text, "RT_APIQ=").filter(|v| v.len() > 20);
    Ok((ck, apiq))
}

fn do_install(tx: Sender<Job>, force: bool) -> i32 {
    let p = platform::paths();
    let _ = std::fs::create_dir_all(p.dir);

    // 1) 已有有效身份就幂等早退
    if !force {
        if let Ok(t) = std::fs::read_to_string(p.dev) {
            if valid_dev_id(&t) {
                let s = t.trim().to_string();
                println!("[install] 已安装 device_id={s}（要换新身份加 --force）");
                println!("[install] 起进程：RT_DEVLINK=1 RT_HOME={} <exe>", p.home);
                return 0;
            }
        }
    }

    // 2) 先定身份（后面交给云电脑产 ck 时要报给它）
    let id = env_nonempty("RT_INSTALL_ID")
        .filter(|v| valid_dev_id(v))
        .unwrap_or_else(rand_id16);
    let pcu = env_nonempty("RT_INSTALL_PC_UUID")
        .filter(|v| v.len() == 32)
        .unwrap_or_else(rand_hex32);
    let name = env_nonempty("RT_INSTALL_NAME")
        .unwrap_or_else(|| format!("rt-poc-{}", &id[id.len().saturating_sub(6)..]));

    // 2.5) RT_INSTALL_COOKIE：调用方直接把用户登录 cookie 交出来，本机落成 cookie_raw.txt，
    //      既是本机的 cookie 源（能发会话），也是发给云电脑注入官方 CLI 的那一份。
    if let Some(k) = env_nonempty("RT_INSTALL_COOKIE") {
        if k.len() >= 100 {
            let dir = format!("{}/doubao-svc", p.home);
            let _ = std::fs::create_dir_all(&dir);
            match std::fs::write(format!("{dir}/cookie_raw.txt"), &k) {
                Ok(_) => println!(
                    "[install] 已收下 RT_INSTALL_COOKIE（{} 字节），本地发会话与交给云电脑用的是同一份",
                    k.len()
                ),
                Err(e) => eprintln!("[install] 写 cookie_raw.txt 失败：{e}"),
            }
        }
    }

    // 3) 取 ck：已有 ck.txt → RT_INSTALL_CK → 云电脑代产 → 回落本机 cookie
    let mut ck = String::new();
    if let Ok(s) = std::fs::read_to_string(p.ck) {
        if s.trim().len() >= 100 {
            ck = s.trim().to_string();
            println!("[install] 复用已有 devlink/ck.txt（{} 字节）", ck.len());
        }
    }
    if ck.is_empty() {
        if let Some(k) = env_nonempty("RT_INSTALL_CK") {
            if k.len() >= 100 {
                ck = k;
                println!("[install] 采用 RT_INSTALL_CK（{} 字节）", ck.len());
            }
        }
    }
    let mut cloud_apiq: Option<String> = None;
    if ck.is_empty() {
        let local = svc::cookie_header()
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| s.len() >= 100);
        match local {
            None => {
                if env_flag("RT_INSTALL_NO_LOGIN") {
                    eprintln!("[install] 没有 ck 也没有 cookie（RT_INSTALL_NO_LOGIN=1 已禁用扫码）：");
                    eprintln!("[install]   RT_INSTALL_COOKIE='a=1; b=2' / RT_COOKIE_FILE=/path/cookies.json / 拷 devlink/ck.txt");
                    return 2;
                }
                // 没凭证：直接把二维码打到控制台，用户扫完接着装
                println!("[install] 本机没有 ck / cookie → 先扫码登录，扫完自动继续安装");
                let rc = login_run();
                if rc != 0 {
                    eprintln!("[install] 登录失败 rc={rc}（码 2~3 分钟过期，重跑 --install 会重新出码）");
                    return 4;
                }
                match svc::cookie_header() {
                    Ok(s) if s.trim().len() >= 100 => {
                        let c0 = s.trim().to_string();
                        println!("[install] 登录成功，cookie {} 字节，继续", c0.len());
                        if env_flag("RT_INSTALL_SKIP_CLOUD") {
                            ck = c0;
                        } else {
                            match ask_cloud_ck(&tx, &pcu, &id, &name, &c0) {
                                Ok((k, q)) => {
                                    ck = k;
                                    cloud_apiq = q;
                                    println!("[install] 云电脑已回传 ck（{} 字节）", ck.len());
                                }
                                Err(e) => {
                                    eprintln!("[install] 云电脑产 ck 失败：{e}；回落直接用刚登录的 cookie 当 ck");
                                    ck = c0;
                                }
                            }
                        }
                    }
                    _ => {
                        eprintln!("[install] 扫码流程跑完但没读到 cookie，检查 RT_COOKIE_FILE 指向");
                        return 5;
                    }
                }
            }
            Some(c0) => {
                if env_flag("RT_INSTALL_SKIP_CLOUD") {
                    ck = c0;
                    println!("[install] RT_INSTALL_SKIP_CLOUD=1：直接拿本机 cookie 当 ck");
                } else {
                    println!("[install] 本机没有 ck → 交给云电脑产（官方 CLI + 注入 cookie + 改 pc_uuid）");
                    match ask_cloud_ck(&tx, &pcu, &id, &name, &c0) {
                        Ok((k, q)) => {
                            ck = k;
                            cloud_apiq = q;
                            println!("[install] 云电脑已回传 ck（{} 字节）", ck.len());
                        }
                        Err(e) => {
                            eprintln!("[install] 云电脑产 ck 失败：{e}");
                            eprintln!("[install] 回落：直接用本机 cookie 当 ck 继续（实测 ck 与 device_id / pc_uuid 不绑）");
                            ck = c0;
                        }
                    }
                }
            }
        }
    }
    if let Err(e) = std::fs::write(p.ck, ck.trim()) {
        eprintln!("[install] 写 {} 失败：{e}", p.ck);
        return 3;
    }

    // 4) apiq 模板缺就补默认
    let need_apiq = std::fs::read_to_string(p.apiq)
        .map(|s| s.trim().len() < 20)
        .unwrap_or(true);
    if let Some(q) = cloud_apiq {
        if need_apiq {
            let _ = std::fs::write(p.apiq, q);
            println!("[install] 采用云电脑回传的 apiq.txt");
        }
    } else if need_apiq {
        let _ = std::fs::write(p.apiq, default_apiq(&id));
        println!("[install] 已补默认 devlink/apiq.txt");
    }

    // 5) 备份旧身份再落盘
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    for path in [p.dev, p.pcuuid, p.devname] {
        if let Ok(old) = std::fs::read(path) {
            if !old.is_empty() {
                let _ = std::fs::write(format!("{path}.bak.{ts}"), &old);
            }
        }
    }
    if let Err(e) = std::fs::write(p.dev, &id) {
        eprintln!("[install] 写 {} 失败：{e}", p.dev);
        return 6;
    }
    let _ = std::fs::write(p.pcuuid, &pcu);
    let _ = std::fs::write(p.devname, &name);
    println!("[install] device_id={id} pc_uuid={pcu} name={name}");

    // 6) 拉起 + 自检
    if env_flag("RT_INSTALL_NOSTART") {
        println!("[install] RT_INSTALL_NOSTART=1：跳过自动拉起");
        return 0;
    }
    let all = other_instances();
    let others = other_instances_same_home(p.home);
    if all.len() > others.len() {
        println!(
            "[install] 注意：本机另有 {} 个实例跑在不同 RT_HOME（不同设备身份），共用 8399 会冲突，用 RT_LISTEN 错开",
            all.len() - others.len()
        );
    }
    if !others.is_empty() {
        if env_flag("RT_INSTALL_RESTART") {
            for pid in &others {
                let _ = platform::run_command(&format!("kill -9 {pid}"), None);
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
            println!("[install] 已停掉旧实例 pid={others:?}");
        } else {
            println!("[install] 已有实例在跑 pid={others:?}，不自动拉起");
            println!("[install] 让新身份生效：停掉旧实例后重启，或 RT_INSTALL_RESTART=1 让我接管");
            return 0;
        }
    }
    let exe = std::env::current_exe().map(|e| e.display().to_string()).unwrap_or_default();
    if cfg!(windows) {
        println!("[install] Windows 请手动起：set RT_DEVLINK=1 && {exe}");
        return 0;
    }
    let logp = format!("{}/devlink.log", p.dir);
    let off = std::fs::metadata(&logp).map(|m| m.len()).unwrap_or(0);
    let outlog = format!("{}/single.log", p.home);
    let cmd = format!("RT_DEVLINK=1 setsid nohup {exe} >> {outlog} 2>&1 < /dev/null & echo $!");
    let (code, out, err) = platform::run_command(&cmd, Some(std::path::Path::new(p.home)));
    if code != 0 {
        eprintln!("[install] 拉起失败 rc={code} {err}");
        return 7;
    }
    println!("[install] 守护已拉起 pid={} 日志={outlog}", out.trim());

    let werr = std::env::var("RT_INSTALL_WAIT")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(25);
    print!("[install] 等待上线（最长 {werr}s）");
    let mut verdict = "timeout";
    let rounds = werr * 2;
    for _ in 0..rounds {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let seg = tail_since(&logp, off);
        if seg.contains(r#"report_device -> {"code":0"#) || seg.contains("report_device ok") {
            verdict = "ok";
            break;
        }
        if seg.contains("login invalid") {
            verdict = "login-invalid";
            break;
        }
        if seg.contains("Handshake-Status: 417") {
            verdict = "417";
            break;
        }
    }
    println!();
    match verdict {
        "ok" => {
            println!("[install] OK 上线成功 device_id={id} name={name}");
            println!("[install] 核对：<exe> devices（RT_HOME={} 下）", p.home);
            0
        }
        "login-invalid" => {
            eprintln!("[install] 上线失败：ck 已过期（710012001 login invalid），换一份 ck 再装");
            8
        }
        "417" => {
            eprintln!("[install] 上线失败：WS 握手 417，多半也是 ck 失效；换 ck 重试");
            9
        }
        _ => {
            eprintln!("[install] {werr}s 内没看到 result，查日志：tail -f {logp}");
            10
        }
    }
}

// ==================== 扫码登录：rt-poc-sign --login ====================
//
// 用途：给这台机器生成一套自洽的 web 身份 —— fp(=s_v_web_id) + cookie。
// 关键契约：query 里的 fp 必须等于 cookie 里的 s_v_web_id，否则服务端直接回
// shark_admin verify；所以 fp 必须由登录流程生成并落盘，不能拿别人的旧值。

const LOGIN_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
(KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36";
const LOGIN_NEXT: &str = "https%3A%2F%2Fwww.doubao.com%2Fchat%2F";
const LOGIN_SERVICE: &str = "https%3A%2F%2Fwww.doubao.com";
const LOGIN_BASE: &str = "https://www.doubao.com/passport/web";

fn rand_alnum(n: usize) -> String {
    const T: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut b = vec![0u8; n];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b.iter().map(|x| T[(*x as usize) % T.len()] as char).collect()
}

/// curl -i：返回 (汇总响应头, body)
fn http_get_full(url: &str, cookie: Option<&str>, timeout: u64) -> Result<(String, String), String> {
    let mut cmd = std::process::Command::new("curl");
    cmd.arg("-sS")
        .arg("-i")
        .arg("--max-time")
        .arg(timeout.to_string())
        .arg("-A")
        .arg(LOGIN_UA)
        .arg("-H")
        .arg("Referer: https://www.doubao.com/")
        .arg("-H")
        .arg("Accept: application/json, text/plain, */*");
    if let Some(c) = cookie {
        cmd.arg("-H").arg(format!("Cookie: {c}"));
    }
    cmd.arg(url);
    let out = cmd.output().map_err(|e| format!("curl: {e}"))?;
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    match s.find("\r\n\r\n") {
        Some(i) => Ok((s[..i].to_string(), s[i + 4..].to_string())),
        None => Ok((String::new(), s)),
    }
}

fn login_run() -> i32 {
    let p = platform::paths();
    let _ = std::fs::create_dir_all(p.dir);
    let fp = format!("verify_{}", rand_alnum(24));

    // 1) 取二维码
    let url = format!(
        "{LOGIN_BASE}/get_qrcode/?aid=497858&next={LOGIN_NEXT}&service={LOGIN_SERVICE}\
&fp={fp}&s_v_web_id={fp}&language=zh&account_sdk_source=web"
    );
    let (_qh, body) = match http_get_full(&url, None, 20) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[login] 取二维码失败：{e}");
            return 2;
        }
    };
    let v: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[login] 二维码响应不是 JSON：{e} :: {}", body.chars().take(200).collect::<String>());
            return 2;
        }
    };
    let d = v.get("data").cloned().unwrap_or(json!({}));
    let token = d.get("token").and_then(|x| x.as_str()).unwrap_or("").to_string();
    if token.is_empty() {
        eprintln!("[login] 没有 token：{}", d.to_string().chars().take(200).collect::<String>());
        return 2;
    }
    let qr = d.get("qrcode").and_then(|x| x.as_str()).unwrap_or("");
    let png = format!("{}/qr.png", p.dir);
    if let Some(b64) = qr.strip_prefix("data:image/png;base64,") {
        let bytes = imgup::b64d(b64);
        if let Err(e) = std::fs::write(&png, &bytes) {
            eprintln!("[login] 写二维码失败：{e}");
        } else {
            println!("[login] 二维码已保存 {} （{}B）", png, bytes.len());
            // 设备上看不到图片，直接把码打成终端字符画
            match rtpoc::qrterm::art_from_png(&bytes) {
                Ok(a) => println!("[login] 用手机扫下面这个码（终端字符画，深/浅底都能试）：\n{a}"),
                Err(e) => println!("[login] 终端画码失败：{e}（用下面的链接）"),
            }
        }
    } else {
        println!("[login] 未拿到内联二维码，用下面的链接扫");
    }
    println!(
        "[login] 扫码链接：{}",
        d.get("qrcode_index_url").and_then(|x| x.as_str()).unwrap_or("")
    );
    println!("[login] fp(s_v_web_id)={fp}");
    println!("[login] 等待扫码…（用手机抖音 App 扫，别关进程）");

    // 2) 轮询
    let exp = d.get("expire_time").and_then(|x| x.as_u64()).unwrap_or(300);
    let mut last = String::new();
    let mut redirect = String::new();
    let mut busy = 0u32;
    for _ in 0..(exp.min(600) / 2 + 1) {
        let u = format!(
            "{LOGIN_BASE}/check_qrconnect/?aid=497858&token={token}&next={LOGIN_NEXT}\
&service={LOGIN_SERVICE}&fp={fp}&s_v_web_id={fp}&language=zh&account_sdk_source=web"
        );
        // 注意：passport 这两个接口必须不带 Cookie —— 带上服务端下发的
        // passport_csrf_token 会被判 2035 非法请求（实测同一 token 下无 cookie 正常）。
        if let Ok((_h, b)) = http_get_full(&u, None, 12) {
            let short: String = b.chars().take(400).collect();
            if std::env::var("RT_LOGIN_DEBUG").is_ok() {
                eprintln!("[login] raw: {short}");
            }
            match serde_json::from_str::<Value>(&b) {
                Ok(v) => {
                    let dd = v.get("data").cloned().unwrap_or(json!({}));
                    let st = dd
                        .get("status")
                        .map(|x| x.to_string().trim_matches('"').to_string())
                        .unwrap_or_default();
                    // 不同端字段名不一样，挨个试
                    let rd = ["redirect_url", "redirect", "url"]
                        .iter()
                        .find_map(|k| dd.get(*k).and_then(|x| x.as_str()))
                        .unwrap_or("")
                        .to_string();
                    let ec = dd.get("error_code").and_then(|x| x.as_i64()).unwrap_or(0);
                    if ec == 2156 {
                        busy += 1;
                        let desc = dd
                            .get("description")
                            .and_then(|x| x.as_str())
                            .unwrap_or("服务繁忙");
                        println!("[login] 服务端限流 2156（{desc}）第 {busy} 次，退避 8s 再试");
                        if busy >= 3 {
                            eprintln!("[login] 连续 2156：这个 IP 被 passport 限流了，本次二维码作废。");
                            eprintln!("[login] 隔 5~10 分钟再扫，或改走不扫码的路：");
                            eprintln!("[login]   RT_INSTALL_CK='sessionid=...; ...' ./rt-poc --install");
                            eprintln!("[login]   RT_COOKIE_FILE=/path/cookies.json ./rt-poc --install");
                            return 6;
                        }
                        std::thread::sleep(Duration::from_secs(8));
                        continue;
                    }
                    if st != last {
                        println!("[login] 状态 -> {st}");
                        if st.is_empty() {
                            let body = serde_json::to_string(&dd).unwrap_or_default();
                            eprintln!("[login] data 为空字段，原始 data={}", body.chars().take(300).collect::<String>());
                        } else if st == "scanned" {
                            println!("[login] 已扫码，等手机端点「确认登录」");
                        }
                        last = st.clone();
                    }
                    if !rd.is_empty() {
                        redirect = rd;
                        println!("[login] 已确认登录，redirect_url={}", redirect.chars().take(120).collect::<String>());
                        break;
                    }
                    // 兜底：没有 redirect 但服务端已经把凭证塞回来了
                    for k in ["ticket", "token", "sessionid", "set_cookie", "cookie", "st"] {
                        if let Some(x) = dd.get(k).and_then(|v| v.as_str()) {
                            if !x.is_empty() {
                                eprintln!("[login] data 里出现 {k}（{}B）", x.len());
                            }
                        }
                    }
                }
                Err(_) => {
                    if last != "__raw__" {
                        eprintln!("[login] 非 JSON 响应：{short}");
                        last = "__raw__".to_string();
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_secs(3));
    }
    if redirect.is_empty() {
        eprintln!("[login] 没有拿到 redirect_url：可能超时或没扫完；重跑 --login 再来");
        return 3;
    }

    // 3) 跟随 redirect 抓 Set-Cookie
    let (_h2, _b2) = match http_get_full(&redirect, None, 20) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[login] 跟 redirect 失败：{e}");
            return 4;
        }
    };
    // http_get_full 只返回最后一段头，改用完整抓取
    let mut cmd = std::process::Command::new("curl");
    cmd.arg("-sS")
        .arg("-i")
        .arg("-L")
        .arg("--max-time")
        .arg("20")
        .arg("-A")
        .arg(LOGIN_UA)
        .arg(&redirect);
    let out = match cmd.output() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("[login] curl redirect: {e}");
            return 4;
        }
    };
    let raw = String::from_utf8_lossy(&out.stdout).to_string();
    let mut cookies: Vec<Value> = Vec::new();
    for line in raw.lines() {
        let l = line.trim_end_matches('\r');
        if l.len() > 12 && l[..11].eq_ignore_ascii_case("set-cookie:") {
            let kv = l[11..].trim();
            let kv = kv.split(';').next().unwrap_or("").trim();
            if let Some(eq) = kv.find('=') {
                let (n, val) = (&kv[..eq], &kv[eq + 1..]);
                if !n.is_empty() && !val.is_empty() {
                    cookies.push(json!({"name": n, "value": val}));
                }
            }
        }
    }
    if cookies.is_empty() {
        eprintln!("[login] redirect 没带回 Set-Cookie；登录未真正完成");
        return 5;
    }
    // 合并已有 cookie（新的覆盖旧的），并补上 fp 作为 s_v_web_id
    let mut merged: Vec<Value> = Vec::new();
    if let Ok(t) = std::fs::read_to_string(svc::cookie_file()) {
        if let Ok(Value::Array(old)) = serde_json::from_str::<Value>(&t) {
            merged = old;
        }
    }
    let mut names: Vec<String> = Vec::new();
    for c in &cookies {
        let n = c.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if n.is_empty() {
            continue;
        }
        merged.retain(|m| m.get("name").and_then(|x| x.as_str()) != Some(n.as_str()));
        merged.push(c.clone());
        names.push(n);
    }
    merged.retain(|m| m.get("name").and_then(|x| x.as_str()) != Some("s_v_web_id"));
    merged.push(json!({"name": "s_v_web_id", "value": fp}));
    let ckf = svc::cookie_file();
    if let Some(dir) = std::path::Path::new(&ckf).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&ckf, serde_json::to_string(&merged).unwrap_or_default()) {
        eprintln!("[login] 写 cookie 失败：{e}");
        return 6;
    }
    println!("[login] cookie 已写入 {} （{} 项，含 s_v_web_id）", ckf, merged.len());
    println!("[login] 新增/更新字段：{:?}", names);

    // 4) 落 fp，并同步 apiq.txt（devlink 的 web 身份）
    let _ = std::fs::write(crate::platform::devlink_file("fp.txt"), &fp);
    let apiq = std::fs::read_to_string(p.apiq).unwrap_or_default();
    if !apiq.is_empty() {
        let mut parts: Vec<String> = apiq
            .split('&')
            .map(|s| {
                if s.starts_with("fp=") || s.starts_with("s_v_web_id=") {
                    format!("fp={fp}")
                } else {
                    s.to_string()
                }
            })
            .collect();
        if !parts.iter().any(|s| s.starts_with("s_v_web_id=")) {
            parts.push(format!("s_v_web_id={fp}"));
        }
        let _ = std::fs::write(p.apiq, parts.join("&"));
        println!("[login] apiq.txt 的 fp/s_v_web_id 已对齐");
    }
    println!("[login] 完成。下一步：rt-poc-sign --install（或直接发消息验证不再 verify）");
    0
}


// ==================== 优雅停机：SIGTERM 时给在飞的 tool_call 回一条 ====================
// 老问题：rt-poc 自己升级自己（外部 kill 旧进程→起新进程），旧进程若正阻塞在命令执行上，
// 直接死掉会让模型永远等这条 tool_call 的结果。这里在停机前主动回一条失败结果，
// 提示模型 10 秒后重发。

#[cfg(unix)]
static SIG_W: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

#[cfg(unix)]
extern "C" fn rt_sig_handler(sig: libc::c_int) {
    use std::sync::atomic::Ordering;
    let fd = SIG_W.load(Ordering::Relaxed);
    if fd >= 0 {
        let b = [sig as u8];
        unsafe {
            libc::write(fd, b.as_ptr() as *const libc::c_void, 1);
        }
    }
}

/// handler 只往 pipe 写一个字节；真正的收尾放在专职线程（普通上下文，能跑 HTTP 上报）
#[cfg(unix)]
fn install_signals() {
    use std::sync::atomic::Ordering;
    unsafe {
        let mut fds = [0i32; 2];
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            eprintln!("!!! 信号 pipe 创建失败：停机不会回传中断消息");
            return;
        }
        libc::fcntl(fds[1], libc::F_SETFL, libc::O_NONBLOCK);
        SIG_W.store(fds[1], Ordering::Relaxed);
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = rt_sig_handler as usize;
        sa.sa_flags = libc::SA_RESTART;
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaction(s, &sa, std::ptr::null_mut());
        }
        let rf = fds[0];
        std::thread::spawn(move || {
            let mut buf = [0u8; 1];
            loop {
                let n = unsafe { libc::read(rf, buf.as_mut_ptr() as *mut libc::c_void, 1) };
                if n == 1 {
                    on_shutdown(buf[0] as i32);
                }
            }
        });
    }
}

#[cfg(not(unix))]
fn install_signals() {}

/// 停机收尾：在飞的 tool_call 逐个回「异常结束，请 10s 后重新下发」
fn on_shutdown(sig: i32) {
    let items = rtpoc::shutdown::inflight();
    if !items.is_empty() {
        let msg = format!(
            "rt-poc 正在停机（signal {sig}，通常是升级/重启），这条命令的结果没拿到。请 10 秒后重新下发同一条命令。"
        );
        for it in items {
            eprintln!("[shutdown] 回传中断 tcid={} name={} cmd={}", it.tcid, it.name, it.cmd);
            rtpoc::devlink::upload_result(&it.tcid, &it.name, "", &msg, 1, it.cmd);
            rtpoc::shutdown::end(&it.tcid);
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
    eprintln!("[shutdown] exit sig={sig}");
    std::process::exit(0);
}

fn main() {
    install_signals();
    // 控制口令（一次性执行后退出）：api on|off、exec on|off、status
    let a: Vec<String> = std::env::args().collect();
    if matches!(a.get(1).map(|s| s.as_str()), Some("login") | Some("--login")) {
        std::process::exit(login_run());
    }
    if matches!(a.get(1).map(|s| s.as_str()), Some("install") | Some("--install")) {
        let force = a.iter().any(|x| x == "--force" || x == "-f");
        let state: Shared = Arc::new(Mutex::new(Stats::default()));
        let tx = spawn_js(state);
        std::process::exit(do_install(tx, force));
    }
    if matches!(a.get(1).map(|s| s.as_str()), Some("qr")) {
        let path = a
            .get(2)
            .cloned()
            .unwrap_or_else(|| format!("{}/qr.png", platform::paths().dir));
        let r = std::fs::read(&path)
            .map_err(|e| format!("读 {path}: {e}"))
            .and_then(|d| rtpoc::qrterm::decode_png(&d))
            .and_then(|img| {
                if std::env::var("RT_QR_DEBUG").is_ok() {
                    let mn = img.gray.iter().copied().min().unwrap_or(0);
                    let mx = img.gray.iter().copied().max().unwrap_or(0);
                    let dk = img.gray.iter().filter(|&&v| v < 128).count();
                    eprintln!(
                        "[qr] {}x{} min={mn} max={mx} dark<128={dk} ({:.1}%)",
                        img.w,
                        img.h,
                        dk as f64 * 100.0 / (img.w * img.h) as f64
                    );
                    let n = 12.min(img.gray.len());
                    eprintln!("[qr] row0[..{n}]={:?}", &img.gray[..n]);
                }
                rtpoc::qrterm::to_art(&img)
            });
        match r {
            Ok(a) => {
                println!("{a}");
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("[qr] {e}");
                std::process::exit(1);
            }
        }
    }
    if let Some(sub) = a.get(1).map(|s| s.as_str()) {
        let on = matches!(a.get(2).map(|s| s.as_str()), Some("on") | Some("1") | Some("true"));
        match sub {
            "api" => {
                let d = ctl_dir();
                let ok = ctl_write(&d, "api.on", on);
                println!(
                    "api {} {} dir={} dev={}{}",
                    if on { "on" } else { "off" },
                    if ok { "ok" } else { "fail" },
                    d.display(),
                    ctl_dev(&d),
                    warn_home(&d)
                );
                return;
            }
            "exec" => {
                let d = ctl_dir();
                let ok = ctl_write(&d, "exec.off", !on);
                println!(
                    "exec {} {} dir={} dev={}{}",
                    if on { "on" } else { "off" },
                    if ok { "ok" } else { "fail" },
                    d.display(),
                    ctl_dev(&d),
                    warn_home(&d)
                );
                return;
            }
            "status" => {
                let d = ctl_dir();
                println!(
                    "device_id={} api={} exec={} pid={} in_flight={} listen={} dir={}{}",
                    ctl_dev(&d),
                    if ctl_exists(&d, "api.on") { "on" } else { "off" },
                    if ctl_exists(&d, "exec.off") { "off" } else { "on" },
                    std::process::id(),
                    rtpoc::shutdown::inflight_count(),
                    std::env::var("RT_LISTEN").unwrap_or_else(|_| LISTEN_DEFAULT.to_string()),
                    d.display(),
                    warn_home(&d)
                );
                return;
            }
            _ => {}
        }
    }
    // 设备链路单开线程，主线程留给 HTTP：一个进程同时提供 WS 与 8399
    if std::env::var("RT_DEVLINK").map(|v| v == "1" || v == "true").unwrap_or(false) {
        std::thread::spawn(|| {
            devlink::start();
        });
    }
    // 纯设备保活模式：RT_API=0 或 RT_LISTEN=off 时不起 HTTP，只留 WS 保活（省端口与线程）
    let api_off = std::env::var("RT_API")
        .map(|v| {
            let l = v.trim().to_ascii_lowercase();
            l == "0" || l == "off" || l == "false" || l == "no"
        })
        .unwrap_or(false)
        || std::env::var("RT_LISTEN")
            .map(|v| {
                let l = v.trim().to_ascii_lowercase();
                l == "off" || l == "none" || l == "0"
            })
            .unwrap_or(false);
    if api_off {
        eprintln!(
            "[rt-poc] RT_API=off：仅设备保活，不监听 HTTP（RT_DEVLINK={}）",
            std::env::var("RT_DEVLINK").unwrap_or_else(|_| "0".to_string())
        );
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
    let state: Shared = Arc::new(Mutex::new(Stats::default()));
    let tx = spawn_js(state.clone());
    let hub = asyncjob::Hub::new();
    let inj: Arc<Mutex<(u64, String)>> = Arc::new(Mutex::new((0, String::new())));
    if std::env::var("RT_TTS").map(|v| v == "1" || v == "true").unwrap_or(false) {
        script::start();
    }
    if std::env::var("RT_BRIDGE").map(|v| v == "1" || v == "true").unwrap_or(false) {
        bridge::start();
    }
    let listen = std::env::var("RT_LISTEN").unwrap_or_else(|_| LISTEN_DEFAULT.to_string());
    let listener = match TcpListener::bind(&listen) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("!!! bind {listen} 失败: {e}（仅设备模式，API 不可用）");
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
    };
    eprintln!("[rt-poc] listening {listen} rss={}KB", rss_kb());
    for conn in listener.incoming() {
        match conn {
            Ok(stream) => {
                let (tx, state, hub, inj2) =
                    (tx.clone(), state.clone(), hub.clone(), inj.clone());
                std::thread::spawn(move || handle(stream, tx, state, hub, inj2));
            }
            Err(e) => eprintln!("[rt-poc] accept: {e}"),
        }
    }
}
