//! rt-poc 入口（纯执行器构建，不含 QuickJS）。
//!
//! 三种跑法：
//! 1. `RT_DEVLINK=1 rt-poc`  → 设备执行器常驻（上线、收命令、执行、回传），跨平台
//! 2. `rt-poc <子命令>`      → 一次性动作，全部在 `rtpoc::cli`，`--help` 看清单
//! 3. `rt-poc-sign`          → 超集：本体全部子命令 + 内嵌 QuickJS 的签名/发消息/8399 服务

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let sign = cfg!(feature = "sign");

    // 所有"跑完就退出"的子命令都在这；没命中才往下走常驻逻辑
    if let Some(rc) = rtpoc::cli::dispatch(&args, sign) {
        std::process::exit(rc);
    }

    if let Some(u) = args.get(1).map(|s| s.as_str()) {
        eprintln!("[rt-poc] 未知子命令：{u}");
        rtpoc::cli::print_usage(&rtpoc::platform::home_str(), sign);
        std::process::exit(2);
    }

    let devlink_on = std::env::var("RT_DEVLINK")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);
    if devlink_on {
        rtpoc::devlink::start();
    }
    eprintln!("[rt-poc] 未设置 RT_DEVLINK=1。");
    rtpoc::cli::print_usage(&rtpoc::platform::home_str(), sign);
    std::process::exit(2);
}
