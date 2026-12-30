#!/bin/sh
# ================================================================
# rt-poc 一键安装器 · 自包含单文件
#   凭证已内嵌；目标机运行后自动登记进账号设备表并上线
# 用法:
#   sh install.sh                       全自动（自动选架构 + 生成 device_id）
#   sh install.sh --dev-id <16位数字>    复用/指定 device_id
#   sh install.sh --name rt-poc-xxx     指定设备名（默认 rt-poc-<hostname>）
#   sh install.sh --uninstall           停服务并移除（身份目录保留）
# 警告: 脚本内含账号 cookie，等同账号凭证，别外传
# ================================================================
set -u
CK_B64='__CK__'
APIQ_B64='__APIQ__'

DEV_ID=""; DEVNAME=""; UNINSTALL=0; TOUT=40
while [ $# -gt 0 ]; do
  case "$1" in
    --dev-id) DEV_ID="$2"; shift 2;;
    --name)   DEVNAME="$2"; shift 2;;
    --timeout) TOUT="$2"; shift 2;;
    --uninstall) UNINSTALL=1; shift;;
    -h|--help) sed -n '2,12p' "$0"; exit 0;;
    *) echo "未知参数: $1"; exit 2;;
  esac
done

if [ -x /system/bin/sh ] && [ -d /data/local/tmp ]; then
  IS_ANDROID=1; ROOT=/data/local/tmp/rtpoc
else
  IS_ANDROID=0; ROOT=${RT_POC_ROOT:-/opt/rt-poc}
fi
DL="$ROOT/devlink"
M=$(uname -m)

if [ "$IS_ANDROID" = 1 ]; then
  case "$M" in
    armv7*|armv8l|arm) ARCH=armv7;;
    aarch64|arm64) echo "[x] Android arm64 暂无对应二进制"; exit 1;;
    *) echo "[x] Android 架构不支持: $M"; exit 1;;
  esac
else
  case "$M" in
    aarch64|arm64) ARCH=aarch64;;
    *) echo "[x] 当前只带 aarch64(Linux)/armv7(Android) 二进制，本机是 $M"; exit 1;;
  esac
fi

if [ "$UNINSTALL" = 1 ]; then
  echo "[*] 停止 $ROOT"
  for pid in $(ls /proc 2>/dev/null | grep -E '^[0-9]+$'); do
    [ "$pid" = "$$" ] && continue
    ex=$(readlink /proc/$pid/exe 2>/dev/null) || continue
    case "$ex" in *"$ROOT/rt-poc"*) kill -9 "$pid" 2>/dev/null;; esac
  done
  if [ "$IS_ANDROID" = 0 ]; then
    systemctl stop rt-poc 2>/dev/null
    systemctl disable rt-poc 2>/dev/null
    rm -f /etc/systemd/system/rt-poc.service
    systemctl daemon-reload
  fi
  echo "[i] 已停。身份目录仍保留: $DL （彻底清理: rm -rf $ROOT）"
  exit 0
fi

echo "[1/5] 环境: $([ "$IS_ANDROID" = 1 ] && echo Android || echo Linux)/$ARCH  安装目录: $ROOT"
mkdir -p "$DL"
if [ "$ARCH" = armv7 ]; then
  base64 -d > "$ROOT/rtpoc.bin" <<'B7' || { echo "[x] 二进制解码失败"; exit 1; }
__ARM7__
B7
else
  base64 -d > "$ROOT/rtpoc.bin" <<'B64' || { echo "[x] 二进制解码失败"; exit 1; }
__ARM64__
B64
fi
mv -f "$ROOT/rtpoc.bin" "$ROOT/rt-poc"
chmod 755 "$ROOT/rt-poc"

echo "[2/5] 写入账号凭证"
printf '%s' "$CK_B64" | base64 -d > "$DL/ck.txt" 2>/dev/null
printf '%s' "$APIQ_B64" | base64 -d > "$DL/apiq.txt" 2>/dev/null
rm -f "$DL/ak.txt"
if [ ! -s "$DL/ck.txt" ]; then echo "[x] ck 解码为空，脚本已损坏"; exit 1; fi
echo "      ck=$(wc -c < "$DL/ck.txt")B apiq=$(wc -c < "$DL/apiq.txt")B"

