// wss.rs: rustls 传输 + WebSocket 客户端 + 简易 HTTPS POST
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use rustls::{ClientConnection, StreamOwned};

pub struct Tls {
    s: StreamOwned<ClientConnection, TcpStream>,
}

impl Tls {
    pub fn connect(host: &str, port: u16, timeout: u64) -> Result<Tls, String> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        // 额外根证书：RT_CA_FILE=/path/ca.pem[:/path2.pem]
        // 企业出网网关（如 alb-outbound-gateway CA）做 TLS 中间人时，webpki-roots 里的公有根验不过，
        // 把自己的根证书 PEM 接进来即可；不设置时行为不变（仍全程校验）。
        if let Ok(list) = std::env::var("RT_CA_FILE") {
            for path in list.split(':').filter(|s| !s.trim().is_empty()) {
                match std::fs::read(path) {
                    Ok(data) => {
                        let mut n = 0usize;
                        for der in pem_certs(&data) {
                            if roots
                                .add(rustls_pki_types::CertificateDer::from(der))
                                .is_ok()
                            {
                                n += 1;
                            }
                        }
                        if std::env::var("RT_DEBUG").map(|v| v == "1").unwrap_or(false) {
                            eprintln!("[wss] RT_CA_FILE {path} 载入 {n} 张根证书");
                        }
                    }
                    Err(e) => eprintln!("[wss] RT_CA_FILE 读取失败 {path}: {e}"),
                }
            }
        }
        let cfg = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let sn = rustls_pki_types::ServerName::try_from(host.to_string())
            .map_err(|e| format!("sni: {e}"))?;
        let conn = ClientConnection::new(Arc::new(cfg), sn).map_err(|e| format!("tls: {e}"))?;
        // 逐个地址尝试，IPv4 优先：本机 IPv6 出口不通时避免卡在 SYN-SENT 几百秒
        let addrs: Vec<std::net::SocketAddr> =
            std::net::ToSocketAddrs::to_socket_addrs(&(host, port))
                .map_err(|e| format!("dns: {e}"))?
                .collect();
        let ordered: Vec<std::net::SocketAddr> = addrs
            .iter()
            .filter(|a| a.is_ipv4())
            .cloned()
            .chain(addrs.iter().filter(|a| a.is_ipv6()).cloned())
            .collect();
        let mut tcp: Option<TcpStream> = None;
        for a in ordered {
            if let Ok(st) = TcpStream::connect_timeout(&a, Duration::from_secs(5)) {
                tcp = Some(st);
                break;
            }
        }
        let tcp = tcp.ok_or_else(|| "tcp: all addr failed".to_string())?;
        tcp.set_read_timeout(Some(Duration::from_secs(timeout))).ok();
        tcp.set_write_timeout(Some(Duration::from_secs(timeout))).ok();
        Ok(Tls {
            s: StreamOwned::new(conn, tcp),
        })
    }

    pub fn send(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.s.write_all(b)?;
        self.s.flush()
    }

    pub fn recv(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.s.read(buf)
    }
}

pub fn rand_bytes(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b
}

const B64C: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64(b: &[u8]) -> String {
    let mut s = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(B64C[((n >> (18 - i * 6)) & 63) as usize] as char);
        }
    }
    s
}

pub fn uuid4() -> String {
    let b = rand_bytes(16);
    let mut s = String::new();
    for (i, x) in b.iter().enumerate() {
        if i == 4 || i == 6 || i == 8 || i == 10 {
            s.push('-');
        }
        s.push_str(&format!("{:02x}", x));
    }
    s
}

pub struct Ws {
    t: Tls,
    buf: Vec<u8>,
}

