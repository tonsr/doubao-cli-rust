# rt-poc — 豆包设备执行器 + 本地 HTTP API（Rust 复刻，二合一）

把一个「豆包客户端设备」的身份、长连接、本地工具执行能力，以及**一个本地 HTTP API（签名 / 发消息 / 会话 / TV 输入框）**，
合进**同一个几 MB 的常驻单进程**。它不是豆包 CLI 的封装，而是自己实现设备侧协议：设备上报 → 拿 `ws_access_key` →
建 frontier WebSocket → 接 `6001/6002/6003/6004/6005` 命令 → 本地执行 → 回传结果。

一个进程同时干两件事，由启动参数决定开哪些：

| 角色 | 干什么 | 开关 |
|---|---|---|
| 设备保活（devlink） | WS 长连、30s 心跳上报、接客户端下发的工具调用并在本机执行 | `RT_DEVLINK=1` |
| 本地 HTTP API（同机客户端后端） | `127.0.0.1:8399`：签名、`/send`、`/sessions`、`/history`、`/jobs`、`/tv/*`。**这就是本机版 doubao-cli 的全量能力面**，豆包 TV 正是这么用的 | 监听层 `RT_API`/`RT_LISTEN`（默认开）；放行层 `devlink/api.on`（默认关）；可选 `RT_TOKEN` |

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

要点：**device_id 不需要预先注册**。服务端没有一道必须走的 `device_register`：第一次 `report_device` 只要带着有效
`ck.txt`，就会把这个 id 登记进该账号的设备表（`code:0`），紧接着的 `launch` 用同一个 id 换 `ws_access_key_v2`，
WS 就通了。所以自举只要三样东西，全在本地 —— **一份 ck + 一个 10–20 位纯数字 id + apiq 模板**，`--install` 会
替你把后两个造好。id 决定“这台机器是谁”，落盘之后就不该再改。细节见 [`docs/device-id.md`](docs/device-id.md)。

## 快速开始

```bash
# 0) 不想自己编就从 Release 下那个整包 rt-poc-<tag>.tar.gz（见「下载」小节）

# 1) 一条命令自举身份（不用再从官方 CLI 那台机器上拷凭证）
#    给法优先级：已有 ck.txt → RT_INSTALL_CK=… → 本机登录 cookie → 什么凭证都没有就在终端打印二维码扫码
RT_HOME=$HOME ./target/release/rt-poc-sign --install
ls ~/devlink    # install 写好 dev.txt / apiq.txt / ua.txt / devname.txt；ak.txt 第一次启动时由 launch 下发

# 2) 编译二合一版（devlink + HTTP API，需 C 工具链编内嵌 QuickJS）
cargo build --release --features sign --bin rt-poc-sign

# 3) 跑起来：三种模式任选
RT_HOME=$HOME RT_DEVLINK=1 RT_LISTEN=127.0.0.1:8399 ./target/release/rt-poc-sign   # 双开（推荐）
RT_HOME=$HOME RT_DEVLINK=1 RT_API=0                 ./target/release/rt-poc-sign   # 只保活，不占端口
RT_HOME=$HOME RT_DEVLINK=0 RT_LISTEN=127.0.0.1:8399 ./target/release/rt-poc-sign   # 只提供 API，不连 WS
```

三个模式的区别：`RT_DEVLINK=1` 决定有没有 WS 长连（设备是否在线）；`RT_API=0`（或 `RT_LISTEN=off`）决定
进程是否 bind 端口、起 HTTP 线程。两个都可以被**运行时文件开关**再收一层，不用重启进程：

