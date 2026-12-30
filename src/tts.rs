//! tts-relay 迁移版：GET /tts?text=&voice=&stream=1 与 GET /health
//!
//! 缓存规则与 python 版完全一致：sha1(f"{voice}\n{text}") + ".mp3"，落在 /media/storage/tts/cache，
//! 文件 >512 字节才算命中。冷合成走一次性 python 助手（/media/storage/tts/edge_stream.py），
//! 边读它的 stdout 边往客户端吐，同时写缓存 —— 常驻内存里不再有 python。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::time::Duration;

const DEF_PORT: u16 = 8920;
const DEF_VOICE: &str = "zh-CN-XiaoxiaoNeural";
const MAX_CHARS: usize = 200;
const DEF_CACHE: &str = "/media/storage/tts/cache";
const DEF_HELPER: &str = "/media/storage/tts/edge_stream.py";

fn env_or(k: &str, d: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| d.to_string())
}

fn cache_dir() -> String {
    env_or("RT_TTS_CACHE", DEF_CACHE)
}

fn helper() -> String {
    env_or("RT_TTS_HELPER", DEF_HELPER)
}

// ---------- SHA-1（只为了和 python 的 hashlib.sha1 对齐，不引 crate） ----------
fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for i in 0..80 {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = String::with_capacity(40);
    for v in h.iter() {
        out.push_str(&format!("{v:08x}"));
    }
    out
}

fn cache_path(voice: &str, text: &str) -> String {
    format!("{}/{}.mp3", cache_dir(), sha1_hex(format!("{voice}\n{text}").as_bytes()))
}

fn read_cached(path: &str) -> Option<Vec<u8>> {
    let md = std::fs::metadata(path).ok()?;
    if md.len() <= 512 {
        return None;
    }
    std::fs::read(path).ok()
}

fn voice_ok(v: &str) -> bool {
    // ^[A-Za-z]{2,3}-[A-Za-z]{2,4}-[A-Za-z]{2,20}Neural$
    let parts: Vec<&str> = v.split('-').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty()) {
        return false;
    }
    let last = parts[2];
    let Some(name) = last.strip_suffix("Neural") else { return false };
    parts[0].len() >= 2
        && parts[0].len() <= 3
        && parts[1].len() >= 2
        && parts[1].len() <= 4
        && name.len() >= 2
        && name.len() <= 20
        && parts.iter().all(|p| p.chars().all(|c| c.is_ascii_alphabetic()))
        && name.chars().all(|c| c.is_ascii_alphabetic())
}

// ---------- HTTP ----------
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

fn query_param(q: &str, key: &str) -> Option<String> {
    for kv in q.split('&') {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        if k == key {
            return Some(pct_decode(v));
        }
    }
    None
}

fn send_json(stream: &mut TcpStream, code: &str, body: &str) {
    let out = format!(
        "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(out.as_bytes());
}

fn send_bytes(stream: &mut TcpStream, code: &str, ctype: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {code}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn start_chunked(stream: &mut TcpStream) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nTransfer-Encoding: chunked\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
    let _ = stream.write_all(head.as_bytes());
}

fn write_chunk(stream: &mut TcpStream, data: &[u8]) -> std::io::Result<()> {
    stream.write_all(format!("{:X}\r\n", data.len()).as_bytes())?;
    stream.write_all(data)?;
    stream.write_all(b"\r\n")?;
    stream.flush()
}

fn end_chunked(stream: &mut TcpStream) {
    let _ = stream.write_all(b"0\r\n\r\n");
    let _ = stream.flush();
}

/// 起一个一次性 python 助手，边读 stdout 边回调，返回累计字节
fn synth_stream(text: &str, voice: &str, mut on_chunk: impl FnMut(&[u8])) -> Result<usize, String> {
    let mut child = Command::new("python3")
        .arg(helper())
        .arg(text)
        .arg(voice)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn: {e}"))?;

    let mut total = 0usize;
    if let Some(mut out) = child.stdout.take() {
        let mut buf = [0u8; 8192];
        loop {
            match out.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    total += n;
                    on_chunk(&buf[..n]);
                }
                Err(e) => return Err(format!("read: {e}")),
            }
        }
    }
    let status = child.wait().map_err(|e| format!("wait: {e}"))?;
    let mut errbuf = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut errbuf);
    }
    if !status.success() && total == 0 {
        return Err(format!("合成失败: {}", errbuf.trim().chars().take(180).collect::<String>()));
    }
    Ok(total)
}

