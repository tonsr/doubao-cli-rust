//! 图片上传链路（ImageX）：prepare_upload 签 STS → ApplyImageUpload → 上传字节 → CommitImageUpload
//! 真值见 /media/storage/docs/doubao-cli/truth/图片上传链路.md
use serde_json::Value;
use std::io::Write;
use std::process::{Command, Stdio};

const REGION: &str = "cn-north-1";
const SERVICE: &str = "imagex";

// ---------------- SHA256 ----------------
const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bitlen = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bitlen.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for i in 0..8 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    out
}

pub fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k = if key.len() > 64 { sha256(key).to_vec() } else { key.to_vec() };
    k.resize(64, 0);
    let mut ipad = Vec::with_capacity(64 + data.len());
    let mut opad = Vec::with_capacity(64 + 32);
    for b in &k {
        ipad.push(b ^ 0x36);
        opad.push(b ^ 0x5c);
    }
    ipad.extend_from_slice(data);
    let ih = sha256(&ipad);
    opad.extend_from_slice(&ih);
    sha256(&opad)
}

pub fn hex(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push(H[(x >> 4) as usize] as char);
        s.push(H[(x & 0x0f) as usize] as char);
    }
    s
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let m = crc & 1;
            crc >>= 1;
            if m == 1 {
                crc ^= 0xedb8_8320;
            }
        }
    }
    !crc
}

// ---------------- UTC 时间 ----------------
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 返回 (20261231T014240Z, 20261231)
pub fn utc_stamps() -> (String, String) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    (
        format!("{:04}{:02}{:02}T{:02}{:02}{:02}Z", y, m, d, rem / 3600, (rem % 3600) / 60, rem % 60),
        format!("{:04}{:02}{:02}", y, m, d),
    )
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------- 编码 / 签名 ----------------
pub fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' || c == '~' {
            o.push(c);
        } else {
            o.push_str(&format!("%{:02X}", b));
        }
    }
    o
}

