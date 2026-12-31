// devlink.rs: 复刻 doubao-cli 设备侧本地循环（WS 在线 + 6002/6003 执行 + 结果上报）
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::pbbp2;
use crate::platform;
use crate::svc;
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

/// 组装握手/上报 query：`device_id`、`fp` 按当前设备身份替换；
/// `os` / `os_version` / `os_arch` 一律用运行机真实值覆盖（apiq.txt 里可能是别的机器抄来的），
/// 模板缺这几项时补在末尾，保证 query 与 `report_device` 报的口径一致。
fn apiq_with_dev(d: &str) -> String {
    let q = &ctx().apiq;
    let os_tag = platform::os_tag();
    let os_ver = platform::os_info().1;
    let os_ver = if os_ver.is_empty() { "unknown".to_string() } else { os_ver };
    let arch = platform::arch_tag();
    let mut out: Vec<String> = Vec::new();
    let (mut has_os, mut has_ver, mut has_arch) = (false, false, false);
    for part in q.split('&') {
        if part.is_empty() {
            continue;
        }
        if part.starts_with("device_id=") {
            out.push(format!("device_id={d}"));
        } else if part.starts_with("fp=verify_") {
            out.push(format!("fp=verify_{d}"));
        } else if part.starts_with("os_version=") {
            out.push(format!("os_version={os_ver}"));
            has_ver = true;
        } else if part.starts_with("os_arch=") {
            out.push(format!("os_arch={arch}"));
            has_arch = true;
        } else if part.starts_with("os=") {
            out.push(format!("os={os_tag}"));
            has_os = true;
        } else {
            out.push(part.to_string());
        }
    }
    if !has_os {
        out.push(format!("os={os_tag}"));
    }
    if !has_ver {
        out.push(format!("os_version={os_ver}"));
    }
    if !has_arch {
        out.push(format!("os_arch={arch}"));
    }
    let joined = out.join("&");
    if std::env::var("RT_DEBUG_QUERY").ok().as_deref() == Some("1") {
        log(&format!("=== query {joined}"));
    }
    joined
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
    // 没有 dev.txt 时的兜底。正常路径是 `--install` 先把 id 落盘再启动。
    // 自造 id 本身是能上线的（report_device code 0 → launch 换 ak，.53 / Windows 都这么跑的）；
    // 历史现象里的 417 来自 ck 失效或 apiq 的 fp 与 id 不配套，不是「新档案网关不认」。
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
            log(&format!("+++ 已建档案 :: {brief}"));
        } else {
            log(&format!("!!! 注册失败 :: {brief}"));
        }
        let _ = std::fs::write(platform::paths().dev, &newid);
        let _ = DEV.set(newid);
        return;
    }
    log(&format!(
        ">>> 没有可用 device_id（回退内置 {FALLBACK_DEV}）；先跑一次 --install 落身份"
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

pub fn upload_result(tcid: &str, name: &str, out: &str, err: &str, rc: i32, cmd: i64) {
    let mut text = out.to_string();
    if !err.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(err);
    }
    let (text, imgs) = split_imgs(&text);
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
        "content": content_of(&text, &imgs),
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

// ================= Read / Grep：补官方 CLI 的本地文件工具 =================
// 输出受 upload_result 的 20000 字符上限约束，这里按 ~17000 字符自截断并显式标注，
// 不做"悄悄截一半"——让模型能看出还有多少没读。
// 参数名按官方口径（file_path / offset / limit；pattern / path / glob / output_mode / -A -B -C -i），
// 同时兼容 camelCase 与常见别名，字段缺失走安全默认。

fn arg_str(input: &Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(s) = input.get(*k).and_then(|x| x.as_str()) {
            let t = s.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    String::new()
}

fn arg_num(input: &Value, keys: &[&str]) -> Option<i64> {
    for k in keys {
        if let Some(v) = input.get(*k) {
            if let Some(n) = v.as_i64() {
                return Some(n);
            }
            if let Some(f) = v.as_f64() {
                return Some(f as i64);
            }
            if let Some(s) = v.as_str() {
                if let Ok(n) = s.trim().parse::<i64>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn arg_bool(input: &Value, keys: &[&str]) -> bool {
    for k in keys {
        if let Some(v) = input.get(*k) {
            if let Some(b) = v.as_bool() {
                return b;
            }
            if let Some(n) = v.as_i64() {
                return n != 0;
            }
            if let Some(s) = v.as_str() {
                return matches!(s.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on");
            }
        }
    }
    false
}

fn resolve_path(p: &str) -> std::path::PathBuf {
    let pb = std::path::PathBuf::from(p);
    if pb.is_absolute() {
        pb
    } else {
        platform::home().join(pb)
    }
}

fn api_base() -> Result<String, String> {
    let listen = std::env::var("RT_LISTEN").unwrap_or_else(|_| "127.0.0.1:8399".to_string());
    if listen.trim().is_empty() || listen == "off" || listen == "0" {
        return Err("本机 HTTP API 未开启（RT_LISTEN=off）".to_string());
    }
    Ok(listen)
}

fn api_json(pathname: &str, body: &str, timeout_s: u64) -> Result<Value, String> {
    let base = api_base()?;
    let url = format!("http://{base}{pathname}");
    let out = std::process::Command::new("curl")
        .arg("-s")
        .arg("-m")
        .arg(timeout_s.to_string())
        .arg("-X")
        .arg("POST")
        .arg("-H")
        .arg("Content-Type: application/json")
        .arg("--data-binary")
        .arg(body)
        .arg(&url)
        .output()
        .map_err(|e| format!("curl 起不来: {e}"))?;
    let t = String::from_utf8_lossy(&out.stdout).to_string();
    serde_json::from_str::<Value>(&t)
        .map_err(|e| format!("解析失败 {e}: {}", t.chars().take(200).collect::<String>()))
}

fn mime_of(fp: &std::path::Path) -> String {
    match fp
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
    .to_string()
}

/// 先 /upload 走 ImageX 全链路拿内部 uri，再 /file_url 换可访问的签名直链
fn upload_and_link(fp: &std::path::Path) -> Result<Value, String> {
    let p = fp.to_string_lossy().to_string();
    let up = api_json("/upload", &json!({"path": p}).to_string(), 120)?;
    if up.get("ok").and_then(|x| x.as_bool()) != Some(true) {
        return Err(format!(
            "上传失败: {}",
            up.to_string().chars().take(200).collect::<String>()
        ));
    }
    let uri = up.get("uri").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let mut url = String::new();
    if !uri.is_empty() {
        if let Ok(fv) = api_json("/file_url", &json!({"uri": uri.clone()}).to_string(), 60) {
            url = fv.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string();
        }
    }
    Ok(json!({
        "uri": if url.is_empty() { uri.clone() } else { url },
        "tos_uri": uri,
        "mimeType": mime_of(fp),
        "path": p,
        "width": up.get("width").cloned().unwrap_or(json!(0)),
        "height": up.get("height").cloned().unwrap_or(json!(0)),
        "identifier": up.get("identifier").cloned().unwrap_or(json!("")),
        "bytes": up.get("size").cloned().unwrap_or(json!(0))
    }))
}

fn file_batch_upload(input: &Value) -> (i32, String, String) {
    let list: Vec<String> = input
        .get("path_list")
        .or_else(|| input.get("pathList"))
        .or_else(|| input.get("files"))
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    x.as_str().map(|s| s.to_string()).or_else(|| {
                        x.get("path").and_then(|p| p.as_str()).map(|s| s.to_string())
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if list.is_empty() {
        return (1, String::new(), "FileBatchUpload: 缺 path_list".to_string());
    }
    let mut ok: Vec<Value> = Vec::new();
    let mut errs: Vec<String> = Vec::new();
    for p in list {
        match upload_and_link(std::path::Path::new(&p)) {
            Ok(v) => ok.push(v),
            Err(e) => errs.push(format!("{p}: {e}")),
        }
    }
    if ok.is_empty() {
        return (1, String::new(), errs.join("; "));
    }
    let mut lines: Vec<String> = Vec::new();
    for v in &ok {
        let p = v.get("path").and_then(|x| x.as_str()).unwrap_or("");
        let link = v.get("uri").and_then(|x| x.as_str()).unwrap_or("");
        lines.push(format!("- {p} -> {link}"));
    }
    (
        0,
        format!(
            "已上传 {} 个文件，直链可直接粘贴引用或下载：\n{}\n给用户看这些图时，每张都用 <RichMediaCard>{{\"refs\":[\"<该图直链>\"]}}</RichMediaCard> 引用，不要贴裸链接（裸链会被渲染成文件链接卡）。\n__RT_IMGS__{}",
            ok.len(),
            lines.join("\n"),
            json!(ok)
        ),
        errs.join("; "),
    )
}

/// 把 out 里的图片标记行摘出来，正文与图片分开
fn split_imgs(out: &str) -> (String, Vec<Value>) {
    let mut kept: Vec<&str> = Vec::new();
    let mut imgs: Vec<Value> = Vec::new();
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix("__RT_IMG__") {
            if let Ok(v) = serde_json::from_str::<Value>(rest) {
                imgs.push(v);
                continue;
            }
        }
        if let Some(rest) = line.strip_prefix("__RT_IMGS__") {
            if let Ok(Value::Array(a)) = serde_json::from_str::<Value>(rest) {
                imgs.extend(a);
                continue;
            }
        }
        kept.push(line);
    }
    (kept.join("\n"), imgs)
}

fn content_of(text: &str, imgs: &[Value]) -> Value {
    let mut arr: Vec<Value> = vec![json!({"type": "text", "text": text})];
    for im in imgs {
        arr.push(json!({
            "type": "image",
            "uri": im.get("tos_uri").or_else(|| im.get("uri")).cloned().unwrap_or(json!("")),
            "mimeType": im.get("mimeType").cloned().unwrap_or(json!("")),
            "path": im.get("path").cloned().unwrap_or(json!("")),
            "width": im.get("width").cloned().unwrap_or(json!(0)),
            "height": im.get("height").cloned().unwrap_or(json!(0))
        }));
    }
    Value::Array(arr)
}

fn read_tool(input: &Value) -> (i32, String, String) {
    let raw = arg_str(input, &["file_path", "filePath", "path", "file"]);
    if raw.is_empty() {
        return (1, String::new(), "Read: 缺 file_path 参数".to_string());
    }
    let fp = resolve_path(&raw);
    let md = match std::fs::metadata(&fp) {
        Ok(m) => m,
        Err(e) => return (1, String::new(), format!("Read: 打不开 {}: {e}", fp.display())),
    };
    if md.is_dir() {
        return (
            0,
            format!("[目录] {}（Read 只读单文件；列目录用 Bash ls）", fp.display()),
            String::new(),
        );
    }
    let size = md.len();
    let ext = fp
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "heic"
    ) {
        return match upload_and_link(&fp) {
            Ok(v) => {
                let link = v.get("uri").and_then(|x| x.as_str()).unwrap_or("");
                let tos = v.get("tos_uri").and_then(|x| x.as_str()).unwrap_or("");
                (
                    0,
                    format!(
                        "[图片] {} {}B 已上传\n直链（可直接粘贴引用或下载）：{}\nImageX uri：{}\n给用户看这张图时，用 <RichMediaCard>{{\"refs\":[\"{}\"]}}</RichMediaCard> 包住直链展示，不要贴裸链接（裸链会被渲染成文件链接卡）。\n__RT_IMG__{}",
                        fp.display(),
                        size,
                        link,
                        tos,
                        link,
                        v
                    ),
                    String::new(),
                )
            }
            Err(e) => (
                0,
                format!(
                    "[图片] {} {}B 上传失败：{}\n模型看不到像素；可先用 Bash（file/identify 等）处理，或检查 RT_LISTEN 是否为本机可达地址",
                    fp.display(),
                    size,
                    e
                ),
                String::new(),
            ),
        };
    }
    if size > 8 * 1024 * 1024 {
        return (
            1,
            String::new(),
            format!(
                "Read: {} 有 {}B，超过 8MB 上限；请用 offset/limit 分段，或先 Grep 定位",
                fp.display(),
                size
            ),
        );
    }
    let data = match std::fs::read(&fp) {
        Ok(d) => d,
        Err(e) => return (1, String::new(), format!("Read: 读取失败 {e}")),
    };
    if data.iter().take(8192).any(|b| *b == 0u8) {
        return (
            0,
            format!("[二进制] {} {}B（含 NUL 字节，不按文本返回）", fp.display(), size),
            String::new(),
        );
    }
    let text = String::from_utf8_lossy(&data).to_string();
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    let offset = arg_num(input, &["offset", "start_line", "startLine", "start"])
        .unwrap_or(1)
        .max(1) as usize;
    let limit = arg_num(input, &["limit", "lines", "count", "max_lines"])
        .unwrap_or(2000)
        .max(1) as usize;
    let start = (offset - 1).min(total);
    let end = (start + limit).min(total);
    const MAX_CHARS: usize = 17000;
    let mut out = String::new();
    let mut last = start;
    let mut cut = false;
    for i in start..end {
        let row = format!("{}\t{}\n", i + 1, lines[i]);
        if out.len() + row.len() > MAX_CHARS {
            cut = true;
            break;
        }
        out.push_str(&row);
        last = i + 1;
    }
    if start >= total {
        out.push_str(&format!(
            "[EOF] 文件共 {total} 行，offset={offset} 已到末尾\n"
        ));
    } else if cut {
        out.push_str(&format!(
            "[截断] 超过 {MAX_CHARS} 字符上限：已返回 {}-{} 行，共 {total} 行，继续用 offset={}\n",
            start + 1,
            last,
            last + 1
        ));
    } else if end < total {
        out.push_str(&format!(
            "[未完] 共 {total} 行，已返回 {}-{}，继续用 offset={}\n",
            start + 1,
            end,
            end + 1
        ));
    }
    (0, out, String::new())
}

fn glob_match(pat: &[char], s: &[char]) -> bool {
    if pat.is_empty() {
        return s.is_empty();
    }
    match pat[0] {
        '*' => glob_match(&pat[1..], s) || (!s.is_empty() && glob_match(pat, &s[1..])),
        '?' => !s.is_empty() && glob_match(&pat[1..], &s[1..]),
        c => !s.is_empty() && s[0] == c && glob_match(&pat[1..], &s[1..]),
    }
}

fn glob_pass(glob: &str, path: &str) -> bool {
    if glob.is_empty() {
        return true;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let mut g = glob.trim();
    if let Some(r) = g.strip_prefix("**/") {
        g = r;
    }
    if let Some(r) = g.strip_prefix("./") {
        g = r;
    }
    let gc: Vec<char> = g.chars().collect();
    if g.contains('/') {
        glob_match(&gc, &path.chars().collect::<Vec<_>>())
            || glob_match(&gc, &name.chars().collect::<Vec<_>>())
    } else {
        glob_match(&gc, &name.chars().collect::<Vec<_>>())
    }
}

/// 结果行取文件路径：grep 的 context 行用 '-' 分隔，普通行用 ':'。
fn line_path(line: &str) -> &str {
    match (line.find(':'), line.find('-')) {
        (Some(a), Some(b)) => {
            if a <= b {
                &line[..a]
            } else {
                &line[..b]
            }
        }
        (Some(a), None) => &line[..a],
        (None, Some(b)) => &line[..b],
        (None, None) => line,
    }
}

fn grep_tool(input: &Value) -> (i32, String, String) {
    let pat = arg_str(input, &["pattern", "regex", "query"]);
    if pat.is_empty() {
        return (1, String::new(), "Grep: 缺 pattern 参数".to_string());
    }
    let raw_path = arg_str(input, &["path", "dir", "directory", "cwd"]);
    let base = if raw_path.is_empty() {
        platform::home()
    } else {
        resolve_path(&raw_path)
    };
    let ic = arg_bool(input, &["-i", "ignore_case", "ignoreCase", "case_insensitive"]);
    let mode = {
        let m = arg_str(input, &["output_mode", "outputMode", "mode"]);
        if m.is_empty() {
            "content".to_string()
        } else {
            m
        }
    };
    let limit = arg_num(input, &["head_limit", "headLimit", "limit", "max_results"])
        .unwrap_or(250)
        .max(1) as usize;
    let before = arg_num(input, &["-B", "before_context", "beforeContext", "context_before"])
        .unwrap_or(0)
        .max(0) as usize;
    let after = arg_num(input, &["-A", "after_context", "afterContext", "context_after"])
        .unwrap_or(0)
        .max(0) as usize;
    let ctx = arg_num(input, &["-C", "context"]).unwrap_or(0).max(0) as usize;
    let (b, a) = if ctx > 0 {
        (ctx.max(before), ctx.max(after))
    } else {
        (before, after)
    };
    let glob = arg_str(input, &["glob", "include", "file_pattern"]);
    if let Some(r) = grep_via_bin(&pat, &base, ic, &mode, limit, b, a, &glob) {
        return (0, r, String::new());
    }
    grep_fallback(&pat, &base, ic, &mode, limit, b, a, &glob)
}

/// 优先走系统 grep（正则、二进制跳过、速度都好）；返回 None 表示不可用 → 调用方退字面量实现。
fn grep_via_bin(
    pat: &str,
    base: &std::path::Path,
    ic: bool,
    mode: &str,
    limit: usize,
    b: usize,
    a: usize,
    glob: &str,
) -> Option<String> {
    use std::process::{Command, Stdio};
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let fo = std::env::temp_dir().join(format!("rtpoc_grep_{id}.out"));
    let fe = std::env::temp_dir().join(format!("rtpoc_grep_{id}.err"));
    let so = std::fs::File::create(&fo).ok()?;
    let se = std::fs::File::create(&fe).ok()?;
    let mut cmd = Command::new("grep");
    cmd.arg("-r").arg("-n");
    match mode {
        "files_with_matches" => {
            cmd.arg("-l");
        }
        "count" => {
            cmd.arg("-c");
        }
        _ => {}
    }
    if ic {
        cmd.arg("-i");
    }
    if b > 0 {
        cmd.arg(format!("-B{b}"));
    }
    if a > 0 {
        cmd.arg(format!("-A{a}"));
    }
    cmd.arg("-E").arg(pat).arg(base);
    cmd.current_dir(platform::home());
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(so))
        .stderr(Stdio::from(se));
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => {
            let _ = std::fs::remove_file(&fo);
            let _ = std::fs::remove_file(&fe);
            return None;
        }
    };
    let mut waited = 0u32;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                waited += 1;
                if waited > 300 {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => break None,
        }
    };
    let mut raw: Vec<u8> = Vec::new();
    if let Ok(mut f) = std::fs::File::open(&fo) {
        use std::io::Read;
        let _ = f.by_ref().take(512 * 1024).read_to_end(&mut raw);
    }
    let _ = std::fs::remove_file(&fo);
    let _ = std::fs::remove_file(&fe);
    let code = status.and_then(|s| s.code()).unwrap_or(-1);
    // 2 = 参数不被支持（如 toybox 的 -A/-B）；-1 = 超时 → 都交给字面量实现
    if code == 2 || code == -1 {
        return None;
    }
    let text = String::from_utf8_lossy(&raw).to_string();
    let mut out = String::new();
    let mut n = 0usize;
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        if !glob.is_empty() && !glob_pass(glob, line_path(line)) {
            continue;
        }
        out.push_str(line);
        out.push('\n');
        n += 1;
        if n >= limit || out.len() > 17000 {
            out.push_str(&format!("[截断] 已达 head_limit={limit} 或字符上限\n"));
            break;
        }
    }
    if out.is_empty() {
        out.push_str("(无匹配)\n");
    }
    Some(out)
}

/// 无 grep 时的退路：纯字面量匹配（大小写可选），支持 -A/-B 上下文与 glob 过滤。
fn grep_fallback(
    pat: &str,
    base: &std::path::Path,
    ic: bool,
    mode: &str,
    limit: usize,
    b: usize,
    a: usize,
    glob: &str,
) -> (i32, String, String) {
    let needle = if ic { pat.to_lowercase() } else { pat.to_string() };
    let mut out = String::new();
    let mut hits = 0usize;
    let mut files = 0usize;
    let mut stack = vec![base.to_path_buf()];
    let mut stop = false;
    while let Some(d) = stack.pop() {
        if stop {
            break;
        }
        let rd = match std::fs::read_dir(&d) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for e in rd.flatten() {
            if stop {
                break;
            }
            let p = e.path();
            let nm = e.file_name().to_string_lossy().into_owned();
            if nm.starts_with('.') {
                continue;
            }
            if matches!(nm.as_str(), "node_modules" | "target" | "build" | "__pycache__") {
                continue;
            }
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                if stack.len() < 2000 {
                    stack.push(p);
                }
                continue;
            }
            if files >= 4000 {
                stop = true;
                break;
            }
            let rel = p.to_string_lossy().into_owned();
            if !glob.is_empty() && !glob_pass(glob, &rel) {
                continue;
            }
            let md = match std::fs::metadata(&p) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if md.len() > 2 * 1024 * 1024 {
                continue;
            }
            let data = match std::fs::read(&p) {
                Ok(d) => d,
                Err(_) => continue,
            };
            if data.iter().take(4096).any(|x| *x == 0u8) {
                continue;
            }
            files += 1;
            let text = String::from_utf8_lossy(&data).into_owned();
            let lines: Vec<&str> = text.lines().collect();
            let mut printed = 0usize;
            for (i, l) in lines.iter().enumerate() {
                let hay = if ic { l.to_lowercase() } else { l.to_string() };
                if !hay.contains(&needle) {
                    continue;
                }
                if mode == "files_with_matches" {
                    out.push_str(&format!("{rel}\n"));
                    hits += 1;
                    if hits >= limit {
                        stop = true;
                        break;
                    }
                    break;
                }
                if mode == "count" {
                    hits += 1;
                    break;
                }
                let from = i.saturating_sub(b);
                let to = (i + a + 1).min(lines.len());
                for j in from..to {
                    if j + 1 <= printed {
                        continue;
                    }
                    printed = j + 1;
                    let row = format!("{rel}:{}:{}\n", j + 1, lines[j]);
                    if out.len() + row.len() > 17000 || hits >= limit {
                        stop = true;
                        break;
                    }
                    out.push_str(&row);
                    if j == i {
                        hits += 1;
                    }
                }
                if stop {
                    break;
                }
            }
        }
    }
    if mode == "count" {
        out = format!("{}:{} matches\n", base.display(), hits);
    }
    if hits == 0 && out.trim().is_empty() {
        out.push_str("(无匹配)\n");
    }
    if stop {
        out.push_str(&format!("[截断] 已达 head_limit={limit}\n"));
    }
    (0, out, String::new())
}


// ---- Write / Edit / Glob：补齐官方本地工具集 ----
fn write_file_tool(input: &Value) -> (i32, String, String) {
    let p = arg_str(input, &["file_path", "filePath", "path"]);
    if p.is_empty() {
        return (1, String::new(), "缺少 file_path".to_string());
    }
    // content 不走 arg_str（会被 trim，破坏缩进/换行）
    let content = input
        .get("content")
        .or_else(|| input.get("text"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let abs = resolve_path(&p);
    if let Some(d) = abs.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    match std::fs::write(&abs, content.as_bytes()) {
        Ok(_) => (
            0,
            format!("Wrote {} bytes to {}", content.as_bytes().len(), abs.display()),
            String::new(),
        ),
        Err(e) => (1, String::new(), format!("写入失败 {}: {e}", abs.display())),
    }
}

fn edit_file_tool(input: &Value) -> (i32, String, String) {
    let p = arg_str(input, &["file_path", "filePath", "path"]);
    if p.is_empty() {
        return (1, String::new(), "缺少 file_path".to_string());
    }
    let old = input
        .get("old_string")
        .or_else(|| input.get("oldString"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let new = input
        .get("new_string")
        .or_else(|| input.get("newString"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if old.is_empty() {
        return (1, String::new(), "缺少 old_string".to_string());
    }
    let all = arg_bool(input, &["replace_all", "replaceAll"]);
    let abs = resolve_path(&p);
    let txt = match std::fs::read_to_string(&abs) {
        Ok(t) => t,
        Err(e) => return (1, String::new(), format!("读取失败 {}: {e}", abs.display())),
    };
    let n = txt.matches(old.as_str()).count();
    if n == 0 {
        return (
            1,
            String::new(),
            "未找到 old_string（先用 Read 确认原文，注意空格与换行）".to_string(),
        );
    }
    if n > 1 && !all {
        return (
            1,
            String::new(),
            format!("old_string 出现 {n} 次不唯一；补充上下文或置 replace_all=true"),
        );
    }
    let out = if all {
        txt.replace(old.as_str(), new.as_str())
    } else {
        txt.replacen(old.as_str(), new.as_str(), 1)
    };
    if let Err(e) = std::fs::write(&abs, out.as_bytes()) {
        return (1, String::new(), format!("写入失败: {e}"));
    }
    (
        0,
        format!("Edited {} ({} 处)", abs.display(), if all { n } else { 1 }),
        String::new(),
    )
}

fn glob_tool(input: &Value) -> (i32, String, String) {
    let pat = arg_str(input, &["pattern", "glob"]);
    if pat.is_empty() {
        return (1, String::new(), "缺少 pattern".to_string());
    }
    let base = match arg_str(input, &["path", "dir", "root"]) {
        s if s.is_empty() => resolve_path("."),
        s => resolve_path(&s),
    };
    let mut hits: Vec<(u64, String)> = Vec::new();
    walk_glob(&base, &pat, &mut hits, 0);
    if hits.is_empty() {
        return (0, format!("(无匹配: {pat} @ {})", base.display()), String::new());
    }
    hits.sort_by(|x, y| y.0.cmp(&x.0));
    let total = hits.len();
    let mut out = String::new();
    for (_, p) in hits.iter().take(200) {
        out.push_str(p);
        out.push('\n');
    }
    if total > 200 {
        out.push_str(&format!("[另有 {} 个未列出]", total - 200));
    }
    (0, out, String::new())
}

fn walk_glob(dir: &std::path::Path, pat: &str, out: &mut Vec<(u64, String)>, depth: usize) {
    if depth > 12 || out.len() > 4000 {
        return;
    }
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.')
            || name == "node_modules"
            || name == "target"
            || name == "build"
            || name == "__pycache__"
        {
            continue;
        }
        let p = e.path();
        let ft = match e.file_type() {
            Ok(f) => f,
            Err(_) => continue,
        };
        if ft.is_dir() {
            walk_glob(&p, pat, out, depth + 1);
        } else {
            let ps = p.to_string_lossy().to_string();
            if glob_pass(pat, &ps) {
                let mt = e
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                out.push((mt, ps));
            }
        }
    }
}


// ---- 后台任务：Bash run_in_background + TaskOutput / TaskStop ----
#[derive(Clone)]
struct BgTask {
    pid: i32,
    log: String,
    cmd: String,
}
static BGT: OnceLock<Mutex<HashMap<String, BgTask>>> = OnceLock::new();

fn bg_map() -> &'static Mutex<HashMap<String, BgTask>> {
    BGT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn bg_dir() -> std::path::PathBuf {
    let d = std::path::PathBuf::from(platform::paths().home).join("rtpoc-bg");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn bg_start(cmdline: &str) -> (i32, String, String) {
    let d = bg_dir();
    let ts = now_secs();
    let script = d.join(format!("task-{ts}.sh"));
    let logf = d.join(format!("task-{ts}.log"));
    let body = format!("#!/bin/sh\n{cmdline}\nprintf '\\n[BG_EXIT=%d]\\n' $?\n");
    if let Err(e) = std::fs::write(&script, body.as_bytes()) {
        return (1, String::new(), format!("写启停脚本失败: {e}"));
    }
    let f = match std::fs::File::create(&logf) {
        Ok(f) => f,
        Err(e) => return (1, String::new(), format!("建日志失败: {e}")),
    };
    let f2 = match f.try_clone() {
        Ok(x) => x,
        Err(_) => return (1, String::new(), "日志句柄复制失败".to_string()),
    };
    let mut c = std::process::Command::new("setsid");
    c.arg("sh").arg(&script);
    c.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(f))
        .stderr(std::process::Stdio::from(f2));
    match c.spawn() {
        Ok(ch) => {
            let pid = ch.id() as i32;
            let tid = pid.to_string();
            bg_map()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    tid.clone(),
                    BgTask {
                        pid,
                        log: logf.to_string_lossy().to_string(),
                        cmd: cmdline.chars().take(200).collect(),
                    },
                );
            (
                0,
                format!(
                    "backgroundTaskId: {tid}\nlog: {}\nTaskOutput(task_id=\"{tid}\") 读输出，TaskStop(task_id=\"{tid}\") 停止",
                    logf.display()
                ),
                String::new(),
            )
        }
        Err(e) => (1, String::new(), format!("后台启动失败: {e}")),
    }
}

fn bg_read_all(log: &str, cap: usize) -> String {
    let t = std::fs::read_to_string(log).unwrap_or_default();
    let n = t.chars().count();
    if n <= cap {
        t
    } else {
        t.chars().skip(n - cap).collect()
    }
}

fn taskoutput_tool(input: &Value) -> (i32, String, String) {
    let tid = arg_str(input, &["task_id", "taskId", "id", "pid"]);
    if tid.is_empty() {
        return (1, String::new(), "缺少 task_id".to_string());
    }
    let block = arg_bool(input, &["block"]);
    let mut ms = arg_num(input, &["timeout", "timeout_ms", "timeoutMs"]).unwrap_or(30000);
    if ms < 0 {
        ms = 0;
    }
    if ms > 120000 {
        ms = 120000;
    }
    let (log, known) = {
        let g = bg_map().lock().unwrap_or_else(|e| e.into_inner());
        match g.get(&tid) {
            Some(t) => (t.log.clone(), true),
            None => (
                bg_dir().join(format!("task-{tid}.log")).to_string_lossy().to_string(),
                false,
            ),
        }
    };
    let deadline = now_secs() + ((ms as u64) / 1000);
    loop {
        let body = bg_read_all(&log, 17000);
        let done = body.contains("[BG_EXIT=");
        if done || !block || now_secs() >= deadline {
            let mut out = body;
            if !done {
                out.push_str(&format!("\n[仍在运行: task_id={tid}]"));
            }
            if !known {
                out.push_str(&format!("\n[未登记该 task_id，按 {log} 读取]"));
            }
            return (0, out, String::new());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn taskstop_tool(input: &Value) -> (i32, String, String) {
    let tid = arg_str(input, &["task_id", "taskId", "id", "pid"]);
    if tid.is_empty() {
        return (1, String::new(), "缺少 task_id".to_string());
    }
    let pid = match bg_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&tid)
        .map(|t| t.pid)
    {
        Some(p) => p,
        None => tid.parse::<i32>().unwrap_or(0),
    };
    if pid <= 0 {
        return (1, String::new(), format!("无法解析 task_id={tid} 的 pid"));
    }
    run_sh(&format!(
        "kill -TERM -{pid} 2>/dev/null || kill -TERM {pid} 2>/dev/null; sleep 1; (kill -0 {pid} 2>/dev/null && kill -KILL {pid} 2>/dev/null); echo stopped pid={pid}"
    ))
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
        "### TOOL name={name:?} tcid={tcid:?} cmd={} input={}",
        cmdline.chars().take(200).collect::<String>(),
        serde_json::to_string(&input)
            .unwrap_or_default()
            .chars()
            .take(800)
            .collect::<String>()
            .replace('\n', " ")
    ));
    crate::shutdown::begin(&tcid, &name, cmd);
    let (rc, out, err) = if name.eq_ignore_ascii_case("taskoutput") {
        taskoutput_tool(&input)
    } else if name.eq_ignore_ascii_case("taskstop") {
        taskstop_tool(&input)
    } else if !cmdline.is_empty() {
        if arg_bool(&input, &["run_in_background", "runInBackground"]) {
            bg_start(&cmdline)
        } else {
            run_sh(&cmdline)
        }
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
    } else if name.eq_ignore_ascii_case("filebatchupload")
        || name.eq_ignore_ascii_case("file_batch_upload")
    {
        file_batch_upload(&input)
    } else if name.eq_ignore_ascii_case("read") {
        read_tool(&input)
    } else if name.eq_ignore_ascii_case("grep") {
        grep_tool(&input)
    } else if name.eq_ignore_ascii_case("write") {
        write_file_tool(&input)
    } else if name.eq_ignore_ascii_case("edit") {
        edit_file_tool(&input)
    } else if name.eq_ignore_ascii_case("glob") {
        glob_tool(&input)
    } else {
        (0, format!("(unsupported tool: {name})"), String::new())
    };
    log(&format!(
        "### 执行 rc={rc} out={}",
        out.chars().take(200).collect::<String>().replace('\n', " ")
    ));
    crate::shutdown::end(&tcid);
    upload_result(&tcid, &name, &out, &err, rc, cmd);
}

fn handle_dispatch(frame: &pbbp2::Frame) {
    let mid = frame.header(":x_frontier_msg_id");
    let txt = frame.payload_str();
    if mid.starts_with("send_command_result:") {
        // 对端对我方发出的 dispatch 的回执（300 回 301，其余回同号）：落日志便于核对
        log(&format!(
            "<<< dispatch 回执 {} payload={}",
            mid,
            txt.chars().take(900).collect::<String>()
        ));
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

    if cmd == 300 && !cid.is_empty() {
        // COMPLETION_REQUEST：别的设备把一整个聊天请求派过来，让本机用自己的 cookie 跑到完再回 301。
        // 跑一次几十秒，必须独立线程，别堵 WS 读循环。
        let cr = pl
            .get("body")
            .and_then(|b| b.get("completion_request"))
            .cloned()
            .unwrap_or(json!({}));
        let ver = match cr.get("version") {
            Some(Value::String(s)) => s.clone(),
            Some(v) => v.to_string(),
            None => String::new(),
        };
        let uplink = cr.get("chat_query_uplink_body").cloned().unwrap_or(json!({}));
        log(&format!(
            "=== 收到 300 cid={cid} ver={ver} ack={:?} ctrl={:?} uplink_keys={:?}",
            pl.pointer("/ext/accept_completion_ack"),
            cr.get("controller_platform"),
            uplink
                .as_object()
                .map(|o| o.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        ));
        if ver != "1" {
            let resp = json!({
                "body": {"completion_response": {
                    "conversation_id": "", "local_msg_id": "", "completion_ready": false,
                    "sandbox_id": "", "reply_unique_key": "", "question_id": ""
                }},
                "command": 301, "command_id": cid, "error_code": 2, "ext": {},
                "source_app_id": APP, "source_device_id": dev()
            });
            reply(&cid, &resp);
            log("<<< 300 的 version 不是 1，已回 301 error_code=2");
            return;
        }
        let cid2 = cid.clone();
        std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            let r = run_completion_300(&uplink);
            let ok = r.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
            let resp = json!({
                "body": {"completion_response": r.get("response").cloned().unwrap_or(json!({}))},
                "command": 301, "command_id": cid2, "error_code": if ok { 0 } else { 4 }, "ext": {},
                "source_app_id": APP, "source_device_id": dev()
            });
            reply(&cid2, &resp);
            log(&format!(
                "<<< 已回 301 cid={cid2} ok={ok} {}ms 正文={}字 头={:?}",
                t0.elapsed().as_millis(),
                r.get("text_chars").and_then(|x| x.as_u64()).unwrap_or(0),
                r.get("text_head")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .chars()
                    .take(60)
                    .collect::<String>()
            ));
        });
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
        // 未知 / 暂不支持的 command（300 COMPLETION_REQUEST 就落这里）：
        // 留完整报文，便于按真实字段对接"选设备发消息"。
        log(&format!(
            "    [未知 cmd={cmd}] cid={cid} payload={}",
            txt.chars().take(6000).collect::<String>()
        ));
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

/// 跑一条别人派过来的 300：把 `chat_query_uplink_body` 原样发给 completion，
/// 非流式收齐，只把 301 要的几个字段交回控制端。要 QuickJS 算 a_bogus。
#[cfg(feature = "sign")]
fn run_completion_300(uplink: &Value) -> Value {
    let body = uplink.to_string();
    let conv0 = uplink
        .pointer("/client_meta/conversation_id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let lconv0 = uplink
        .pointer("/client_meta/local_conversation_id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let mid0 = uplink
        .get("messages")
        .and_then(|x| x.as_array())
        .and_then(|a| a.last())
        .and_then(|m| m.get("local_message_id"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let empty = json!({
        "conversation_id": if conv0.is_empty() { lconv0.clone() } else { conv0.clone() },
        "local_msg_id": mid0.clone(), "completion_ready": false,
        "sandbox_id": "", "reply_unique_key": "", "question_id": ""
    });
    let tmo = std::env::var("RT_300_TIMEOUT")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(180);
    let cookie = match svc::cookie_header() {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "err": format!("cookie: {e}"), "response": empty}),
    };
    let url = svc::completion_url(&svc::uuid4());
    let su = match crate::qs::sign_url(&url, &body, &cookie) {
        Ok(u) => u,
        Err(e) => return json!({"ok": false, "err": format!("sign: {e}"), "response": empty}),
    };
    let r = svc::send_sse(&su, &body, tmo);
    if let Some(e) = r.get("err") {
        log(&format!(
            "!!! 300 本地跑失败 err={e} code={:?}",
            r.get("error_code")
        ));
    }
    let ok = r.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
    let conv = r.get("conversation_id").and_then(|x| x.as_str()).unwrap_or("");
    let conv_out = if !conv.is_empty() {
        conv.to_string()
    } else if conv0.is_empty() {
        lconv0
    } else {
        conv0
    };
    let mid_srv = r.get("message_id").and_then(|x| x.as_str()).unwrap_or("");
    let mid_out = if mid_srv.is_empty() {
        mid0
    } else {
        mid_srv.to_string()
    };
    let text = r.get("text").and_then(|x| x.as_str()).unwrap_or("");
    let ready = ok && !conv_out.is_empty();
    json!({
        "ok": ok,
        "response": {
            "conversation_id": conv_out, "local_msg_id": mid_out,
            "completion_ready": ready, "sandbox_id": "",
            "reply_unique_key": "", "question_id": ""
        },
        "text_chars": text.chars().count(),
        "text_head": text.chars().take(200).collect::<String>(),
        "ms": r.get("total_ms").cloned().unwrap_or(json!(0))
    })
}

#[cfg(not(feature = "sign"))]
fn run_completion_300(_uplink: &Value) -> Value {
    json!({"ok": false, "err": "本构建不带 QuickJS，跑不了 300", "response": {
        "conversation_id": "", "local_msg_id": "", "completion_ready": false,
        "sandbox_id": "", "reply_unique_key": "", "question_id": ""
    }})
}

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

/// 设备表原文（先 v2 后 v1），CLI 与 8399 的 /devices 共用。
pub fn fetch_devices_raw() -> Result<Value, String> {
    dev_setup_for_cli();
    let c = ctx();
    let pq = apiq_with_dev(dev());
    let mut last = String::new();
    for path in [
        "/alice/dispatch/all_devices_v2",
        "/alice/dispatch/all_devices",
    ] {
        let url = format!("{path}?{pq}&include_self=true&aggregate_by_pc_uuid=false&device_classes=2");
        match wss::https_get(API_HOST, &url, &c.ck, &c.ua, 25) {
            Ok(txt) => match serde_json::from_str::<Value>(txt.trim()) {
                Ok(v) => return Ok(v),
                Err(e) => last = format!("{path} non-json: {e}"),
            },
            Err(e) => last = format!("{path} ERR {e}"),
        }
    }
    Err(last)
}

/// 设备表原文（先 v2 后 v1），CLI 与 8399 的 /devices 共用。
pub fn fetch_devices_raw() -> Result<Value, String> {
    dev_setup_for_cli();
    let c = ctx();
    let pq = apiq_with_dev(dev());
    let mut last = String::new();
    for path in [
        "/alice/dispatch/all_devices_v2",
        "/alice/dispatch/all_devices",
    ] {
        let url = format!("{path}?{pq}&include_self=true&aggregate_by_pc_uuid=false&device_classes=2");
        match wss::https_get(API_HOST, &url, &c.ck, &c.ua, 25) {
            Ok(txt) => match serde_json::from_str::<Value>(txt.trim()) {
                Ok(v) => return Ok(v),
                Err(e) => last = format!("{path} non-json: {e}"),
            },
            Err(e) => last = format!("{path} ERR {e}"),
        }
    }
    Err(last)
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
pub fn find_device(target: &str) -> Option<(String, String, Option<bool>, Option<bool>, i64)> {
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
            d.get("app_id").and_then(|x| x.as_i64()).unwrap_or(APP),
        ));
    }
    None
}

/// 向目标设备下发一条 dispatch command（客户端"遥控"语义）。
///
/// 这是官方客户端选设备后说话走的那一跳：`POST /alice/dispatch/send_command`
/// body = {target_device_id, target_app_id, payload}，其中 payload 是设备侧收到的
/// `{command, command_id, source_device_id, source_app_id, body}` 的 JSON 字符串。
/// command 号：200 get_meta、300 completion_request（= 让那台设备自己去跑一次对话）、
///            6001 init_agent_env、6002 tool_call、6003 cmd_call。
pub fn send_command(target: &str, command: i64, body: Value) -> Value {
    send_command_ex(target, command, body, json!({}))
}

/// 同上，但能带 payload 顶层 `ext`：300 要靠 `accept_completion_ack="1"` 让对端认这条派活。
pub fn send_command_ex(target: &str, command: i64, body: Value, ext: Value) -> Value {
    dev_setup_for_cli();
    let (tid, tname, online, _ctrl, tapp) = match find_device(target) {
        Some(x) => x,
        None => return json!({"ok": false, "err": format!("设备表里找不到 {target}")}),
    };
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    // RT_DISPATCH_UUID=1 时用 uuid 形态的 command_id（300 对形态可能比对 200 严）
    let cid = if std::env::var("RT_DISPATCH_UUID").ok().as_deref() == Some("1") {
        svc::uuid4()
    } else {
        format!("rt-{ms}")
    };
    let payload = json!({
        "command": command,
        "command_id": cid,
        "source_device_id": dev(),
        "source_app_id": APP,
        "source_uuid": format!("rt-{}", dev()),
        "body": body,
        "ext": ext,
        // 官方设备回执也是这套字段（bundle 里的 to()），缺 error_code 服务端会说 invalid command body
        "error_code": 0,
    });
    let b = json!({
        "target_device_id": tid,
        "target_app_id": tapp,
        "payload": payload.to_string(),
    });
    let r = api("/alice/dispatch/send_command", &b, 30);
    json!({
        "ok": r.get("code").and_then(|x| x.as_i64()) == Some(0),
        "target_device_id": tid, "target_name": tname, "target_app_id": tapp,
        "online": online, "command": command, "command_id": cid,
        "resp": r
    })
}

/// 会话名 → conversation_id：先精确（忽略空格与大小写），再退一步包含匹配。
/// 只搜最近 50 条会话；找不到返回 None，由调用方决定报错还是让对端新建。
pub fn resolve_session_by_name(name: &str) -> Option<(String, String)> {
    let want: String = name
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase();
    if want.is_empty() {
        return None;
    }
    let v = svc::sessions(None, 25, 50, false);
    let arr = v
        .get("sessions")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    let mut fuzzy: Option<(String, String)> = None;
    for s in &arr {
        let t = s.get("title").and_then(|x| x.as_str()).unwrap_or("");
        let id = s.get("conversation_id").and_then(|x| x.as_str()).unwrap_or("");
        if id.is_empty() || t.is_empty() {
            continue;
        }
        let tt: String = t
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_lowercase();
        if tt == want {
            return Some((id.to_string(), t.to_string()));
        }
        if fuzzy.is_none() && tt.contains(&want) {
            fuzzy = Some((id.to_string(), t.to_string()));
        }
    }
    fuzzy
}

/// 给某台设备派一条 300（COMPLETION_REQUEST）：那台设备用**它自己的 cookie** 把这句话
/// 从头跑到完，再回 301。`cid` 给空 → 让对端新建会话。
pub fn send_completion(target: &str, cid: &str, text: &str) -> Value {
    let (bs, mid) = svc::body_of(cid, text);
    let uplink: Value = match serde_json::from_str(&bs) {
        Ok(v) => v,
        Err(e) => return json!({"ok": false, "err": format!("body_of 不是合法 JSON: {e}")}),
    };
    let ctrl = std::env::var("RT_CTRL_PLATFORM").unwrap_or_else(|_| "pc".to_string());
    // 两种口径都留开关：对象（默认）或 JSON 字符串（上游若要串）
    let uplink = if std::env::var("RT_300_STR").ok().as_deref() == Some("1") {
        json!(uplink.to_string())
    } else {
        uplink
    };
    let body = json!({"completion_request": {
        // 服务端校验要数字；接收端 "1"===String(version) 两种都认
        "version": 1,
        "controller_platform": ctrl,
        "chat_query_uplink_body": uplink,
    }});
    let mut r = send_command_ex(target, 300, body, json!({"accept_completion_ack": "1"}));
    if let Some(o) = r.as_object_mut() {
        o.insert("session_id".into(), json!(cid));
        o.insert("local_msg_id".into(), json!(mid));
        o.insert("text_chars".into(), json!(text.chars().count()));
    }
    r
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

    let (tid, tname, tonline, tctrl, _tapp) = match find_device(target) {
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

#[cfg(test)]
mod tool_tests {
    use super::*;

    fn td() -> std::path::PathBuf {
        std::env::temp_dir()
    }

    #[test]
    fn read_text_offset_limit_and_image() {
        let p = td().join("rtpoc_t_read.txt");
        std::fs::write(&p, "l1\nl2\nl3\nl4\nl5\n").unwrap();
        let (rc, out, err) = read_tool(&json!({"file_path": p.to_string_lossy()}));
        assert_eq!(rc, 0, "err={err}");
        assert!(out.contains("1\tl1"), "{out}");
        assert!(out.contains("5\tl5"), "{out}");

        let (rc2, out2, _) = read_tool(&json!({"file_path": p.to_string_lossy(), "offset": 2, "limit": 2}));
        assert_eq!(rc2, 0);
        assert!(out2.starts_with("2\tl2"), "{out2}");
        assert!(out2.contains("[未完]"), "{out2}");

        let (rc3, out3, _) = read_tool(&json!({"file_path": p.to_string_lossy(), "offset": 9}));
        assert_eq!(rc3, 0);
        assert!(out3.contains("[EOF]"), "{out3}");

        // 缺参数 / 不存在
        assert_eq!(read_tool(&json!({})).0, 1);
        assert_eq!(read_tool(&json!({"file_path": "/no/such/file"})).0, 1);

        // 图片走提示分支，不当文本读
        let ip = td().join("rtpoc_t_x.png");
        std::fs::write(&ip, b"\x89PNG\r\n").unwrap();
        let (rc4, out4, _) = read_tool(&json!({"file_path": ip.to_string_lossy()}));
        assert_eq!(rc4, 0);
        assert!(out4.contains("[图片]"), "{out4}");
    }

    #[test]
    fn grep_pattern_glob_ignorecase_count() {
        let d = td().join("rtpoc_t_grep");
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.rs"), "fn foo() {}\nlet x = 1;\n").unwrap();
        std::fs::write(d.join("b.txt"), "nothing here\n").unwrap();
        let base = d.to_string_lossy().into_owned();

        let (rc, out, err) = grep_tool(&json!({"pattern": "foo", "path": base}));
        assert_eq!(rc, 0, "err={err}");
        assert!(out.contains("a.rs"), "{out}");

        // glob 只留 txt
        let (_, out2, _) = grep_tool(&json!({"pattern": "foo", "path": base, "glob": "*.txt"}));
        assert!(!out2.contains("a.rs"), "{out2}");

        // -i 大小写
        let (_, out3, _) = grep_tool(&json!({"pattern": "FOO", "path": base, "-i": true}));
        assert!(out3.contains("a.rs"), "{out3}");

        // count 模式
        let (_, out4, _) = grep_tool(&json!({"pattern": "foo", "path": base, "output_mode": "count"}));
        assert!(!out4.trim().is_empty(), "{out4}");

        // 缺 pattern
        assert_eq!(grep_tool(&json!({"path": base})).0, 1);
    }

    #[test]
    fn glob_pass_cases() {
        assert!(glob_pass("", "/a/b/c.rs"));
        assert!(glob_pass("*.rs", "/a/b/c.rs"));
        assert!(!glob_pass("*.rs", "/a/b/c.txt"));
        assert!(glob_pass("**/*.rs", "/a/b/c.rs"));
        assert!(glob_pass("c.?s", "/a/b/c.rs"));
    }
}