```bash
rt-poc-sign api off     # 立刻让 HTTP 除 /health 外全回 503
rt-poc-sign exec off    # 立刻停止执行客户端下发的命令/工具（保活照常）
rt-poc-sign status      # 看 device_id / api / exec / pid / listen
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
| `RT_DEV_AUTOREG` | – | 历史开关，正常用不上：`--install` 本来就造 id。设 `1` 只是在**没有** `dev.txt` 时用 `report_device` 现造一个（`<ms>/7%10` 拼的 16 位），仅适合临时调试 |
| `RT_SHELL` | `cmd` | Windows 下执行命令用的 shell，可设 `pwsh` |
| `RT_DOMAINS` | `<RT_HOME>/domains` | 签名服务的 JS 脚本目录 |
| `RT_COOKIE_FILE` | `<RT_HOME>/doubao-svc/cookies.json` | svc 模块的 cookie 文件 |
| `RT_LISTEN` | `127.0.0.1:8399` | HTTP API 监听地址；设 `off`/`none`/`0` 表示完全不监听（等同 `RT_API=0`） |
| `RT_API` | 开 | `0`/`off`/`false` 时只跑设备保活，不起 HTTP 线程、不占端口 |
| `RT_TOKEN` | – | 设了就要带 `X-Token: <值>` 或 `?token=<值>`，`/health`、`/rss` 例外 |
| `RT_IMGCACHE` | `<RT_HOME>/imgcache` | `/img` 图片代理的落盘缓存目录 |
| `RT_CA_FILE` | – | 额外根证书 PEM（`:` 分隔多个）。企业出网网关做 TLS 中间人时必须设，见排障表 |
| `RT_DEBUG` | – | `1` 时打印证书加载等调试信息 |
| `RT_TTS` / `RT_BRIDGE` | – | 签名服务附带的 TTS / 本地 bridge 开关 |

### device_id 从哪来

三条路，**没有一条是“先向服务端申请”**：

1. `--install` 自己造：`rand_id16()` = 纳秒时间戳前 12 位 + 4 位随机尾，形如 `1798713900701234`；
2. `RT_INSTALL_ID=1234567890123 ./rt-poc --install` 指定，只要 10–20 位纯数字；
3. 沿用旧身份：`dev.txt` 里已有合法 id 时 `--install` 幂等早退不重造，加 `--force` 才换。

服务端是在第一次 `report_device` 时认识这个 id 的 —— 它把 id 登记进**当前 ck 所属账号**的设备表。所以设备表里
有几台，取决于你报了几台，不存在“后台偷偷注册”。代价在另一头：**同一个 id 换个 ck 就换了归属**，旧账号里会
留一条查得到、删不掉的孤儿档案。所以 id 落盘后别再动，撤销用 `remove-device`（撤权不改档，见下节）。

## 凭证目录文件（`<RT_HOME>/devlink/`）

| 文件 | 必需 | 说明 |
|---|---|---|
| `dev.txt` | ✅ | device_id，10–20 位纯数字。`--install` 造好并落盘，之后不再参与任何“注册握手”，只是自报家门 |
| `apiq.txt` | ✅ | 查询串模板（`device_platform` / `aid` / `pkg_type` / `chromium_version` …）。里面的 `device_id=`、`fp=verify_<id>` 在运行时被 `dev.txt` 覆盖，`os` / `os_version` / `os_arch` 也按本机真实值覆盖 —— 模板写错不会带到服务端 |
| `ck.txt` | ✅ | 账号级 cookie（`sessionid`/`sid_tt`/`sid_guard`…），一份可配多个 device_id |
| `ua.txt` | ✅ | `doubao-cli/2.42.1 (linux; aarch64)` / `(android; armv7)` 之类，`--install` 按本机自动生成 |
| `ak.txt` | 自动 | `ws_access_key_v2`（32 位 hex），由 `launch` 下发并落盘；下次启动先复用、再调一次 `launch` 对齐（防轮换） |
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

## 指定设备：`dispatch`（走官方"选设备说话"那一跳）

官方客户端在会话里选一台设备再发消息，走的是 `POST /alice/dispatch/send_command`，
不是换个 query 参数。rt-poc 现在能直接打这一跳：

```
rt-poc-sign dispatch <设备名|device_id> <command号> [payload-json]
```

设备名从 `rt-poc-sign devices` 取（本机 `rt-poc-41`、电视 `ATV`、Windows `rt-poc-256145`）。

command 号（官方枚举原样）：

| 号 | 名字 | 说明 |
|---|---|---|
| 100/101 | `DEVICE_ENABLE_CONTROL_REQUEST/RESPONSE` | 开控制权 |
| 200/201 | `GET_META_REQUEST/RESPONSE` | 探活 + 取对端 sandbox/skills，rt-poc 已实现接收 |
| 300/301 | `COMPLETION_REQUEST/RESPONSE` | **设备间互控**：body 带整条 `chat_query_uplink_body`，对端用自己的 cookie 把这句话跑到完。**不是**客户端那个"选设备"，rt-poc 目前只落盘不执行 |
| 400 | `DEVICE_STATUS_CHANGE` | 上线/下线/控制权变化通知，rt-poc 已接收并回 ACK（`cid=device_status_change_*`） |
| 6001/6002/6003 | `init_agent_env` / `tool_call` / `cmd_call` | agent 工具通道，rt-poc 已实现接收 |
| 6004 | 会话结束通知（日志 `[agent_finished] status=…`） | 一轮 agent 跑完的回执，rt-poc 已接收并回 `cmd_result(6004)` |

实测（`.41`）：

```
rt-poc-sign dispatch rt-poc-41 200 '{}'        # 打自己 -> 本机日志立刻出现 === CMD command=200 cid=rt-...
rt-poc-sign dispatch ATV      200 '{}'         # 电视 -> code=0
rt-poc-sign dispatch rt-poc-256145 200 '{}'    # Win-rt -> code=0
```

`ok:true` + `resp.code=0` = 云端已投递给目标设备；`resp.data.error_code` 是对端回执错误码。

### “选设备发消息”到底走哪条：6001/6002，不是 300

实测（手机端把设备选成 rt-poc 机器后发一句话，`.41` 的 devlink 日志）：

```
=== CMD command=200  ...
=== CMD command=6001 cid=multienv:...   # init_agent_env
=== CMD command=6002 cid=...            # tool_call  ← 工具就在这台机器上跑
```

也就是说客户端选设备 = 建一个账号级会话，然后**把工具调用通过 6001/6002 派给那台设备**。
`300 COMPLETION_REQUEST` 是另一件事：两台设备之间互相转发**整条会话请求**
（`body.completion_request = {version:"1", chat_query_uplink_body:{...}}`），让对端用自己的 cookie
把一句话从头跑到尾，再回 `301`。rt-poc 目前不处理 300（日志里 `[未知 cmd=300]` 会把整段报文落盘），
一般场景用不到。

## HTTP API（默认 `127.0.0.1:8399`）

只绑回环，不进局域网。这套端点的定位不是"调试口"，而是**同机客户端后端**：TV 端只做界面，
发消息、传图、换直链、拉历史、算 `a_bogus` 全由这里做。换句话说，一个不带内嵌引擎的普通客户端
（Linux 上甚至可以就是 `curl` + `jq` 的 shell 脚本）把它当成本机的 doubao-cli 全量能力即可。

除 `/health`、`/rss` 外，全部受两级开关控制，两层别混：

| 层 | 谁管 | 默认 | 语义 |
|---|---|---|---|
| 监听 | `RT_API` / `RT_LISTEN` | **开** | 进程起不起 `TcpListener`。`RT_API=0`、`RT_LISTEN=off` 时只保活 WS，一个端口都不开 |
| 放行 | `<RT_HOME>/devlink/api.on` 文件 | **关** | 文件存在才处理请求，否则除 `/health`、`/rss` 外一律 `503`。`rt-poc-sign api on` 建文件，不用重启 |

> **安全提醒**：`127.0.0.1` 不是隔离边界——同机任何 uid、任何容器（NAT 出去的流量也能打到宿主回环）、
> 任何本地脚本都能连上。`api on` 一开且不设 `RT_TOKEN`，等于把"用你的账号发消息、上传文件、拿签名"
> 交给本机所有进程。多用户机器或容器环境请务必设 `RT_TOKEN`。

### 所谓"全量"是两侧合起来，别指望 HTTP 全覆盖

| 侧 | 通道 | 覆盖什么 | 谁能用 |
|---|---|---|---|
| 主动 | HTTP `8399` | 发消息（含 SSE 流式与异步 job）、上传图片、换可访问直链、会话列表、历史消息、`a_bogus` 签名、图片代理 | 同机客户端全部能调，`curl` 起步 |
| 被动 | WS devlink | 服务端把工具调用（6001/6002/6003）推给本机执行并回传结果 | **不暴露 HTTP**，客户端调不到；这是"被 LLM 操纵"的那一侧，`RT_DEVLINK=0` 可关 |

已有的现成例子：豆包 TV 只用主动侧（它的界面要的是"问一句、拿回答、看图"），完全不碰被动侧；
而 `.41` 那种挂着当设备的跑法只用被动侧。两者同一个二进制，靠 `RT_DEVLINK` / `RT_API` 拼。

### 状态 / 诊断

| 方法 | 路径 | 返回 |
|---|---|---|
| GET | `/health` | `{ok, loaded, signs, init_ms, rss_kb, rss_loaded_kb, engine:"qjs", send:"curl"}` |
| GET | `/rss` | 同上（内存快照，不看 api.on 也能查） |

### 一条命令就能问（不用写代码）

```bash
rt-poc-sign sessions 5                          # 挑一个已存在的会话，拿到 id
rt-poc-sign send --sessionid <id> "今天几点下班"   # 命令行动作跟 curl 完全等价
rt-poc-sign send -s <id> -t 300 "跑个长的"         # -t 超时秒数，默认 180
rt-poc-sign history <id> 20                      # 拉该会话历史
```

退出码：`0` 成功、`1` 业务失败（JSON 里 `ok:false`）、`2` 参数缺失。脚本可以直接
`if rt-poc-sign send -s "$CID" "..." >/dev/null; then ...` 判断。

没有 `--devicename` 这类参数，这是设计使然：**会话属于账号，跟哪台机器无关**。设备只决定"服务端把工具调用
派给谁执行"（devlink 那条链），和发消息是两条不同的链路。要看本账号下有哪些设备，用 `devices`。

### 签名 / 发消息

| 方法 | 路径 | 请求体 | 说明 |
|---|---|---|---|
| POST | `/sign` | `{url, body?}` | 用内嵌 QuickJS 给 URL 补 `a_bogus` 等签名参数，返回签名后的 url 与耗时 |
| POST | `/send` | `{text, conversation_id?, timeout?=150, async?, images?}` | 签名 + 直连 `/chat/completion` 发一句话。同步回 SSE 结果（含 `sign_ms`/`total_ms`）；`async=true` 立刻回 `202` + tag，用 `/jobs/<tag>` 取结果。**`conversation_id` 尽量别留空**：空值会新建会话并回填，但新会话首条消息容易被风控要求人机验证（`verify`），定时脚本应先用 `GET /sessions` 取一个已有 id 存起来复用 |
| POST | `/chat` | `{text, conversation_id?, timeout?, idle?, progress?}` | 长等待式对话（`progress=true` 时每 3s 刷状态），给本机应用/脚本用 |
| POST | `/resume` | 同 `/chat` | 续聊同一会话（走 resume 记录） |

```bash
# 发一句话，空 conversation_id 也行
curl -s -X POST 127.0.0.1:8399/send -H 'content-type: application/json' \
  -d '{"text":"你好","timeout":120}' | head -c 400
