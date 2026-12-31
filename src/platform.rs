//! 平台差异集中在这里，其它模块不再直接写 `/root`、`sh`、`/proc`。
//!
//! - 数据根目录：环境变量 `RT_HOME` > 平台默认（Unix `/root`，Windows `%USERPROFILE%`）
//! - shell 执行：Unix `sh -c`，Windows `cmd /C`（需要 PowerShell 可用 `RT_SHELL=pwsh`）
//! - RSS：Linux 读 `/proc/self/status`，其它平台返回 0（只用于日志）
//! - 内存归还：glibc 走 `malloc_trim`，其余空实现

use std::path::{Path, PathBuf};

/// 数据根目录。所有凭证、日志、设备表都放它下面。
pub fn home() -> PathBuf {
    if let Ok(v) = std::env::var("RT_HOME") {
        if !v.trim().is_empty() {
            return PathBuf::from(v);
        }
    }
    if cfg!(windows) {
        if let Ok(v) = std::env::var("USERPROFILE") {
            if !v.trim().is_empty() {
                return PathBuf::from(v);
            }
        }
    }
    if cfg!(target_os = "android") {
        return PathBuf::from("/data/local/tmp");
    }
    PathBuf::from("/root")
}

pub fn home_str() -> String {
    home().to_string_lossy().into_owned()
}

pub fn devlink_dir() -> PathBuf {
    home().join("devlink")
}

pub fn devlink_file(name: &str) -> PathBuf {
    devlink_dir().join(name)
}

/// 便利函数：直接拿字符串给 serde_json / 日志用
pub fn devlink_file_str(name: &str) -> String {
    devlink_file(name).to_string_lossy().into_owned()
}

/// 执行一条 shell 命令，返回 (退出码, stdout, stderr)。
/// Windows 默认走 `cmd /C`；设 `RT_SHELL=pwsh` 可切 PowerShell。
pub fn run_command(cmd: &str, cwd: Option<&Path>) -> (i32, String, String) {
    let mut c = if cfg!(windows) {
        let shell = std::env::var("RT_SHELL").unwrap_or_else(|_| "cmd".into());
        if shell.eq_ignore_ascii_case("pwsh") || shell.eq_ignore_ascii_case("powershell") {
            let mut c = std::process::Command::new(shell);
            c.arg("-NoProfile").arg("-Command").arg(cmd);
            c
        } else {
            let mut c = std::process::Command::new("cmd");
            c.arg("/C").arg(cmd);
            c
        }
    } else {
        let mut c = std::process::Command::new("sh");
        c.arg("-c").arg(cmd);
        c
    };
    if let Some(d) = cwd {
        c.current_dir(d);
    }
    match c.output() {
        Ok(o) => (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).to_string(),
            String::from_utf8_lossy(&o.stderr).to_string(),
        ),
        Err(e) => (127, String::new(), format!("spawn: {e}")),
    }
}

/// 当前进程 RSS（KB）。只用于日志，拿不到就返回 0。
pub fn rss_kb() -> u64 {
    #[cfg(target_os = "linux")]
    {
        return std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("VmRSS:"))
                    .and_then(|l| l.split_whitespace().nth(1).map(|v| v.parse().ok()))
                    .flatten()
            })
            .unwrap_or(0);
    }
    #[allow(unreachable_code)]
    0
}

/// 把空闲内存还给内核（仅 glibc 有 malloc_trim）。
pub fn trim() {
    // malloc_trim 只有 glibc 有，musl 的 libc crate 里不存在这个符号（CI 的 *-musl 目标会直接编译失败）
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}

/// 常用路径缓存：一次解析，全局 `&'static str` 复用，避免到处拼字符串。
pub struct Paths {
    pub home: &'static str,
    pub dir: &'static str,
    pub dev: &'static str,
    pub ak: &'static str,
    pub log: &'static str,
    pub devlog: &'static str,
    pub ck: &'static str,
    pub apiq: &'static str,
    pub ua: &'static str,
    pub pcuuid: &'static str,
    pub devname: &'static str,
}

static PATHS: std::sync::OnceLock<Paths> = std::sync::OnceLock::new();

pub fn paths() -> &'static Paths {
    PATHS.get_or_init(|| {
        let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
        let h = leak(home_str());
        let d = |n: &str| leak(devlink_file_str(n));
        let d0 = || leak(devlink_dir().to_string_lossy().into_owned());
        Paths {
            home: h,
            dir: d0(),
            dev: d("dev.txt"),
            ak: d("ak.txt"),
            log: d("devlink.log"),
            devlog: d("devices.tsv"),
            ck: d("ck.txt"),
            apiq: d("apiq.txt"),
            ua: d("ua.txt"),
            pcuuid: d("pc_uuid.txt"),
            devname: d("devname.txt"),
        }
    })
}

/// 设备上报用的 `(os_name, os_version)`，取自运行机器自身，不写死。
/// Android 的内核也是 Linux，但对外要报 Android + 系统版本，否则客户端里显示成宿主机的内核号。
pub fn os_info() -> (String, String) {
    if cfg!(target_os = "android") {
        let (rc, out, _) = run_command("getprop ro.build.version.release", None);
        let rel = out.trim().to_string();
        if rc == 0 && !rel.is_empty() {
            return ("Android".to_string(), rel);
        }
        return ("Android".to_string(), kernel_release());
    }
    if cfg!(windows) {
        let (_, out, _) = run_command("ver", None);
        let v = out
            .split(|c: char| c == '[' || c == ']' || c.is_whitespace())
            .find(|t| t.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false))
            .unwrap_or("")
            .to_string();
        return ("Windows".to_string(), v);
    }
    if cfg!(target_os = "macos") {
        let (_, out, _) = run_command("uname -r", None);
        return ("macOS".to_string(), out.trim().to_string());
    }
    ("Linux".to_string(), kernel_release())
}

fn kernel_release() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// WS 路径 `os=` 参数用的短名，官方取值是 `linux` / `windows` / `mac` / `android`。
pub fn os_tag() -> &'static str {
    if cfg!(target_os = "android") {
        "android"
    } else if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "mac"
    } else {
        "linux"
    }
}

/// 上报/UA 用的架构短名，取编译目标真实架构，官方取值是 `x86_64` / `aarch64` / `armv7`。
pub fn arch_tag() -> &'static str {
    if cfg!(target_arch = "arm") {
        "armv7"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "x86") {
        "x86"
    } else {
        std::env::consts::ARCH
    }
}

/// 默认 UA。官方是 `doubao-cli/2.42.1 (linux; aarch64)` 这种形状，按运行机实际平台生成。
pub fn ua() -> String {
    format!("doubao-cli/2.42.1 ({}; {})", os_tag(), arch_tag())
}

/// ---- 运行时开关（文件存在即生效，守护进程每次处理前现查，改完不用重启）----
/// API 开关：`rt-poc-sign api on` 建 `devlink/api.on`，`api off` 删除。
pub fn ctl_api_on() -> bool {
    devlink_dir().join("api.on").exists()
}

/// 命令执行开关：默认开；`rt-poc-sign exec off` 建 `devlink/exec.off` 关闭。
pub fn ctl_exec_enabled() -> bool {
    !devlink_dir().join("exec.off").exists()
}

/// 建/删控制文件，返回是否成功。
pub fn ctl_set(name: &str, on: bool) -> bool {
    let d = devlink_dir();
    let _ = std::fs::create_dir_all(&d);
    let p = d.join(name);
    if on {
        std::fs::write(&p, b"1").is_ok()
    } else {
        std::fs::remove_file(&p).is_ok() || !p.exists()
    }
}
