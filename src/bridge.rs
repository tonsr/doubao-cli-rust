//! scale-bridge 迁移版：adb logcat -s BLESCAN 流 → 解析称重帧 → POST /api/scale/frame
//!
//! 对照 python 版 /media/storage/health-hub/bridge.py：
//! - ADB 命令、HUB 地址、水位文件、设备名都用 env 覆盖，默认值与原版一致
//! - 解析规则等价于原版正则：
//!   ^(MM)-(DD) HH:MM:SS.frac ... BLESCAN : ... NOTIFY <hex>
//! - 水位在 post 之后推进，和原版一致（post 失败也照样推进，避免同一帧反复重发）
//! - shadow 模式只解析不打点，用于对拍

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

const DEF_ADB: &str = "podman exec -i adb adb -s 192.168.1.53:5555 shell";
const DEF_HUB: &str = "http://127.0.0.1:8899";
const DEF_STATE: &str = "/var/lib/scale-bridge/watermark";
const DEF_DEVICE: &str = "AFU-WL-TZ-A1";

fn env_or(k: &str, d: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| d.to_string())
}

fn flag(k: &str) -> bool {
    std::env::var(k).map(|v| v == "1" || v == "true").unwrap_or(false)
}

/// 解析一行 logcat。返回 (hex, ts)；不匹配返回 None。
pub fn parse_line(raw: &str) -> Option<(String, f64)> {
    let mut it = raw.split_whitespace();
    let date = it.next()?;
    let time = it.next()?;

    let (mo, dd) = date.split_once('-')?;
    let mo: u32 = mo.parse().ok()?;
    let dd: u32 = dd.parse().ok()?;

    let mut tp = time.split(':');
    let hh: u32 = tp.next()?.parse().ok()?;
    let mi: u32 = tp.next()?.parse().ok()?;
    let sf = tp.next()?;
    let (ss, frac) = sf.split_once('.')?;
    let ss: u32 = ss.parse().ok()?;

    // BLESCAN 之后才认 NOTIFY，和原版 regex 的顺序约束一致
    let b = raw.find("BLESCAN")?;
    let rel = raw[b..].find("NOTIFY")?;
    let hex: String = raw[b + rel + 6..]
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_hexdigit())
        .collect();
    if hex.is_empty() {
        return None;
    }

    // python: int(frac.ljust(6,"0")[:6])
    let f6 = format!("{:0<6}", frac);
    let micros: u32 = f6[..f6.len().min(6)].parse().ok()?;

    let ts = ts_from(mo, dd, hh, mi, ss, micros)?;
    Some((hex.to_ascii_lowercase(), ts))
}

/// 用本地时区的“今年”拼出时间戳，等价于 datetime(now.year, mo, dd, ...).timestamp()
#[cfg(unix)]
#[allow(deprecated)] // libc::time_t 的 deprecated 标记来自 musl 1.2 的 64 位切换，32 位目标仍要用它
fn ts_from(mo: u32, dd: u32, hh: u32, mi: u32, ss: u32, micros: u32) -> Option<f64> {
    if !(1..=12).contains(&mo) || !(1..=31).contains(&dd) || hh > 23 || mi > 59 || ss > 60 {
        return None;
    }
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs() as libc::time_t;
    let mut cur: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&now, &mut cur) };
    if cur.tm_year == 0 && cur.tm_mday == 0 {
        return None;
    }
    let mut t = cur;
    t.tm_mon = mo as i32 - 1;
    t.tm_mday = dd as i32;
    t.tm_hour = hh as i32;
    t.tm_min = mi as i32;
    t.tm_sec = ss as i32;
    t.tm_isdst = -1;
    let secs = unsafe { libc::mktime(&mut t) };
    if secs < 0 {
        return None;
    }
    Some(secs as f64 + micros as f64 / 1e6)
}

/// 非 Unix：没有 localtime_r/mktime，用纯算术按 UTC 换算（只差时区偏移）。
#[cfg(not(unix))]
fn ts_from(mo: u32, dd: u32, hh: u32, mi: u32, ss: u32, micros: u32) -> Option<f64> {
    if !(1..=12).contains(&mo) || !(1..=31).contains(&dd) || hh > 23 || mi > 59 || ss > 60 {
        return None;
    }
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs() as i64;
    let (y, _, _) = civil_from_days(now.div_euclid(86400));
    let days = days_from_civil(y, mo as i64, dd as i64);
    Some((days * 86400 + (hh as i64) * 3600 + (mi as i64) * 60 + ss as i64) as f64
        + micros as f64 / 1e6)
}

#[cfg(not(unix))]
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