```

#### 签名白名单（要签新接口时看这里）

`a_bogus` 由内嵌的 `bdms-sdk.js` 算，但**不是对所有 URL 生效**：`assets/entry.js` 里 `bdms.init({ aid: 497858, pageId: 26930, paths: [...] })` 的 `paths` 就是白名单，不在列表里的 path 直接原样返回（`/sign` 会回 `{"ok":false, url:<未改动>}`，耗时 1~2ms 一眼能看出来）。

当前已注册：`/chat/completion`、`/alice/message/get_file_url`（换图片可访问 URL，实测 `code:0` 拿到 `main_url`；只要 `a_bogus`，不需要 `msToken`）。

要签别的 web 接口，把 path 加进这个数组再重编即可：

```sh
sed -i "s#paths: \['/chat/completion','/alice/message/get_file_url'\]#paths: ['/chat/completion','/alice/message/get_file_url','/你的/path']#" assets/entry.js
cargo build --release --features sign --bin rt-poc-sign   # assets 变更会被 build.rs 跟踪
```


### 会话 / 历史 / 异步任务

| 方法 | 路径 | 参数 | 说明 |
|---|---|---|---|
| GET | `/sessions` | `cursor`, `limit=20`, `raw=1` | 会话列表（游标分页），返回带 `ms` |
| GET | `/history` | `conversation_id`（必填）、`anchor_index`/`cursor`, `direction=1`, `limit=20`, `raw`, `timeout=25` | 某会话历史消息 |
| GET | `/jobs` | – | 最近 20 个异步任务 |
| GET | `/jobs/<tag>` | – | 单个异步任务结果 |

### 图片代理 / TV 输入框（机顶盒场景）

| 方法 | 路径 | 参数 | 说明 |
|---|---|---|---|
| GET | `/img` | `u=<urlencoded 原图地址>` | 宿主代取图片并落盘缓存到 `RT_IMGCACHE`，给只能访问内网的 TV 用 |
| POST | `/tv/push` | `{text}` | 把一句话塞进 TV 前台输入框（**不发送**），返回 `seq` |
| GET | `/tv/pull` | `since=<seq>`, `ui=<view>` | TV 轮询取新文本，只有新内容才给 `text` |
| POST | `/inject` | `{text, clear?}` | 哑输入法注入当前焦点输入框（Android，默认输入法须为 `com.zxtt.dumbime`），绝不发送 |
| GET | `/inject/status` | – | 当前输入法、前台 view、TV 界面状态 |

### 控制口令（一次性执行后退出，改完不用重启）

```bash
rt-poc-sign api on|off   # 写 <RT_HOME>/devlink/api.on
rt-poc-sign exec on|off  # 写 <RT_HOME>/devlink/exec.off
rt-poc-sign status       # device_id / api / exec / pid / listen / dir
```

### 客户端下发的本地工具（devlink 侧）

`Bash`（支持 `run_in_background`）、`Read`、`Write`、`Edit`、`Glob`、`Grep`、`TaskOutput`、`TaskStop`，
以及 `local.workspace.apply`、`sandbox`（仅 release）。后台任务的输出落在 `<RT_HOME>/rtpoc-bg/task-*.log`，
末尾自动带 `[BG_EXIT=<rc>]`，`TaskStop` 按进程组整组 kill。

没实现的工具名回 `(unsupported tool: X)`；日志里 `### TOOL name="X" ... input={…}` 会打出下发的参数，
照着补就行。

