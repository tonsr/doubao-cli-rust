# 部署

三种形态，按机器选：容器（最省事）、systemd（Linux 常驻）、Android 直接跑。

## 1. 容器（Docker / Podman）

目录结构：

```
.
├── docker-compose.yml
└── devlink/
    ├── dev.txt
    ├── apiq.txt
    ├── ck.txt
    ├── ua.txt（可选，默认按平台自动生成 UA，不再必填）
    └── devname.txt
```

```bash
docker compose up -d --build
docker logs -f rt-poc
```

`docker-compose.yml` 已经把 `./devlink` 只读挂到 `/data/devlink`、设了 `RT_DEVLINK=1` 和 `restart: unless-stopped`。
`ak.txt` 是运行时回写的，只读挂载会失败但不影响上线（启动时重新 `launch` 就是了）。

企业网关出网的环境，把根证书挂进去再设变量：

```yaml
    volumes:
      - /etc/ssl/certs/ca-certificates.crt:/etc/ssl/certs/ca-certificates.crt:ro
    environment:
      - RT_CA_FILE=/etc/ssl/certs/ca-certificates.crt
```

Podman 一样：`podman build -t rt-poc . && podman run -d --name rt-poc -e RT_DEVLINK=1 -v $PWD/devlink:/data/devlink:ro --restart=always rt-poc`。

## 2. systemd（Linux 宿主常驻）

`/etc/systemd/system/rt-poc.service`：

```ini
[Unit]
Description=rt-poc doubao device executor
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
Environment=RT_HOME=/root
Environment=RT_DEVLINK=1
ExecStart=/root/rt-poc-bin
Restart=always
RestartSec=5
LimitNOFILE=65535

[Install]
WantedBy=multi-user.target
```

```bash
systemctl daemon-reload && systemctl enable --now rt-poc
journalctl -u rt-poc -f
```

升级二进制：停服务 → 覆盖 `/root/rt-poc-bin` → `systemctl start`。**别在原文件上覆盖后不重启**，
`ETXTBSY` 也会让进程跑的是老 inode。

## 3. Android（无 root 也可）

```bash
adb push rt-poc /data/local/tmp/rt-poc4
adb shell "chmod 755 /data/local/tmp/rt-poc4"
adb shell "mkdir -p /data/local/tmp/devlink"
adb push dev.txt apiq.txt ck.txt ua.txt（可选，默认按平台自动生成 UA，不再必填） devname.txt /data/local/tmp/devlink/
adb shell "cd /data/local/tmp && RT_HOME=/data/local/tmp RT_DEVLINK=1 nohup ./rt-poc4 > /data/local/tmp/rt.log 2>&1 &"
```

开机自启脚本 `start53.sh`（Android 9 上可靠的做法是先杀旧进程再起）：

```sh
#!/system/bin/sh
pkill -f rt-poc4
sleep 1
export RT_HOME=/data/local/tmp
export RT_DEVLINK=1
cd /data/local/tmp
nohup ./rt-poc4 >> /data/local/tmp/rt.log 2>&1 &
```

Android 上注意两点：
- `RT_HOME` 默认是 `/data/local/tmp`（不可写时 `/sdcard` 也不一定行，优先前者）。
- `EAGAIN` 的错误文案是 bionic 的 `Try again`，代码里已经按这个匹配，改错误处理时别只匹配 POSIX 文案。

## 多设备 / 多实例

| 场景 | 做法 |
|---|---|
| 一台机器跑一台设备 | 一个 `<RT_HOME>/devlink/`，跑一个 rt-poc |
| 一台机器跑多台设备 | 多个 `RT_HOME`（如 `/srv/dev1`、`/srv/dev2`），每份独立 `device_id` + `apiq.txt` + `devname.txt`，`ck.txt` 可以共用 |
| 同一 device_id | **只能有一个进程**。两个进程会让服务端 `online_1/online_0` 每 3 秒翻转，客户端里看着像设备抽风 |

## 观测

- 日志：`<RT_HOME>/devlink/devlink.log`（systemd 时同时进 journal）。
- 在线客观依据：`/alice/dispatch/all_devices_v2` 里的 `is_online`。
- 内存：linux 下 `rss_kb()` 会打日志；常驻约 4–5 MB。
- 设备表：`rt-poc devices`（只查一次，不建 WS），`--json` 出原始结构。
- 重启别太勤：WS 重连有抖动窗口，客户端会短暂识别不到设备。
