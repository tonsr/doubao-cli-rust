// devlink.rs: 复刻 doubao-cli 设备侧本地循环（WS 在线 + 6002/6003 执行 + 结果上报）
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::pbbp2;
use crate::platform;
use crate::wss;

const HOST: &str = "wss100-normal.doubao.com";
const API_HOST: &str = "www.doubao.com";
// 不再内置任何真实 device_id：没有 dev.txt 就明确报错，避免把你的设备身份带进别人的部署
const FALLBACK_DEV: &str = "";
static DEV: OnceLock<String> = OnceLock::new();

fn dev() -> &'static str {
    DEV.get().map(|s| s.as_str()).unwrap_or("")
}
/// pc_uuid 由凭证目录里的 pc_uuid.txt 决定，缺省为空（服务端不强制）
const PC_UUID_DEFAULT: &str = "";
fn pc_uuid() -> String {
    std::fs::read_to_string(&platform::paths().pcuuid)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| PC_UUID_DEFAULT.to_string())
}

const APP: i64 = 1072024;
const AID_WS: &str = "482431";
const FPID: &str = "1289";
// WS 握手用的是 launch 下发的 data.config.ws_access_key_v2（与 device_id 一对一），
// 这里仅作拿不到时的兜底（老设备 49904049749048 的 v2）。
// 兜底的 ws_access_key：留空，正常情况下都由 launch 下发
const AK_FALLBACK: &str = "";
static AKM: Mutex<Option<String>> = Mutex::new(None);

fn ak() -> String {
    AKM.lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_else(|| AK_FALLBACK.to_string())
}

/// 用 cookie 调 /alice/user/launch 取当前 device 对应的 ws_access_key_v2，并落盘缓存。
/// device_id 换了或服务端轮换 key 时都能自动跟上，避免 417。
fn refresh_ak() {
    let d = dev();
    if d.is_empty() {
        return;
    }
    if let Ok(raw) = std::fs::read_to_string(platform::paths().ak) {
        let s = raw.trim().to_string();
        if s.len() == 32 && s.chars().all(|c| c.is_ascii_hexdigit()) {
            if let Ok(mut g) = AKM.lock() {
                *g = Some(s.clone());
            }
            log(&format!("=== 复用本地 ak={s}"));
        }
    }
    let pq = format!("/alice/user/launch?{}", apiq_with_dev(d));
    let c = ctx();
    match wss::https_post(API_HOST, &pq, &c.ck, &c.ua, "{}", 20) {
        Ok(txt) => {
            if let Ok(v) = serde_json::from_str::<Value>(txt.trim()) {
                if let Some(k) = v
                    .pointer("/data/config/ws_access_key_v2")
                    .and_then(|x| x.as_str())
                {
                    if k.len() == 32 {
                        let changed = ak() != k;
                        let _ = std::fs::write(platform::paths().ak, k);
                        if let Ok(mut g) = AKM.lock() {
                            *g = Some(k.to_string());
                        }
                        log(&format!(
                            "+++ launch 下发 ws_access_key_v2={k}（{}）",
                            if changed { "已更新" } else { "无变化" }
                        ));
                        return;
                    }
                }
            }
            log("!!! launch 未返回 ws_access_key_v2");
        }
        Err(e) => log(&format!("!!! launch 失败: {e}")),
    }
}
const SVC_DISPATCH: u64 = 33555736;
const SVC_IM: u64 = 33554695;

/// 设备台账：注册/复用/回退都落一行，避免重复注册后查不到
fn record_dev(id: &str, source: &str, note: &str) {
    use std::io::Write as _;
    const HDR: &str = "ts\tdevice_id\tsource\tnote\tpc_uuid";
    if std::fs::metadata(platform::paths().devlog).is_err() {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(platform::paths().devlog)
        {
            let _ = writeln!(f, "{HDR}");
        }
    }
    if let Ok(txt) = std::fs::read_to_string(platform::paths().devlog) {
        for line in txt.lines() {
            let mut it = line.split('\t');
            let _ = it.next();
            if it.next() == Some(id) && it.next() == Some(source) {
                return;
            }
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(platform::paths().devlog)
    {
        let _ = writeln!(f, "{}\t{}\t{}\t{}\t{}", now_ts(), id, source, note, pc_uuid());
    }
}

fn log(msg: &str) {
    eprintln!("[devlink] {msg}");
    use std::io::Write as _;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&platform::paths().log)
    {
        let _ = writeln!(f, "{} {msg}", now_ts());
    }
}

fn now_ts() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

struct Ctx {
    ck: String,
    apiq: String,
    ua: String,
    sandbox: Mutex<String>,
    agent: Mutex<String>,
    cursor: Mutex<HashMap<String, u64>>,
    seen: Mutex<Vec<String>>,
}

fn ctx() -> &'static Ctx {
    static C: OnceLock<Ctx> = OnceLock::new();
    C.get_or_init(|| {
        let rd = |p: &str| {
            std::fs::read_to_string(p)
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        };
        Ctx {
            ck: rd(&platform::paths().ck),
            apiq: rd(&platform::paths().apiq),
            ua: std::env::var("RT_UA")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or_else(|| {
                    if std::env::var("RT_UA_FILE").map(|v| !v.is_empty()).unwrap_or(false) {
                        let t = rd(&platform::paths().ua);
                        if t.is_empty() { None } else { Some(t) }
                    } else {
                        None
                    }
                })
                .unwrap_or_else(platform::ua),
            sandbox: Mutex::new(String::new()),
            agent: Mutex::new(String::new()),
            cursor: Mutex::new(HashMap::new()),
            seen: Mutex::new(Vec::new()),
        }
    })
}

