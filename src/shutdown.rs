//! 优雅停机：收到 SIGTERM / SIGINT / SIGHUP 时，若还有正在执行、尚未回传的工具调用，
//! 先给模型回一条「异常结束，请 10 秒后重新下发」再退出。
//!
//! 动机：rt-poc 常自己升级自己（外部 kill 旧进程 → 起新进程）。旧进程如果正阻塞在
//! 命令执行上，直接死掉会让模型永远等这条 tool_call 的结果，整段对话卡死。

use std::sync::Mutex;

#[derive(Clone)]
pub struct Item {
    pub tcid: String,
    pub name: String,
    pub cmd: i64,
}

static Q: Mutex<Vec<Item>> = Mutex::new(Vec::new());

/// 工具调用开始执行：登记，供停机时兜底回传
pub fn begin(tcid: &str, name: &str, cmd: i64) {
    if let Ok(mut q) = Q.lock() {
        q.push(Item {
            tcid: tcid.to_string(),
            name: name.to_string(),
            cmd,
        });
    }
}

/// 工具调用正常结束：撤销登记
pub fn end(tcid: &str) {
    if let Ok(mut q) = Q.lock() {
        q.retain(|x| x.tcid != tcid);
    }
}

/// 当前在飞的调用
pub fn inflight() -> Vec<Item> {
    Q.lock().map(|q| q.clone()).unwrap_or_default()
}

/// 在飞数量（status 子命令用）
pub fn inflight_count() -> usize {
    Q.lock().map(|q| q.len()).unwrap_or(0)
}
