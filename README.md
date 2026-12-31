# rt-poc — 豆包设备执行器（Rust 复刻）

把一个「豆包客户端设备」的身份、长连接和本地命令执行能力，复刻成一个**几 MB 的常驻单进程**。
它不是豆包 CLI 的封装，而是自己实现设备侧协议：设备上报 → 拿 `ws_access_key` → 建 frontier WebSocket →
接 `6001/6002/6003/6004/6005` 命令 → 本地执行 → 回传结果。

> 这份 README 写给「接手的人或 AI」看：读完这一篇就能把设备跑上线、能改、能排障。
> 协议细节在 [`docs/protocol.md`](docs/protocol.md)，设备身份怎么搞在 [`docs/device-id.md`](docs/device-id.md)。

## 30 秒理解它

```
        ┌──────────────── 你的凭证目录 (RT_HOME/devlink) ──────────────┐
        │ dev.txt  device_id      apiq.txt  查询串(含 fp=verify_<id>)  │
        │ ck.txt   cookie         ua.txt    User-Agent                 │
        │ ak.txt   ws_access_key  devname.txt 设备显示名               │
        └────────────────────────────┬─────────────────────────────────┘
                                     │
   rt-poc ──POST report_device──────►  www.doubao.com/alice/dispatch/report_device
          ◄──ws_access_key_v2──────  /alice/user/launch
          ═══ WS wss100-normal.doubao.com/ws/v2 ═══  (pbbp2 帧)
          ◄── 6001 init_agent_env / 6002 tool_call / 6003 cmd_call
          ──► 本地 sh 执行 ──► upload_command_result / upload_tool_call_result
```

要点：**设备身份（device_id + fp）必须是服务端真的注册过的**，自己编的 id 能上报成功（`code:0`）但 WS 握手会被回
`417 authentication failed`。怎么拿到合法身份见 [`docs/device-id.md`](docs/device-id.md)。

## 快速开始

```bash
# 1) 准备凭证目录（从一台已经用官方 CLI 登录过的机器上取，见 docs/device-id.md）
mkdir -p ~/devlink
ls ~/devlink    # 需要有 dev.txt / ck.txt / apiq.txt / ua.txt（ak.txt 会自动生成）

# 2) 编译（默认构建只有设备执行器，不含内嵌 QuickJS）
cargo build --release --bin rt-poc

# 3) 跑起来
RT_HOME=$HOME RT_DEVLINK=1 ./target/release/rt-poc
```

看到这些就说明成了：

```
[devlink] >>> devlink start ck=679B apiq=450B ua=doubao-cli/2.42.1 (linux; aarch64)
[devlink] === 复用本地 device_id=<你的 id>
[devlink] <<< 启动 report_device -> {"code":0,...}
[devlink] +++ launch 下发 ws_access_key_v2=<32 hex>
[devlink] === WS 已连接 tab=<uuid>
[devlink] === CMD command=200 cid=... <<< 已回 get_meta_response（空 skills）
[devlink] >>> report_loop 线程已启动（30s 周期，device_name=<名字>）
```

然后在豆包客户端里，这台设备就是「在线」的，可以直接对它下发命令。

## 环境变量

| 变量 | 默认 | 作用 |
|---|---|---|
| `RT_DEVLINK` | – | `1` 才启动设备执行器（否则只打印用法退出） |
| `RT_HOME` | Unix `/root`，Windows `%USERPROFILE%`，Android `/data/local/tmp` | 数据根目录，凭证在 `<RT_HOME>/devlink/` |
| `RT_DEV_AUTOREG` | – | `1` 时允许用 `report_device` 自造 device_id（**仅能建档案，WS 会 417**） |
| `RT_SHELL` | `cmd` | Windows 下执行命令用的 shell，可设 `pwsh` |
| `RT_DOMAINS` | `<RT_HOME>/domains` | 签名服务的 JS 脚本目录 |
| `RT_COOKIE_FILE` | `<RT_HOME>/doubao-svc/cookies.json` | svc 模块的 cookie 文件 |
| `RT_LISTEN` | `127.0.0.1:8399` | 签名服务监听地址（`rt-poc-sign`） |
| `RT_CA_FILE` | – | 额外根证书 PEM（`:` 分隔多个）。企业出网网关做 TLS 中间人时必须设，见排障表 |
| `RT_DEBUG` | – | `1` 时打印证书加载等调试信息 |
| `RT_TTS` / `RT_BRIDGE` | – | 签名服务附带的 TTS / 本地 bridge 开关 |

