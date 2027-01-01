#!/bin/sh
# Rust 版と Python 版の突き合わせを、コンテナで動かす（先に cargo build --release）。イメージ hdt-fast-test（tests/Dockerfile）は onnxruntime・openvino・av・cv2・scipy・pyyaml 入り
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
: "${VIDEO:?試験に使う人の動画のパスを VIDEO に指定してください}"
docker run --rm -u "$(id -u):$(id -g)" -e HOME=/tmp -v "$root":/r:ro -v "$VIDEO":/video.mp4:ro hdt-fast-test sh -c '
  mkdir -p /tmp/ov /tmp/m/yolox
  for f in /usr/local/lib/python3.12/site-packages/openvino/libs/*.so*; do ln -s "$f" /tmp/ov/; b=$(basename "$f"); ln -sf "$f" "/tmp/ov/${b%%.so*}.so"; done
  cp /r/models/yolox/yolox_tiny.416.onnx /tmp/m/yolox/
  python -c "
import onnx
m=onnx.load(\"/tmp/m/yolox/yolox_tiny.416.onnx\")
for i,d in zip((2,3),(\"h\",\"w\")): m.graph.input[0].type.tensor_type.shape.dim[i].dim_param=d
m.graph.output[0].type.tensor_type.shape.dim[1].dim_param=\"n\"
del m.graph.value_info[:]
onnx.save(m,\"/tmp/m/yolox/yolox_tiny.416.dyn.onnx\")"
  BACKEND=ort LD_LIBRARY_PATH=/tmp/ov python -u -B /r/worker/tests/parity.py /r/worker/target/release/parity /r /tmp/m /video.mp4
'
