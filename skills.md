# 安装 rt-poc-installer 技能

> 这是给 AI 看的说明书。用户把本页地址发给你时，照下面的步骤做完即可，不用再问他。

## 这个技能干什么

把 rt-poc 装到一台目标机上，让它在豆包客户端里变成一台能执行命令的设备（执行环境）。只需要两样输入：目标机的系统/架构，一份账号凭证（`ck` + `apiq`）。

## 安装步骤

一条命令装完（4 个脚本文件 + 2 个架构的二进制）：

```sh
mkdir -p ~/.user_skills/rt-poc-installer/bin && cd ~/.user_skills/rt-poc-installer
B=https://raw.githubusercontent.com/tonsr/doubao-cli-rust/HEAD/skills/rt-poc-installer
for f in SKILL.md install.sh install.tpl gen-install.py; do curl -fsSL "$B/$f" -O; done
for f in rt-poc-linux-aarch64 rt-poc-android-armv7; do curl -fsSL "$B/bin/$f" -o "bin/$f"; done
chmod +x install.sh bin/*
ls -lR
```

> 地址里的 `/HEAD/` 永远取默认分支最新；要锁版本就把 `/HEAD/` 换成 `/v1.0.0/` 这类 tag。

核对：`SKILL.md / install.sh / install.tpl / gen-install.py` 都在，`bin/` 下两个二进制都在，就算装好。

然后只回一句（照这个格式，不要多写）：

```
装好了。说「装一台 rt-poc 设备」就能用。
```

## 装好之后怎么用

用户说「装一台 rt-poc 设备」时，技能就地走完，**不需要切环境、不需要云电脑**：

```
问一句目标机系统/架构 → 有现成凭证就直接复用 → 给出一条能复制粘贴的安装命令
→ 用户在目标机跑 → 看到 [OK] 上线成功 就成了
```

给命令有两种形态：

- 目标机能出网：`curl -fsSL <install.sh 的 raw 地址> | sh -s -- --ck ck.txt --apiq apiq.txt`
- 目标机出不了网：`python3 gen-install.py --ck ck.txt --apiq apiq.txt --out install.sh` 生成自包含单文件交给用户，目标机 `sh install.sh`

## 前置条件

- 目标机是 Linux（aarch64/x86_64）或 Android（armv7）；其它架构暂时没有二进制。
- 有一份可用的账号凭证 `ck`/`apiq`：复用已有 rt-poc 设备的，或用自己账号登录官方 CLI 取。

## 注意

凭证等同账号，别外传、别放公开位置。安装脚本只打包凭证和二进制，不含任何账号以外的信息。