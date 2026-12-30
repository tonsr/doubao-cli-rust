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

    // rt-poc send-result <tcid> <sandbox_id|-> <text...>  补发/排障
    if args.len() > 4 && args[1] == "send-result" {
        let text = args[4..].join(" ");
        rtpoc::devlink::probe_result(&args[2], &args[3], &text);
        return;
    }

    let devlink_on = std::env::var("RT_DEVLINK")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);

    if devlink_on {
        rtpoc::devlink::start();
    }

    eprintln!(
        "[rt-poc] 未设置 RT_DEVLINK=1。\n\
         设备执行模式：  RT_DEVLINK=1 RT_HOME={} rt-poc\n\
         查设备表：      rt-poc devices [--json]
         撤销设备控制权：rt-poc remove-device <设备名|device_id>\n\
         补发工具结果：  rt-poc send-result <tcid> <sandbox_id|-> <text...>\n\
         签名服务（需 sign 特性构建）：  rt-poc-sign",
        rtpoc::platform::home_str()
    );
    std::process::exit(2);
}
