//! rt-poc 入口。
//!
//! 三种跑法：
//! 1. `RT_DEVLINK=1 rt-poc`  → 设备执行器常驻（上线、收命令、执行、回传），跨平台
//! 2. `rt-poc devices [--json]` → 只查一次设备表（不建 WS、不常驻），排障用
//! 3. 编译时带 `sign` 特性再跑另一个 bin `rt-poc-sign` → 内嵌 QuickJS 的签名服务（仅 Unix）

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // rt-poc devices / rt-poc devices --json
    if args.len() > 1 && (args[1] == "devices" || args[1] == "dev") {
        rtpoc::devlink::print_devices(args.iter().any(|a| a == "--json"));
        return;
    }

    // rt-poc remove-device <名字|id> 或 rt-poc --remove-device <名字|id>
    let rm_target = if args.len() > 2 && args[1] == "remove-device" {
        Some(args[2].clone())
    } else if args.len() > 2 && args[1] == "--remove-device" {
        Some(args[2].clone())
    } else {
        None
    };
    if let Some(t) = rm_target {
        rtpoc::devlink::remove_device(&t);
        return;
    }

    // rt-poc run '<cmd>' [timeout_secs]  本地执行一条命令，验证超时/输出
    if args.len() > 2 && args[1] == "run" {
        let to = args
            .get(3)
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or_else(rtpoc::devlink::cmd_timeout_secs);
        let (rc, out, err) = rtpoc::devlink::run_sh_timeout(&args[2], to);
        println!("rc={rc}");
        println!("--- stdout ---\n{out}");
        println!("--- stderr ---\n{err}");
        return;
    }

    // rt-poc sessions [limit]   列出会话（取 conversation_id 用）
    // rt-poc send <text> [conversation_id]   往会话发一条消息（需 sign 特性）
    #[cfg(feature = "sign")]
    {
        if args.len() > 1 && args[1] == "sessions" {
            let limit = args.get(2).and_then(|v| v.parse::<usize>().ok()).unwrap_or(10);
            let r = rtpoc::svc::sessions(None, 25, limit, false);
            println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
            return;
        }
        if args.len() > 2 && args[1] == "history" {
            let conv = args[2].clone();
            let limit = args.get(3).and_then(|v| v.parse::<usize>().ok()).unwrap_or(20);
            let r = rtpoc::svc::history(&conv, args.get(4).map(|v| v.as_str()).unwrap_or("-1"), args.get(5).and_then(|v| v.parse::<i64>().ok()).unwrap_or(1), limit, 25, args.get(6).map(|v| v == "raw").unwrap_or(false));
            println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
            return;
        }
        if args.len() > 2 && args[1] == "send" {
            let text = args[2].clone();
            let conv = args.get(3).cloned().unwrap_or_default();
            let (b, _mid) = rtpoc::svc::body_of(&conv, &text);
            let url = rtpoc::svc::completion_url(&rtpoc::svc::uuid4());
            let cookie = match rtpoc::svc::cookie_header() {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("cookie: {e}");
                    std::process::exit(1);
                }
            };
            let su = match rtpoc::qs::sign_url(&url, &b, &cookie) {
                Ok(u) => u,
                Err(e) => {
                    eprintln!("sign: {e}");
                    std::process::exit(1);
                }
            };
            let r = rtpoc::svc::send_sse(&su, &b, 180);
            println!("{}", serde_json::to_string(&r).unwrap_or_default());
            return;
        }
    }

    // rt-poc sessions [limit]   列出会话（取 conversation_id 用）
    // rt-poc send <text> [conversation_id]   往会话发一条消息（需 sign 特性）
    #[cfg(feature = "sign")]
    {
        if args.len() > 1 && args[1] == "sessions" {
            let limit = args.get(2).and_then(|v| v.parse::<usize>().ok()).unwrap_or(10);
            let r = rtpoc::svc::sessions(None, 25, limit, false);
            println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
            return;
        }
        if args.len() > 2 && args[1] == "send" {
            let text = args[2].clone();
            let conv = args.get(3).cloned().unwrap_or_default();
            let (b, _mid) = rtpoc::svc::body_of(&conv, &text);
            let url = rtpoc::svc::completion_url(&rtpoc::svc::uuid4());
            let cookie = match rtpoc::svc::cookie_header() {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("cookie: {e}");
                    std::process::exit(1);
                }
            };
            let su = match rtpoc::qs::sign_url(&url, &b, &cookie) {
                Ok(u) => u,
                Err(e) => {
                    eprintln!("sign: {e}");
                    std::process::exit(1);
                }
            };
            let r = rtpoc::svc::send_sse(&su, &b, 180);
            println!("{}", serde_json::to_string(&r).unwrap_or_default());
            return;
        }
    }

    // rt-poc sessions [limit]   列出会话（取 conversation_id 用）
    // rt-poc send <text> [conversation_id]   往会话发一条消息（需 sign 特性）
    #[cfg(feature = "sign")]
    {
        if args.len() > 1 && args[1] == "sessions" {
            let limit = args.get(2).and_then(|v| v.parse::<usize>().ok()).unwrap_or(10);
            let r = rtpoc::svc::sessions(None, 25, limit, false);
            println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
            return;
        }
        if args.len() > 2 && args[1] == "send" {
            let text = args[2].clone();
            let conv = args.get(3).cloned().unwrap_or_default();
            let (b, _mid) = rtpoc::svc::body_of(&conv, &text);
            let url = rtpoc::svc::completion_url(&rtpoc::svc::uuid4());
            let cookie = match rtpoc::svc::cookie_header() {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("cookie: {e}");
                    std::process::exit(1);
                }
            };
            let su = match rtpoc::qs::sign_url(&url, &b, &cookie) {
                Ok(u) => u,
                Err(e) => {
                    eprintln!("sign: {e}");
                    std::process::exit(1);
                }
            };
            let r = rtpoc::svc::send_sse(&su, &b, 180);
            println!("{}", serde_json::to_string(&r).unwrap_or_default());
            return;
        }
    }

    // rt-poc send-result <tcid> <sandbox_id|-> <text...>  补发/排障
    if args.len() > 4 && args[1] == "send-result" {
        let text = args[4..].join(" ");
        rtpoc::devlink::probe_result(&args[2], &args[3], &text);
        return;
    }

    let home = rtpoc::platform::home_str();
    let unknown = args.get(1).cloned();

    // `--login` / `--install` / `qr` 只存在于签名服务 bin（rt-poc-sign），先单独指路
    if matches!(
        unknown.as_deref(),
        Some("--login") | Some("-login") | Some("login")
            | Some("--install") | Some("install")
            | Some("qr") | Some("--qr")
    ) {
        let a = unknown.as_deref().unwrap_or("");
        eprintln!(
            "[rt-poc] `{a}` 是签名服务程序的子命令，rt-poc 本体没有。\n\
             Linux / Android：  RT_HOME={home} rt-poc-sign {a}\n\
             Windows / musl：   构建里没有内嵌 QuickJS，扫码登录不可用；\n\
             可把别的机器生成的 {home}/devlink/ck.txt 拷到本机同名路径复用（ck 与 device_id 不绑定）。"
        );
        std::process::exit(3);
    }

    if let Some(u) = unknown.as_deref() {
        eprintln!("[rt-poc] 未知子命令：{u}");
    } else {
        let devlink_on = std::env::var("RT_DEVLINK")
            .map(|v| v == "1" || v == "true")
            .unwrap_or(false);
        if devlink_on {
            rtpoc::devlink::start();
        }
        eprintln!("[rt-poc] 未设置 RT_DEVLINK=1。");
    }

    eprintln!(
        "用法：rt-poc <子命令>\n\n\
         设备执行器（跨平台，纯执行器构建不含内嵌 QuickJS）\n\
         常驻执行                        RT_DEVLINK=1 RT_HOME={home} rt-poc\n\
         devices [--json]                列出已知设备\n\
         remove-device <名字|device_id>  撤销设备控制权\n\
         run '<cmd>' [秒]                本地跑一条命令（排障，默认 180s）\n\
         send-result <tcid> <sandbox_id|-> <text...>   补发工具结果\n\n\
         签名服务（独立程序 rt-poc-sign，sign 特性构建，仅 Unix）\n\
         --login          扫码登录拿 ck\n\
         --install        自举安装（无 ck 时终端直接打印二维码）\n\
         qr <qr.png>      把二维码 PNG 渲染成终端字符画\n\
         sessions / history / send       会话与消息接口"
    );
    std::process::exit(2);
}