## 凭证目录文件（`<RT_HOME>/devlink/`）

| 文件 | 必需 | 说明 |
|---|---|---|
| `dev.txt` | ✅ | device_id，10–20 位纯数字 |
| `apiq.txt` | ✅ | 查询串，含 `device_id=`、`fp=verify_<device_id>`、`aid`、`pkg_type`、`pc_version` 等；**换设备时要和 dev.txt 一起改** |
| `ck.txt` | ✅ | 账号级 cookie（`sessionid`/`sid_tt`/`sid_guard`…），一份可配多个 device_id |
| `ua.txt` | ✅ | `doubao-cli/2.42.1 (linux; aarch64)` 之类 |
| `ak.txt` | 自动 | `ws_access_key_v2`，启动时由 `launch` 下发并落盘 |
| `devname.txt` | 建议 | 客户端里显示的设备名；缺省用 `/etc/hostname` |
| `pc_uuid.txt` | 可选 | 设备指纹，服务端不强制 |
| `devlink.log` | 自动 | 运行日志 |
| `devices.tsv` | 自动 | 设备表台账 |

## 子命令

```bash
rt-poc devices [--json]              # 查设备表（本地台账 + 服务端 all_devices_v2/all_devices）
rt-poc remove-device <名字|device_id> # 撤销设备控制权（device/remove）
rt-poc --remove-device <名字|device_id>  # 同上，长参数写法
```

`remove-device` 的语义是**撤权不是物理删档**：服务端把目标设备的 `enable_control` 从 true 改成 false，
`device/detail` 仍能查到、`all_devices` 里也还在。两条硬限制：

- 不能移除自己（服务端回 `710010202 current computer cannot be removed`），所以发起方必须是另一台设备；
- 带 `pc_uuid` 时它必须与目标设备自己的 `pc_uuid` 一致，否则 `710010202`，本工具不传这个字段。

## 两种二进制

| 二进制 | 平台 | 作用 |
|---|---|---|
| `rt-poc` | **全平台** | 设备执行器（本文档主角） |
| `rt-poc-sign` | Unix（需 `--features sign`，要 C 工具链） | 内嵌 QuickJS 的签名服务 / TTS / bridge，跑 `127.0.0.1:8399` |

签名用的豆包前端 JS 不入库（第三方产物），构建时 `build.rs` 会写占位文件；要用真签名就把文件放到 `assets/` 再编。
设备执行器本身**不需要**签名服务。

## 平台支持

| 目标 | 编译方式 | 说明 |
|---|---|---|
| linux x86_64 / aarch64 | `cargo build --release` | 首选 |
| linux x86_64 musl | `--target x86_64-unknown-linux-musl` | 静态二进制，适合丢进任意发行版 |
| linux armv7 | `--target armv7-unknown-linux-musleabihf` | 需要 `gcc-arm-linux-gnueabihf` |
| macOS x86_64 / arm64 | 原生 `cargo build` | 可用，`malloc_trim` 自动跳过 |
| Windows x86_64 | `cargo build --release --bin rt-poc` | 只支持执行器；命令走 `cmd /C`；`sh`/`curl` 类辅助功能不可用 |
| Android armv7 / arm64 | NDK clang 交叉编译 | 见 [`docs/build.md`](docs/build.md)，注意 bionic 的 `strerror(11)="Try again"` |

全部平台的构建在 CI 里跑（`.github/workflows/build.yml`），产物是 `rt-poc-<platform>`。

## 容器化

```bash
# 把凭证放进 ./devlink 后
docker compose up -d --build
docker logs -f rt-poc        # 看到 "WS 已连接" 就成了
```

镜像基于 alpine，运行态只有 `rt-poc` + `ca-certificates` + `curl`，常驻内存约 4–5 MB。
细节见 [`docs/deploy.md`](docs/deploy.md)。

## 图片能力（/upload + images）

截图或本地图片要发给豆包，分两步走：先 `POST /upload` 拿到附件 uri 与 identifier，再带 `images` 发消息。