fn api(path: &str, body: &Value, timeout: u64) -> Value {
    let c = ctx();
    let pq = format!("{path}?{}", apiq_with_dev(dev()));
    let s = body.to_string();
    match wss::https_post(API_HOST, &pq, &c.ck, &c.ua, &s, timeout) {
        Ok(txt) => {
            let txt = txt.trim().trim_start_matches(|ch: char| ch.is_whitespace()).to_string();
            match serde_json::from_str::<Value>(&txt) {
                Ok(v) => v,
                Err(_) => json!({"code": -1, "_raw": txt.chars().take(300).collect::<String>()}),
            }
        }
        Err(e) => json!({"code": -2, "_err": e}),
    }
}

fn apiq_with_dev(d: &str) -> String {
    let q = &ctx().apiq;
    let mut out: Vec<String> = Vec::new();
    for part in q.split('&') {
        if part.starts_with("device_id=") {
            out.push(format!("device_id={d}"));
        } else if part.starts_with("fp=verify_") {
            out.push(format!("fp=verify_{d}"));
        } else {
            out.push(part.to_string());
        }
    }
    out.join("&")
}

fn report_device(d: &str) -> Value {
    let pc_uuid = std::fs::read_to_string(&platform::paths().pcuuid)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    let devname = std::fs::read_to_string(&platform::paths().devname)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "doubao-cli".to_string())
        });
    let (os_name, os_version) = platform::os_info();
    let body = json!({
        "device_name": devname,
        "device_type": "pc",
        "os_name": os_name,
        "os_version": os_version,
        "pc_version": "2.42.1",
        "supported_req_cmds": [100, 200, 600, 2000, 3000, 4000, 5000, 5001, 5002, 5003, 5004,
                               6000, 6001, 6002, 6003, 6004, 6005, 10000, 11000, 11002],
        "enable_ws_multi_env": "1",
        "device_class": 2,
        "pc_uuid": pc_uuid
    });
    let pq = format!("/alice/dispatch/report_device?{}", apiq_with_dev(d));
    let s = body.to_string();
    match wss::https_post(API_HOST, &pq, &ctx().ck, &ctx().ua, &s, 25) {
        Ok(txt) => {
            let t = txt.trim().to_string();
            match serde_json::from_str::<Value>(&t) {
                Ok(v) => v,
                Err(_) => json!({"code": -1, "_raw": t.chars().take(240).collect::<String>()}),
            }
        }
        Err(e) => json!({"code": -2, "_err": e}),
    }
}

fn ensure_device() {
    if let Ok(raw) = std::fs::read_to_string(platform::paths().dev) {
        let s = raw.trim().to_string();
        if s.len() >= 10 && s.len() <= 20 && s.chars().all(|c| c.is_ascii_digit()) {
            record_dev(&s, "reuse-dev.txt", "启动复用本地已注册 id");
            let _ = DEV.set(s.clone());
            log(&format!("=== 复用本地 device_id={s}"));
            return;
        }
        log(&format!("!!! dev.txt 内容非法（{s:?}）"));
    } else {
        log("!!! 本地无 dev.txt");
    }
    // 自造 device_id 能建档案（report_device code 0），但 WS 网关会回
    // 417 authentication failed —— 网关只认已授权绑定的设备，不认新档案。
    // 故默认回退到内置可用 device_id；仅在显式要求时尝试注册。
    if std::env::var("RT_DEV_AUTOREG").ok().as_deref() == Some("1") {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let salt = (ms / 7) % 10;
        let newid = format!("{ms}{salt}");
        log(&format!(">>> RT_DEV_AUTOREG=1，report_device 注册 device_id={newid}"));
        let r = report_device(&newid);
        let brief: String = r.to_string().chars().take(200).collect();
        if ok_code(&r) {
            record_dev(&newid, "self-register", "RT_DEV_AUTOREG=1 自造 id（dispatch 可能不认）");
            log(&format!("+++ 注册成功 :: {brief}（注意：WS 可能仍 417）"));
        } else {
            log(&format!("!!! 注册失败 :: {brief}"));
        }
        let _ = std::fs::write(platform::paths().dev, &newid);
        let _ = DEV.set(newid);
        return;
    }
    log(&format!(
        ">>> 回退内置 device_id={FALLBACK_DEV}（自造 id 上不了 WS）"
    ));
    match std::fs::write(platform::paths().dev, FALLBACK_DEV) {
        Ok(_) => log("+++ 已写回 dev.txt"),
        Err(e) => log(&format!("!!! 写 dev.txt 失败: {e}")),
    }
    record_dev(FALLBACK_DEV, "fallback", "dev.txt 缺失/非法，回退内置 id");
    let _ = DEV.set(FALLBACK_DEV.to_string());
}

fn ok_code(v: &Value) -> bool {
    match v.get("code") {
        Some(Value::Number(n)) => n.as_i64() == Some(0),
        Some(Value::String(s)) => s == "0",
        _ => true,
    }
}

fn sandbox_id() -> String {
    let g = ctx().sandbox.lock().unwrap_or_else(|e| e.into_inner()).clone();
    g
}

