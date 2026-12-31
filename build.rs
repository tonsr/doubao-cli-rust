//! 构建脚本做两件事：
//! 1. 准备 `assets/`：仓库不提交豆包前端签名 JS（涉及第三方产物），
//!    文件存在就拷进 OUT_DIR，不存在就写占位，保证任何平台都能 `cargo build` 通过。
//! 2. 只有开启 `sign` 特性时，才编译并链接内嵌的 quickjs 静态库。

use std::path::{Path, PathBuf};

const QJS_SRC: &[&str] = &[
    "qjs-src/quickjs.c",
    "qjs-src/cutils.c",
    "qjs-src/dtoa.c",
    "qjs-src/libregexp.c",
    "qjs-src/libunicode.c",
    "src/qs_shim.c",
    "src/qs_host.c",
];

fn mtime(p: &str) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).ok().and_then(|m| m.modified().ok())
}

fn prepare_assets(out: &Path) {
    let files = [
        ("bdms-sdk.js", "签名 SDK（自备）"),
        ("entry.js", "签到入口脚本（自备）"),
    ];
    for (name, desc) in files {
        let dst = out.join(name);
        let src = Path::new("assets").join(name);
        if src.exists() {
            let _ = std::fs::copy(&src, &dst);
        } else if !dst.exists() {
            let stub = format!("// placeholder: 未提供 {desc}，见 README「签名服务」一节\n");
            let _ = std::fs::write(&dst, stub);
        }
    }
    // 目录级 rerun-if-changed 只在增删文件时生效；改内容（覆盖写）不会触发重建，故逐文件声明
    println!("cargo:rerun-if-changed=assets/entry.js");
    println!("cargo:rerun-if-changed=assets/bdms-sdk.js");
}

fn build_qjs() {
    // Windows(msvc ABI) 用 clang-cl 产 qjs-prebuilt/libqjs.lib；其余平台用 qjs-build.sh 产 libqjs.a
    let lib = if cfg!(windows) {
        Path::new("qjs-prebuilt/libqjs.lib")
    } else {
        Path::new("qjs-prebuilt/libqjs.a")
    };
    for f in QJS_SRC {
        println!("cargo:rerun-if-changed={f}");
    }
    println!("cargo:rerun-if-changed=qjs-build.sh");
    println!("cargo:rerun-if-changed=qjs-build-clangcl.bat");

    let lib_t = std::fs::metadata(lib).ok().and_then(|m| m.modified().ok());
    let need = match lib_t {
        None => true,
        Some(t) => QJS_SRC.iter().filter_map(|f| mtime(f)).any(|s| s > t),
    };
    if need {
        eprintln!("[build] 重编 quickjs 静态库");
        let st = if cfg!(windows) {
            std::process::Command::new("cmd")
                .arg("/C")
                .arg("qjs-build-clangcl.bat")
                .status()
                .expect("运行 qjs-build-clangcl.bat 失败：需要 VS2022(vcvars64) 与 clang-cl")
        } else {
            std::process::Command::new("sh")
                .arg("qjs-build.sh")
                .status()
                .expect("运行 qjs-build.sh 失败：sign 特性需要可用的 sh 与 C 编译器")
        };
        assert!(st.success(), "qjs-build.sh 退出码非 0");
    }
    println!("cargo:rustc-link-search=native=qjs-prebuilt");
    println!("cargo:rustc-link-lib=static=qjs");
}

fn main() {
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    prepare_assets(&out);

    if std::env::var("CARGO_FEATURE_SIGN").is_ok() {
        build_qjs();
        // Windows 上数学函数在 msvcrt/ucrt 里，没有独立的 libm
        if !std::env::var("CARGO_CFG_WINDOWS").is_ok() {
            println!("cargo:rustc-link-lib=m");
        }
    }
}
