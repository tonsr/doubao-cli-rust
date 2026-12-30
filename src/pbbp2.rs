// pbbp2: 自研 protobuf 编解码（字段 1=SeqID 2=LogID 3=service 4=method 5=headers 7=enc 8=payload）
pub fn put_varint(out: &mut Vec<u8>, v: u64) {
    let mut x = v;
    loop {
        let b = (x & 0x7f) as u8;
        x >>= 7;
        if x == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn put_tag(out: &mut Vec<u8>, field: u32, wire: u8) {
    put_varint(out, ((field << 3) | wire as u32) as u64);
}

pub fn put_uint(out: &mut Vec<u8>, field: u32, v: u64) {
    put_tag(out, field, 0);
    put_varint(out, v);
}

pub fn put_bytes(out: &mut Vec<u8>, field: u32, b: &[u8]) {
    put_tag(out, field, 2);
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

fn read_varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut r: u64 = 0;
    let mut s = 0;
    loop {
        if *i >= b.len() {
            return None;
        }
        let x = b[*i];
        *i += 1;
        r |= ((x & 0x7f) as u64) << s;
        if x & 0x80 == 0 {
            return Some(r);
        }
        s += 7;
        if s > 63 {
            return None;
        }
    }
}

#[derive(Default, Debug)]
pub struct Frame {
    pub seq: u64,
    pub logid: u64,
    pub service: u64,
    pub method: u64,
    pub headers: Vec<(String, String)>,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn header(&self, k: &str) -> String {
        self.headers
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }

    pub fn payload_str(&self) -> String {
        String::from_utf8_lossy(&self.payload).to_string()
    }
}

pub fn decode(b: &[u8]) -> Frame {
    let mut f = Frame::default();
    let mut i = 0usize;
    while i < b.len() {
        let t = match read_varint(b, &mut i) {
            Some(v) => v,
            None => break,
        };
        let field = (t >> 3) as u32;
        let wire = (t & 7) as u8;
        match wire {
            0 => {
                let v = match read_varint(b, &mut i) {
                    Some(v) => v,
                    None => break,
                };
                match field {
                    1 => f.seq = v,
                    2 => f.logid = v,
                    3 => f.service = v,
                    4 => f.method = v,
                    _ => {}
                }
            }
            2 => {
                let ln = match read_varint(b, &mut i) {
                    Some(v) => v as usize,
                    None => break,
                };
                if i + ln > b.len() {
                    break;
                }
                let p = &b[i..i + ln];
                i += ln;
                match field {
                    5 => {
                        let mut j = 0usize;
                        let mut key = String::new();
                        while j < p.len() {
                            let t2 = match read_varint(p, &mut j) {
                                Some(v) => v,
                                None => break,
                            };
                            let f2 = (t2 >> 3) as u32;
                            let w2 = (t2 & 7) as u8;
                            if w2 != 2 {
                                break;
                            }
                            let l2 = match read_varint(p, &mut j) {
                                Some(v) => v as usize,
                                None => break,
                            };
                            if j + l2 > p.len() {
                                break;
                            }
                            let v2 = String::from_utf8_lossy(&p[j..j + l2]).to_string();
                            j += l2;
                            if f2 == 1 {
                                key = v2;
                            } else if f2 == 2 {
                                f.headers.push((key.clone(), v2));
                            }
                        }
                    }
                    8 => f.payload = p.to_vec(),
                    _ => {}
                }
            }
            5 => i += 4,
            1 => i += 8,
            _ => break,
        }
    }
    f
}

pub fn encode(
    seq: u64,
    logid: u64,
    service: u64,
    method: u64,
    headers: &[(&str, String)],
    payload: &[u8],
) -> Vec<u8> {
    let mut o = Vec::new();
    put_uint(&mut o, 1, seq);
    put_uint(&mut o, 2, logid);
    put_uint(&mut o, 3, service);
    put_uint(&mut o, 4, method);
    for (k, v) in headers {
        let mut h = Vec::new();
        put_bytes(&mut h, 1, k.as_bytes());
        put_bytes(&mut h, 2, v.as_bytes());
        put_bytes(&mut o, 5, &h);
    }
    if !payload.is_empty() {
        put_bytes(&mut o, 8, payload);
    }
    o
}