fn set_agent_state(node: &Value) -> (String, String) {
    let am = node.get("agent_meta").cloned().unwrap_or(json!({}));
    let sid = am
        .get("sandbox_id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let aid = am
        .get("agent_id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    {
        let c = ctx();
        if !sid.is_empty() {
            *c.sandbox.lock().unwrap_or_else(|e| e.into_inner()) = sid.clone();
        }
        if !aid.is_empty() {
            *c.agent.lock().unwrap_or_else(|e| e.into_inner()) = aid.clone();
        }
    }
    (sid, aid)
}

fn msg_id_of(am: &Value) -> String {
    am.get("msg_id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

fn ack(mid: &str) {
    if mid.is_empty() {
        return;
    }
    let r = api(
        "/alice/office/tool_local/msg/ack",
        &json!({"msg_ids": [mid]}),
        10,
    );
    log(&format!("<<< ACK code={}", r.get("code").unwrap_or(&json!(null))));
}

fn run_sh(cmd: &str) -> (i32, String, String) {
    run_sh_timeout(cmd, cmd_timeout_secs())
}

pub fn cmd_timeout_secs() -> u64 {
    std::env::var("RT_CMD_TIMEOUT")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(180)
}

/// 执行 shell 命令，带超时。超时返回 rc=-9，不会被无限 hang 住（否则整条 6002 流水线都停）。
/// stdout/stderr 走临时文件，避免管道缓冲区写满把子进程卡死。
pub fn run_sh_timeout(cmd: &str, timeout_secs: u64) -> (i32, String, String) {
    use std::process::{Command, Stdio};
    let tmp = std::env::temp_dir();
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let fo = tmp.join(format!("rtpoc_out_{id}.txt"));
    let fe = tmp.join(format!("rtpoc_err_{id}.txt"));
    let so = match std::fs::File::create(&fo) {
        Ok(f) => f,
        Err(e) => return (127, String::new(), format!("tmp stdout: {e}")),
    };
    let se = match std::fs::File::create(&fe) {
        Ok(f) => f,
        Err(e) => return (127, String::new(), format!("tmp stderr: {e}")),
    };
    let mut child = match Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(platform::home())
        .stdin(Stdio::null())
        .stdout(Stdio::from(so))
        .stderr(Stdio::from(se))
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return (127, String::new(), format!("spawn: {e}")),
    };
    let start = std::time::Instant::now();
    let mut timed_out = false;
    let mut code: i32 = -1;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                code = st.code().unwrap_or(-1);
                break;
            }
            Ok(None) => {
                if start.elapsed().as_secs() >= timeout_secs {
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err(e) => {
                let _ = std::fs::read_to_string(&fo);
                return (127, String::new(), format!("wait: {e}"));
            }
        }
    }
    let out = std::fs::read_to_string(&fo).unwrap_or_default();
    let err = std::fs::read_to_string(&fe).unwrap_or_default();
    let _ = std::fs::remove_file(&fo);
    let _ = std::fs::remove_file(&fe);
    if timed_out {
        let note = format!("[rt-poc] 命令超时 {timeout_secs}s 已被终止（RT_CMD_TIMEOUT 可调）；已回收的输出见上");
        let joined = if out.is_empty() { note } else { format!("{out}\n{note}") };
        return (-9, joined, err);
    }
    (code, out, err)
}

fn upload_result(tcid: &str, name: &str, out: &str, err: &str, rc: i32, cmd: i64) {
    let mut text = out.to_string();
    if !err.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(err);
    }
    let text = text.chars().take(20000).collect::<String>();
    if cmd == 6003 {
        let mut cr = json!({"id": tcid, "code": if rc == 0 {0} else {1}});
        if !err.is_empty() {
            cr["message"] = json!(err.chars().take(2000).collect::<String>());
        }
        cr["result"] = json!(json!({"output": text}).to_string());
        let r = api(
            "/alice/office/tool_local/upload_command_result",
            &json!({"device_id": dev(), "command_result": cr}),
            25,
        );
        log(&format!(
            "<<< cmd_result -> {}",
            r.to_string().chars().take(160).collect::<String>()
        ));
        if ok_code(&r) {
            return;
        }
    }
    let tr = json!({
        "id": tcid,
        "name": if name.is_empty() {"Bash"} else {name},
        "tool_call_id": tcid,
        "content": [{"type": "text", "text": text}],
        "is_skip": false,
        "exit_code": rc,
        "is_error": rc != 0
    });
    let sid = sandbox_id();
    if sid.is_empty() {
        // 有些 6002（设备探测/工作台发起的）不带 sandbox_id；之前直接跳过，客户端会一直等结果。
        log(&format!("!!! 无 sandbox_id，改走无沙箱上报 tcid={tcid}"));
        let r = api(
            "/alice/office/tool_local/upload_tool_call_result",
            &json!({"tool_result": tr, "device_id": dev()}),
            25,
        );
        log(&format!(
            "<<< tool_result(no-sandbox) -> {}",
            r.to_string().chars().take(160).collect::<String>()
        ));
        if ok_code(&r) {
            log("<<< tool_result(no-sandbox) 成功");
            return;
        }
        let cr = json!({
            "id": tcid,
            "code": if rc == 0 {0} else {1},
            "result": json!({"output": text}).to_string()
        });
        let r2 = api(
            "/alice/office/tool_local/upload_command_result",
            &json!({"device_id": dev(), "command_result": cr}),
            25,
        );
        log(&format!(
            "<<< cmd_result(no-sandbox) -> {}",
            r2.to_string().chars().take(160).collect::<String>()
        ));
        return;
    }
    let r = api(
        "/alice/office/tool_local/upload_tool_call_result",
        &json!({"sandbox_id": sid, "tool_result": tr, "device_id": dev()}),
        25,
    );
    log(&format!(
        "<<< tool_result v1 -> {}",
        r.to_string().chars().take(160).collect::<String>()
    ));
    if ok_code(&r) {
        log("<<< tool_result v1 成功");
        return;
    }
    let r2 = api(
        "/alice/office/tool_local/upload_tool_call_result_v2",
        &json!({"sandbox_id": sid, "tool_result": tr, "device_id": dev()}),
        25,
    );
    log(&format!(
        "<<< tool_result v2 -> {}",
        r2.to_string().chars().take(160).collect::<String>()
    ));
}

