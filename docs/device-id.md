# 怎么搞定一个新的 deviceId

这是整个项目最容易卡住的地方。结论先给：

> **注册做一次（用官方 CLI），身份复制到任意多台机器（跑 rt-poc）。**
> 不要在目标机器上想办法注册，也不要用别人的 device_id。

## 一、自研注册为什么不行（别再试了）

`device_register` 是独立匿名接口：

```
POST https://api-normal.doubao.com/service/2/desktop/device_register/   (h2, 无 Cookie)
请求体 335B → 成功返回 301B + set-cookie；失败只有 127B
```

实测过、全部失败的路线：

| 尝试 | 结果 |
|---|---|
| 在 JS 层 hook 请求体 | provider vtable 的 read 调用 0 次，拿不到 body |
| `LD_PRELOAD` 抓 TLS 明文 | 服务直接 `exit=3` |
| MITM（自签证书） | 11 次全 `SSLV3_ALERT_CERTIFICATE_UNKNOWN`（证书钉扎） |
| 纯 HTTP 重放 11 种变体 | 全部 `device_id:0` |
| 直连 `mssdk.bytedance.com/service/2/device_register/` | 404 |
| 自造 device_id 再 `report_device` | 上报 `code:0`（能建档案），但 WS 网关回 `417 authentication failed` |

签名（`x-argus` / `x-helios` / `x-medusa`）在 native 混淆库里，没导出入口。

## 二、真正会拦你的一个坑：同出口已有设备在线

在 `.41` 上折腾了很久，`login` 一直报：

```
auth_unavailable: 设备注册失败：stage=3 error=11 net=0 http=0
auth_unavailable: 设备注册服务返回了无效结果，请联系支持。
```

换 machine-id、换随机指纹、清理 `~/.local/share/doubao_cli` 全都无效。
**根因**：这台机器（同一个出口 IP）上已经有一个豆包设备在线（宿主跑着 rt-poc 守护进程）。
注册请求本身发得出去（`net=0 http=0` 表示网络和 HTTP 都没问题），但服务端判「这个来源不该再注册一台」，回无效结果。

处理办法：

```bash
# 注册前，把本机所有在线设备停掉（以 .41 为例）
systemctl stop rt-poc
# 确认没有残留进程
pgrep -af rt-poc
```

停完再 `login`，注册立刻通过。

## 三、标准流程（以在 armbian 容器的官方 CLI 为例）

1. **停掉本机在线设备**

   ```bash
   systemctl stop rt-poc      # 或 pkill -f rt-poc
   ```

2. **给新设备一个独立身份**（容器里 `/root/.local/share/doubao_cli` 是身份存放处）

   ```bash
   # 备份旧身份，换一个随机 machine-id，避免复用老指纹
   cp -a /root/.local/share/doubao_cli /root/.local/share/doubao_cli.bak.$(date +%s)
   mv /root/.local/share/doubao_cli /root/.local/share/doubao_cli.old
   echo $(openssl rand -hex 16) > /etc/machine-id
   ```

3. **发起登录，二维码画在终端**（不要发图片/链接给别人扫）

   ```bash
   /cli/doubao login --qr=small
   ```

4. **手机豆包扫码确认**，然后核对身份

   ```bash
   /cli/doubao auth status
   # 登录成功，账号 <uid>，设备 ID <device_id>
   ```

5. **把凭证拷出来**（`~/.local/share/doubao_cli` 下的 `ck.txt` / `apiq.txt` / `ua.txt` 等，
   以及 `device_id`、`devname`），打包带走：

   ```bash
   tar czf creds-<host>-<device_id>.tgz -C /root/.local/share/doubao_cli .
   ```

6. **把原机器恢复原样**（把备份的 HOME 换回去、machine-id 还原、把 rt-poc 起回来）。

7. **目标机**：把凭证解到 `<RT_HOME>/devlink/`，补一个 `devname.txt`，跑 rt-poc。

## 四、凭证的三种粒度（决定「能不能共用」）

| 粒度 | 文件 | 能否跨设备共用 |
|---|---|---|
| 账号级 | `ck.txt`（`sessionid`/`sid_tt`/`sid_guard`，约 680B） | ✅ 一份 cookie 可以配多个 device_id |
| 设备级 | `dev.txt`（device_id）+ `apiq.txt` 里的 `fp=verify_<device_id>` | ❌ 必须成对，且每台设备唯一 |
| 会话级 | `ak.txt`（`ws_access_key_v2`） | ❌ **不要跨机拷**，目标机自己从 `launch` 取 |

`pc_uuid.txt` 服务端不强制（本仓库 `grep pc_uuid` 只剩一个上报字段），有就用，没有也能上线。

所以一台新设备的准备动作是：

```bash
mkdir -p <RT_HOME>/devlink
cp ck.txt ua.txt <RT_HOME>/devlink/          # 账号级，可直接复用
echo "<新 device_id>"        > <RT_HOME>/devlink/dev.txt
# apiq.txt：把 device_id= 和 fp=verify_ 都换成新 id，其余保持
echo "rt-poc-<机器名>"       > <RT_HOME>/devlink/devname.txt
```

## 五、验证上线（别只看日志，看服务端）

日志里 `WS 已连接` 只是本地视角。最客观的探针是设备列表接口：

```
GET https://www.doubao.com/alice/dispatch/all_devices_v2?<apiq>
```

每台设备会带 `is_online` 和 `device_name`。连续查两次（间隔 >30s），两次都 `true` 才算稳定。

也可以用本仓库内置的设备表（需要一个带 cookie 的 apiq）：

```bash
RT_DEVLINK=1 rt-poc devices        # 打印本地台账 + 服务端设备表
```

## 六、清理与回收

```bash
rt-poc devices                        # 先看有哪些，确认 device_id 和 device_name
rt-poc remove-device doubao-cli-41     # 撤销控制权（不是物理删档）
```

- `device/remove` 是**撤销控制权**：`enable_control` true → false，档案仍在，`device/detail` 还能查到，
  `all_devices` 里也照样列出。dispatch 侧没有物理删档的接口（`device/delete`、`delete_device` 等全 0 命中）。
- 不能删自己：服务端回 `710010202 current computer cannot be removed`，所以发起方得是另一台设备。
- 带 `pc_uuid` 必须与目标设备一致，否则 `710010202`；不带反而最稳（本工具不传）。
- 残留设备无害化做法：`device_name` 改成 `zz-retired-*` + `enable_control=false`，别指望它从列表消失。
- 重装机器时 `dev.txt` 可以直接复用（同一 device_id 换硬件没关系），但要保证**同一时刻只有一个进程连 WS**，
  两个进程抢同一条连接会让服务端状态每 3 秒翻转一次（`online_1` / `online_0`）。

## 七、边界

- 只用自己账号、自己设备的身份。
- 不要把 cookie / ws_access_key 提交到仓库或贴到公开地方。
- 本仓库的代码不会、也不该自动去注册新设备。
