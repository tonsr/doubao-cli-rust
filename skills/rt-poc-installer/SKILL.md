---
name: rt-poc-installer
description: 把 rt-poc 设备执行器装到一台机器上，让这台机器出现在豆包客户端的设备列表里，之后可以直接在它上面执行命令。用户说"装一台 rt-poc 设备/装个豆包设备执行器/给这台机器加个执行环境"时使用。
---

# rt-poc-installer

把 rt-poc（1~2MB 的自研豆包设备执行器，替代官方 CLI 那套 300MB 依赖）装成你豆包账号下的一台在线设备。

**只需一样东西：一份有效的账号 `ck`。** 其余全自动。

## 先认清两个二进制

| 程序 | 内容 | 子命令 |
|---|---|---|
| `rt-poc` | 纯设备执行器（跨平台，不含内嵌 QuickJS） | `devices` / `remove-device` / `run` / `send-result`；常驻靠 `RT_DEVLINK=1` |
| `rt-poc-sign` | 二合一（设备保活 + 本地 HTTP API + 签名登录） | 以上全部，另加 `--install` / `--login` / `qr` / `sessions` / `history` / `send` |

`--install`、`--login`、`qr` **只在 `rt-poc-sign` 里**，用 `rt-poc` 跑这三个会直接报"该子命令属于签名服务程序"。
Windows 与 musl 构建编不了内嵌 QuickJS，因此只有 `rt-poc`：要登录拿 ck 请在 Linux/Android 上跑
`rt-poc-sign --login`，再把 `<RT_HOME>/devlink/ck.txt` 拷到目标机同名路径（ck 与 device_id 不绑定）。

## 一条命令装完

```sh
RT_HOME=/opt/rt-poc ./rt-poc-sign --install
```

`--install` 内部依次做完：`ck` 落进 `devlink/ck.txt` → 生成 16 位 `device_id` 和 32 位 `pc_uuid` → 补 `apiq.txt` 模板 → 拉起守护 → 自检 `report_device` 是否 `code 0`。

成功会打印：

```
[install] OK 上线成功 device_id=1798xxxxxxxxxxxx name=rt-poc-xxxxxx
```

**不需要**官方 CLI、**不需要** `device_register`/`x-argus`、**不需要** podman/容器、**不需要**云电脑代注册。旧方案（把注册外包给云电脑、让另一台机器跑官方 CLI 产 device_id、往提示词里塞登录 cookie）已废弃：官方 CLI 的登录态是加密的 `doubao-cli-pc-login` + 本机 keyring，塞 web cookie 变不出登录态；云电脑侧 AhaNet 请求还会被出口层掐掉（`sdk_error=-202`）。

## ck 从哪来（四种给法）

1. **本机已有 rt-poc**：直接复用它的 `<安装目录>/devlink/ck.txt`，零成本。
2. **手头有 cookies.json / 原始 cookie 串**：
   ```sh
   RT_COOKIE_FILE=/path/cookies.json ./rt-poc-sign --install
   # 或
   RT_INSTALL_CK='sessionid=...; sid_tt=...; ...' ./rt-poc-sign --install
   ```
3. **本机只有 web cookie、没有 ck**（第三方用户最常见的起点）：`--install` 默认把这活交给云电脑——
   新建一个会话，请对端在云电脑上装官方 `doubao-cli`、把这份 cookie 注入成登录态、把 `pc_uuid` 改成
   目标机这台的、跑一次拿服务端下发的 `ck`，用 `RT_CK=<cookie串>` 回传，本机落盘后继续自举。
   云电脑失败或超时会自动回落成"直接拿这份 cookie 当 ck"（实测 ck 与 device_id / pc_uuid 不绑定）。
   想跳过云电脑这一步：`RT_INSTALL_SKIP_CLOUD=1`。

4. **什么都没有**（裸机器，最常见）：直接 `./rt-poc-sign --install` 就行，它会把登录二维码**打成终端字符画**，
   用手机豆包/抖音扫控制台里的码，扫完自动接着装，全程不需要离开终端、也不需要看图。

   ```sh
   ./rt-poc-sign --install
   ```
   - 码是 29~41 模块的等宽字符画（`▀ ▄ █` 半块渲染），**请用等宽字体、不要缩放/换行**；深色终端里
     黑块显示为空白、亮块显示为实心，也能扫；实在扫不动就复制下面打印的 `扫码链接` 或 `devlink/qr.png`。
   - 有效期 2~3 分钟，过期就重跑 `--install`（会重新出码）；`error_code 2156 服务繁忙` 是并发出码撞了，等几秒再来。
   - 想只出码不装：`./rt-poc-sign --login`；想看已落盘的码：`./rt-poc-sign qr [png路径]`。
   - 明确不希望安装器自己出码（比如批量部署、CI）：`RT_INSTALL_NO_LOGIN=1`，它会退回提示三种手工入口。

## 环境变量