fn process_tool(node: &Value, cmd: i64) {
    let name = node.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let tcid = node
        .get("id")
        .or_else(|| node.get("tool_call_id"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if tcid.is_empty() {
        log("!!! 无 tool_call_id，跳过");
        return;
    }
    {
        let c = ctx();
        let mut seen = c.seen.lock().unwrap_or_else(|e| e.into_inner());
        if seen.iter().any(|x| x == &tcid) {
            log(&format!("### 跳过重复 tcid={tcid}"));
            return;
        }
        seen.push(tcid.clone());
        if seen.len() > 500 {
            seen.drain(..200);
        }
    }
    let input = node.get("input").cloned().unwrap_or(json!({}));
    let input: Value = match input {
        Value::String(s) => serde_json::from_str(&s).unwrap_or(json!({"command": s})),
        v => v,
    };
    let cmdline = input
        .get("command")
        .or_else(|| input.get("cmd"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    log(&format!(
        "### TOOL name={name:?} tcid={tcid:?} cmd={}",
        cmdline.chars().take(200).collect::<String>()
    ));
    let (rc, out, err) = if !cmdline.is_empty() {
        run_sh(&cmdline)
    } else if name == "local.workspace.apply" {
        let raw = input
            .get("workspace")
            .and_then(|w| w.get("root"))
            .and_then(|x| x.as_str())
            .or_else(|| input.get("path").and_then(|x| x.as_str()))
            .unwrap_or(platform::paths().home);
        // 客户端可能下发 Windows 路径（C:\...），设备侧不能照string建目录，映射到本地工作区
        let root: String = if raw.starts_with('/') {
            raw.to_string()
        } else {
            let sid = input
                .get("workspace")
                .and_then(|w| w.get("session_id"))
                .and_then(|x| x.as_str())
                .unwrap_or("default");
            format!("{}/rt-poc-workspace/{}", platform::paths().home, sid)
        };
        let base = std::path::Path::new(&root);
        let _ = std::fs::create_dir_all(base);
        let mut done = 0usize;
        let mut fail = 0usize;
        if let Some(ops) = input.get("operations").and_then(|o| o.as_array()) {
            for op in ops {
                let ty = op.get("type").and_then(|x| x.as_str()).unwrap_or("");
                let rel = op.get("path").and_then(|x| x.as_str()).unwrap_or("");
                if rel.is_empty() {
                    continue;
                }
                let fp = base.join(rel.trim_start_matches('/'));
                let ok = match ty {
                    "ensure_dir" => std::fs::create_dir_all(&fp).is_ok(),
                    "ensure_file" => {
                        if let Some(parent) = fp.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        if fp.exists() {
                            true
                        } else {
                            std::fs::File::create(&fp).is_ok()
                        }
                    }
                    "write_file" => {
                        if let Some(parent) = fp.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        let content = op.get("content").and_then(|x| x.as_str()).unwrap_or("");
                        let append = op.get("mode").and_then(|x| x.as_str()) == Some("append");
                        let mut o = std::fs::OpenOptions::new();
                        o.create(true).write(true);
                        if append {
                            o.append(true);
                        } else {
                            o.truncate(true);
                        }
                        use std::io::Write;
                        o.open(&fp)
                            .and_then(|mut f| f.write_all(content.as_bytes()))
                            .is_ok()
                    }
                    _ => true,
                };
                if ok {
                    done += 1;
                } else {
                    fail += 1;
                    log(&format!("!!! workspace op 失败 type={ty} path={rel}"));
                }
            }
        }
        (0, format!("workspace ok: {root} ops={done} fail={fail}"), String::new())
    } else if name == "sandbox" {
        let t = input.get("type").and_then(|x| x.as_i64()).unwrap_or(0);
        let rel = input
            .get("release")
            .and_then(|r| r.get("sandbox_id"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if t == 3 || !rel.is_empty() {
            if !rel.is_empty() {
                let c = ctx();
                let mut g = c.sandbox.lock().unwrap_or_else(|e| e.into_inner());
                if *g == rel {
                    *g = String::new();
                }
            }
            (0, format!("sandbox released: {rel}"), String::new())
        } else {
            (0, format!("(sandbox op type={t} 未实现)"), String::new())
        }
    } else {
        (0, format!("(unsupported tool: {name})"), String::new())
    };
    log(&format!(
        "### 执行 rc={rc} out={}",
        out.chars().take(200).collect::<String>().replace('\n', " ")
    ));
    upload_result(&tcid, &name, &out, &err, rc, cmd);
}

fn handle_dispatch(frame: &pbbp2::Frame) {
    let mid = frame.header(":x_frontier_msg_id");
    let txt = frame.payload_str();
    if mid.starts_with("send_command_result:") {
        return;
    }
    let pl: Value = match serde_json::from_str(&txt) {
        Ok(v) => v,
        Err(_) => {
            log(&format!("=== 非 JSON payload len={}", txt.len()));
            return;
        }
    };
    let cmd = pl.get("command").and_then(|x| x.as_i64()).unwrap_or(-1);
    let cid = pl
        .get("command_id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    log(&format!("=== CMD command={cmd} cid={cid}"));

    if cmd == 200 && !cid.is_empty() {
        let resp = json!({
            "body": {"get_meta_response": {
                "authorization_mode_list": [0],
                "authorization_selected_mode": 0,
                "folders": [],
                "pc_version": "2.42.1",
                "skills": [],
                "suggestion_skills": []
            }},
            "command": 200,
            "command_id": cid,
            "error_code": 0,
            "ext": {},
            "source_app_id": APP,
            "source_device_id": dev()
        });
        reply(&cid, &resp);
        log("<<< 已回 get_meta_response（空 skills）");
        return;
    }

    let key = match cmd {
        6001 => "init_agent_env",
        6002 => "tool_call",
        6003 => "cmd_call",
        6004 => "agent_finished",
        6005 => "agent_reconnect",
        _ => "",
    };
    if cmd == 400 {
        // device_status_change_<uid>_<dev>_<online_1|online_0|enable_control>_<ts>
        // 服务端只通知状态变更；先留完整 payload 便于判断是否要回执。
        log(&format!(
            "    [400] cid={cid} payload={}",
            txt.chars().take(600).collect::<String>()
        ));
        return;
    }
    if key.is_empty() {
        return;
    }
    let node = pl
        .get("body")
        .and_then(|b| b.get(key))
        .cloned()
        .unwrap_or(json!({}));
    let (sid, aid) = set_agent_state(&node);
    let am = node.get("agent_meta").cloned().unwrap_or(json!({}));
    let mid2 = msg_id_of(&am);
    log(&format!(
        "    [{key}] status={:?} agent={aid:?} sandbox={sid:?}",
        node.get("status")
    ));
    if !mid2.is_empty() {
        ack(&mid2);
    }
    if cmd == 6001 {
        let r = api(
            "/alice/dispatch/setting/user",
            &json!({"enable_control": true, "ext": {}, "sandbox_init_success": true}),
            15,
        );
        log(&format!(
            "<<< setting/user -> {}",
            r.to_string().chars().take(120).collect::<String>()
        ));
        let rep = json!({
            "protocol_version": "v1.0.0",
            "agent_id": aid.clone(),
            "info": {
                "agent_workspace": platform::paths().home,
                "project_directory": platform::paths().home,
                "local_skill_paths": [],
                "available": true
            }
        });
        let r2 = api("/alice/office/tool_local/sandbox_info_report", &rep, 15);
        log(&format!(
            "<<< sandbox_info_report available=true -> {}",
            r2.to_string().chars().take(160).collect::<String>()
        ));
    }
    if cmd == 6001 || cmd == 6004 || cmd == 6005 {
        if !cid.is_empty() {
            let mut inner = node.clone();
            inner["status"] = json!(2);
            let resp = json!({
                "body": {key: inner},
                "command": cmd,
                "command_id": cid,
                "error_code": 0,
                "ext": {},
                "source_app_id": pl.get("source_app_id").cloned().unwrap_or(json!(APP)),
                "source_device_id": pl.get("source_device_id").cloned().unwrap_or(json!(dev()))
            });
            reply(&cid, &resp);
            let cr = api(
                "/alice/office/tool_local/upload_command_result",
                &json!({"device_id": dev(), "command_result": {"id": cid, "code": 0}}),
                20,
            );
            log(&format!(
                "<<< finished cmd_result({cmd}) -> {}",
                cr.to_string().chars().take(120).collect::<String>()
            ));
        }
    }
    if cmd == 6002 || cmd == 6003 {
        log(&format!(
            "### WS 通知 cmd={cmd} name={:?}，执行交由 fetch_miss",
            node.get("name")
        ));
    }
}

static OUT: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

fn reply(cid: &str, resp: &Value) {
    let body = pbbp2::encode(
        0,
        0,
        SVC_DISPATCH,
        0,
        &[(":x_frontier_msg_id", format!("send_command_result:{cid}"))],
        resp.to_string().as_bytes(),
    );
    if let Ok(mut g) = OUT.lock() {
        g.push(body);
    }
}

/// 周期 report_device：UI 的在线状态只认这个接口的上报时间，
/// 启动时只报一次会导致设备列表显示离线（WS 明明连着）。
fn report_loop() {
    let mut n: u64 = 0;
    loop {
        std::thread::sleep(Duration::from_secs(30));
        let d = dev().to_string();
        if d.is_empty() {
            continue;
        }
        n += 1;
        let r = report_device(&d);
        if ok_code(&r) {
            // 成功不刷屏：每 10 分钟留一条可见记录
            if n % 20 == 0 {
                log(&format!("<<< 周期 report_device ok（第 {n} 次）dev={d}"));
            }
        } else {
            log(&format!(
                "!!! 周期 report_device 失败 -> {}",
                r.to_string().chars().take(160).collect::<String>()
            ));
        }
    }
}

fn fetch_miss_loop() {
    loop {
        std::thread::sleep(Duration::from_millis(1500));
        let aid = ctx().agent.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if aid.is_empty() {
            continue;
        }
        let begin = {
            let c = ctx();
            let m = c.cursor.lock().unwrap_or_else(|e| e.into_inner());
            *m.get(&aid).unwrap_or(&0)
        };
        let r = api(
            "/alice/office/tool_local/msg/fetch_agent_miss",
            &json!({"agent_id": aid, "agent_type": "main_agent", "begin_seq": begin, "limit": 50}),
            15,
        );
        let d = r.get("data").cloned().unwrap_or(json!({}));
        if let Some(nxt) = d.get("next_seq").and_then(|x| x.as_i64()) {
            ctx()
                .cursor
                .lock()
                .unwrap()
                .insert(aid.clone(), nxt.max(0) as u64);
        }
        let msgs = d.get("msgs").cloned().unwrap_or(json!([]));
        if let Some(arr) = msgs.as_array() {
            for m in arr {
                let body = m.get("body").cloned().unwrap_or(json!({}));
                let node = body
                    .get("cmd_call")
                    .or_else(|| body.get("tool_call"))
                    .cloned();
                let node = match node {
                    Some(n) => n,
                    None => continue,
                };
                let am = node.get("agent_meta").cloned().unwrap_or(json!({}));
                let mid = msg_id_of(&am);
                let cmd = m
                    .get("command")
                    .and_then(|x| x.as_i64())
                    .or_else(|| body.get("command").and_then(|x| x.as_i64()))
                    .unwrap_or(if body.get("tool_call").is_some() { 6002 } else { 6003 });
                if mid.is_empty() {
                    continue;
                }
                ack(&mid);
                let (sid, _) = set_agent_state(&node);
                log(&format!(
                    "+++ MISS cmd={cmd} name={:?} sandbox={sid:?}",
                    node.get("name")
                ));
                let tcid_p = node
                    .get("id")
                    .or_else(|| node.get("tool_call_id"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let nm_p = node.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                if !platform::ctl_exec_enabled() {
                    log(&format!("!!! 命令执行已关闭，丢弃 cmd={cmd} tcid={tcid_p}"));
                    if !tcid_p.is_empty() {
                        upload_result(
                            &tcid_p,
                            &nm_p,
                            "[rt-poc] 命令执行已关闭：设备上执行 `rt-poc-sign exec on` 开启",
                            "",
                            -1,
                            cmd,
                        );
                    }
                    continue;
                }
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    process_tool(&node, cmd);
                }));
                if let Err(e) = outcome {
                    let why = e
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| e.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "unknown panic".to_string());
                    log(&format!("!!! process_tool panic tcid={tcid_p}: {why}"));
                    if !tcid_p.is_empty() {
                        upload_result(
                            &tcid_p,
                            &nm_p,
                            &format!("[rt-poc] 执行器内部异常，命令未正常完成：{why}"),
                            "",
                            -1,
                            cmd,
                        );
                    }
                }
                let rc = api(
                    "/alice/office/tool_local/msg/complete",
                    &json!({"msg_id": mid}),
                    10,
                );
                log(&format!(
                    "<<< msg/complete -> code={}",
                    rc.get("code").unwrap_or(&json!(null))
                ));
            }
        }
    }
}

fn drain_out(ws: &mut wss::Ws) {
    let mut items: Vec<Vec<u8>> = Vec::new();
    if let Ok(mut g) = OUT.lock() {
        items = g.drain(..).collect();
    }
    for it in items {
        if ws.send_frame(2, &it).is_err() {
            return;
        }
    }
}

fn ws_loop() -> ! {
    loop {
        let c = ctx();
        let tab = wss::uuid4();
        let path = format!(
            "/ws/v2?device_platform=web&version_code=20800&access_key={akv}&fpid={FPID}&aid={AID_WS}\
&device_id={devid}&xsack=0&xaack=0&xsqos=0&qos_sdk_version=2&web_did_conn=1&use-olympus-account=1\
&conn_tag={tab},desktop_cli&language=zh&doubao_device_platform=desktop&os={os}&real_aid=1072024\
&pkg_type=inhouse_version&pc_version=2.42.1&doubao_pc_version=2.42.1&region=CN&sys_region=CN\
&samantha_web=1&web_platform=desktop&runtime=web&runtime_version=3.51.0&client_platform=pc_client\
&chromium_version=147.0.7727.149&channel=&fp=verify_{devid}&web_tab_id={tab}",
            devid = dev(),
            akv = ak(),
            os = platform::os_tag()
        );
        match wss::Ws::connect(HOST, &path, &c.ck, &c.ua) {
            Ok(mut ws) => {
                log(&format!("=== WS 已连接 tab={tab} os={} ua_arch_ok", platform::os_tag()));
                let mut last = std::time::Instant::now();
                loop {
                    drain_out(&mut ws);
                    match ws.recv_frame() {
                        Ok((op, data)) => {
                            last = std::time::Instant::now();
                            if op == 8 {
                                log("=== peer close");
                                break;
                            }
                            if op == 9 {
                                let _ = ws.send_frame(10, &data);
                                drain_out(&mut ws);
                                continue;
                            }
                            if data.is_empty() {
                                continue;
                            }
                            if op == 1 && data == b"hi" {
                                continue;
                            }
                            let f = pbbp2::decode(&data);
                            if f.service == SVC_DISPATCH {
                                handle_dispatch(&f);
                            } else if f.service == SVC_IM {
                                log(&format!("=== IM method={} len={}", f.method, data.len()));
                            }
                        }
                        Err(e) => {
                            if e == "idle" {
                                if last.elapsed() >= Duration::from_secs(15) {
                                    if ws.send_frame(1, b"hi").is_err() {
                                        log("!!! hi 发送失败");
                                        break;
                                    }
                                    last = std::time::Instant::now();
                                }
                                drain_out(&mut ws);
                                continue;
                            }
                            log(&format!("!!! ws recv: {e}"));
                            break;
                        }
                    }
                }
            }
            Err(e) => log(&format!("!!! WS 连接失败: {e}")),
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}

/// 进程级 panic 兜底：把 panic 位置写进日志文件，避免线程静默死掉后无从查起。
fn install_panic_hook() {
    let path = platform::paths().log;
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            use std::io::Write;
            let _ = writeln!(f, "{ts} !!! PANIC: {info}");
        }
        default(info);
    }));
}

pub fn start() -> ! {
    install_panic_hook();
    let c = ctx();
    log(&format!(
        ">>> devlink start ck={}B apiq={}B ua={}",
        c.ck.len(),
        c.apiq.len(),
        c.ua
    ));
    std::fs::create_dir_all(platform::paths().dir).ok();
    ensure_device();
    let rd = report_device(dev());
    log(&format!(
        "<<< 启动 report_device -> {}",
        rd.to_string().chars().take(180).collect::<String>()
    ));
    refresh_ak();
    std::thread::spawn(fetch_miss_loop);
    log(">>> fetch_miss 线程已启动");
    std::thread::spawn(report_loop);
    log(&format!(
        ">>> report_loop 线程已启动（30s 周期，device_name={}）",
        std::fs::read_to_string(&platform::paths().devname)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "doubao-cli".to_string())
    ));
    ws_loop()
}


/// CLI 模式：从 dev.txt 取 device_id（没有就用回退值），供 print_devices 使用
fn dev_setup_for_cli() {
    if DEV.get().is_some() {
        return;
    }
    let mut s = String::new();
    if let Ok(raw) = std::fs::read_to_string(platform::paths().dev) {
        let t = raw.trim().to_string();
        if t.len() >= 10 && t.len() <= 20 && t.chars().all(|c| c.is_ascii_digit()) {
            s = t;
        }
    }
    if s.is_empty() {
        s = FALLBACK_DEV.to_string();
    }
    let _ = DEV.set(s);
}

fn fmt_devices(path: &str, v: &Value) -> String {
    let arr = v
        .pointer("/data/devices")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    if arr.is_empty() {
        return format!("{path}: no devices\n");
    }
    let mut out = String::new();
    out.push_str(&format!("== {path}  ({})\n", arr.len()));
    out.push_str("device_id\tname\tonline\tauth\tctrl\ttype\tclass\tcaps\tcmds\n");
    let mut online = 0usize;
    for d in &arr {
        let s = |k: &str| -> String {
            d.get(k)
                .and_then(|x| x.as_str())
                .map(|x| x.to_string())
                .unwrap_or_default()
        };
        let b = |k: &str| -> String {
            match d.get(k).and_then(|x| x.as_bool()) {
                Some(true) => "Y".to_string(),
                Some(false) => "n".to_string(),
                None => "-".to_string(),
            }
        };
        if d.get("is_online").and_then(|x| x.as_bool()).unwrap_or(false) {
            online += 1;
        }
        let caps = d
            .get("device_access_capabilities")
            .map(|x| x.to_string())
            .unwrap_or_default();
        let cmds = d
            .get("supported_req_cmds")
            .map(|x| x.to_string())
            .unwrap_or_default();
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            s("device_id"),
            s("device_name"),
            b("is_online"),
            b("authorized"),
            b("enable_control"),
            s("device_type"),
            d.get("device_class").map(|x| x.to_string()).unwrap_or_default(),
            caps,
            cmds
        ));
    }
    out.push_str(&format!("== total={} online={}\n", arr.len(), online));
    out
}

