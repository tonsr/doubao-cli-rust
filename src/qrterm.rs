//! 极简 PNG → 终端二维码
//!
//! passport 的 `get_qrcode` 只回一张内联 PNG（512×512、8bit、非交错、RGB），设备上又看不到图片，
//! 所以这里自带一个最小 PNG 解码（zlib inflate + 反滤波）把图还原成像素，再按模块格转成终端字符画，
//! 直接打印到控制台让用户扫。零外部 crate —— 容器/离线环境也能编译。

// ==================== inflate（RFC1951 子集：stored / fixed / dynamic） ====================

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
    buf: u32,
    cnt: u32,
}

impl<'a> Bits<'a> {
    fn new(d: &'a [u8]) -> Self {
        Bits { d, pos: 0, buf: 0, cnt: 0 }
    }
    fn bit(&mut self) -> Result<u32, String> {
        if self.cnt == 0 {
            if self.pos >= self.d.len() {
                return Err("inflate: 数据提前结束".into());
            }
            self.buf = self.d[self.pos] as u32;
            self.pos += 1;
            self.cnt = 8;
        }
        let b = self.buf & 1;
        self.buf >>= 1;
        self.cnt -= 1;
        Ok(b)
    }
    fn bits(&mut self, n: u32) -> Result<u32, String> {
        let mut v = 0u32;
        for i in 0..n {
            v |= self.bit()? << i;
        }
        Ok(v)
    }
    fn align(&mut self) {
        self.cnt = 0;
    }
}

struct Huff {
    count: [u16; 16],
    sym: Vec<u16>,
}