```bash
# 1) 上传（支持 {"path":"/path/a.png"} 或 {"b64":"..."}）
curl -s -X POST http://127.0.0.1:8399/upload -H 'Content-Type: application/json' \
  --data-binary '{"path":"/tmp/shot.png"}'
# → {"ok":true,"uri":"tos-cn-i-.../xxx.png","identifier":"<uuid>","pre_handle":true,
#    "width":..,"height":..,"format":"png","md5":"..","size":..,"total_ms":..}

# 2) 带图发消息（identifier 必须原样带回，否则服务端不产出回复）
curl -s -X POST http://127.0.0.1:8399/send -H 'Content-Type: application/json' \
  --data-binary '{"conversation_id":"<cid>","text":"看下这个报错",
    "images":[{"uri":"tos-cn-i-.../xxx.png","identifier":"<上一步的 uuid>",
               "name":"shot.png","width":1080,"height":1920,"format":"png"}]}'
```

链路：`/alice/resource/prepare_upload`(签 STS) → `ApplyImageUpload`(AWS4) → 上传字节 →
`CommitImageUpload` → **`/alice/message/pre_handle_v2_without_conv`**(登记 identifier) →
`/chat/completion` 里 `attachment_block.identifier` 用同一个值。

**坑**：漏了 pre_handle 那步，消息会写进会话（`ok:true`）但 assistant 永远空、`streaming:true`。
STS 在进程内缓存 50 分钟，`/upload` 连续调用不会重复签。

## 排障对照表

| 现象 | 原因 |
|---|---|
| `WS 连接失败: 417` | device_id 不是真注册的，或 `apiq.txt` 里的 `fp` 和 `dev.txt` 不配套 |
| WS 连上 5 秒就断、循环重连 | Android 上 `EAGAIN` 没被识别（bionic 文案是 `Try again`） |
| 客户端里显示离线但命令能进来 | 缺周期 `report_device`（本仓库已内置 30s 上报） |
| 有日志但 `launch` 没回 key | cookie 过期，重新登录过账号 |
| 设备名重复/混乱 | 多台共用 `devname.txt` 默认值，给每台写不同名字 |
| 官方 CLI 注册报「设备注册失败：stage=3 error=11」 | 同一出口上还有别的设备在线，先停掉再注册 |
| `remove-device` 报 `710010202 current computer cannot be removed` | 目标就是本机，换一台设备视角发起 |
| `remove-device` 报 `710010202 pc_uuid does not match` | 别传 pc_uuid（本工具默认不传） |
| `invalid peer certificate: UnknownIssuer` | 出口有 TLS 中间人网关（如 `alb-outbound-gateway CA`），设 `RT_CA_FILE=/etc/ssl/certs/ca-certificates.crt` 或网关根证书 |

## 目录结构

```
src/devlink.rs   设备身份 + report_device + WS 循环 + 命令分发（核心，900 行）
src/wss.rs       TLS WebSocket 客户端（rustls + ring，含 https_post/https_get）
src/pbbp2.rs     frontier pbbp2 帧编解码
src/svc.rs       豆包 HTTP 接口（走 curl 子进程）
src/asyncjob.rs  6003 长任务轮询
src/platform.rs  平台差异：RT_HOME / shell / RSS / trim
src/bridge.rs    本地 8399 转发（Unix）
src/script.rs    脚本路由 + TTS（sign 特性）
src/bin/sign.rs  内嵌 QuickJS 签名服务（sign 特性）
```

## 合规与边界

- 仓库不含任何真实设备身份、cookie、`ws_access_key`，也不含豆包前端签名 JS。
- 设备注册走官方 CLI，本仓库不实现、不绕过注册风控。
- 仅用于自己账号下的自有设备；不要拿去做批量注册或账号共享。

## 让豆包自己把这个流程装上（推荐）

不想读文档、不想敲命令，直接把这句话丢给豆包：

> 帮我装这个技能 https://raw.githubusercontent.com/tonsr/doubao-cli-rust/HEAD/skills/rt-poc-installer/SKILL.md

豆包读完 `skills.md` 会自己把技能落到本地。之后你只要说：

> 装一台 rt-poc 设备

技能就地走完，不切环境、不需要云电脑：问一句目标机系统/架构 → 有现成凭证就直接复用，没有才扫码一次 → 回一条能复制粘贴的安装命令。

把那条命令复制到任意目标机器上跑（Linux aarch64 / Android armv7），跑完豆包客户端设备列表里就多一台能执行命令的设备。

整个过程你只做两件事：**给一份账号凭证**（已有设备就直接复用，没有才扫一次码），**把最后那条命令复制到目标机执行**。
