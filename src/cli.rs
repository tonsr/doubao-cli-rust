//! CLI 子命令分发。
//!
//! 唯一的发布形态是 rt-poc-sign（带内嵌 QuickJS）：它除了自己的 api/exec/status 与 8399 服务，
//! 还要能跑本体全部子命令（install/login/qr/devices/run/sessions/history…），
//! 这样一个 exe 就够用，不用记哪个版本有哪些命令。
//! `src/bin/rt-poc.rs` 那个不链 QuickJS 的小构建只作本地调试，共用这份分发。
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
    out.push_str("  --install [--force]             自举安装；有 ck 直接自举，没有才在终端出登录二维码\n");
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
        out.push_str("\n发消息与控制（要算 a_bogus，内嵌 QuickJS 提供）\n");
        out.push_str("  send [--sessionid <id>] [-t 秒] '<文本>'  发一条消息并打印回复（不给会话 id 会新建，易触发验证）\n");
        out.push_str("  api on|off                      放行/封锁 8399 上的端点（默认 off：除 /health /rss 一律 503；\n");
        out.push_str("                                  监听本身另由 RT_API / RT_LISTEN 控制，默认是开着的）\n");
        out.push_str("  dispatch <设备名|id> <号> [json]    往**别的设备**下发一条 dispatch command（客户端选设备说话就是这一跳）\n");
        out.push_str("                                  号：200=get_meta 300=completion_request(让对方自己跑一次对话)\n");
        out.push_str("                                      6001=init_agent_env 6002=tool_call 6003=cmd_call\n");
        out.push_str("  exec on|off                     开/停接收端下发的命令与工具\n");
        out.push_str("  status                          打印 device_id / api / exec / pid / in_flight / listen / dir\n");
        out.push_str("\nHTTP（只绑 127.0.0.1:8399，不进局域网）——这是给同机客户端用的全量后端，\n");
        out.push_str("      豆包 TV 就是这套：TV 只做 UI，发消息/传图/拿直链/拉历史全走这里。\n");
        out.push_str("      两层开关：监听=RT_API/RT_LISTEN（默认开）；放行=devlink/api.on 文件（默认关，改完不用重启）\n");
        out.push_str("  POST /sign                      {url,body}        → a_bogus\n");
        out.push_str("  POST /send                      {conversation_id,text,timeout?=150,async?,images?}\n");
        out.push_str("                                  conversation_id 要给已存在的会话 id，留空会新建（易触发验证）\n");
        out.push_str("  POST /upload                    {path}|{b64}     图片上传，拿 identifier\n");
        out.push_str("  POST /file_url                  {uri}             换可访问直链（main_url）\n");
        out.push_str("  GET  /sessions?limit=10                           会话列表\n");
        out.push_str("  GET  /history?conversation_id=..&limit=20         历史消息\n");
        out.push_str("  GET  /img?u=<urlencoded>                          图片代理（落盘缓存）\n");
        out.push_str("  GET  /health                                      引擎加载状态、签名计数（不受开关限制）\n");
        out.push_str("  GET  /rss                                         进程内存（不受开关限制）\n");
        out.push_str("  鉴权：设了 RT_TOKEN 就得带头 X-Token: <值> 或 ?token=<值>；不给 token 时同机任意进程都能用你的账号\n");
        out.push_str("\n常见调用（同机 shell 直接跑，不需要 SDK）\n");
        out.push_str("  rt-poc-sign sessions 5                              # 先拿一个已存在的会话 id\n");
        out.push_str("  rt-poc-sign send --sessionid <id> \"今天几点下班\"     # 续到该会话里发\n");
        out.push_str("  rt-poc-sign send -s <id> -t 300 \"跑个长的\"           # -t 超时秒数，默认 180\n");
        out.push_str("  rt-poc-sign history <id> 20                          # 拉历史\n");
        out.push_str("  curl -s 127.0.0.1:8399/sessions?limit=5              # 同一件事走 HTTP\n");
        out.push_str("  curl -s -X POST 127.0.0.1:8399/send -d '{\"conversation_id\":\"<id>\",\"text\":\"hi\"}'\n");
        out.push_str("  curl -s -X POST 127.0.0.1:8399/sign -d '{\"url\":\"https://www.doubao.com/x\",\"body\":\"{}\"}'\n");
        out.push_str("  没有 --devicename 这种参数：会话属于账号，跟哪台机器无关；设备只决定\n");
        out.push_str("  谁来执行服务端下发的工具调用（devlink 那条链）。要列出本账号设备用 `devices`。\n");
        out.push_str("\n环境变量：RT_HOME(默认~) RT_DEVLINK=0|1 RT_LISTEN=127.0.0.1:8399 RT_API=0|1 RT_TOKEN=.. \n");
        out.push_str("          RT_DOMAINS=<bdms-sdk.js/entry.js 目录> RT_CA_FILE=<自签根证书 pem，冒号分隔>\n");
        out.push_str("          RT_IMGCACHE=</img 缓存目录> RT_INSTALL_CK / RT_INSTALL_ID / RT_INSTALL_SKIP_CLOUD…\n");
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
    // dispatch <设备名|id> <command号> [payload-json]
    // 客户端"选设备后说话"走的就是这一条：POST /alice/dispatch/send_command。
    if a.len() > 3 && first == Some("dispatch") {
        let target = a[2].clone();
        let cmd: i64 = match a[3].parse() {
            Ok(v) => v,
            Err(_) => {
                eprintln!("dispatch: command 要是数字（200/300/6001/6002/6003）");
                return Some(2);
            }
        };
        let body = match a.get(4) {
            Some(js) => match serde_json::from_str::<serde_json::Value>(js) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("dispatch: payload 不是合法 JSON：{e}");
                    return Some(2);
                }
            },
            None => serde_json::json!({}),
        };
        let r = crate::devlink::send_command(&target, cmd, body);
        let ok = r.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
        return Some(if ok { 0 } else { 1 });
    }

    if a.len() > 2 && first == Some("send") {
        // 两种写法都认：`send "文本" [会话id]`（旧）与 `send --sessionid <id> -t 180 "文本"`（新）
        let mut text = String::new();
        let mut conv = String::new();
        let mut timeout = 180u64;
        let mut i = 2;
        while i < a.len() {
            match a[i].as_str() {
                "--sessionid" | "--conv" | "-s" => {
                    i += 1;
                    if let Some(v) = a.get(i) {
                        conv = v.clone();
                    }
                }
                "--timeout" | "-t" => {
                    i += 1;
                    if let Some(v) = a.get(i) {
                        timeout = v.parse::<u64>().unwrap_or(180);
                    }
                }
                other => {
                    if text.is_empty() {
                        text = other.to_string();
                    } else if conv.is_empty() {
                        conv = other.to_string();
                    }
                }
            }
            i += 1;
        }
        if text.trim().is_empty() {
            eprintln!("send: 缺少消息内容。用法 `rt-poc-sign send --sessionid <id> \"文本\"`");
            return Some(2);
        }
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
        let r = crate::svc::send_sse(&su, &b, timeout);
        // 给 shell 用就要有退出码：成功 0，失败 1（原来一律 0，脚本判不出成败）
        let ok = r.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        println!("{}", serde_json::to_string(&r).unwrap_or_default());
        return Some(if ok { 0 } else { 1 });
    }

    let _ = &home;
    None
}