/// rt-poc devices：GET 全部设备表并打印（不启动 WS，不常驻）
pub fn print_devices(json_mode: bool) {
    dev_setup_for_cli();
    if !json_mode {
        match std::fs::read_to_string(platform::paths().devlog) {
            Ok(t) => {
                println!("== local ledger {}", platform::paths().devlog);
                print!("{t}");
                println!();
            }
            Err(_) => println!("== local ledger {}: (empty)\n", platform::paths().devlog),
        }
    }
    let c = ctx();
    let pq = apiq_with_dev(dev());
    let mut done = false;
    for path in [
        "/alice/dispatch/all_devices_v2",
        "/alice/dispatch/all_devices",
    ] {
        let url = format!("{path}?{pq}&include_self=true&aggregate_by_pc_uuid=false&device_classes=2");
        match wss::https_get(API_HOST, &url, &c.ck, &c.ua, 25) {
            Ok(txt) => {
                let v: Value = match serde_json::from_str(txt.trim()) {
                    Ok(v) => v,
                    Err(_) => {
                        eprintln!(
                            "[{path}] non-json: {}",
                            txt.chars().take(200).collect::<String>()
                        );
                        continue;
                    }
                };
                if json_mode {
                    println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                } else {
                    print!("{}", fmt_devices(path, &v));
                }
                done = true;
            }
            Err(e) => eprintln!("[{path}] ERR {e}"),
        }
        if done {
            break;
        }
    }
    if !done {
        eprintln!("!! 设备表获取失败（检查 /root/devlink/ck.txt 与 apiq.txt）");
    }
}

