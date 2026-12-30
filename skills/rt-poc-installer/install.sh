#!/bin/sh
# ============================================================
# rt-poc 通用安装器（通用版）
#   - 二进制从 GitHub raw 下载，不内嵌、不占体积
#   - 账号凭证由你提供：--ck <文件> --apiq <文件>（或用 - 走 stdin）
#   - 一条命令：curl -fsSL <本文件URL> | sh -s -- --ck ck.txt --apiq apiq.txt
# 用法:
#   sh install.sh --ck ck.txt --apiq apiq.txt [--name 设备名] [--dev-id 16位ID]
#   sh install.sh --uninstall
# 说明: 凭证等同账号，别外传；本脚本不含任何账号信息
# ============================================================
set -u
RAW=${RT_RAW:-https://raw.githubusercontent.com/tonsr/doubao-cli-rust/HEAD/skills/rt-poc-installer}
RAW_BIN="$RAW/bin"
CKF=""; APQF=""; DEV_ID=""; DEVNAME=""; UNINSTALL=0; TOUT=40
while [ $# -gt 0 ]; do
  case "$1" in
    --ck) CKF="$2"; shift 2;;
    --apiq) APQF="$2"; shift 2;;
    --dev-id) DEV_ID="$2"; shift 2;;
    --name) DEVNAME="$2"; shift 2;;
    --timeout) TOUT="$2"; shift 2;;
    --uninstall) UNINSTALL=1; shift;;
    --raw) RAW="$2"; RAW_BIN="$RAW/bin"; shift 2;;
    -h|--help) sed -n '2,17p' "$0"; exit 0;;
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
    armv7*|armv8l|arm) BIN=rt-poc-android-armv7;;
    *) echo "[x] Android $M 暂无二进制"; exit 1;;
  esac
else
  case "$M" in
    aarch64|arm64) BIN=rt-poc-linux-aarch64;;
    x86_64|amd64) BIN=rt-poc-linux-x86_64;;
    *) echo "[x] 暂不支持 $M"; exit 1;;
  esac
fi

stop_all() {
  for p in /proc/[0-9]*; do
    pid=${p#/proc/}
    ex=$(readlink "$p/exe" 2>/dev/null) || continue
    case "$ex" in
      "$ROOT/rt-poc"|"$ROOT/rt-poc (deleted)") kill -9 "$pid" 2>/dev/null;;
    esac
  done
  [ "$IS_ANDROID" = 0 ] && command -v systemctl >/dev/null 2>&1 && systemctl stop rt-poc 2>/dev/null
  sleep 1
}

if [ "$UNINSTALL" = 1 ]; then
  echo "[1/2] 停止并移除"
  stop_all
  if [ "$IS_ANDROID" = 0 ] && command -v systemctl >/dev/null 2>&1; then
    systemctl disable rt-poc 2>/dev/null; rm -f /etc/systemd/system/rt-poc.service; systemctl daemon-reload
  fi
  rm -rf "$ROOT"
  echo "[OK] 已卸载（身份目录一并删除）"
  exit 0
fi

[ -n "$CKF" ] || { echo "[x] 缺少 --ck（账号 cookie 文件）"; exit 2; }
[ -n "$APQF" ] || { echo "[x] 缺少 --apiq（账号 apiq 文件）"; exit 2; }
mkdir -p "$ROOT" "$DL"

echo "[1/5] 取凭证"
tmpd=$(mktemp -d); trap 'rm -rf "$tmpd"' EXIT
if [ "$CKF" = "-" ]; then cat > "$tmpd/ck.txt"; else cp "$CKF" "$tmpd/ck.txt"; fi
if [ "$APQF" = "-" ]; then cat > "$tmpd/apiq.txt"; else cp "$APQF" "$tmpd/apiq.txt"; fi
[ -s "$tmpd/ck.txt" ] || { echo "[x] ck 为空"; exit 1; }
[ -s "$tmpd/apiq.txt" ] || { echo "[x] apiq 为空"; exit 1; }