## 只有一个产物：`rt-poc-sign`

发布里只有一类文件，全都是同一个二合一程序：设备执行（WS 长连 + 6001/6002/6003）+ 本地 HTTP API（8399）+
`a_bogus` 签名（内嵌 QuickJS）。**没有“功能少一点的版本”，也没有第二个 exe 需要挑** —— 用法看 `--help`，那里面
子命令、HTTP 端点、环境变量全列齐了。

```
rt-poc-sign-linux-x86_64        x86_64 Linux / 云主机（CI 现编）
rt-poc-sign-linux-aarch64       aarch64 Linux / Armbian（带随 tag 上传的预编译）
rt-poc-sign-android-armv7       Android armv7 / TV 盒子（NDK 编）
rt-poc-sign-windows-x86_64.exe  Windows x86_64（msvc + clang-cl）
```

`src/bin/rt-poc.rs` 那个不链 QuickJS 的纯执行器保留在源码里，只用于「目标架构暂时编不出 JS 引擎时先打通执行
链路」的本地调试，**不再出现在 release 里**。多出来的约 1.1 MB 全是 `libqjs` 的目标码，不吃常驻内存 —— QuickJS
只在每次 `/sign` 时跑 20 ms 就释放。

签名用的豆包前端 JS（`bdms-sdk.js`、`entry.js`）不进仓库，运行时优先读 `<RT_HOME>/domains/`（`RT_DOMAINS` 可覆盖），
读不到才用编译期内嵌；两个都缺时 `/sign` 返回 503 并提示该把 js 放到哪。