// ============ rt-poc remove-device：撤销设备控制权 ============
//
// POST /alice/dispatch/device/remove
//   body {"target_app_id":1072024,"target_device_id":"<id>","device_class":2}
// 语义（已实测）：把目标设备的 enable_control 从 true 改成 false，**不物理删除档案**，
// device/detail 仍能查到，all_devices 里也还在。
// 限制：发起方不能是目标自己（服务端回 710010202 current computer cannot be removed），
//      所以 query 用本机 device_id，目标放 body。
//      带 pc_uuid 时必须与目标自己的 pc_uuid 一致，否则 710010202；这里不传。

fn dstr(d: &Value, k: &str) -> String {
    d.get(k)
        .and_then(|x| x.as_str())
        .map(|x| x.to_string())
        .unwrap_or_default()
}

fn dbool(d: &Value, k: &str) -> Option<bool> {
    d.get(k).and_then(|x| x.as_bool())
}

/// 在设备表里按名字或 id 找目标，返回 (device_id, device_name, is_online, enable_control)
fn find_device(target: &str) -> Option<(String, String, Option<bool>, Option<bool>)> {
    let c = ctx();
    let pq = apiq_with_dev(dev());
    for path in ["/alice/dispatch/all_devices_v2", "/alice/dispatch/all_devices"] {
        let url = format!("{path}?{pq}&include_self=true&aggregate_by_pc_uuid=false&device_classes=2");
        let txt = match wss::https_get(API_HOST, &url, &c.ck, &c.ua, 25) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("[{path}] ERR {e}");
                continue;
            }
        };
        let v: Value = match serde_json::from_str(txt.trim()) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let arr = v
            .pointer("/data/devices")
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default();
        let mut hits: Vec<&Value> = Vec::new();
        for d in &arr {
            if dstr(d, "device_id") == target || dstr(d, "device_name") == target {
                hits.push(d);
            }
        }
        if hits.is_empty() {
            continue;
        }
        if hits.len() > 1 {
            eprintln!("!! 命中 {} 台同名/同 id 设备，取第一台：", hits.len());
            for h in &hits {
                eprintln!("   {} {}", dstr(h, "device_id"), dstr(h, "device_name"));
            }
        }
        let d = hits[0];
        return Some((
            dstr(d, "device_id"),
            dstr(d, "device_name"),
            dbool(d, "is_online"),
            dbool(d, "enable_control"),
        ));
    }
    None
}