if [ -n "$DEV_ID" ]; then
  echo "$DEV_ID" > "$DL/dev.txt"; echo "      device_id=$DEV_ID（指定）"
elif [ -s "$DL/dev.txt" ]; then
  echo "      device_id=$(cat "$DL/dev.txt")（复用已有）"
else
  RAND=$(od -An -N8 -tu8 /dev/urandom 2>/dev/null | tr -d ' \n')
  ID=$(printf '%s' "$RAND" | cut -c1-16)
  case "$ID" in ''|*[!0-9]*) ID=$(date +%s)$(date +%S);; esac
  while [ ${#ID} -lt 16 ]; do ID="1$ID"; done
  ID=$(printf '%s' "$ID" | cut -c1-16)
  echo "$ID" > "$DL/dev.txt"
  echo "      device_id=$ID（新生成，首次 report_device 自动登记进账号）"
fi

if [ -n "$DEVNAME" ]; then
  echo "$DEVNAME" > "$DL/devname.txt"
elif [ ! -s "$DL/devname.txt" ]; then
  H=$(hostname 2>/dev/null | tr -cd 'A-Za-z0-9-' | cut -c1-16)
  [ -z "$H" ] && H=$(cat /proc/sys/kernel/hostname 2>/dev/null | tr -cd 'A-Za-z0-9-' | cut -c1-16)
  [ -z "$H" ] && H="node"
  echo "rt-poc-$H" > "$DL/devname.txt"
fi
[ -s "$DL/ua.txt" ] || echo "doubao-cli/2.42.1 (android; armv7)" > "$DL/ua.txt"
echo "      设备名=$(cat "$DL/devname.txt")  UA=$(cat "$DL/ua.txt")"

echo "[3/5] 单实例保护（按 /proc/<pid>/exe 精确匹配，躲开 Android ps 截断）"
for pid in $(ls /proc 2>/dev/null | grep -E '^[0-9]+$'); do
  [ "$pid" = "$$" ] && continue
  ex=$(readlink /proc/$pid/exe 2>/dev/null) || continue
  case "$ex" in
    *"$ROOT/rt-poc"*) kill -9 "$pid" 2>/dev/null;;
  esac
done
if [ "$IS_ANDROID" = 0 ]; then systemctl stop rt-poc 2>/dev/null; fi
sleep 1

echo "[4/5] 启动"
LOG="$ROOT/rt-poc.log"
: > "$LOG"
if [ "$IS_ANDROID" = 1 ]; then
  cd "$ROOT"
  RT_DEVLINK=1 RT_HOME="$ROOT" nohup "$ROOT/rt-poc" > "$LOG" 2>&1 &
else
  cat > /etc/systemd/system/rt-poc.service <<UNIT
[Unit]
Description=rt-poc doubao executor
After=network-online.target
[Service]
Type=simple
Environment=RT_DEVLINK=1
Environment=RT_HOME=$ROOT
WorkingDirectory=$ROOT
ExecStart=$ROOT/rt-poc
StandardOutput=append:$ROOT/rt-poc.log
StandardError=append:$ROOT/rt-poc.log
Restart=always
RestartSec=5
[Install]
WantedBy=multi-user.target
UNIT
  systemctl daemon-reload
  systemctl enable rt-poc >/dev/null 2>&1
  systemctl restart rt-poc
fi

echo "[5/5] 等待上线（最多 ${TOUT}s）"
i=0; OK=0
while [ $i -lt $TOUT ]; do
  if grep -q 'WS 已连接' "$LOG" 2>/dev/null; then OK=1; break; fi
  if grep -q '710012001' "$LOG" 2>/dev/null; then
    echo "[x] ck 已过期(710012001)，需要在能跑官方 CLI 的机器重新登录刷新 cookie"
    break
  fi
  i=$((i+1)); sleep 1
done

echo "---- 启动日志 ----"
head -8 "$LOG" 2>/dev/null
echo "------------------"
if [ "$OK" = 1 ]; then
  echo "[OK] 上线成功 device_id=$(cat "$DL/dev.txt") name=$(cat "$DL/devname.txt")"
  exit 0
else
  echo "[!!] ${TOUT}s 内没等到「WS 已连接」，完整日志: $LOG"
  tail -20 "$LOG" 2>/dev/null
  exit 1
fi