### 下载（GitHub Release）

每个 `v*` tag 推送后 CI（`.github/workflows/build.yml`）自动建 Release，**两个下法都有**：

- 只想拿自己平台那一份 → 直接下对应的 `rt-poc-sign-<平台>` 单文件（2~3 MB）
- 想一次全拿（或给多台异构机器部署）→ 下整包 `rt-poc-<tag>.tar.gz`，里面是同样的文件

整包结构：

```
rt-poc-<tag>/
  bin/rt-poc-sign-linux-x86_64       x86_64 Linux / 云主机
  bin/rt-poc-sign-linux-aarch64      aarch64 Linux（Armbian、树莓派一类）
  bin/rt-poc-sign-android-armv7      Android armv7（TV 盒子）
  bin/rt-poc-sign-windows-x86_64.exe Windows x86_64
  README.md   SHA256SUMS
```

```bash
TAG=v1.4.15
# 只下自己平台那一个（按 uname -m 选）
curl -L -O "https://github.com/tonsr/doubao-cli-rust/releases/download/$TAG/rt-poc-sign-linux-aarch64"

# 或者下整包，一次全拿
curl -L -O "https://github.com/tonsr/doubao-cli-rust/releases/download/$TAG/rt-poc-$TAG.tar.gz"
tar xzf "rt-poc-$TAG.tar.gz" && cd "rt-poc-$TAG"

RT_HOME=/opt/rt-poc ./bin/rt-poc-sign --install   # 有 ck/cookie 直接自举；什么凭证都没有才打印二维码
```

