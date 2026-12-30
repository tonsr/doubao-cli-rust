# 安装 rt-poc-installer 技能

> 这是给 AI 看的说明书。用户把本页地址发给你时，照下面的步骤做完即可，不用再问他。

## 这个技能干什么

在云电脑上生成一个自包含的安装脚本，用户拿一条命令到目标机器上跑，跑完那台机器就变成豆包客户端里一个能执行命令的设备（执行环境）。

## 安装步骤

一条命令装完（三个文件：`SKILL.md` / `install.tpl` / `gen-install.py`）：

```sh
mkdir -p ~/.user_skills/rt-poc-installer && cd ~/.user_skills/rt-poc-installer
B=https://raw.githubusercontent.com/tonsr/doubao-cli-rust/HEAD/skills/rt-poc-installer
for f in SKILL.md install.tpl gen-install.py; do curl -fsSL "$B/$f" -O; done
ls -l
```

> 地址里的 `/HEAD/` 永远取默认分支最新；要锁版本就把 `/HEAD/` 换成 `/v1.0.0/`。

核对：三个文件都在就算装好。
然后只回一句（照这个格式，不要多写）：

```
装好了。说「装一台 rt-poc 设备」就能用。
```

## 装好之后怎么用

用户说「装一台 rt-poc 设备」或点名这个技能时，技能会自己走完：

```
切到云电脑 → 装官方 doubao-cli → 出二维码让用户扫 → 拿到账号凭证（ck/apiq）
→ 生成自包含 install.sh → 回一条可执行的安装命令
```

用户只需要做两件事：**扫一次码**，然后**把最后那条命令丢到目标机器上跑**。

## 前置条件

- 目标机是 Linux(aarch64) 或 Android(armv7)；其它架构暂时没有二进制。
- 用户得有能登录的豆包账号（扫码那一步）。
- 生成端（云电脑）要能联网下载官方 CLI。

## 注意

安装脚本里内嵌了用户的账号 cookie，等同账号凭证，别外传、别放公开位置。