fn handle_tts(stream: &mut TcpStream, q: &str) {
    let text = query_param(q, "text").unwrap_or_default().trim().to_string();
    let mut voice = query_param(q, "voice").unwrap_or_default().trim().to_string();
    if !voice_ok(&voice) {
        voice = DEF_VOICE.to_string();
    }
    let stream_flag = matches!(
        query_param(q, "stream").unwrap_or_default().as_str(),
        "1" | "true" | "yes"
    );
    if text.is_empty() {
        return send_json(stream, "400 Bad Request", "{\"ok\":false,\"error\":\"text is required\"}");
    }
    let text: String = text.chars().take(MAX_CHARS).collect();

    let path = cache_path(&voice, &text);
    if let Some(whole) = read_cached(&path) {
        if stream_flag {
            start_chunked(stream);
            if write_chunk(stream, &whole).is_err() {
                return;
            }
            return end_chunked(stream);
        }
        return send_bytes(stream, "200 OK", "audio/mpeg", &whole);
    }

    // 冷合成：先落临时文件，再按 stream 与否分别吐
    let dir = cache_dir();
    let _ = std::fs::create_dir_all(&dir);
    let tmp = format!("{path}.{}.tmp", std::process::id());
    let mut f = match std::fs::File::create(&tmp) {
        Ok(f) => f,
        Err(e) => {
            return send_json(
                stream,
                "500 Internal Server Error",
                &format!("{{\"ok\":false,\"error\":\"tmp: {e}\"}}"),
            )
        }
    };

    if stream_flag {
        start_chunked(stream);
        let mut broken = false;
        let res = synth_stream(&text, &voice, |chunk| {
            let _ = f.write_all(chunk);
            if !broken && write_chunk(stream, chunk).is_err() {
                broken = true; // 客户端跑了（又来了新消息），缓存照写，不中断合成
            }
        });
        end_chunked(stream);
        let _ = f.flush();
        drop(f);
        match res {
            Ok(n) if n > 512 => {
                let _ = std::fs::rename(&tmp, &path);
            }
            _ => {
                let _ = std::fs::remove_file(&tmp);
            }
        }
        return;
    }

    let res = synth_stream(&text, &voice, |chunk| {
        let _ = f.write_all(chunk);
    });
    let _ = f.flush();
    drop(f);
    match res {
        Ok(n) if n > 512 => {
            let _ = std::fs::rename(&tmp, &path);
            match std::fs::read(&path) {
                Ok(data) => send_bytes(stream, "200 OK", "audio/mpeg", &data),
                Err(e) => send_json(
                    stream,
                    "500 Internal Server Error",
                    &format!("{{\"ok\":false,\"error\":\"read: {e}\"}}"),
                ),
            }
        }
        Ok(_) => {
            let _ = std::fs::remove_file(&tmp);
            send_json(stream, "502 Bad Gateway", "{\"ok\":false,\"error\":\"empty synthesis\"}");
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            send_json(
                stream,
                "502 Bad Gateway",
                &format!("{{\"ok\":false,\"error\":\"{}\"}}", e.replace('"', "'")),
            );
        }
    }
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

    match path {
        "/health" => {
            let body = format!("{{\"ok\":true,\"port\":{},\"engine\":\"rust\"}}", port());
            send_json(&mut stream, "200 OK", &body);
        }
        "/tts" => handle_tts(&mut stream, q),
        _ => send_json(&mut stream, "404 Not Found", "{\"ok\":false,\"error\":\"use /tts?text=\"}"),
    }
}

fn port() -> u16 {
    std::env::var("RT_TTS_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(DEF_PORT)
}

pub fn start() {
    let p = port();
    std::thread::spawn(move || match TcpListener::bind(("0.0.0.0", p)) {
        Ok(listener) => {
            eprintln!("[tts] listening 0.0.0.0:{p} cache={}", cache_dir());
            for conn in listener.incoming() {
                if let Ok(stream) = conn {
                    std::thread::spawn(move || handle(stream));
                }
            }
        }
        Err(e) => eprintln!("[tts] bind {p} 失败: {e}"),
    });
}
