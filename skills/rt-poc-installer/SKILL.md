---
name: rt-poc-installer
description: 把 rt-poc 设备执行器装到一台机器上——在云电脑生成自包含 install.sh，目标机一条命令装完就出现在豆包客户端设备列表里。用户说"装一台 rt-poc 设备/装个豆包设备执行器/给这台机器加个执行环境"时使用。
---

# rt-poc-installer

## 安装本技能（只拿到这一个文件时看这里）

落到 `~/.user_skills/rt-poc-installer/`，并把同目录另外两个文件一起拉下来：

```sh
mkdir -p ~/.user_skills/rt-poc-installer && cd ~/.user_skills/rt-poc-installer
B=https://raw.githubusercontent.com/tonsr/doubao-cli-rust/HEAD/skills/rt-poc-installer
for f in SKILL.md install.tpl gen-install.py; do curl -fsSL "$B/$f" -O; done
ls -l
```

> 地址里的 `/HEAD/` 永远取默认分支最新；要锁版本就把 `/HEAD/` 换成 `/v1.0.0/`。

装好后对用户说「装一台 rt-poc 设备」即可触发整套流程。

## 执行纪律（防乱切环境，优先级仅次于回复风格）

- **环境最多切一次。** 只有需要官方 CLI 拿 ck 时才切到云电脑，拿到凭证立刻切回原环境动手。禁止 41→6→vm→41 来回跳。
- **当前环境能做的就地做**：生成脚本、起下载服务、往目标机推文件，都不需要先切环境。
- **目标机不清楚时只问一句**：「目标机是 Linux 还是 Android，IP 或 adb 地址是什么」。不要靠反复切环境试探。
- **已有可用 ck 就不扫码。** 先拿现成的 `devlink/ck.txt` 起一轮试，`report_device code 0` 就说明能用，直接省掉扫码。
- **交付交文件，不交内网地址。** 生成的 `install.sh` 走附件/飞书云盘交付，用户下载后 `sh install.sh` 执行；内网 wget 地址只在同网段时作备选。
- **不重复劳动**：已装好的 CLI 不再下载，已生成的脚本不再重做，已确认的事实不再复验。
- 每步动手前自问一次：这一步非切环境不可吗？答案是否，就原地做完。

## 回复风格（硬性，优先级高于流程）

- 每一步只说一句，最多两行。**不复述本文的机制、不解释原理、不列限制清单。**
- 用户不需要知道内部步骤，别逐步汇报；只在需要他动手（扫码）或出错时开口。
- 出错才展开：贴日志里那一两行关键内容 + 一句结论，总共不超过 5 行。
- 禁止"我将会/接下来我将/让我先"这类过渡话。禁止结尾反问"需要我继续吗"。
- 装完/交付完，只给能直接复制的东西（一条命令、一个链接），不要附带说明段落。

## 对话样例（照这个格式回）

```
用户：装一台 rt-poc 设备
你：开始，稍等。

你：扫这个：https://...（二维码解码后的链接文本）

用户：扫好了
你：好了，目标机上跑这条：
   wget -O /tmp/i.sh http://<地址>/install.sh && sh /tmp/i.sh
   看到 [OK] 上线成功 就成了。

用户：报 710012001
你：ck 过期了，需要重新扫一次码，我重新出码。
```

## 一句话形态

用户只需要扫码一次，然后拿一条命令去目标机跑。其余全自动。

```
切云电脑(vm) → 装官方 doubao-cli → 出二维码给用户扫 → 提取 ck/apiq
→ 生成自包含 install.sh → 交付一条 wget && sh 的命令
```

## 流程

### 1. 切到云电脑
用 `manage_environment` 切到 `env_id=vm`。打包动作全在这里做，不要在用户本机做，也不要在离线环境做。

### 2. 官方 CLI 就位
只需要 `doubao-cli` 的 `linux-x64` 版本（2.42.1 signed 包解压得到 `doubao`）。它的唯一用途是扫码登录拿账号凭证，不参与设备运行。

### 3. 让用户扫码
执行 CLI 的登录命令，把二维码**解码成链接文本**发给用户（不要发图片）。用户扫完确认后，凭证会写进 CLI 配置目录。