impl Huff {
    fn build(lengths: &[u16]) -> Huff {
        let mut count = [0u16; 16];
        for &l in lengths {
            count[l as usize] += 1;
        }
        count[0] = 0;
        let mut offs = [0u16; 16];
        for i in 1..16 {
            offs[i] = offs[i - 1] + count[i - 1];
        }
        let mut sym = vec![0u16; lengths.len()];
        for (i, &l) in lengths.iter().enumerate() {
            if l != 0 {
                sym[offs[l as usize] as usize] = i as u16;
                offs[l as usize] += 1;
            }
        }
        Huff { count, sym }
    }
    fn decode(&self, s: &mut Bits) -> Result<u16, String> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0i32;
        for len in 1..16 {
            code |= s.bit()? as i32;
            let count = self.count[len] as i32;
            if code - first < count {
                return Ok(self.sym[(index + (code - first)) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("inflate: huffman 解码失败".into())
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
    131, 163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
    13, 13,
];

fn inflate(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 2 {
        return Err("zlib: 太短".into());
    }
    // zlib 头：2 字节（CMF/FLG），跳过
    let mut s = Bits::new(&data[2..]);
    let mut out: Vec<u8> = Vec::with_capacity(1 << 18);
    loop {
        let last = s.bit()?;
        let typ = s.bits(2)?;
        match typ {
            0 => {
                s.align();
                if s.pos + 4 > s.d.len() {
                    return Err("stored: 头越界".into());
                }
                let len = (s.d[s.pos] as usize) | ((s.d[s.pos + 1] as usize) << 8);
                s.pos += 4;
                if s.pos + len > s.d.len() {
                    return Err("stored: 数据越界".into());
                }
                out.extend_from_slice(&s.d[s.pos..s.pos + len]);
                s.pos += len;
            }
            1 | 2 => {
                let (lit, dist) = if typ == 1 {
                    let mut l = [0u16; 288];
                    for (i, v) in l.iter_mut().enumerate() {
                        *v = match i {
                            0..=143 => 8,
                            144..=255 => 9,
                            256..=279 => 7,
                            _ => 8,
                        };
                    }
                    let d = [5u16; 30];
                    (Huff::build(&l), Huff::build(&d))
                } else {
                    let hlit = s.bits(5)? as usize + 257;
                    let hdist = s.bits(5)? as usize + 1;
                    let hclen = s.bits(4)? as usize + 4;
                    const ORD: [usize; 19] =
                        [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
                    let mut cl = [0u16; 19];
                    for i in 0..hclen {
                        cl[ORD[i]] = s.bits(3)? as u16;
                    }
                    let clh = Huff::build(&cl);
                    let mut lens = vec![0u16; hlit + hdist];
                    let mut i = 0;
                    while i < hlit + hdist {
                        let sym = clh.decode(&mut s)?;
                        match sym {
                            0..=15 => {
                                lens[i] = sym;
                                i += 1;
                            }
                            16 => {
                                if i == 0 {
                                    return Err("dynamic: 重复无前值".into());
                                }
                                let prev = lens[i - 1];
                                let n = 3 + s.bits(2)? as usize;
                                for _ in 0..n {
                                    if i >= lens.len() {
                                        break;
                                    }
                                    lens[i] = prev;
                                    i += 1;
                                }
                            }
                            17 => {
                                let n = 3 + s.bits(3)? as usize;
                                i += n;
                            }
                            _ => {
                                let n = 11 + s.bits(7)? as usize;
                                i += n;
                            }
                        }
                    }
                    (
                        Huff::build(&lens[..hlit]),
                        Huff::build(&lens[hlit..hlit + hdist]),
                    )
                };
                loop {
                    let sym = lit.decode(&mut s)?;
                    if sym < 256 {
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else {
                        let idx = (sym - 257) as usize;
                        if idx >= LEN_BASE.len() {
                            return Err("长度码越界".into());
                        }
                        let len = LEN_BASE[idx] as usize + s.bits(LEN_EXTRA[idx] as u32)? as usize;
                        let dsym = dist.decode(&mut s)? as usize;
                        if dsym >= DIST_BASE.len() {
                            return Err("距离码越界".into());
                        }
                        let d = DIST_BASE[dsym] as usize + s.bits(DIST_EXTRA[dsym] as u32)? as usize;
                        if d > out.len() {
                            return Err("距离回看越界".into());
                        }
                        let start = out.len() - d;
                        for k in 0..len {
                            let b = out[start + k];
                            out.push(b);
                        }
                    }
                }
            }
            _ => return Err("inflate: 非法块类型".into()),
        }
        if last == 1 {
            break;
        }
    }
    Ok(out)
}

// ==================== PNG 解码（8bit、非交错） ====================

pub struct Img {
    pub w: usize,
    pub h: usize,
    /// 每像素一个字节的灰度
    pub gray: Vec<u8>,
}

fn paeth(a: i32, b: i32, c: i32) -> i32 {
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

pub fn decode_png(d: &[u8]) -> Result<Img, String> {
    if d.len() < 8 || &d[..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("不是 PNG".into());
    }
    let mut i = 8usize;
    let mut w = 0usize;
    let mut h = 0usize;
    let mut bd = 0u8;
    let mut ct = 0u8;
    let mut interlace = 0u8;
    let mut plte: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();
    while i + 8 <= d.len() {
        let ln = u32::from_be_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]) as usize;
        let typ = &d[i + 4..i + 8];
        let start = i + 8;
        if start + ln > d.len() {
            break;
        }
        let data = &d[start..start + ln];
        match typ {
            b"IHDR" if ln >= 13 => {
                w = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
                h = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize;
                bd = data[8];
                ct = data[9];
                interlace = data[12];
            }
            b"PLTE" => plte = data.to_vec(),
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        i = start + ln + 4;
    }
    if w == 0 || h == 0 {
        return Err("PNG 缺 IHDR".into());
    }
    if interlace != 0 {
        return Err("不支持交错 PNG".into());
    }
    let channels = match ct {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => return Err(format!("不支持的 color type {ct}")),
    };
    if bd != 8 {
        return Err(format!("不支持的位深 {bd}"));
    }
    let bpp = channels;
    let stride = w * bpp;
    let raw = inflate(&idat)?;
    if raw.len() < h * (stride + 1) {
        return Err(format!("像素数据不足 {} < {}", raw.len(), h * (stride + 1)));
    }
    // 反滤波
    let mut cur = vec![0u8; stride];
    let mut prev = vec![0u8; stride];
    let mut gray = vec![0u8; w * h];
    for y in 0..h {
        let off = y * (stride + 1);
        let f = raw[off];
        let line = &raw[off + 1..off + 1 + stride];
        for x in 0..stride {
            let a = if x >= bpp { cur[x - bpp] as i32 } else { 0 };
            let b = prev[x] as i32;
            let c = if x >= bpp { prev[x - bpp] as i32 } else { 0 };
            let v = line[x] as i32;
            let out = match f {
                0 => v,
                1 => v + a,
                2 => v + b,
                3 => v + (a + b) / 2,
                4 => v + paeth(a, b, c),
                _ => return Err(format!("非法滤波类型 {f}")),
            };
            cur[x] = (out & 0xff) as u8;
        }
        for x in 0..w {
            let g = match ct {
                0 | 4 => cur[x * bpp],
                2 | 6 => {
                    let (r, gg, bb) =
                        (cur[x * bpp] as u32, cur[x * bpp + 1] as u32, cur[x * bpp + 2] as u32);
                    ((r * 299 + gg * 587 + bb * 114) / 1000) as u8
                }
                3 => {
                    let idx = cur[x] as usize * 3;
                    if idx + 2 < plte.len() {
                        let (r, gg, bb) =
                            (plte[idx] as u32, plte[idx + 1] as u32, plte[idx + 2] as u32);
                        ((r * 299 + gg * 587 + bb * 114) / 1000) as u8
                    } else {
                        255
                    }
                }
                _ => 255,
            };
            gray[y * w + x] = g;
        }
        std::mem::swap(&mut cur, &mut prev);
        cur.iter_mut().for_each(|b| *b = 0);
    }
    Ok(Img { w, h, gray })
}

// ==================== 转终端字符画 ====================

const DARK_T: u8 = 128;

/// 按"格内一致性"搜索最佳模块数：正确网格下每格四邻域与格心同色，
/// 错网格会跨模块边界、一致性明显下降。只试标准二维码尺寸 21+4k。
fn best_grid(img: &Img) -> usize {
    let dark = |x: usize, y: usize| img.gray[y * img.w + x] < DARK_T;
    let mut best_n = 0usize;
    let mut best_s = -1.0f64;
    let mut n = 21usize;
    while n <= 177 {
        let sx = img.w as f64 / n as f64;
        let sy = img.h as f64 / n as f64;
        if sx < 1.5 {
            break;
        }
        let mut same = 0u32;
        let mut tot = 0u32;
        for r in 0..n {
            for c in 0..n {
                let cx = ((c as f64 + 0.5) * sx) as usize;
                let cy = ((r as f64 + 0.5) * sy) as usize;
                let cx = cx.min(img.w - 1);
                let cy = cy.min(img.h - 1);
                let base = dark(cx, cy);
                for (dx, dy) in [(-0.3f64, 0.0f64), (0.3, 0.0), (0.0, -0.3), (0.0, 0.3)] {
                    let x = (((c as f64 + 0.5 + dx) * sx) as usize).min(img.w - 1);
                    let y = (((r as f64 + 0.5 + dy) * sy) as usize).min(img.h - 1);
                    if dark(x, y) == base {
                        same += 1;
                    }
                    tot += 1;
                }
            }
        }
        let sc = same as f64 / tot as f64;
        if sc > best_s {
            best_s = sc;
            best_n = n;
        }
        n += 4;
    }
    if best_n == 0 {
        29
    } else {
        best_n
    }
}

/// 渲染成终端字符画：一格一个字符宽、两格一个字符高（用 ▀ ▄ █），
/// 每个字符正好代表"1 模块宽 × 2 模块高"，比例与真码一致，可直接扫。
/// 深色终端请反色阅读（黑块=空白、亮块=实心）；扫不动就用打印出来的链接。
pub fn to_art(img: &Img) -> Result<String, String> {
    let dark = |x: usize, y: usize| img.gray[y * img.w + x] < DARK_T;
    let n = best_grid(img);
    let sx = img.w as f64 / n as f64;
    let sy = img.h as f64 / n as f64;
    let cell = |r: usize, c: usize| -> bool {
        let x = (((c as f64 + 0.5) * sx) as usize).min(img.w - 1);
        let y = (((r as f64 + 0.5) * sy) as usize).min(img.h - 1);
        dark(x, y)
    };
    let invert = std::env::var("RT_QR_FORCE_DARK").is_ok();
    let mut out = String::new();
    let pad = " ".repeat(n + 2);
    out.push_str(&pad);
    out.push('\n');
    let mut r = 0usize;
    while r < n {
        out.push(' ');
        for c in 0..n {
            let up = cell(r, c);
            let dn = if r + 1 < n { cell(r + 1, c) } else { false };
            let ch = match (up, dn) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            };
            // 默认输出"反色"版：深色终端里黑块显示为空白、亮块为实心，手机能扫；
            // 浅色终端或扫不动时设 RT_QR_INVERT=1 换成正色（黑块=实心）。
            out.push(if invert {
                ch
            } else {
                match ch {
                    '█' => ' ',
                    ' ' => '█',
                    '▀' => '▄',
                    '▄' => '▀',
                    c => c,
                }
            });
        }
        out.push(' ');
        out.push('\n');
        r += 2;
    }
    out.push_str(&pad);
    out.push('\n');
    Ok(out)
}

/// 一步到位：从 PNG 字节到可直接 println! 的字符画
pub fn art_from_png(d: &[u8]) -> Result<String, String> {
    to_art(&decode_png(d)?)
}
