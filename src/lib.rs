#![recursion_limit = "256"]
//! rt-poc 设备执行器：把豆包 CLI 的设备侧本地循环（设备上报 / WS 长连接 /
//! 工具调用执行 / 结果回传）复刻成一个单二进制、几 MB 的常驻进程。
//!
//! 模块划分：
//! - [`devlink`]  设备身份、report_device、WS 循环、6001/6002/6003/6004/6005 处理
//! - [`wss`]      TLS WebSocket 客户端（rustls + ring）
//! - [`pbbp2`]    frontier pbbp2 帧编解码
//! - [`svc`]      豆包 HTTP 接口封装（curl 通道）
//! - [`asyncjob`] 异步任务轮询（6003 长任务）
//! - [`bridge`]   本地 8399 bridge（容器内 CLI 转发，Unix）
//! - [`script`]   脚本路由 + TTS（需 sign 特性，依赖外部 python3 / edge-tts）
//! - [`platform`] 平台差异：家目录、shell、RSS、内存回收

/// 签名任务：请求体进、签名结果出。
pub struct Job {
    pub req: String,
    pub resp: std::sync::mpsc::Sender<Result<(String, u128), String>>,
}

pub mod asyncjob;
pub mod cli;
pub mod imgup;
pub mod bridge;
pub mod devlink;
pub mod pbbp2;
pub mod platform;
pub mod qrterm;
pub mod shutdown;
pub mod script;
pub mod svc;
pub mod install;
#[cfg(feature = "sign")]
pub mod qs;

pub mod wss;