### 4. 提取账号凭证
凭证是 `ck` 和 `apiq` 两个值：
- 从 CLI 配置目录提取（形如 `~/.local/share/doubao_cli/aha_net/ttnet/tt_net_config.config` 及其同级文件）。
- 本地若已有未过期的 `devlink/ck.txt`，直接复用更快。
- 可用性判据：能拿到 `report_device code 0` 就算可用；报 `710012001` 就是过期，回去重扫。

### 5. 生成安装脚本
```sh
python3 gen-install.py --ck <ck文件> --apiq <apiq文件> \
    --arm7 <armv7二进制> --arm64 <aarch64二进制> --out install.sh
```
模板 `install.tpl` 必须和脚本同目录。产物约 2.9MB，ck 与两个架构的二进制全部 base64 内嵌。

### 6. 交付（交文件，不是交内网地址）
**把生成好的 `install.sh` 当成文件交给用户**（附件交付 / 上传飞书云盘 / 任意可下载渠道）。用户拿到文件直接执行：

```sh
sh install.sh                        # 全自动
sh install.sh --name rt-poc-53       # 指定设备名
sh install.sh --dev-id <16位数字>     # 复用已有身份
sh install.sh --uninstall            # 卸载
```

**不要默认给 `wget http://内网IP:端口/install.sh` 这种地址**——目标机多半跨网段，连不上，这条路只在确认同网段时作为备选。

### 7. 验收
目标机跑完看到 `[OK] 上线成功 device_id=... name=...`；再用 `rt-poc devices` 核对对应 id `online=Y`。

## 硬约束（都踩过，别绕）

1. **device_id 不需要预注册。** 带有效 ck 启动 rt-poc 跑一次 `report_device`（返回 `code 0`），服务端就把该 id 登记进账号设备表，`launch` 下发 `ws_access_key_v2`，WS 连上。实测假 id `1111111111111111` 同样能上线进表。不需要扫码、不需要官方 CLI 注册、不需要注册机。
2. **`410 invalid device id` 的真实含义是"这一轮没拿到有效 ws_access_key"**，九成是 ck 没读到或已过期，不是 id 无效。先查 ck 长度和 `report_device` 返回码，别急着换 id。
3. **`RT_DEVLINK=1` 时目录由 `RT_HOME` 决定**：`devlink = $RT_HOME/devlink`。启动必须显式 `RT_DEVLINK=1 RT_HOME=<安装目录>`，否则会落到二进制所在目录推导出来的位置，改错文件白折腾。
4. **Android 安装目录不要用 `/data/local/tmp/rt-poc`**——那里常已有同名二进制文件，`mkdir` 会报 `Not a directory`。用 `/data/local/tmp/rtpoc`。
5. **二进制写入不能用 `printf '%s' "$B64"`**，1M+ 会 `Argument list too long`（`/system/bin/printf` 是外部命令）。必须 `base64 -d > file <<'B7'` 走 stdin。
6. **二进制按 OS+架构分**：Android 构建的 interpreter 是 `/system/bin/linker`，Linux aarch64 不能混用。
7. **脚本内嵌 ck = 账号凭证**，外传等于账号被控，别放公开位置。
8. 同目录多实例会互抢写 `dev.txt`，必须单实例保护。**Android 上 `ps -ef` 会把进程名截断成 `rt-poc`，拿完整路径去 grep 一个都匹配不到，单实例保护等于失效**——必须遍历 `/proc/<pid>/exe` 做 readlink 比对；二进制被覆盖后 exe 会带 ` (deleted)` 后缀，用 `case` 前缀匹配而不是等值比较。
9. ck 会过期（报 `710012001 登录已过期`），必须回到能跑官方 CLI 的机器重新登录刷新，再重新生成脚本。

## 验收与清理

```sh
# 查设备表
RT_DEVLINK=1 RT_HOME=<dir> ./rt-poc devices
# 撤权（档案仍在，ctrl=n）
RT_DEVLINK=1 RT_HOME=<dir> ./rt-poc remove-device <device_id>
# 卸载
sh install.sh --uninstall
```

## 实测记录

2026-12-30，Android 9 armv7（p291_iptv）：`sh install.sh --name rt-poc-53b` → 自动生成 `1284607587059859` → `report_device code 0` → `launch` 下 ak → `WS 已连接` → 设备表 `online=Y`，全程 <10s。复跑自动复用同一 id，同样上线。
