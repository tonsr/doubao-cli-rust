//! 自举安装与扫码登录（不依赖内嵌 QuickJS，全平台可编）。
//!
//! `--install` / `--login` / `qr` 由 rt-poc 本体直接提供；只有"云电脑代产 ck"这一步需要
//! 内嵌 QuickJS 的签名能力，通过 `cloud` 回调注入：带 sign 特性的构建（rt-poc-sign）传闭包，
//! 纯执行器构建传 None，自动跳过往云电脑那条路。

use std::io::Read;
use std::time::Duration;

use serde_json::{json, Value};

use crate::platform;

/// 云电脑代产 ck 的回调：pcu / devid / devname / cookie -> (ck, apiq?)
pub type CloudCk = dyn Fn(&str, &str, &str, &str) -> Result<(String, Option<String>), String>;

fn call_cloud(
    cloud: Option<&CloudCk>,
    pcu: &str,
    devid: &str,
    name: &str,
    cookie: &str,
) -> Result<(String, Option<String>), String> {
    match cloud {
        Some(f) => f(pcu, devid, name, cookie),
        None => Err("该构建没有内嵌 QuickJS，云电脑代产 ck 不可用".to_string()),
    }
}

pub fn valid_dev_id(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty() && s.len() >= 10 && s.len() <= 20 && s.chars().all(|c| c.is_ascii_digit())
}

pub fn env_nonempty(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

pub fn env_flag(k: &str) -> bool {
    std::env::var(k)
        .map(|x| x == "1" || x.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// 16 位数字 device_id（纳秒时间戳前 16 位，实践上不冲突）
pub fn rand_id16() -> String {
    // 12 位时间纳秒 + 4 位随机尾，避免同纳秒内重复
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut t: String = n.to_string().chars().take(12).collect();
    while t.len() < 12 {
        t.push('0');
    }
    for b in rand_bytes(4) {
        t.push((b'0' + (b % 10)) as char);
    }
    t.chars().take(16).collect()
}

/// 32 位小写 hex pc_uuid
pub fn rand_hex32() -> String {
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
/// `os` / `os_version` / `os_arch` 取运行机真实值，不写死某一台机器（Windows 上跑就不能报 linux/aarch64）。
pub fn default_apiq(id: &str) -> String {
    let (_, os_ver) = platform::os_info();
    let os_ver = if os_ver.is_empty() { "unknown".to_string() } else { os_ver };
    format!(
        "device_platform=web&os={}&os_version={}&os_arch={}&doubao_device_platform=desktop&aid=1072024&real_aid=1072024&pkg_type=inhouse_version&device_id={id}&pc_version=2.42.1&doubao_pc_version=2.42.1&region=CN&sys_region=CN&samantha_web=1&web_platform=desktop&version_code=20800&language=zh&use-olympus-account=1&runtime=web&runtime_version=3.51.0&client_platform=pc_client&chromium_version=147.0.7727.149&fp=verify_{id}",
        platform::os_tag(),
        os_ver,
        platform::arch_tag(),
    )
}

/// 从日志文件 offset 之后读新增内容
pub fn tail_since(path: &str, off: u64) -> String {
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
pub fn pick(t: &str, key: &str) -> Option<String> {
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

/// 只取与本机 RT_HOME 相同的实例（不同目录=不同身份，不算冲突）
#[cfg(unix)]
pub fn other_instances_same_home(home: &str) -> Vec<u32> {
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
pub fn other_instances_same_home(_home: &str) -> Vec<u32> {
    Vec::new()
}

/// 扫 /proc 找其它 rt-poc 实例（避免 --install 拉起第二份抢 8399 和 device_id）
#[cfg(unix)]
pub fn other_instances() -> Vec<u32> {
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
pub fn other_instances() -> Vec<u32> {
    Vec::new()
}


pub fn install_prompt_ck(pcu: &str, devid: &str, devname: &str, cookie: &str) -> String {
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

pub fn do_install(cloud: Option<&CloudCk>, force: bool) -> i32 {
    let p = platform::paths();
    if cloud.is_none() {
        println!("[install] 本构建不含内嵌 QuickJS：跳过云电脑代产 ck，有 cookie 就直接当 ck 用");
    }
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
        let local = crate::svc::cookie_header()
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
                match crate::svc::cookie_header() {
                    Ok(s) if s.trim().len() >= 100 => {
                        let c0 = s.trim().to_string();
                        println!("[install] 登录成功，cookie {} 字节，继续", c0.len());
                        if env_flag("RT_INSTALL_SKIP_CLOUD") || cloud.is_none() {
                            ck = c0;
                        } else {
                            match call_cloud(cloud, &pcu, &id, &name, &c0) {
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
                if env_flag("RT_INSTALL_SKIP_CLOUD") || cloud.is_none() {
                    ck = c0;
                    println!("[install] RT_INSTALL_SKIP_CLOUD=1：直接拿本机 cookie 当 ck");
                } else {
                    println!("[install] 本机没有 ck → 交给云电脑产（官方 CLI + 注入 cookie + 改 pc_uuid）");
                    match call_cloud(cloud, &pcu, &id, &name, &c0) {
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

const ALNUM: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// 取 n 个随机字节。优先 /dev/urandom；没有（Windows）就用时间+pid+地址做种子的 xorshift，
/// 不能退化成全 0 —— 否则 fp 会变成 verify_aaaa... 这种一眼假的值。
fn rand_bytes(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut b).is_ok() {
            return b;
        }
    }
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut x = t
        ^ ((std::process::id() as u64) << 32)
        ^ ((&b as *const Vec<u8> as u64).rotate_left(23))
        ^ 0x9E37_79B9_7F4A_7C15;
    for v in b.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *v = (x >> 33) as u8;
    }
    b
}

pub fn rand_alnum(n: usize) -> String {
    rand_bytes(n)
        .iter()
        .map(|x| ALNUM[(*x as usize) % ALNUM.len()] as char)
        .collect()
}

/// 浏览器 s_v_web_id 的真实形状：7 段，段长 6/8/8/4/4/4/12，用 `_` 连接，总 52 字符。
/// 之前只生成 `verify_` + 24 位无分段，长度和形状都跟真值不一样。
fn rand_fp_body() -> String {
    [6usize, 8, 8, 4, 4, 4, 12]
        .iter()
        .map(|&n| rand_alnum(n))
        .collect::<Vec<_>>()
        .join("_")
}

/// curl -i：返回 (汇总响应头, body)
pub fn http_get_full(url: &str, cookie: Option<&str>, timeout: u64) -> Result<(String, String), String> {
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

pub fn login_run() -> i32 {
    let p = platform::paths();
    let _ = std::fs::create_dir_all(p.dir);
    let fp = format!("verify_{}", rand_fp_body());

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
        let bytes = crate::imgup::b64d(b64);
        if let Err(e) = std::fs::write(&png, &bytes) {
            eprintln!("[login] 写二维码失败：{e}");
        } else {
            println!("[login] 二维码已保存 {} （{}B）", png, bytes.len());
            // 设备上看不到图片，直接把码打成终端字符画
            match crate::qrterm::art_from_png(&bytes) {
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
    println!("[login] （fp 是本机新生成的浏览器设备指纹，会写进 cookie 与 apiq，必须与 query 一致才能过 shark_admin；不是服务端发的）");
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
    if let Ok(t) = std::fs::read_to_string(crate::svc::cookie_file()) {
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
    let ckf = crate::svc::cookie_file();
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