#[cfg(not(unix))]
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 最小 HTTP POST，只给 127.0.0.1 的 health-hub 用，不引 reqwest。
fn post_frame(hub: &str, hex: &str, ts: f64, device: &str) -> Option<String> {
    let rest = hub.strip_prefix("http://")?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let (host, port) = match hostport.split_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().ok()?),
        None => (hostport, 80u16),
    };
    let body = format!("{{\"hex\":\"{hex}\",\"ts\":{ts},\"device\":\"{device}\"}}");
    let mut s = TcpStream::connect((host, port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    s.set_write_timeout(Some(Duration::from_secs(5))).ok()?;
    let req = format!(
        "POST {path}/api/scale/frame HTTP/1.1\r\nHost: {hostport}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    s.write_all(req.as_bytes()).ok()?;
    let mut out = String::new();
    let mut buf = [0u8; 512];
    while let Ok(n) = s.read(&mut buf) {
        if n == 0 {
            break;
        }
        out.push_str(&String::from_utf8_lossy(&buf[..n]));
        if out.len() > 1024 {
            break;
        }
    }
    Some(out)
}

fn save_wm(path: &str, v: f64) {
    if let Some(dir) = std::path::Path::new(path).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, format!("{v:.3}"));
}

fn load_wm(path: &str) -> f64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .unwrap_or(0.0)
}

fn adb_sh(cmd: &str) -> Option<String> {
    let out = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .stdin(Stdio::null())   // podman exec -i 会读 stdin，必须断开，否则一直挂着
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// 盒子重启后 blescan 不自启、定位开关复位，这里兜住（原版 ensure_app）
fn ensure_app(adb: &str) {
    let n = adb_sh(&format!("{adb} \"ps -A | grep -c zxtt.blescan\" 2>/dev/null"));
    if let Some(n) = n {
        if n.trim().parse::<u32>().ok() == Some(0) {
            eprintln!("[bridge] blescan 不在，拉起");
            adb_sh(&format!("{adb} \"settings put secure location_mode 3\""));
            adb_sh(&format!("{adb} \"am start -n zxtt.blescan/.MainActivity\""));
        }
    }
}

pub fn start() {
    let shadow = flag("RT_BRIDGE_SHADOW");
    std::thread::spawn(move || run_loop(shadow));
}

fn run_loop(shadow: bool) {
    let adb = env_or("RT_BRIDGE_ADB", DEF_ADB);
    let hub = env_or("RT_BRIDGE_HUB", DEF_HUB);
    let state = env_or("RT_BRIDGE_WM", DEF_STATE);
    let device = env_or("RT_BRIDGE_DEVICE", DEF_DEVICE);

    let mut wm = load_wm(&state);
    let mut backoff: u64 = 1;
    let mut last_check: Option<Instant> = None;
    eprintln!("[bridge] 启动 shadow={shadow} hub={hub} wm={state} wm0={wm:.3}");

    loop {
        if last_check.map(|t| t.elapsed() > Duration::from_secs(60)).unwrap_or(true) {
            ensure_app(&adb);
            last_check = Some(Instant::now());
        }

        let cmd = format!("{adb} \"logcat -s BLESCAN -T 1\"");
        let mut child = match Command::new("sh")
            .arg("-c")
            .arg(&cmd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[bridge] spawn 失败: {e}");
                std::thread::sleep(Duration::from_secs(backoff));
                backoff = (backoff * 2).min(30);
                continue;
            }
        };

        let started = Instant::now();
        if let Some(stdout) = child.stdout.take() {
            for line in BufReader::new(stdout).lines() {
                let Ok(raw) = line else { break };
                let Some((hex, ts)) = parse_line(&raw) else { continue };
                if ts <= wm {
                    continue;
                }
                if shadow {
                    eprintln!("[bridge] shadow frame {hex} ts={ts:.3}");
                } else {
                    match post_frame(&hub, &hex, ts, &device) {
                        Some(r) => {
                            let code = r.lines().next().unwrap_or("");
                            eprintln!("[bridge] post {hex} ts={ts:.3} {code}");
                        }
                        None => eprintln!("[bridge] post 失败 {hex}"),
                    }
                }
                wm = ts;
                if !shadow {
                    save_wm(&state, wm); // shadow 模式绝不写水位，免得把生产的水位顶高
                }
                backoff = 1;
            }
        }
        let _ = child.kill();
        let _ = child.wait();

        if started.elapsed().as_secs() > 30 {
            backoff = 1;
        }
        std::thread::sleep(Duration::from_secs(backoff));
        backoff = (backoff * 2).min(30);
    }
}
