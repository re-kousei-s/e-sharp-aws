#!/bin/sh
# EC2 に置く一式（build/worker.tgz）を作る。先に worker/build.sh で hdt-worker を作っておく。docker がいる。
# 中身：hdt-worker・ov/（OpenVINO の共有ライブラリ）・models/（YOLOX-tiny）・matrix.yaml・hdt-worker.service
set -eu
cd "$(dirname "$0")/.."
test -x build/worker/hdt-worker || { echo "build/worker/hdt-worker がありません。先に task build:worker を実行してください"; exit 1; }
mkdir -p build/cache
docker run --rm -i -v "$PWD:/src:ro" -v "$PWD/build:/build" -e OWNER="$(id -u):$(id -g)" python:3.12-slim-bookworm sh -eu <<'SH'
cache=/build/cache
if [ ! -f $cache/openvino.ok ]; then
  pip -q --disable-pip-version-check download --no-deps --only-binary=:all: --dest $cache openvino==2026.5.1
  touch $cache/openvino.ok
fi
if [ ! -f $cache/yolox_tiny.416.dyn.onnx ]; then
  pip -q --disable-pip-version-check install --root-user-action=ignore onnx==1.19.1
  python - $cache <<'PY'
import sys, urllib.request
import onnx
m = onnx.load_from_string(urllib.request.urlopen("https://github.com/Megvii-BaseDetection/YOLOX/releases/download/0.1.1rc0/yolox_tiny.onnx", timeout=60).read())
# 画面を切り分けた 1 枚ずつの大きさが違うので、入力の大きさを決めうちにしない
for i, name in ((2, "h"), (3, "w")):
    m.graph.input[0].type.tensor_type.shape.dim[i].dim_param = name
m.graph.output[0].type.tensor_type.shape.dim[1].dim_param = "n"
del m.graph.value_info[:]
onnx.checker.check_model(m)
onnx.save(m, sys.argv[1] + "/yolox_tiny.416.dyn.onnx")
PY
fi
python - $cache <<'PY'
import glob, gzip, io, os, re, sys, tarfile, zipfile
cache = sys.argv[1]
wheel = zipfile.ZipFile(glob.glob(cache + "/openvino-*.whl")[0])
skip = re.compile(r"_(gpu|npu)_plugin|_(jax|gguf|paddle|pytorch|tensorflow|tensorflow_lite)_frontend")  # 使わないもの
files, links = {}, {}
for n in wheel.namelist():
    m = re.fullmatch(r"openvino/libs/([^/]+\.so[^/]*)", n)
    if m and not skip.search(n):
        files["ov/" + m[1]] = (wheel.read(n), 0o755)
        if (short := m[1][:m[1].index(".so") + 3]) != m[1]:
            links["ov/" + short] = m[1]   # Rust 側は、版の付かない名前で探す
read = lambda p: open(p, "rb").read()
files["hdt-worker"] = (read("/build/worker/hdt-worker"), 0o755)
files["hdt-worker.service"] = (read("/src/worker/hdt-worker.service"), 0o644)
files["matrix.yaml"] = (read("/src/config/matrix.yaml"), 0o644)
files["models/yolox/yolox_tiny.416.dyn.onnx"] = (read(cache + "/yolox_tiny.416.dyn.onnx"), 0o644)
# 時刻を固定して、中身が同じなら同じファイルにする（変わらなければ、EC2 の設定も変わらない）
with open("/build/worker.tgz", "wb") as out, gzip.GzipFile("", "wb", mtime=0, fileobj=out) as gz, tarfile.open(fileobj=gz, mode="w") as tar:
    for n in sorted(files):
        t = tarfile.TarInfo(n); t.size, t.mode = len(files[n][0]), files[n][1]
        tar.addfile(t, io.BytesIO(files[n][0]))
    for n in sorted(links):
        t = tarfile.TarInfo(n); t.type, t.linkname = tarfile.SYMTYPE, links[n]
        tar.addfile(t)
PY
chown -R "$OWNER" $cache /build/worker.tgz
SH
ls -l build/worker.tgz