fn dec(s: &str) -> String {
    let bs = s.as_bytes();
    let mut o = Vec::new();
    let mut i = 0;
    while i < bs.len() {
        if bs[i] == b'%' && i + 2 < bs.len() {
            let h = (bs[i + 1] as char).to_digit(16);
            let l = (bs[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (h, l) {
                o.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        o.push(bs[i]);
        i += 1;
    }
    String::from_utf8_lossy(&o).to_string()
}

pub fn split_url(url: &str) -> (String, String, Vec<(String, String)>) {
    let rest = url.splitn(2, "://").nth(1).unwrap_or(url);
    let (host, pathq) = match rest.find(|c| c == '/' || c == '?') {
        Some(i) => (rest[..i].to_string(), rest[i..].to_string()),
        None => (rest.to_string(), "/".to_string()),
    };
    let (path, qs) = match pathq.find('?') {
        Some(i) => (pathq[..i].to_string(), pathq[i + 1..].to_string()),
        None => (pathq, String::new()),
    };
    let mut q = Vec::new();
    for kv in qs.split('&').filter(|x| !x.is_empty()) {
        match kv.find('=') {
            Some(i) => q.push((kv[..i].to_string(), dec(&kv[i + 1..]))),
            None => q.push((kv.to_string(), String::new())),
        }
    }
    (host, path, q)
}

pub fn canonical_query(q: &[(String, String)]) -> String {
    let mut v: Vec<(String, String)> = q.iter().map(|(k, x)| (enc(k), enc(x))).collect();
    v.sort();
    v.iter().map(|(k, x)| format!("{k}={x}")).collect::<Vec<_>>().join("&")
}

/// 返回 Authorization 头值；with_sha=true 时把 x-amz-content-sha256 计入 SignedHeaders（Commit 用）
pub fn sigv4(
    method: &str,
    url: &str,
    payload: &[u8],
    ak: &str,
    sk: &str,
    token: &str,
    amz: &str,
    ymd: &str,
    with_sha: bool,
) -> String {
    let (_host, path, q) = split_url(url);
    let cq = canonical_query(&q);
    let ph = hex(&sha256(payload));
    let mut ch = String::new();
    let signed = if with_sha {
        ch.push_str(&format!("x-amz-content-sha256:{ph}\n"));
        ch.push_str(&format!("x-amz-date:{amz}\n"));
        ch.push_str(&format!("x-amz-security-token:{token}\n"));
        "x-amz-content-sha256;x-amz-date;x-amz-security-token"
    } else {
        ch.push_str(&format!("x-amz-date:{amz}\n"));
        ch.push_str(&format!("x-amz-security-token:{token}\n"));
        "x-amz-date;x-amz-security-token"
    };
    let creq = format!("{method}\n{path}\n{cq}\n{ch}\n{signed}\n{ph}");
    let scope = format!("{ymd}/{REGION}/{SERVICE}/aws4_request");
    let sts = format!("AWS4-HMAC-SHA256\n{amz}\n{scope}\n{}", hex(&sha256(creq.as_bytes())));
    let k1 = hmac(format!("AWS4{sk}").as_bytes(), ymd.as_bytes());
    let k2 = hmac(&k1, REGION.as_bytes());
    let k3 = hmac(&k2, SERVICE.as_bytes());
    let k4 = hmac(&k3, b"aws4_request");
    let sig = hex(&hmac(&k4, sts.as_bytes()));
    format!("AWS4-HMAC-SHA256 Credential={ak}/{scope}, SignedHeaders={signed}, Signature={sig}")
}

// ---------------- curl ----------------
pub fn curl(
    url: &str,
    method: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    timeout: u64,
) -> Result<(u16, String), String> {
    let mut c = Command::new("curl");
    c.arg("-sS")
        .arg("--max-time")
        .arg(timeout.to_string())
        .arg("-X")
        .arg(method);
    for (k, v) in headers {
        c.arg("-H").arg(format!("{k}: {v}"));
    }
    if body.is_some() {
        c.arg("--data-binary").arg("@-");
    }
    c.arg("-w").arg("\n__C__%{http_code}");
    c.arg(url);
    c.stdin(if body.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut ch = c.spawn().map_err(|e| format!("curl spawn: {e}"))?;
    if let Some(b) = body {
        if let Some(si) = ch.stdin.as_mut() {
            let _ = si.write_all(b);
        }
        drop(ch.stdin.take());
    }
    let out = ch.wait_with_output().map_err(|e| format!("curl wait: {e}"))?;
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    let (txt, code) = match s.rfind("__C__") {
        Some(i) => (
            s[..i].trim_end().to_string(),
            s[i + 5..].trim().parse::<u16>().unwrap_or(0),
        ),
        None => (s.clone(), 0),
    };
    if code == 0 {
        return Err(format!(
            "curl code0: {}",
            String::from_utf8_lossy(&out.stderr).chars().take(200).collect::<String>()
        ));
    }
    Ok((code, txt))
}

// ---------------- 业务拼接 ----------------
pub fn apply_url(service_id: &str, size: usize, ext: &str, rnd: &str) -> String {
    format!(
        "https://www.doubao.com/top/v1?Action=ApplyImageUpload&Version=2018-08-01&ServiceId={service_id}\
&NeedFallback=true&FileSize={size}&FileExtension={ext}&s={rnd}"
    )
}

pub fn commit_url(service_id: &str) -> String {
    format!(
        "https://www.doubao.com/top/v1?Action=CommitImageUpload&Version=2018-08-01&ServiceId={service_id}"
    )
}

pub fn commit_body(session_key: &str) -> String {
    serde_json::json!({ "SessionKey": session_key }).to_string()
}

/// 从 STS2 token 里解出策略里的 service 信息（备用，当前直接吃 prepare_upload 的 data）
pub fn sts_of(v: &Value) -> Option<(String, String, String, String, String)> {
    let d = v.get("data")?;
    let t = d.get("upload_auth_token")?;
    Some((
        d.get("service_id").and_then(|x| x.as_str()).unwrap_or("a9rns2rl98").to_string(),
        t.get("access_key").and_then(|x| x.as_str())?.to_string(),
        t.get("secret_key").and_then(|x| x.as_str())?.to_string(),
        t.get("session_token").and_then(|x| x.as_str())?.to_string(),
        d.get("expired_time").and_then(|x| x.as_str()).unwrap_or("").to_string(),
    ))
}

pub fn b64d(s: &str) -> Vec<u8> {
    fn v(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut n = 0;
    for c in s.bytes() {
        if c == b'=' {
            break;
        }
        if let Some(x) = v(c) {
            acc = (acc << 6) | x as u32;
            n += 6;
            if n >= 8 {
                n -= 8;
                out.push((acc >> n) as u8);
            }
        }
    }
    out
}
