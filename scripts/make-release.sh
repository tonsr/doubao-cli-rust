#!/usr/bin/env bash
# 手工发版：把本地已构建好的二进制挂到 GitHub Release。
# Actions 长期 queued 跑不动时用这条路径，一条命令搞定。
#
# 用法：
#   GITHUB_TOKEN=xxx bash scripts/make-release.sh v1.3.6
#   GITHUB_TOKEN=xxx GITHUB_REPO=tonsr/doubao-cli-rust bash scripts/make-release.sh v1.3.6
#
# token 权限（fine-grained）：Repository access = tonsr/doubao-cli-rust
#   Permissions -> Contents: Read and write（够建 release 和传资产）
# 经典 token 用 repo scope。
set -euo pipefail

REPO="${GITHUB_REPO:-tonsr/doubao-cli-rust}"
TAG="${1:-}"
API="https://api.github.com/repos/$REPO"
UP="https://uploads.github.com/repos/$REPO"

[ -n "$TAG" ] || { echo "usage: GITHUB_TOKEN=... $0 <tag>"; exit 1; }
[ -n "${GITHUB_TOKEN:-}" ] || { echo "缺少 GITHUB_TOKEN"; exit 1; }

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN_DIR="${BIN_DIR:-$ROOT/prebuilt}"
[ -d "$BIN_DIR" ] || { echo "找不到 $BIN_DIR"; exit 1; }

AUTH=(-H "Authorization: Bearer $GITHUB_TOKEN")
ACC=(-H "Accept: application/vnd.github+json" -H "X-GitHub-Api-Version: 2022-11-28")

say() { printf '\033[1m[release]\033[0m %s\n' "$*"; }

# 1. tag 必须已经在远端
say "检查远端 tag $TAG"
if ! git ls-remote --tags origin "refs/tags/$TAG" | grep -q "refs/tags/$TAG"; then
  echo "远端没有 tag $TAG，先推送：git push origin HEAD:refs/heads/main && git push origin $TAG"
  exit 2
fi

# 2. 收集产物
mapfile -t ASSETS < <(find "$BIN_DIR" -maxdepth 1 -type f -name 'rt-poc*' | sort)
[ "${#ASSETS[@]}" -gt 0 ] || { echo "$BIN_DIR 里没有 rt-poc* 产物"; exit 3; }

# 3. 组装 release body（带 sha256）
BODY_FILE="$(mktemp)"
{
  echo "rt-poc 设备执行器 — 单进程（devlink WS + 本地 HTTP API 8399）"
  echo
  echo "| 文件 | 平台 | 大小 | sha256 |"
  echo "|---|---|---|---|"
  for f in "${ASSETS[@]}"; do
    n="$(basename "$f")"
    case "$n" in
      *linux-aarch64) plat="Linux aarch64 (ARM64)" ;;
      *android-armv7) plat="Android armv7 (armeabi-v7a)" ;;
      *linux-x86_64)  plat="Linux x86_64" ;;
      *android-arm64) plat="Android arm64" ;;
      *) plat="" ;;
    esac
    echo "| \`$n\` | $plat | $(stat -c%s "$f") | \`$(sha256sum "$f" | cut -d' ' -f1)\` |"
  done
  echo
  echo "安装（手动三条）："
  echo
  echo '```'
  echo "curl -L -o rt-poc <本页对应平台的资产链接>"
  echo "chmod +x rt-poc && RT_HOME=/opt/rt-poc ./rt-poc --install   # 有 ck 直接自举，没有才出二维码"
  echo "RT_HOME=/opt/rt-poc RT_DEVLINK=1 RT_LISTEN=127.0.0.1:8399 ./rt-poc"
  echo '```'
  echo
  echo "或直接下载对应二进制：无 ck 时跑 \`./rt-poc-sign --install\` 会在终端打印登录二维码。"
} > "$BODY_FILE"

# 4. 建或复用 release
say "查询 release $TAG"
RESP="$(curl -sS -w '\n%{http_code}' "${AUTH[@]}" "${ACC[@]}" "$API/releases/tags/$TAG")"
CODE="$(printf '%s' "$RESP" | tail -n1)"
JSON="$(printf '%s' "$RESP" | sed '$d')"

if [ "$CODE" = "200" ]; then
  RID="$(printf '%s' "$JSON" | python3 -c 'import sys,json;print(json.load(sys.stdin)["id"])')"
  say "release 已存在 id=$RID，只补资产"
else
  say "创建 release $TAG"
  CJ="$(mktemp)"
  python3 - "$TAG" "$BODY_FILE" > "$CJ" <<'PY'
import json,sys
tag,body=sys.argv[1],sys.argv[2]
print(json.dumps({"tag_name":tag,"name":tag,"body":open(body,encoding="utf-8").read(),"draft":False,"prerelease":False},ensure_ascii=False))
PY
  RESP="$(curl -sS -w '\n%{http_code}' -X POST "${AUTH[@]}" "${ACC[@]}" \
        -H 'Content-Type: application/json' --data-binary @"$CJ" "$API/releases")"
  CODE="$(printf '%s' "$RESP" | tail -n1)"
  JSON="$(printf '%s' "$RESP" | sed '$d')"
  [ "$CODE" = "201" ] || { echo "创建失败 HTTP $CODE"; echo "$JSON"; exit 4; }
  RID="$(printf '%s' "$JSON" | python3 -c 'import sys,json;print(json.load(sys.stdin)["id"])')"
  rm -f "$CJ"
  say "已创建 id=$RID"
fi

# 5. 上传资产（同名先删再传）
for f in "${ASSETS[@]}"; do
  n="$(basename "$f")"
  OLD="$(curl -sS "${AUTH[@]}" "${ACC[@]}" "$API/releases/$RID/assets" \
        | python3 -c "import sys,json;print(' '.join(str(a['id']) for a in json.load(sys.stdin) if a['name']=='$n'))" 2>/dev/null || true)"
  for id in $OLD; do
    say "删除旧资产 $n (id=$id)"
    curl -sS -X DELETE "${AUTH[@]}" "${ACC[@]}" "$API/releases/assets/$id" > /dev/null || true
  done
  say "上传 $n ($(stat -c%s "$f") B)"
  RESP="$(curl -sS -w '\n%{http_code}' -X POST "${AUTH[@]}" "${ACC[@]}" \
        -H 'Content-Type: application/octet-stream' --data-binary @"$f" \
        "$UP/releases/$RID/assets?name=$n")"
  CODE="$(printf '%s' "$RESP" | tail -n1)"
  if [ "$CODE" = "201" ]; then
    say "OK $n"
  else
    echo "上传失败 HTTP $CODE"
    printf '%s' "$RESP" | sed '$d'
    exit 5
  fi
done

rm -f "$BODY_FILE"
say "完成：https://github.com/$REPO/releases/tag/$TAG"