echo "[2/5] 下载二进制 $BIN"
LOCAL_BIN="$(dirname "$0")/bin/$BIN"
if [ -f "$LOCAL_BIN" ]; then
  cp "$LOCAL_BIN" "$tmpd/rt-poc"
else
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --retry 3 --max-time 180 "$RAW_BIN/$BIN" -o "$tmpd/rt-poc" || { echo "[x] 下载失败: $RAW_BIN/$BIN"; exit 1; }
  else
    wget -q -T 180 -O "$tmpd/rt-poc" "$RAW_BIN/$BIN" || { echo "[x] 下载失败: $RAW_BIN/$BIN"; exit 1; }
  fi
fi
chmod +x "$tmpd/rt-poc"

echo "[3/5] 写身份"
cp "$tmpd/ck.txt" "$DL/ck.txt"
cp "$tmpd/apiq.txt" "$DL/apiq.txt"
if [ -z "$DEV_ID" ]; then
  if [ -s "$DL/dev.txt" ]; then
    DEV_ID=$(cat "$DL/dev.txt")
  else
    DEV_ID=$(od -An -N8 -tu8 /dev/urandom | tr -d ' ')
    DEV_ID=$(printf '%016d' $((DEV_ID % 9000000000000000 + 1000000000000000)) 2>/dev/null || echo "")
    [ -n "$DEV_ID" ] || DEV_ID=$(date +%s%N | tail -c 17)
  fi
fi
printf '%s' "$DEV_ID" > "$DL/dev.txt"
[ -n "$DEVNAME" ] || DEVNAME="rt-poc-$(hostname 2>/dev/null || echo dev)"
printf '%s' "$DEVNAME" > "$DL/devname.txt"
echo "[i] device_id=$DEV_ID name=$DEVNAME"

echo "[4/5] 安装并启动"
stop_all
cp "$tmpd/rt-poc" "$ROOT/rt-poc.new" && chmod 755 "$ROOT/rt-poc.new" && mv -f "$ROOT/rt-poc.new" "$ROOT/rt-poc"
LOG="$ROOT/rt-poc.log"; : > "$LOG"
if [ "$IS_ANDROID" = 1 ]; then
  cd "$ROOT"
  RT_DEVLINK=1 RT_HOME="$ROOT" nohup "$ROOT/rt-poc" > "$LOG" 2>&1 &
else
  if command -v systemctl >/dev/null 2>&1; then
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
StandardOutput=append:$LOG
StandardError=append:$LOG
Restart=always
RestartSec=5
[Install]
WantedBy=multi-user.target
UNIT
    systemctl daemon-reload; systemctl enable rt-poc >/dev/null 2>&1; systemctl restart rt-poc
  else
    RT_DEVLINK=1 RT_HOME="$ROOT" nohup "$ROOT/rt-poc" > "$LOG" 2>&1 &
  fi
fi

echo "[5/5] 等待上线（最多 ${TOUT}s）"
i=0; OK=0
while [ $i -lt $TOUT ]; do
  if grep -q 'WS 已连接' "$LOG" 2>/dev/null; then OK=1; break; fi
  if grep -q '710012001' "$LOG" 2>/dev/null; then
    echo "[x] 凭证已过期(710012001)，需用该账号重新登录后换一份 ck/apiq"
    break
  fi
  i=$((i+1)); sleep 1
done
echo "---- 启动日志 ----"; head -8 "$LOG" 2>/dev/null; echo "------------------"
if [ "$OK" = 1 ]; then
  echo "[OK] 上线成功 device_id=$(cat "$DL/dev.txt") name=$(cat "$DL/devname.txt")"
  exit 0
fi
echo "[!!] ${TOUT}s 内没等到「WS 已连接」，完整日志: $LOG"
tail -20 "$LOG" 2>/dev/null
exit 1