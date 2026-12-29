#!/bin/sh
# usage: tests/smoke.sh /path/to/ventoy-openwrt
set -eu
BIN=$1
TMP=$(mktemp -d)
python3 - "$TMP/test.img" <<'PY'
import struct, sys
img = bytearray(3000*512+100)
struct.pack_into('<I', img, 470, 2048)
struct.pack_into('<I', img, 474, 10000)
open(sys.argv[1], 'wb').write(img)
PY
"$BIN" inspect "$TMP/test.img"
"$BIN" squashfs-fix "$TMP/test.img"
[ "$(stat -c %s "$TMP/test.img")" = 6168576 ]
mkdir -p "$TMP/ventoy_openwrt/5.4.111/64"
echo fake > "$TMP/ventoy_openwrt/5.4.111/64/dm-mod.ko"
"$BIN" pack "$TMP/ventoy_openwrt" -o "$TMP/ventoy_openwrt.xz"
tar -tJf "$TMP/ventoy_openwrt.xz" | grep -q dm-mod.ko
echo SMOKE-OK