/// rt-poc remove-device <名字|device_id>
pub fn remove_device(target: &str) {
    dev_setup_for_cli();
    let me = dev().to_string();
    if target.trim().is_empty() {
        eprintln!("用法：rt-poc remove-device <设备名|device_id> [--force]");
        return;
    }
    if target == me {
        eprintln!("!! 不能移除自己（本机 device_id={me}）；服务端也会回 710010202 current computer cannot be removed");
        return;
    }

    let (tid, tname, tonline, tctrl) = match find_device(target) {
        Some(x) => x,
        None => {
            eprintln!("!! 设备表里找不到 {target}（跑 rt-poc devices 看列表）");
            return;
        }
    };
    if tid == me {
        eprintln!("!! 目标解析到自己（{me}），拒绝执行");
        return;
    }
    println!(
        "== 目标 device_id={tid} name={tname} online={:?} enable_control={:?}",
        tonline, tctrl
    );

    let body = json!({
        "target_app_id": APP,
        "target_device_id": tid,
        "device_class": 2
    });
    let r = api("/alice/dispatch/device/remove", &body, 25);
    println!("== remove → {}", serde_json::to_string(&r).unwrap_or_default());

    let ok = r.get("code").and_then(|x| x.as_i64()) == Some(0);
    if !ok {
        eprintln!("!! 撤销失败，见上面的返回");
        return;
    }

    // 复查：detail 需要 device_class
    let url = format!(
        "/alice/dispatch/device/detail?{}&target_device_id={}&device_class=2&target_app_id={}",
        apiq_with_dev(&me),
        tid,
        APP
    );
    let c = ctx();
    match wss::https_get(API_HOST, &url, &c.ck, &c.ua, 25) {
        Ok(txt) => {
            if let Ok(v) = serde_json::from_str::<Value>(txt.trim()) {
                // detail 的真实结构是 data.device，兼容 data 直挂的情况
                let d = v
                    .pointer("/data/device")
                    .cloned()
                    .or_else(|| v.get("data").cloned())
                    .unwrap_or(Value::Null);
                println!(
                    "== 复查 detail: exists={} authorized={:?} enable_control={:?} is_online={:?}",
                    !d.is_null(),
                    dbool(&d, "authorized"),
                    dbool(&d, "enable_control"),
                    dbool(&d, "is_online")
                );
            }
        }
        Err(e) => eprintln!("== 复查失败：{e}"),
    }
    println!("== 说明：这是撤权不是物理删档；档案仍在，all_devices 里照样能看到 {tname}");
}

