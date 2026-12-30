---
name: rt-poc-installer
description: 把 rt-poc 设备执行器装到一台机器上，让这台机器出现在豆包客户端的设备列表里，之后可以直接在它上面执行命令。用户说"装一台 rt-poc 设备/装个豆包设备执行器/给这台机器加个执行环境"时使用。
---

# rt-poc-installer

把 rt-poc（一个 1~2MB 的自研豆包设备执行器，替代官方 CLI 那套 300MB 依赖）装到目标机上，让它以"一台在线设备"的身份注册进你的豆包账号，可以在客户端里选中它跑命令。

只需要两样东西：**目标机**（什么系统、什么架构）和**一份账号凭证**（`ck` + `apiq`）。剩下的全自动。

## 装本技能（只拿到这一个文件时）

```sh
mkdir -p ~/.user_skills/rt-poc-installer/bin && cd ~/.user_skills/rt-poc-installer
B=https://raw.githubusercontent.com/tonsr/doubao-cli-rust/HEAD/skills/rt-poc-installer
for f in SKILL.md install.sh install.tpl gen-install.py; do curl -fsSL "$B/$f" -O; done
for f in rt-poc-linux-aarch64 rt-poc-android-armv7; do curl -fsSL "$B/bin/$f" -o "bin/$f"; done
chmod +x install.sh bin/*
ls -lR
```

地址里的 `/HEAD/` 永远取默认分支最新；要锁版本换成 `/v1.0.0/` 这类 tag。

## 两种交付形态，按目标机选

**A. 目标机能直接跑命令、能出网**（绝大多数 Linux 机器）：一条命令，几 KB 的脚本，二进制现拉。

```sh
curl -fsSL https://raw.githubusercontent.com/tonsr/doubao-cli-rust/HEAD/skills/rt-poc-installer/install.sh \
  | sh -s -- --ck ./ck.txt --apiq ./apiq.txt --name rt-poc-xxx
```

**B. 目标机出不了网 / 跨网段 / 是 Android 盒子**：先生成自包含单文件（凭证和两个架构的二进制全内嵌，约 2.9MB），再把文件交给用户，目标机本地跑。

```sh
python3 gen-install.py --ck ./ck.txt --apiq ./apiq.txt --out install.sh
# 交付：sh install.sh  /  --name xxx  /  --dev-id <已有id>  /  --uninstall
```

同网段想给 wget 命令也行：

```sh
# 生成方（任一装了 python3 的机器）
python3 -m http.server 8000 --directory .
# 目标机
wget -O- http://<生成方IP>:8000/install.sh | sh
```

## 凭证从哪来

`ck`（账号 cookie 串）和 `apiq`（apiq 模板）来自**你自己的豆包账号**，两条路：

1. **你已经有机器在跑 rt-poc**：直接复用它的 `<安装目录>/devlink/ck.txt` 和 `apiq.txt`，零成本。
2. **没有**：用你的账号登录一次官方 CLI（`doubao login`，扫一次码），从登录态里取出 ck/apiq；或者用你手头已有的提取工具。这一步没有万能脚本，按你机器的实际情况走。

凭证等同账号，别外传、别放公开位置。

## 流程（agent 怎么走）

1. **只问一句**：「目标机是什么系统（Linux/Android）、什么架构？」拿不到就先看当前环境。不清楚再问，不要靠反复切环境试探。
2. **不要切环境**。生成脚本、起下载服务、推文件都在当前环境就地做；这台机器做不了的事（比如没有 python3）才换，换一次就够。
3. **有现成凭证就别扫码**：拿 `devlink/ck.txt` 先跑一轮，`report_device code 0` 说明可用，直接省掉登录。
4. 按上面的 A/B 形态给出一条能复制粘贴的命令。
5. 目标机看到 `[OK] 上线成功 device_id=... name=...` 即成功，再用 `rt-poc devices` 核对 `online=Y`。

## 硬约束（都是踩过的坑）

1. **device_id 不需要预注册。** 带有效 ck 启动，`report_device` 返回 `code 0`，服务端就把该 id 登记进账号设备表。全新机器让脚本自己生成 16 位 id 即可。
2. **`410 invalid device id` 的真实含义是"这一轮没拿到有效 ws_access_key"**，九成是 ck 没读到或过期，不是 id 无效。先查 ck 长度和 `report_device` 返回码。
3. **启动必须显式 `RT_DEVLINK=1 RT_HOME=<安装目录>`**，否则身份目录会落到别的地方，改错文件白折腾。
4. **Linux 默认装 `/opt/rt-poc`，Android 装 `/data/local/tmp/rtpoc`**。Android 不要用 `/data/local/tmp/rt-poc`，那里常已有同名文件，`mkdir` 会报 `Not a directory`。
5. **二进制按 OS+架构分开**：Android 的 interpreter 是 `/system/bin/linker`，Linux aarch64 的不能混用。
6. **同目录多实例会互抢写 `dev.txt`，必须单实例**。Android 的 `ps -ef` 会把进程名截断成 `rt-poc`，grep 完整路径匹配不到——要遍历 `/proc/<pid>/exe` 做 readlink 比对，二进制被覆盖后还会带 ` (deleted)` 后缀，用前缀匹配。
7. **ck 会过期**，报 `710012001 登录已过期`，这时只能重新登录换一份 ck/apiq 再装，换 id 没用。

## 回复风格（硬性）

- 一步一句，最多两行。不复述原理、不列限制清单、不报内部步骤。
- 只在需要用户动手（扫码/提供凭证）或出错时开口。
- 出错就贴关键那一两行 + 一句结论，总共不超过 5 行。
- 禁止"我将会/接下来我将/让我先"。禁止结尾反问"需要我继续吗"。
- 交付只给能直接复制的东西：一条命令，或一个文件。

## 验收与卸载

```sh
RT_DEVLINK=1 RT_HOME=<安装目录> ./rt-poc devices      # 看设备表
sh install.sh --uninstall                            # 停服务并删除安装目录
```