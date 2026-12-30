# 协议与接口

本文只写**实测通得过**的部分。标注「未验证」的是推出来但没打通的，别当结论用。

## 全局常量

| 名字 | 值 |
|---|---|
| `APP` / `aid` | `1072024` |
| `real_aid` | `1072024` |
| `AID_WS` | `482431` |
| `SVC_DISPATCH` | `33555736` |
| `SVC_IM` | `33554695` |
| HTTP 主机 | `www.doubao.com` |
| 注册主机 | `api-normal.doubao.com` |
| WS 主机 | `wss100-normal.doubao.com` |
| 客户端版本串 | `pc_version=2.42.1`、`pkg_type=inhouse_version`、`runtime_version=3.51.0`、`chromium_version=147.0.7727.149` |

## 1. 设备注册（做不到，但要知道为什么）

```
POST https://api-normal.doubao.com/service/2/desktop/device_register/
```

- 匿名请求（无 Cookie），h2，请求体约 335 字节，成功返回约 301 字节 + `set-cookie`。
- **请求体不可复现**：签名（`x-argus` / `x-helios` / `x-medusa`）在 native 混淆层，JS 侧 hook 不到；纯 HTTP 重放 11 种变体全部返回 `device_id:0`；MITM 因证书钉扎失败；`LD_PRELOAD` 一挂服务即 exit。
- 结论：**别在自研执行器里做注册**。用官方 CLI 一次性注册，再拷身份。详见 [`device-id.md`](device-id.md)。

## 2. report_device —— 设备上报（在线状态的唯一来源）

```
POST https://www.doubao.com/alice/dispatch/report_device?<apiq>
Cookie: <ck.txt 内容>
User-Agent: doubao-cli/2.42.1 (<os>; <arch>)   # 默认按平台生成；RT_UA 覆盖，RT_UA_FILE=1 才读 ua.txt
```

`<apiq>` 就是 `apiq.txt` 的内容（形如 `device_id=...&fp=verify_...&aid=1072024&...`）。
`fp` 必须等于 `verify_<device_id>`，换设备时两个一起改。

请求体（JSON）：

```json
{
  "device_name": "rt-poc-41",
  "device_type": "pc",
  "os_name": "Linux",          // Android 上必须是 "Android"，否则客户端显示宿主内核号
  "os_version": "6.12.120",    // 本机真实内核；Android 取 getprop ro.build.version.release
  "pc_version": "2.42.1",
  "supported_req_cmds": [100, 200, 600, 2000, 3000, 4000, 5000, 5001, 5002, 5003, 5004,
                         6000, 6001, 6002, 6003, 6004, 6005, 10000, 11000, 11002],
  "enable_ws_multi_env": "1",
  "device_class": 2,
  "pc_uuid": "<pc_uuid.txt>"
}
```

返回 `{"data":{},"code":0,"msg":"","message":""}`。

**关键**：客户端 UI 的「在线」只看这个接口的上报时间，不看 WS 是否连接。
只在上线时报一次 → 设备列表很快显示离线（WS 其实还在，命令也能进）。所以要**周期上报**，本仓库用 30 秒。

另一个副作用：`device_name` 每次上报都会覆盖服务端记录，所以它就是「设备显示名」。

## 3. launch —— 拿 WS 的 access key

```
GET https://www.doubao.com/alice/user/launch?<apiq>
```

返回里取 `data.config.ws_access_key_v2`，32 位 hex，与 device_id 一对一。换设备后 key 会变；本仓库启动时拉一次并写回 `ak.txt`。

## 4. WebSocket 握手

```
wss://wss100-normal.doubao.com/ws/v2
  ?device_platform=web&version_code=20800
  &access_key=<ws_access_key_v2>&fpid=1289&aid=482431
  &device_id=<device_id>&xsack=0&xaack=0&xsqos=0&qos_sdk_version=2&web_did_conn=1
  &use-olympus-account=1&conn_tag=<uuid>,desktop_cli&language=zh
  &doubao_device_platform=desktop&os=<平台短名：linux|android|windows|mac>&real_aid=1072024
  &pkg_type=inhouse_version&pc_version=2.42.1&doubao_pc_version=2.42.1
  &region=CN&sys_region=CN&samantha_web=1&web_platform=desktop&runtime=web
  &runtime_version=3.51.0&client_platform=pc_client
  &chromium_version=147.0.7727.149&channel=&fp=verify_<device_id>&web_tab_id=<uuid>
```