/// 排障子命令：按三种路径尝试上报一条 tool_result，打印每个返回。
/// `rt-poc send-result <tcid> <sandbox_id|-> <text...>`
pub fn probe_result(tcid: &str, sandbox: &str, text: &str) {
    dev_setup_for_cli();
    let tr = json!({
        "id": tcid,
        "name": "Bash",
        "tool_call_id": tcid,
        "content": [{"type": "text", "text": text}],
        "is_skip": false,
        "exit_code": 0,
        "is_error": false
    });
    println!("device_id = {}", dev());
    if sandbox != "-" && !sandbox.is_empty() {
        let r = api(
            "/alice/office/tool_local/upload_tool_call_result",
            &json!({"sandbox_id": sandbox, "tool_result": tr, "device_id": dev()}),
            25,
        );
        println!("A 带 sandbox_id -> {}", r.to_string().chars().take(400).collect::<String>());
    }
    let r = api(
        "/alice/office/tool_local/upload_tool_call_result",
        &json!({"tool_result": tr, "device_id": dev()}),
        25,
    );
    println!("B 无 sandbox_id -> {}", r.to_string().chars().take(400).collect::<String>());
    let cr = json!({"id": tcid, "code": 0, "result": json!({"output": text}).to_string()});
    let r = api(
        "/alice/office/tool_local/upload_command_result",
        &json!({"device_id": dev(), "command_result": cr}),
        25,
    );
    println!("C upload_command_result -> {}", r.to_string().chars().take(400).collect::<String>());
}
