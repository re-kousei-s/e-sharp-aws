"""YOLOX（ONNX、CPU の onnxruntime）で、人だけを検出する。ライセンスは Apache-2.0（YOLOv8 は AGPL-3.0 のため、使わない）。

軽量の EfficientDet-Lite0 は、人が大量にいて重なる場面で、半数以上を見落とした（広場の動画で、基準の 41% しか見つけられなかった）。
YOLOX-tiny（入力 416）は、同じ CPU 2 コアで、67% を見つけた（1 枚 約 0.15 秒。Lite0 は 約 0.16 秒）。
YOLOX-s（入力 640）なら 77%（約 0.58 秒）。

モデルは、公式の ONNX（Megvii-BaseDetection/YOLOX の releases）を、MODELS_DIR/yolox/ に置く。
名前：yolox_tiny_416 → yolox/yolox_tiny.416.onnx（s なら yolox_s_640。数字は、入力の大きさ。tiny は 416 固定）

高速化の 2 つは、環境変数で選ぶ（どちらも指定しなければ、これまでと同じ）：
  YOLOX_RECT=1            入力を正方形にせず、映像の形（32 の倍数）にする。余白の計算が減る。16:9 なら 416×256
  YOLOX_BACKEND=openvino  OpenVINO で動かす。新しい Xeon では、AVX-512 と AMX を使う
RECT は、入力の大きさを可変にした <名前>.dyn.onnx を使う。
"""

import os
from pathlib import Path

import cv2
import numpy as np

MODELS_DIR = Path(os.environ.get("MODELS_DIR", "/models"))


class YoloxOnnxDetector:
    def __init__(self, name, min_score, iou=0.5):
        size_name, imgsz = name.rsplit("_", 1)  # "yolox_tiny_416" → ("yolox_tiny", "416")
        self.rect = os.environ.get("YOLOX_RECT") == "1"
        self.backend = os.environ.get("YOLOX_BACKEND", "ort")
        path = MODELS_DIR / "yolox" / f"{size_name}.{imgsz}{'.dyn' if self.rect else ''}.onnx"
        if not path.exists():
            raise SystemExit(f"YOLOX のモデルがありません: {path}（公式の ONNX を置いてください）")
        self.imgsz, self.conf, self.iou = int(imgsz), min_score, iou
        self.threads = int(os.environ.get("ORT_THREADS", "2"))  # worker の CPU 数に合わせる
        self.grids = {}  # 入力の (高さ, 幅) ごとの (格子, 歩幅)
        if self.backend == "openvino":
            import openvino as ov

            self.core, self.path, self.compiled = ov.Core(), str(path), {}
        else:
            import onnxruntime as ort

            so = ort.SessionOptions()
            so.intra_op_num_threads = self.threads
            self.sess = ort.InferenceSession(str(path), so, providers=["CPUExecutionProvider"])
            self.input = self.sess.get_inputs()[0].name

    def _infer(self, x):
        if self.backend != "openvino":
            return self.sess.run(None, {self.input: x})[0][0]
        model = self.compiled.get(x.shape)
        if model is None:  # 形ごとに 1 回だけ組み立てる
            net = self.core.read_model(self.path)
            net.reshape(list(x.shape))
            model = self.compiled[x.shape] = self.core.compile_model(
                net, "CPU", {"PERFORMANCE_HINT": "LATENCY", "INFERENCE_NUM_THREADS": self.threads}).create_infer_request()
        return model.infer([x])[0][0]

    def _grid(self, height, width):
        """出力は、格子（8・16・32 ピクセルごと）の相対値。元の座標にするための格子と歩幅。"""
        found = self.grids.get((height, width))
        if found is None:
            grids, strides = [], []
            for s in (8, 16, 32):
                gx, gy = np.meshgrid(np.arange(width // s), np.arange(height // s))
                grids.append(np.stack([gx, gy], 2).reshape(-1, 2))
                strides.append(np.full((gx.size, 1), s))
            found = self.grids[(height, width)] = (np.concatenate(grids), np.concatenate(strides))
        return found

    def detect(self, image_bgr):
        """(枠 xyxy の配列, スコアの配列) を返す。枠は、元の画像の座標。"""
        h, w = image_bgr.shape[:2]
        r = self.imgsz / max(h, w)  # 長い辺を、入力の大きさに合わせて、余白を足す
        nh, nw = int(round(h * r)), int(round(w * r))
        height, width = ((nh + 31) // 32 * 32, (nw + 31) // 32 * 32) if self.rect else (self.imgsz, self.imgsz)
        canvas = np.full((height, width, 3), 114, np.uint8)
        canvas[:nh, :nw] = cv2.resize(image_bgr, (nw, nh))
        x = np.ascontiguousarray(canvas.transpose(2, 0, 1)[None], dtype=np.float32)  # BGR のまま、0〜255
        out = self._infer(x)  # (候補の数, 85)：x, y, 幅, 高さ, 物体らしさ, 80 クラス
        grid, stride = self._grid(height, width)
        scores = out[:, 4] * out[:, 5]  # 物体らしさ × 人（クラス 0）
        keep = scores >= self.conf
        if not keep.any():
            return np.zeros((0, 4), np.float32), np.zeros(0, np.float32)
        out, scores = out[keep], scores[keep]
        xy = (out[:, :2] + grid[keep]) * stride[keep]
        wh = np.exp(out[:, 2:4]) * stride[keep]
        boxes = np.concatenate([xy - wh / 2, xy + wh / 2], 1) / r
        idx = cv2.dnn.NMSBoxes([[float(b[0]), float(b[1]), float(b[2] - b[0]), float(b[3] - b[1])] for b in boxes],
                               scores.tolist(), self.conf, self.iou)
        idx = np.array(idx).reshape(-1)
        return boxes[idx].astype(np.float32), scores[idx].astype(np.float32)
