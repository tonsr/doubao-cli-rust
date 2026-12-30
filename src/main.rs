//! rt-poc 入口。
//!
//! 两种跑法：
//! 1. `RT_DEVLINK=1 rt-poc`  → 设备执行器常驻（上线、收命令、执行、回传），跨平台
//! 2. 编译时带 `sign` 特性再跑另一个 bin `rt-poc-sign` → 内嵌 QuickJS 的签名服务（仅 Unix）

fn main() {
    let devlink_on = std::env::var("RT_DEVLINK")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);

    if devlink_on {
        rtpoc::devlink::start();
    }

    eprintln!(
        "[rt-poc] 未设置 RT_DEVLINK=1。\n\
         设备执行模式：  RT_DEVLINK=1 RT_HOME={} rt-poc\n\
         签名服务（需 sign 特性构建）：  rt-poc-sign",
        rtpoc::platform::home_str()
    );
    std::process::exit(2);
}
