# 构建

## 依赖

- Rust stable（developed on 1.8x）。默认 `default = []`，**不含签名功能**，所以只需要 `pkg-config` 和系统 OpenSSL/curl 之外什么都没。
- `ring` 需要 C 编译器（交叉编译时是目标平台的 cc）。
- TLS 用 `rustls` + `webpki-roots`（内置公有根），不依赖系统 CA；需要额外根时用 `RT_CA_FILE`。

```bash
cargo build --release --bin rt-poc
```

产物 ~2.6 MB（strip 后）。

## 目标平台矩阵

| target | 命令 | 额外要求 |
|---|---|---|
| `x86_64-unknown-linux-gnu` | `cargo build --release` | – |
| `x86_64-unknown-linux-musl` | `cargo build --release --target x86_64-unknown-linux-musl` | `musl-tools` |
| `aarch64-unknown-linux-gnu` | `--target aarch64-unknown-linux-gnu` | `gcc-aarch64-linux-gnu`；在 aarch64 机器上原生编最省事 |
| `armv7-unknown-linux-gnueabihf` | `--target armv7-unknown-linux-gnueabihf` | `gcc-arm-linux-gnueabihf`（CI 用这个） |
| `armv7-unknown-linux-musleabihf` | `--target armv7-unknown-linux-musleabihf` | 需自备 arm musl 工具链，Ubuntu 无现成包 |
| `aarch64-apple-darwin` / `x86_64-apple-darwin` | 原生 `cargo build` | macOS runner |
| `x86_64-pc-windows-gnu` | `cargo build --release --bin rt-poc` | 只要 `rt-poc`（`sign` 在 Windows 上不必编） |
| `x86_64-pc-windows-msvc` | 同上 | CI 用 windows-2022 |
| `aarch64-linux-android` | `--target aarch64-linux-android` | NDK clang，见下 |
| `armv7-linux-androideabi` | `--target armv7-linux-androideabi` | NDK clang，见下 |

其他架构已从依赖里拿掉，不需要额外处理。

## Android 交叉编译（最容易出错的一步）

NDK 提供自带 clang 的 wrapper，例如 r25c：

```
NDK=/path/to/android-ndk-r25c
TC=$NDK/toolchains/llvm/prebuilt/linux-x86_64
```

### arm64

```bash
export CC_aarch64_linux_android=$TC/bin/aarch64-linux-android28-clang
export AR_aarch64_linux_android=$TC/bin/llvm-ar
export CXX_aarch64_linux_android=$TC/bin/aarch64-linux-android28-clang++
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$TC/bin/aarch64-linux-android28-clang
cargo build --release --bin rt-poc --target aarch64-linux-android
```

### armv7

```bash
export CC_armv7_linux_androideabi=$TC/bin/armv7a-linux-androideabi28-clang
export AR_armv7_linux_androideabi=$TC/bin/llvm-ar
export CXX_armv7_linux_androideabi=$TC/bin/armv7a-linux-androideabi28-clang++
export CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER=$TC/bin/armv7a-linux-androideabi28-clang
cargo build --release --bin rt-poc --target armv7-linux-androideabi
```

**必须把 `CC_*` / `AR_*` / `CXX_*` 全设上。** 只设 `..._LINKER` 时 `ring` 的 build script 会回落到宿主 `gcc`，报
`unrecognized command-line option '-mthumb'`，看起来像代码问题其实是工具链没选对。

产物 `target/<target>/release/rt-poc` 可以直接 push 到 Android 上跑（无需 root 也能跑，只要目录可写）。

## 签名特性（可选，Unix）

```bash
cargo build --release --bin rt-poc-sign --features sign
```

内嵌 QuickJS，需要宿主 `cc` 和 `make`；首次编译要几十秒。
`assets/bdms-sdk.js` 等前端签名 JS **不在仓库里**，`build.rs` 在缺失时写占位注释，所以任何平台都能编过；
要用真签名就把文件放进 `assets/`。

## 容器

```bash
docker build -t rt-poc .
```

`Dockerfile` 是 `rust:1-alpine` 多阶段 → `alpine:3.20` 运行态，`ENV RT_HOME=/data`，`ENTRYPOINT ["rt-poc"]`。

## CI

`.github/workflows/build.yml`，9 个组合：
`linux-x86_64` / `linux-x86_64-musl` / `linux-aarch64` / `linux-armv7` / `macos-x86_64` / `macos-arm64` /
`windows-x86_64` / `android-armv7` / `android-arm64`，各出 `rt-poc-<platform>` 产物。

> musl 目标要 `musl-tools` 并把 `CC_x86_64_unknown_linux_musl` 指到 `musl-gcc`（cc-rs 默认找 `x86_64-linux-musl-gcc`，Ubuntu 只装 `musl-gcc`）。
>
> 状态：首轮 CI 已在跑，musl 缺工具链的报错已修（v2）。本机（x86_64）上实际验证过的是：linux x86_64 release 构建成功、
> windows-gnu 与 aarch64-linux-gnu 类型检查通过、`--features sign` 构建成功。macOS/Android 的真实链接依赖 CI 原生 runner。

## 常见编译错误

| 报错 | 原因 |
|---|---|
| `ring: failed to run custom build command` | 目标平台的 C 编译器没配（Android 见上；macOS 只能在 mac 上编） |
| `unrecognized command-line option '-mthumb'` | 只给了 LINKER 没给 `CC_*` |
| `localtime_r / malloc_trim not found` | 目标不是 Unix；本仓库已在 `platform.rs` / `bridge.rs` 里按 `cfg` 分支处理 |
| `recursion limit reached`（`json!` 宏） | 已加 `#![recursion_limit = "256"]`，改动时别删 |
