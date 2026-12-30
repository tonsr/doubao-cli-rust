#!/usr/bin/env python3
"""生成自包含 rt-poc 安装脚本（ck/apiq + 双架构二进制全部内嵌）。

二进制默认取本目录 bin/ 下的文件，不需要外部路径。
用法:
  python3 gen-install.py --ck ck.txt --apiq apiq.txt --out install.sh
  python3 gen-install.py --ck ck.txt --apiq apiq.txt --arm7 <路径> --arm64 <路径> --out install.sh
"""
import argparse, base64, os, sys

HERE = os.path.dirname(os.path.abspath(__file__))
DEFAULT = {'arm7': os.path.join(HERE, 'bin', 'rt-poc-android-armv7'),
           'arm64': os.path.join(HERE, 'bin', 'rt-poc-linux-aarch64')}

ap = argparse.ArgumentParser()
ap.add_argument('--ck', required=True, help='账号 cookie 文件')
ap.add_argument('--apiq', required=True, help='账号 apiq 文件')
ap.add_argument('--arm7', help='Android armv7 二进制（默认 bin/rt-poc-android-armv7）')
ap.add_argument('--arm64', help='Linux aarch64 二进制（默认 bin/rt-poc-linux-aarch64）')
ap.add_argument('--out', default='install.sh')
ap.add_argument('--template', default=None)
a = ap.parse_args()

arm7 = a.arm7 or DEFAULT['arm7']
arm64 = a.arm64 or DEFAULT['arm64']
for p in (arm7, arm64):
    if not os.path.exists(p):
        sys.exit('二进制不存在: %s（可放回 bin/ 或用 --arm7/--arm64 指定）' % p)

tpl_path = a.template or os.path.join(HERE, 'install.tpl')
if not os.path.exists(tpl_path):
    sys.exit('模板不存在: ' + tpl_path)


def b64(p):
    with open(p, 'rb') as f:
        return base64.b64encode(f.read()).decode()


tpl = open(tpl_path, encoding='utf-8').read()
for ph, val in (('__CK__', b64(a.ck)), ('__APIQ__', b64(a.apiq)),
                ('__ARM7__', b64(arm7)), ('__ARM64__', b64(arm64))):
    if ph not in tpl:
        sys.exit('模板缺少占位符: ' + ph)
    tpl = tpl.replace(ph, val)

with open(a.out, 'w', encoding='utf-8') as f:
    f.write(tpl)
os.chmod(a.out, 0o755)
print('generated %s (%.2f MB)' % (a.out, os.path.getsize(a.out) / 1048576.0))
print('  ck    %d B' % os.path.getsize(a.ck))
print('  apiq  %d B' % os.path.getsize(a.apiq))
print('  arm7  %d B' % os.path.getsize(arm7))
print('  arm64 %d B' % os.path.getsize(arm64))