> 命名说明：`rt-poc-sign-*` 是现在的统一格式。v1.4.14 及更早的 `rt-poc-linux-aarch64`、`rt-poc-android-armv7`
> 内容上同样是二合一，只是名字没带 `sign`。

> `--install` 取 ck 的顺序：已有 `devlink/ck.txt` → `RT_INSTALL_CK=…` → 本机登录 cookie。带着内嵌 QuickJS 的
> 构建默认会先去“云电脑代产一份干净的 ck”，失败自动回落本机 cookie，不想走那条路就设 `RT_INSTALL_SKIP_CLOUD=1`。
> `ak.txt` 跟这条路无关 —— 它永远是本机 `launch` 换的。

> `--help` 是完整的用法清单：`--install` / `--login` / `qr` / `sessions` / `history` / `devices` / `run` / `send` /
> `api on|off` / `exec on|off` / `status`，外加 HTTP 端点表和环境变量段。Windows 上是同一个程序，只是命令走 `cmd /C`。


> **签名 JS 不再必须内嵌**：运行时优先读 `<RT_HOME>/domains/bdms-sdk.js` 与 `entry.js`（`RT_DOMAINS` 可覆盖），读不到才用编译期内嵌。所以预编译的 `rt-poc-sign*`（含 Windows 版）下载后把两个 js 丢进 `domains/` 就生效，`/sign`、`/send` 立刻可用，不用重编。
> 想连内嵌一次到位：把文件放进 `assets/` 再 `cargo build --features sign`；`assets/` 缺席时 build.rs 写占位，`/sign` 报 `__signReq missing`，日志会打印"缺 bdms-sdk.js … 放到 <RT_HOME>/domains"。

## 平台支持

| 目标 | 编译方式 | 说明 |
|---|---|---|
| linux x86_64 | `cargo build --release --bin rt-poc-sign --features sign` | 主形态，CI 现编 |
| linux aarch64 | 同上（在 aarch64 机器上编） | CI 编不了内嵌 QuickJS，产物随 tag 上传到 `prebuilt/` |
| android armv7 | `--target armv7-linux-androideabi`（NDK r25c clang） | TV 盒子（E900V22C / Android 9）。上报走 `android` 分支：`os=android`、版本取 `getprop ro.build.version.release`、`os_arch=armv7` |
| android arm64 | NDK clang 交叉编译 | 见 [`docs/build.md`](docs/build.md)，注意 bionic 的 `strerror(11)="Try again"` |
| macOS x86_64 / arm64 | 原生 `cargo build` | 可用，`malloc_trim` 自动跳过 |
| Windows x86_64 | msvc + `clang-cl` | `cargo build --release --bin rt-poc-sign --features sign`：`build.rs` 调 `qjs-build-clangcl.bat`（需要 VS2022 `vcvars64` + `clang-cl`）编出 `libqjs.lib`；mingw 交叉编的 PE 版在本机会启动即 `0xC0000005`，已弃用 |
| linux x86_64 musl、linux armv7 glibc | **不再发布** | 这两个目标只编得出纯执行器（QuickJS 静态/交叉链接没过）。确实需要就按 [`docs/build.md`](docs/build.md) 自己编 |

