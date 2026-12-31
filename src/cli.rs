//! 两个 bin（rt-poc / rt-poc-sign）共用的 CLI 子命令分发。
//!
//! 目的：rt-poc-sign 是超集，除了它自己的 api/exec/status 与 8399 服务，
//! 也要能跑本体全部子命令（install/login/qr/devices/run/sessions/history…），
//! 这样用户下一个 exe 就够用，不用再记哪个版本有哪些命令。
//!
//! 约定：命中子命令就执行并返回退出码；不命中返回 None，由调用方继续走常驻逻辑。

use crate::platform;

pub fn print_usage(home: &str, sign: bool) {
    let mut out = String::new();
    out.push_str("用法：<程序> <子命令>          --help / -h / help 看这份说明\n\n");
    out.push_str("设备执行（跨平台，安装/登录内置，不需要内嵌 QuickJS）\n");
    out.push_str(&format!(
        "  常驻执行                        RT_DEVLINK=1 RT_HOME={home} <程序>\n"
    ));
    out.push_str("  --install [--force]             自举安装；没有 ck 时直接在终端出登录二维码\n");
    out.push_str("  --login                         只扫码登录，拿到 cookie / ck\n");
    out.push_str("  qr [png路径]                    把二维码 PNG 渲染成终端字符画\n");
    out.push_str("  devices [--json]                列出已知设备\n");
    out.push_str("  remove-device <名字|device_id>  撤销设备控制权\n");
    out.push_str("  run '<cmd>' [秒]                本地跑一条命令（排障，默认 180s）\n");
    out.push_str("  send-result <tcid> <sandbox_id|-> <text...>   补发工具结果\n\n");
    out.push_str("会话（纯 cookie，不需要签名）\n");
    out.push_str("  sessions [条数]                 列出会话\n");
    out.push_str("  history <会话id> [条数] [anchor] [方向] [raw]   拉历史\n");
    if sign {
        out.push_str("\n发消息（要算 a_bogus，只有带 QuickJS 的 rt-poc-sign 有）\n");
        out.push_str("  send '<文本>' <会话id>          发一条消息并打印回复\n");
        out.push_str("  api on|off                      开/关 8399 HTTP API\n");
        out.push_str("  exec on|off                     开/关远端命令执行\n");
        out.push_str("  status                          device_id/api/exec/pid/in_flight/listen\n");
        out.push_str("\nHTTP（起服务后默认只绑 127.0.0.1:8399，外部别进局域网）\n");
        out.push_str("  POST /sign {url,body}           a_bogus 签名\n");
        out.push_str("  POST /send {conv,text}          发消息\n");
        out.push_str("  GET  /sessions?limit=10         会话列表\n");
        out.push_str("  GET  /history?conv=..&limit=20  历史消息\n");
        out.push_str("  GET  /health                    引擎/签名计数\n");
        out.push_str("  POST /upload  GET /file_url     图片上传与直链\n");
        out.push_str("\n环境变量：RT_HOME（默认 ~） RT_DEVLINK=0|1 RT_LISTEN=127.0.0.1:8399\n");
        out.push_str("          RT_DOMAINS=<bdms-sdk.js/entry.js 目录> RT_CA_FILE=<自签根证书 pem，冒号分隔>\n");
    }
    print!("{out}");
}

pub fn dispatch(args: &[String], sign: bool) -> Option<i32> {
    let a = args;
    let first = a.get(1).map(|s| s.as_str());
    let home = platform::home_str();

    if matches!(first, Some("--help") | Some("-h") | Some("help")) {
        print_usage(&home, sign);
        return Some(0);
    }
    if matches!(first, Some("--install") | Some("install")) {
        let force = a.iter().any(|x| x == "--force" || x == "-f");
        return Some(crate::install::do_install(None, force));
    }
    if matches!(first, Some("--login") | Some("login")) {
        return Some(crate::install::login_run());
    }
    if matches!(first, Some("qr") | Some("--qr")) {
        let path = a
            .get(2)
            .cloned()
            .unwrap_or_else(|| format!("{}/qr.png", platform::paths().dir));
        let r = std::fs::read(&path)
            .map_err(|e| format!("读 {path}: {e}"))
            .and_then(|d| crate::qrterm::decode_png(&d))
            .and_then(|img| crate::qrterm::to_art(&img));
        match r {
            Ok(art) => {
                println!("{art}");
                return Some(0);
            }
            Err(e) => {
                eprintln!("[qr] {e}");
                return Some(1);
            }
        }
    }
    if matches!(first, Some("devices") | Some("dev")) {
        crate::devlink::print_devices(a.iter().any(|x| x == "--json"));
        return Some(0);
    }
    if a.len() > 2 {
        if matches!(first, Some("remove-device") | Some("--remove-device")) {
            crate::devlink::remove_device(&a[2]);
            return Some(0);
        }
    }
    if a.len() > 2 && first == Some("run") {
        let to = a
            .get(3)
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or_else(crate::devlink::cmd_timeout_secs);
        let (rc, out, err) = crate::devlink::run_sh_timeout(&a[2], to);
        println!("rc={rc}");
        println!("--- stdout ---\n{out}");
        println!("--- stderr ---\n{err}");
        return Some(0);
    }
    if a.len() > 4 && first == Some("send-result") {
        let text = a[4..].join(" ");
        crate::devlink::probe_result(&a[2], &a[3], &text);
        return Some(0);
    }
    if first == Some("sessions") {
        let limit = a.get(2).and_then(|v| v.parse::<usize>().ok()).unwrap_or(10);
        let r = crate::svc::sessions(None, 25, limit, false);
        println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
        return Some(0);
    }
    if a.len() > 2 && first == Some("history") {
        let conv = a[2].clone();
        let limit = a.get(3).and_then(|v| v.parse::<usize>().ok()).unwrap_or(20);
        let r = crate::svc::history(
            &conv,
            a.get(4).map(|v| v.as_str()).unwrap_or("-1"),
            a.get(5).and_then(|v| v.parse::<i64>().ok()).unwrap_or(1),
            limit,
            25,
            a.get(6).map(|v| v == "raw").unwrap_or(false),
        );
        println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
        return Some(0);
    }

    // rt-poc-sign send '<文本>' <会话id>：要算 a_bogus，只能在 sign 构建里
    #[cfg(feature = "sign")]
    if a.len() > 2 && first == Some("send") {
        let text = a[2].clone();
        let conv = a.get(3).cloned().unwrap_or_default();
        let (b, _mid) = crate::svc::body_of(&conv, &text);
        let url = crate::svc::completion_url(&crate::svc::uuid4());
        let cookie = match crate::svc::cookie_header() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("cookie: {e}");
                return Some(1);
            }
        };
        let su = match crate::qs::sign_url(&url, &b, &cookie) {
            Ok(u) => u,
            Err(e) => {
                eprintln!("sign: {e}");
                return Some(1);
            }
        };
        let r = crate::svc::send_sse(&su, &b, 180);
        println!("{}", serde_json::to_string(&r).unwrap_or_default());
        return Some(0);
    }

    let _ = &home;
    None
}
