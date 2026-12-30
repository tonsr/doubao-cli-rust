#!/bin/sh
# 一次性把 quickjs 2025-04-26 + C 垫片编成静态库，之后 Rust 侧只增量编自己的代码
set -e
CC="${CC:-cc}"
AR="${AR:-ar}"
cd "$(dirname "$0")"

mkdir -p qjs-prebuilt
rm -f ./*.o

"$CC" -O3 -DNDEBUG -D_GNU_SOURCE -fno-strict-aliasing \
   -DCONFIG_VERSION='"2025-04-26"' \
   -I qjs-src \
   -c qjs-src/quickjs.c qjs-src/cutils.c qjs-src/dtoa.c qjs-src/libregexp.c qjs-src/libunicode.c src/qs_shim.c src/qs_host.c

"$AR" rcs qjs-prebuilt/libqjs.a quickjs.o cutils.o dtoa.o libregexp.o libunicode.o qs_shim.o qs_host.o
rm -f ./*.o
echo "built qjs-prebuilt/libqjs.a ($(wc -c < qjs-prebuilt/libqjs.a) bytes)"