- `Cookie` 与 `User-Agent` 同 HTTP。
- device_id 未真注册时回 `417 authentication failed`（连接被拒，不是握手参数错）。
- 空闲每 15s 发一次文本帧 `hi` 保活；对端 ping 要回 pong。

## 5. pbbp2 帧

自定义二进制帧（`src/pbbp2.rs`）：

```
[4B total_len][4B header_len][header KV...][payload]

常用 header：
  :x_frontier_msg_id      ← 回执用它对齐
  :x_frontier_service_id  ← 33555736 = dispatch, 33554695 = IM
```

回执时帧头写 `:x_frontier_msg_id = "send_command_result:<command_id>"`。

## 6. 命令表（dispatch service）

| command | 含义 | 设备要做的事 |
|---|---|---|
| `200` | get_meta | 回 `get_meta_response`（`skills`、`folders`、`pc_version`、`authorization_mode_list`） |
| `400` | 设备状态变更广播 | 纯通知，**不需要回执**。`cid` 形如 `device_status_change_<uid>_<devid>_<online_1\|online_0>_<ts>`，`ext.source=frontier_send_event`；同账号内任意设备上下线都会推给所有在线设备 |
| `6001` | init_agent_env | 回 `status=2`；再调 `setting/user {enable_control:true}` 与 `sandbox_info_report {available:true}` |
| `6002` | tool_call | `input` 是 **JSON 字符串**（不是对象），里面 `command` 是 shell 命令、`name` 是工具名 |
| `6003` | cmd_call | 工作区运维（`local.workspace.apply` 等），不是任意 shell |
| `6004` | agent_finished | 回 `status=2` + `upload_command_result` |
| `6005` | agent_reconnect | 同上，用于会话恢复 |
| `1000x` / `11000` / `11002` | 文件/图片/上下文类 | 本仓库只声明能力，未实现 |

`6002` 的 payload 形状：

```json
{
  "command": 6002,
  "command_id": "<uuid>",
  "body": { "tool_call": {
      "agent_meta": {"msg_id": "...", "sandbox_id": "...", "agent_id": "..."},
      "name": "bash",
      "input": "{\"command\": \"uname -a\"}"
  }}
}
```

拿到后先 `msg/ack` 这个 `msg_id`，再执行，再 `upload_tool_call_result`。

## 7. 回传接口

| 接口 | 用途 | 关键字段 |
|---|---|---|
| `/alice/office/tool_local/upload_command_result` | 命令级结果（6001/6004/6005） | `{device_id, command_result:{id:<command_id>, code:0}}` |
| `/alice/office/tool_local/upload_tool_call_result` | 工具结果（6002/6003） | `content` 必须是**对象数组**；字段名严格按抓包（`tool_result` 里 id/name 写错 agent 就不认，表现为「一直转圈」） |
| `/alice/office/tool_local/msg/ack` | 消息确认 | `{msg_ids:[...]}` |
| `/alice/office/tool_local/sandbox_info_report` | 沙箱信息 | `{protocol_version, agent_id, info:{agent_workspace, project_directory, available}}` |
| `/alice/dispatch/setting/user` | 打开控制 | `{enable_control:true, ext:{}, sandbox_init_success:true}` |
| `/alice/dispatch/all_devices_v2` | 设备列表（排障用） | 返回每台 `is_online`，是最客观的在线探针 |

## 8. 可选：/chat/completion

给某个会话发一条消息，让 agent 侧触发 6002/6003 下发。

- **不需要签名**；风控只看「同一会话并发」，串行调用即可。
- 不要跟客户端同时打同一会话，会互相踢。
- 本仓库没有内置这条链路（设备执行器不需要它），需要时按抓包体自己组请求。

## 9. 与在线状态相关的坑（都踩过）

1. **只报一次 `report_device`** → UI 显示离线，但 WS 通、命令能进。
2. **同一 device_id 起两个进程** → 服务端 `device_status_change` 每 3s `online_1/online_0` 翻转，设备路由被打乱。
3. **`fp` 与 `device_id` 不配套** → WS 417。
4. **Android 的 `EAGAIN`**：bionic `strerror(11)` 是 `Try again`，只匹配 `Would block` / `temporarily` 会把它当致命错误，表现是连上 5 秒必断、无限重连。
