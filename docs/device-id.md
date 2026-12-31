# 怎么搞定一个新的 deviceId

先把结论说在前面：

> **不需要向服务端注册。** device_id 是本机自己定的一个 10–20 位纯数字，第一次 `report_device` 带着有效 ck 就把它
> 登记进该 ck 所属账号的设备表（`code:0`），紧接着 `launch` 用同一个 id 换 `ws_access_key_v2`，WS 就连上了。
> 所以一台新机器只缺两样东西：**一份 ck**、**一个 id**（后者 `--install` 自动造）。

`--install` 实测跑通过的机器：Armbian aarch64（.41）、Android 9 armv7 TV 盒子（.53）、Windows 10 x86_64，同一个流程。

## 一、两条路，正常走 A

| 路径 | 做法 | 什么时候用 |
|---|---|---|
| **A. 本地自定（默认）** | `RT_HOME=<目录> ./rt-poc --install` | 常规。给一份 ck 就一行搞定 |
| **B. 官方 CLI 注册再拷** | `/cli/doubao login --qr=small` → 拷 `~/.local/share/doubao_cli` | 需要官方签发的 id、或想让这台机器出现在官方 CLI 的设备列表里 |

两条路的 id 在服务端是同等地位的 —— 设备表里只看「有没有报过档」，不看这个号是谁签发的。

## 二、A 路径：一条命令自举

```bash
# 有 ck（或本机已有登录 cookie）时
RT_HOME=/opt/rt-poc ./rt-poc --install

# 什么凭证都没有时：install 会先在终端把登录二维码打出来，手机扫完自动继续
RT_HOME=/opt/rt-poc ./rt-poc --install

# 已经有身份，只想确认一下（幂等：不重造 id，直接告诉你现在用的是哪个）
RT_HOME=/opt/rt-poc ./rt-poc --install
# → [install] 已安装 device_id=1798708781505713（要换新身份加 --force）
```

`ck` 的取法有优先级，前一个不给才往下走：

1. `<RT_HOME>/devlink/ck.txt` 已存在；
2. 环境变量 `RT_INSTALL_CK='sessionid=...; sid_tt=...'`；
3. 本机登录 cookie（`RT_COOKIE_FILE` 指向的 `cookies.json`）。**纯执行器构建**（不链 QuickJS）到这一步就直接当 ck 用；
   带内嵌 QuickJS 的 `rt-poc-sign` 默认会先去「云电脑代产一份干净 ck」，失败自动回落到本机 cookie，不想走就设
   `RT_INSTALL_SKIP_CLOUD=1`；
4. 以上都没有 → 终端出二维码，扫码登录拿到 cookie。

> `ak.txt` 跟上面任何一条都无关：它永远是本机启动时 `launch` 自己换的，不参与 install，也不能跨机拷。

安装参数与环境变量：

| 变量 / 参数 | 作用 |
|---|---|
| `--force` | 已有 `dev.txt` 也重造一个 id（默认幂等早退） |
| `RT_INSTALL_ID` | 指定 id（10–20 位纯数字），不设就 `rand_id16()` 造 |
| `RT_INSTALL_NAME` | 设备显示名，默认 `rt-poc-<id 后 6 位>` |
| `RT_INSTALL_PC_UUID` | 32 位 hex 指纹，不设就随机 |
| `RT_INSTALL_CK` / `RT_INSTALL_COOKIE` | 直接交 ck / 交原始 cookie |
| `RT_INSTALL_NO_LOGIN=1` | 禁止出码（无凭证时直接报错退出，脚本里用） |
| `RT_INSTALL_NOSTART=1` | 只落身份，不自动拉起进程 |
| `RT_INSTALL_RESTART=1` | 换完身份让 install 自己停掉旧实例再起（否则它会让你手动重启） |
| `RT_INSTALL_WAIT` / `RT_INSTALL_TIMEOUT` | 自检等「上线」的秒数 |

id 是怎么造的：`rand_id16()` = 纳秒时间戳前 12 位 + 4 位随机尾，当前时间造出来形如 `1798713900701234`。纯数字、
长度 10–20，服务端就认。

## 三、`device_register` 为什么不用碰

`device_register` 是官方 CLI 走的独立匿名接口，带 `x-argus` / `x-helios` / `x-medusa` 签名：

```
POST https://api-normal.doubao.com/service/2/desktop/device_register/   (h2, 无 Cookie)
请求体 335B → 成功返回 301B + set-cookie；失败只有 127B
```

签名在 native 混淆库里，没有导出入口。实测过、全部失败的路线：

| 尝试 | 结果 |
|---|---|
| 在 JS 层 hook 请求体 | provider vtable 的 read 调用 0 次，拿不到 body |
| `LD_PRELOAD` 抓 TLS 明文 | 服务直接 `exit=3` |
| MITM（自签证书） | 11 次全 `SSLV3_ALERT_CERTIFICATE_UNKNOWN`（证书钉扎） |
| 纯 HTTP 重放 11 种变体 | 全部 `device_id:0` |
| 直连 `mssdk.bytedance.com/service/2/device_register/` | 404 |

**但这条路本来就不必要**：`device_register` 只决定「设备档案存在」，真正的门槛是 `report_device` 要求的
「id + 有效 ck + 配套 fp」，而这三样都在本机手里。历史文档里记的「自造 id → WS 417」是当年的现象，实际原因是：
apiq 里的 `fp` 与 `dev.txt` 不配套、或这个 id 第一次上报后还没走 `launch`。现在 `apiq_with_dev()` 在运行时强制
覆盖这三项，先 `report_device` 再 `launch`，.53（`2247084747304945`）和 Windows（`1798708781505713`）都是这么上去的。