impl Ws {
    pub fn connect(host: &str, path_query: &str, cookie: &str, ua: &str) -> Result<Ws, String> {
        let mut t = Tls::connect(host, 443, 5)?;
        let key = b64(&rand_bytes(16));
        let req = format!(
            "GET {path_query} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: pbbp2\r\n\
Origin: chrome://doubao-js-runtime\r\nCookie: {cookie}\r\nUser-Agent: {ua}\r\n\r\n"
        );
        t.send(req.as_bytes()).map_err(|e| format!("hs send: {e}"))?;
        let mut head = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            let n = t.recv(&mut tmp).map_err(|e| format!("hs recv: {e}"))?;
            if n == 0 {
                return Err("hs closed".into());
            }
            head.extend_from_slice(&tmp[..n]);
            if head.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
            if head.len() > 65536 {
                return Err("hs too long".into());
            }
        }
        let line = String::from_utf8_lossy(&head)
            .lines()
            .next()
            .unwrap_or("")
            .to_string();
        if !line.contains("101") {
            let full = String::from_utf8_lossy(&head).replace("\r\n", " | ");
            return Err(format!(
                "handshake: {line} :: {}",
                full.chars().take(400).collect::<String>()
            ));
        }
        Ok(Ws {
            t,
            buf: Vec::new(),
        })
    }

    fn fill(&mut self, n: usize) -> Result<(), String> {
        let mut tmp = [0u8; 8192];
        while self.buf.len() < n {
            match self.t.recv(&mut tmp) {
                Ok(0) => return Err("ws closed".into()),
                Ok(r) => self.buf.extend_from_slice(&tmp[..r]),
                Err(e) => {
                    // 读超时在两种平台上是两种东西，必须按 kind 判，不能按文案：
                    //   Linux  EAGAIN        -> WouldBlock, "Resource temporarily unavailable (os error 11)"
                    //   Windows WSAETIMEDOUT -> TimedOut,   "由于连接方在一段时间后没有正确答复…(os error 10060)"
                    // 以前只匹配英文字符串，中文 Windows 一个都命中不了，
                    // 于是每 5s 静默超时都被当致命错误 -> break -> 重连，日志里就是满屏 os error 10060。
                    let idle = matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) || {
                        let s = e.to_string();
                        s.contains("timed out")
                            || s.contains("Would block")
                            || s.contains("temporarily")
                            || s.contains("Try again")
                            || s.contains("os error 11")
                            || s.contains("os error 10060")
                    };
                    if self.buf.is_empty() && idle {
                        return Err("idle".into());
                    }
                    return Err(format!("ws recv: {e}"));
                }
            }
        }
        Ok(())
    }

    pub fn send_frame(&mut self, op: u8, payload: &[u8]) -> Result<(), String> {
        let mut o = Vec::new();
        o.push(0x80 | op);
        let n = payload.len();
        if n < 126 {
            o.push(0x80 | n as u8);
        } else if n < 65536 {
            o.push(0x80 | 126);
            o.extend_from_slice(&(n as u16).to_be_bytes());
        } else {
            o.push(0x80 | 127);
            o.extend_from_slice(&(n as u64).to_be_bytes());
        }
        let mask = rand_bytes(4);
        o.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            o.push(b ^ mask[i % 4]);
        }
        self.t.send(&o).map_err(|e| format!("ws send: {e}"))
    }

    pub fn recv_frame(&mut self) -> Result<(u8, Vec<u8>), String> {
        self.fill(2)?;
        let op = self.buf[0] & 0x0f;
        let mut ln = (self.buf[1] & 0x7f) as usize;
        let mut off = 2usize;
        if ln == 126 {
            self.fill(4)?;
            ln = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
            off = 4;
        } else if ln == 127 {
            self.fill(10)?;
            let mut a = [0u8; 8];
            a.copy_from_slice(&self.buf[2..10]);
            ln = u64::from_be_bytes(a) as usize;
            off = 10;
        }
        self.fill(off + ln)?;
        let data = self.buf[off..off + ln].to_vec();
        self.buf.drain(..off + ln);
        Ok((op, data))
    }
}

/// 简易 HTTPS POST：Connection: close，一次读完，返回响应体
pub fn https_post(
    host: &str,
    path_query: &str,
    cookie: &str,
    ua: &str,
    body: &str,
    timeout: u64,
) -> Result<String, String> {
    let mut t = Tls::connect(host, 443, timeout)?;
    let req = format!(
        "POST {path_query} HTTP/1.1\r\nHost: {host}\r\nCookie: {cookie}\r\nUser-Agent: {ua}\r\n\
Content-Type: application/json\r\nAccept: */*\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    t.send(req.as_bytes()).map_err(|e| format!("post send: {e}"))?;
    let mut all = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        match t.recv(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                all.extend_from_slice(&tmp[..n]);
                if all.len() > 4_000_000 {
                    break;
                }
            }
            Err(e) => {
                if all.is_empty() {
                    return Err(format!("post recv: {e}"));
                }
                break;
            }
        }
    }
    let pos = all
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("no header end")?;
    Ok(String::from_utf8_lossy(&all[pos + 4..]).to_string())
}


/// 简易 HTTPS GET：Connection: close，一次读完，返回响应体
pub fn https_get(
    host: &str,
    path_query: &str,
    cookie: &str,
    ua: &str,
    timeout: u64,
) -> Result<String, String> {
    let mut t = Tls::connect(host, 443, timeout)?;
    let req = format!(
        "GET {path_query} HTTP/1.1\r\nHost: {host}\r\nCookie: {cookie}\r\nUser-Agent: {ua}\r\n\
Accept: */*\r\nConnection: close\r\n\r\n"
    );
    t.send(req.as_bytes()).map_err(|e| format!("get send: {e}"))?;
    let mut all = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        match t.recv(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                all.extend_from_slice(&tmp[..n]);
                if all.len() > 4_000_000 {
                    break;
                }
            }
            Err(e) => {
                if all.is_empty() {
                    return Err(format!("get recv: {e}"));
                }
                break;
            }
        }
    }
    let pos = all
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("no header end")?;
    Ok(String::from_utf8_lossy(&all[pos + 4..]).to_string())
}

/// 极简 PEM 证书提取：不引入额外依赖（离线/容器里也能编）。
/// 抓 `-----BEGIN CERTIFICATE-----` … `-----END CERTIFICATE-----`，去空白后 base64 解码。
fn pem_certs(data: &[u8]) -> Vec<Vec<u8>> {
    let text = String::from_utf8_lossy(data);
    let mut out = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with("-----BEGIN") && l.contains("CERTIFICATE") {
            inside = true;
            cur.clear();
            continue;
        }
        if l.starts_with("-----END") && l.contains("CERTIFICATE") {
            if inside {
                if let Some(b) = b64_decode(&cur) {
                    if !b.is_empty() {
                        out.push(b);
                    }
                }
            }
            inside = false;
            cur.clear();
            continue;
        }
        if inside {
            cur.extend(l.bytes().filter(|c| !c.is_ascii_whitespace()));
        }
    }
    out
}

fn b64_decode(s: &[u8]) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u8> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        })
    }
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for &c in s {
        if c == b'=' {
            break;
        }
        let v = val(c)? as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}