| 变量 | 作用 |
|---|---|
| `RT_HOME` | 安装目录。Linux 默认 `/opt/rt-poc`，Android 用 `/data/local/tmp/rtpoc` |
| `RT_INSTALL_CK` | 直接给 cookie 串，写进 `devlink/ck.txt` |
| `RT_INSTALL_ID` | 指定 16 位 device_id（不给就随机） |
| `RT_INSTALL_NAME` | 设备显示名（不给就 `rt-poc-<id 后 6 位>`） |
| `RT_INSTALL_COOKIE` | 直接把用户登录 cookie 串交给安装器：本机留一份（`doubao-svc/cookie_raw.txt`），同时发给云电脑注入官方 CLI |
| `RT_INSTALL_SKIP_CLOUD=1` | 不走云电脑产 ck，直接拿本机 cookie 当 ck |
| `RT_INSTALL_TIMEOUT` | 云电脑产 ck 的等待秒数，默认 600 |
| `RT_INSTALL_NOSTART=1` | 只落盘，不拉守护 |
| `RT_INSTALL_RESTART=1` | 同目录已有实例时先杀掉再拉新的 |
| `RT_INSTALL_WAIT` | 自检等待秒数，默认 25 |
| `RT_INSTALL_NO_LOGIN=1` | 没有 ck/cookie 时不要自己出二维码（批量部署用） |
| `RT_LISTEN` | HTTP API 监听地址，默认 `127.0.0.1:8399`；同机多份用不同端口错开 |
| `--force` | 已有 dev.txt 也重新生成身份 |

## 拿二进制

本技能仓带预编译产物：

```sh
mkdir -p ~/.user_skills/rt-poc-installer/bin && cd ~/.user_skills/rt-poc-installer
B=https://raw.githubusercontent.com/tonsr/doubao-cli-rust/HEAD/skills/rt-poc-installer
curl -fsSL "$B/SKILL.md" -O
for f in rt-poc-linux-aarch64 rt-poc-android-armv7; do curl -fsSL "$B/bin/$f" -o "bin/$f"; done
chmod +x bin/*
```

地址里的 `/HEAD/` 永远取默认分支最新；要锁版本换成 `/v1.2.0/` 这类 tag。

目标机出不了网时，`install.sh` 与 `gen-install.py`（自包含单文件，凭证+二进制内嵌）仍可用作搬运兜底；能直接传二进制就别用它们。

## 流程（agent 怎么走）

1. **只问一句**：「目标机是什么系统、什么架构？」拿不到就先看当前环境。
2. **不要切环境**。放二进制、跑安装都在当前环境就地做；确实做不了，换一次就够。
3. **有现成 ck 就别扫码**，先跑 `--install`；它自带上线自检，成不成一条命令就看到。
4. 失败按返回码定位：`2` 没 ck、`8` ck 过期（`710012001`）、`9` WS 握手 417、`10` 25 秒没回结果（看 `devlink/devlink.log`）。
5. 成功后用 `rt-poc devices` 核对 `online=Y`。

## 优雅停机（自升级不卡死）

进程收到 `SIGTERM / SIGINT / SIGHUP` 时，若有正在执行、还没回传结果的工具调用，会先给模型回一条：

> rt-poc 正在停机（signal 15，通常是升级/重启），这条命令的结果没拿到。请 10 秒后重新下发同一条命令。

再退出。所以"自己升级自己"时不用怕模型死等一条永远不回来的 `tool_call`：直接换二进制重启，模型收到
中断提示会自己重发。`rt-poc status` 里的 `in_flight` 就是当前在飞条数。

## 硬约束（都是踩过的坑）

1. **device_id 不用预注册。** 有效 ck + 随机 16 位 id，`report_device` 就回 `code 0`，服务端当场把该 id 登记进账号设备表。
2. **`cookies.json` 不等于 ck。** 真正被 WS 用的是 `devlink/ck.txt`；只放 `cookies.json` 会一直 `710012001 login invalid` + 握手 417。`--install` 会自动从 cookie 文件生成 `ck.txt`。
3. **`710012001 登录已过期` / `410 invalid device id` 基本都是 ck 过期或没读到**，换 id 没用。
4. **启动必须显式 `RT_DEVLINK=1 RT_HOME=<安装目录>`**，否则身份目录落到别处。
5. **Linux 默认 `/opt/rt-poc`，Android 用 `/data/local/tmp/rtpoc`**；Android 别写 `/data/local/tmp/rt-poc`（常已有同名文件，`mkdir` 报 `Not a directory`）。
6. **二进制按 OS+架构分开**：Android 的 interpreter 是 `/system/bin/linker`，Linux aarch64 的不能混用。
7. **同目录只能单实例**（会互抢写 `dev.txt`）。不同目录=不同设备身份，但默认都抢 8399，要 `RT_LISTEN` 错开。Android 的 `ps -ef` 会截断进程名，按 `/proc/<pid>/exe` 判断。
8. **`apiq.txt` 是握手参数模板**，缺了握手必失败；`--install` 会补一份默认模板，里面的 `device_id` 会被自动替换成当前值。

## 回复风格（硬性）

- 一步一句，最多两行。不复述原理、不列限制清单、不报内部步骤。
- 只在需要用户动手（扫码/提供 ck）或出错时开口。
- 出错贴关键那一两行 + 一句结论，总共不超过 5 行。
- 禁止"我将会/接下来我将/让我先"。禁止结尾反问"需要我继续吗"。
- 交付只给能直接复制的东西：一条命令，或一个文件。

## 验收与卸载

```sh
RT_DEVLINK=1 RT_HOME=<安装目录> ./rt-poc devices      # 看设备表
rm -rf <安装目录>                                       # 卸载（先停进程）
```