## 四、B 路径：官方 CLI 注册（会撞的一个坑）

自己需要官方签发 id 时才走这条。**最大的坑不是签名，是同出口已有设备在线。**

`.41` 上 `login` 一直报：

```
auth_unavailable: 设备注册失败：stage=3 error=11 net=0 http=0
auth_unavailable: 设备注册服务返回了无效结果，请联系支持。
```

换 machine-id、换随机指纹、清 `~/.local/share/doubao_cli` 都无效。**根因**：同一出口 IP 上已经有一个豆包设备在线
（宿主跑着 rt-poc），`net=0 http=0` 说明网络和 HTTP 都没问题，是服务端判「这个来源不该再注册一台」。

```bash
# 注册前把本机在线设备全停掉
systemctl stop rt-poc && pgrep -af rt-poc      # 确认无残留
```

停完再 `login`，注册立刻通过。完整流程：

1. 停掉本机在线设备；
2. 备份并挪走旧身份，换一个 machine-id：`mv /root/.local/share/doubao_cli{,.old}`、`echo $(openssl rand -hex 16) > /etc/machine-id`；
3. `/cli/doubao login --qr=small`，二维码画在终端（不要发图片/链接给别人扫）；
4. 手机扫码确认后 `auth status` 核对 `device ID`；
5. 把 `ck.txt` / `apiq.txt` / `ua.txt` / `device_id` / `devname` 打包带走；
6. 原机器恢复原样（HOME 换回、machine-id 还原、rt-poc 起回来）；
7. 目标机把凭证解到 `<RT_HOME>/devlink/`，补 `devname.txt`，跑 rt-poc。

⚠️ 官方注册出来的 id 同样可以**直接复用**到别处跑 rt-poc —— 现在更省事的做法是干脆省掉这条：拿第 5 步的 `ck.txt`，
在目标机上 `--install` 让本地造 id。

## 五、凭证的三种粒度（决定「能不能共用」）

| 粒度 | 文件 | 能否跨设备共用 |
|---|---|---|
| 账号级 | `ck.txt`（`sessionid`/`sid_tt`/`sid_guard`，约 680B） | ✅ 一份 cookie 可以配多个 device_id |
| 设备级 | `dev.txt`（device_id）+ `apiq.txt` 里的 `fp=verify_<device_id>` | ❌ 每台唯一；`fp` 那项运行时会被 `dev.txt` 覆盖，不用手工对 |
| 会话级 | `ak.txt`（`ws_access_key_v2`） | ❌ **不要跨机拷**，目标机自己从 `launch` 取 |

`pc_uuid.txt` 服务端不强制（本仓库里它只是个上报字段），有就用，没有也能上线。

手工准备一台新设备（不走 install 时）：

```bash
mkdir -p <RT_HOME>/devlink
cp ck.txt ua.txt <RT_HOME>/devlink/          # 账号级，可直接复用
echo "<新 device_id>"        > <RT_HOME>/devlink/dev.txt
cp apiq.txt <RT_HOME>/devlink/               # device_id / fp / os 三项运行时自动覆盖，原样拷即可
echo "rt-poc-<机器名>"       > <RT_HOME>/devlink/devname.txt
```

## 六、验证上线（别只看日志，看服务端）

日志里 `WS 已连接` 只是本地视角。最客观的探针是设备列表接口：

```
GET https://www.doubao.com/alice/dispatch/all_devices_v2?<apiq>
```

每台设备带 `is_online` 和 `device_name`。间隔 >30s 连查两次，两次都 `true` 才算稳定。也可以用本仓库内置台账：

```bash
RT_DEVLINK=1 rt-poc devices        # 本地 devices.tsv + 服务端设备表
```

## 七、清理与回收

```bash
rt-poc devices                        # 先看有哪些，确认 device_id 和 device_name
rt-poc remove-device doubao-cli-41    # 撤销控制权（不是物理删档）
```

- `device/remove` 是**撤销控制权**：`enable_control` true → false，档案仍在，`device/detail` 和 `all_devices` 照样列出。
  dispatch 侧没有物理删档接口（`device/delete`、`delete_device` 等全 0 命中）。
- 不能删自己：回 `710010202 current computer cannot be removed`，发起方得是另一台设备。
- 带 `pc_uuid` 必须与目标设备一致，否则 `710010202`；不带反而最稳（本工具不传）。
- 残留设备无害化：`device_name` 改成 `zz-retired-*` + `enable_control=false`，别指望它从列表消失。
- 重装机器时 `dev.txt` 可以直接复用（同一 device_id 换硬件没关系），但要保证**同一时刻只有一个进程连 WS**，
  两个进程抢同一条连接会让服务端状态每 3 秒翻转一次（`online_1` / `online_0`）。

## 八、边界

- 只用自己账号、自己设备的身份。
- 不要把 cookie / `ws_access_key` 提交到仓库或贴到公开地方。
- 一个 id 换个 ck 就换了归属：旧账号里会留一条查得到、删不掉的孤儿档案。所以 id 落盘后别乱换，换身份只在
  `--install --force` 这种明确动作里做。
- 本仓库不实现 `device_register`，也不做批量造号或账号共享。