CI（`.github/workflows/build.yml`）在每个 `v*` tag 上编 x86_64 gnu/musl、armv7 gnu、windows(msvc，含 sign 版)、并带上仓库内已验证的 aarch64 / android-armv7 二合一，**Release 同时挂整包 `rt-poc-<tag>.tar.gz` 和每个平台的单文件**，按需取其一。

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
| `WS 连接失败: 417` | 九成是 ck 过期；其次 `apiq.txt` 里的 `fp`/`device_id` 和 `dev.txt` 不配套（运行时本来会覆盖，除非手工改坏了 `apiq.txt`）；再就是这个 id 还没在本账号下报过档 —— 先跑一次 `--install` 让它 `report_device` 一次 |
| WS 连上 5 秒就断、循环重连 | Android 上 `EAGAIN` 没被识别（bionic 文案是 `Try again`） |
| 客户端里显示离线但命令能进来 | 缺周期 `report_device`（本仓库已内置 30s 上报） |
| 有日志但 `launch` 没回 key | cookie 过期，重新登录过账号 |
| 设备名重复/混乱 | 多台共用 `devname.txt` 默认值，给每台写不同名字 |
| 官方 CLI 注册报「设备注册失败：stage=3 error=11」 | 同一出口上还有别的设备在线，先停掉再注册 |
| `remove-device` 报 `710010202 current computer cannot be removed` | 目标就是本机，换一台设备视角发起 |
| `remove-device` 报 `710010202 pc_uuid does not match` | 别传 pc_uuid（本工具默认不传） |
| `invalid peer certificate: UnknownIssuer` | 出口有 TLS 中间人网关（如 `alb-outbound-gateway CA`），设 `RT_CA_FILE=/etc/ssl/certs/ca-certificates.crt` 或网关根证书 |
| `/sign`、`/send` 报 `{"ok":false,"stage":"sign","err":"init: __signReq missing"}` | 当前构建里的签名 JS 是占位文件：把真实 `bdms-sdk.js`、`entry.js` 放进 `assets/` 后重编（`touch build.rs` 或 `cargo clean -p rt-poc` 强制重跑 build script），`/sign` 才会真的产出 `a_bogus` |
| `/send` 返回 `detail` 里含 `"type":"verify"` | 基本是 `conversation_id` 传了空值：空值会新建会话，新会话首条消息最容易触发人机验证。先 `GET /sessions` 取一个已有 id 带上再发（实测 `.53` 空 cid → `verify`，带 cid → `200` + 正常回答） |
| Windows 上满屏 `ws recv: … (os error 10060)`、每几秒重连一次 | 已修（v1.4.13）：WS 读超时原来靠英文字符串匹配判 `idle`，中文 Windows 的 `WSAETIMEDOUT` 文案「由于连接方在一段时间后没有正确答复…」一个都命中不了，5s 静默就被当致命错误踢掉重连。现在判 `io::ErrorKind::WouldBlock / TimedOut`，外加 `os error 10060` 兜底 |

## 目录结构

```
src/devlink.rs   设备身份 + report_device + WS 循环 + 命令分发（核心，900 行）
src/cli.rs       子命令分发与 --help（唯一的发布形态 rt-poc-sign 走这里）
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
- 本仓库不实现官方 `device_register`（那条路要 `x-argus` 签名）：设备身份由本机自己持有（`dev.txt`），经
  `report_device` 登记进 cookie 所属账号。全程只是“报一台自己的机器”，不做批量造号、不做账号共享。
- 仅用于自己账号下的自有设备；不要拿去做批量注册或账号共享。

## 手动部署（三步，不依赖任何安装器）

没有一键安装脚本，也不需要。三件事：

```bash
# 1) 取二进制：从 Release 下你自己平台那一个（或整包全拿）
curl -L -o rt-poc-sign https://github.com/tonsr/doubao-cli-rust/releases/download/v1.4.15/rt-poc-sign-linux-aarch64
chmod +x rt-poc-sign

# 2) 落身份：给一份 ck 就行（没 ck 会先在终端出登录二维码）
RT_HOME=/opt/rt-poc ./rt-poc-sign --install
#   [install] device_id=1798713900701234 pc_uuid=… name=rt-poc-701234
#   [install] <<< 启动 report_device -> {"code":0,…}
#   [install] OK 上线成功 device_id=1798713900701234

# 3) 常驻：交给 systemd / crontab / nohup，进程自己连 WS + 开 8399
RT_HOME=/opt/rt-poc RT_DEVLINK=1 RT_LISTEN=127.0.0.1:8399 ./rt-poc-sign
```

`--install` 是幂等的：`devlink/dev.txt` 已经有合法 id 就直接早退，加 `--force` 才换新身份。想指定 id/名字就
`RT_INSTALL_ID=… RT_INSTALL_NAME=…`。

常驻单元示例（Linux）：

```ini
# /etc/systemd/system/rt-poc.service
[Unit]
Description=rt-poc device executor
After=network-online.target

[Service]
Environment=RT_HOME=/opt/rt-poc RT_DEVLINK=1 RT_LISTEN=127.0.0.1:8399
ExecStart=/opt/rt-poc/rt-poc-sign
Restart=always
RestartSec=5

[Install]
WantedBy=multi-user.target
```

平台差异（Android 盒子、Windows）见上面的「平台支持」表；`RT_HOME` 在 Android 用 `/data/local/tmp`、Windows 用
`%USERPROFILE%`。跑完去豆包客户端设备列表里确认状态是「在线」，再发一句 `echo ok` 验执行链路。

