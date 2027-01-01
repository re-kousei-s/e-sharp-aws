#!/bin/sh
# Lambda に置く zip を作る。使い方：./build.sh 出力先のフォルダ  → admin.zip・scaler.zip・authorize.zip
set -eu
cd "$(dirname "$0")"
out=$(mkdir -p "$1" && cd "$1" && pwd)
for name in admin scaler authorize; do
  CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -trimpath -tags lambda.norpc -ldflags "-s -w" -o "$out/$name/bootstrap" "./cmd/$name"
  python3 - "$out/$name" <<'PY'
import sys, zipfile
d = sys.argv[1]
info = zipfile.ZipInfo("bootstrap")  # 時刻を固定して、中身が同じなら同じ zip にする
info.external_attr, info.compress_type = 0o755 << 16, zipfile.ZIP_DEFLATED
with zipfile.ZipFile(d + ".zip", "w") as z:
    z.writestr(info, open(d + "/bootstrap", "rb").read())
PY
done
ls -l "$out"/*.zip
