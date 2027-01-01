"""Rust 版と Python 版の突き合わせ。引数：parity の実行ファイル リポジトリ モデルのフォルダ 動画
  1. 追跡と判定：同じ検出の列（乱数の場面 と 実際の動画）を流して、通過の記録が同じか
  2. 復号と検出：送信ページと同じ H.264 の本文を渡して、枠が同じか
"""
import base64, json, os, random, subprocess, sys, time
from fractions import Fraction

BIN, ROOT, MODELS, VIDEO = sys.argv[1:5]
sys.path[:0] = [ROOT + "/worker-python"]
import yaml
from aggregator.judges import make_judge
from aggregator.head_tracker import HeadTracker
from aggregator.simple_tracker import SimpleTracker

PROD = '{"tracker":{"mode":"head"},"judge":{"type":"track","edge":0.97}}'
OLD = '{"tracker":{"lost_seconds":2.4,"near_lost_seconds":0.5},"judge":{"type":"vote","edge":0.97}}'
MATRIX = ROOT + "/config/matrix.yaml"
LINES = [{"id": "l1", "name": "線1", "line": [[0.5555, 0.5068], [0.1397, 1]]}, {"id": "l2", "name": "線2", "line": [[0.6522, 0.4482], [0.5873, 0.5377]]}]

def python_judge(scene):
    agg = yaml.safe_load(open(MATRIX))["aggregator"]
    for section, values in json.loads(scene["override"] or "{}").items():
        agg[section] = {**agg.get(section, {}), **values}
    w, h = scene["w"], scene["h"]
    if agg["tracker"].get("mode") == "head":
        tracker = HeadTracker(scene["lines"], (w, h), **agg.get("head", {}))
    else:
        tracker = SimpleTracker(**agg["tracker"], lines=scene["lines"], frame_size=(w, h))
    judge = make_judge(scene["lines"], w, h, agg, None, None)
    out, last = [], 0
    for ts, dets in scene["frames"]:
        if ts <= last: continue
        tracks = tracker.update([d[0] for d in dets], [d[1] for d in dets], ts / 1000.0)
        for e in judge.update(ts / 1000.0, tracks):
            out.append([ts, e[1], int(e[2]), e[5]])
        last = ts
    return out

def random_scene(seed):
    r = random.Random(seed)
    w, h = r.choice([(640, 360), (360, 640), (640, 480)])
    lines = []
    for i in range(r.randint(1, 3)):
        cx, cy = r.uniform(.2, .8), r.uniform(.3, .8)
        dx, dy = r.uniform(-.35, .35), r.uniform(-.25, .25)
        lines.append({"id": f"l{i+1}", "name": f"線{i+1}", "line": [[round(cx - dx, 4), round(cy - dy, 4)], [round(cx + dx, 4), round(cy + dy, 4)]]})
    people = []
    for _ in range(r.randint(3, 14)):
        start = r.randint(0, 250)
        people.append(dict(start=start, end=start + r.randint(2, 90), x=r.uniform(0, w), y=r.uniform(h * .2, h * 1.05),
                           vx=r.uniform(-14, 14), vy=r.uniform(-10, 10), height=r.uniform(h * .12, h * .6)))
    frames, ts = [], 1_800_000_000_000
    for k in range(300):
        ts += 200 if r.random() > .03 else r.choice([400, 1000, 3000])
        dets = []
        for p in people:
            if not p["start"] <= k < p["end"]: continue
            if r.random() < .03: p["vx"], p["vy"] = r.uniform(-14, 14), r.uniform(-10, 10)
            p["x"] += p["vx"] + r.gauss(0, 2); p["y"] += p["vy"] + r.gauss(0, 2)
            if r.random() < .08: continue
            bh = p["height"] * (r.uniform(.4, .75) if r.random() < .08 else r.uniform(.95, 1.05))
            top = p["y"] - p["height"]
            dets.append([[round(p["x"] - bh * .2, 1), round(top, 1), round(p["x"] + bh * .2, 1), round(top + bh, 1)], round(r.uniform(.15, .95), 3)])
        r.shuffle(dets)
        frames.append([ts, dets])
    override = r.choice([PROD, PROD, PROD, OLD, OLD, "", '{"judge":{"type":"track"}}', '{"tracker":{"predict":true,"size_ratio":1.6},"judge":{"type":"vote"}}'])
    return {"override": override, "lines": lines, "w": w, "h": h, "frames": frames}

def compare_judge(scenes, label):
    res = subprocess.run([BIN, "judge", MATRIX], input="".join(json.dumps(s, ensure_ascii=False) + "\n" for s in scenes), capture_output=True, text=True, check=True)
    got = [json.loads(x) for x in res.stdout.splitlines()]
    want = [python_judge(s) for s in scenes]
    bad = [i for i in range(len(scenes)) if got[i] != want[i]]
    print(f"{label}: {len(scenes)} 場面、通過 {sum(map(len, want))} 件、食い違う場面 {len(bad)}", flush=True)
    for i in bad[:2]:
        a, b = want[i], got[i]
        d = next((j for j in range(max(len(a), len(b))) if j >= len(a) or j >= len(b) or a[j] != b[j]), 0)
        print("  場面", i, scenes[i]["override"], "Python", a[d:d + 3], "Rust", b[d:d + 3])

compare_judge([random_scene(i) for i in range(2000)], "乱数")

# ---- 復号と検出（送信ページと同じ H.264） ----
import av, cv2, numpy as np
os.environ.update(FRAMES_BUCKET="x", MODELS_DIR=MODELS, YOLOX_RECT="1", YOLOX_BACKEND=os.environ.get("BACKEND", "openvino"), ORT_THREADS="1")
from common.detector_yolox import YoloxOnnxDetector
import ec2_worker

def encode(fr):
    c = av.CodecContext.create("libx264", "w"); c.width, c.height, c.pix_fmt = fr[0].shape[1], fr[0].shape[0], "yuv420p"
    c.time_base = Fraction(1, 5); c.framerate = Fraction(5); c.bit_rate = 500_000; c.gop_size = 1000; c.max_b_frames = 0; c.thread_count = 1
    c.options = {"preset": "ultrafast", "profile": "baseline", "tune": "zerolatency", "maxrate": "500k", "bufsize": "500k"}
    out = b""
    for k, x in enumerate(fr):
        v = av.VideoFrame.from_ndarray(x, format="bgr24"); v.pts = k
        for p in c.encode(v): out += bytes(p)
    for p in c.encode(None): out += bytes(p)
    return base64.b64encode(out).decode()

cap = cv2.VideoCapture(VIDEO); step = max(1, round(cap.get(cv2.CAP_PROP_FPS) / 5)); frames = []; i = 0
while True:
    ok, f = cap.read()
    if not ok: break
    if i % step == 0: frames.append(cv2.resize(f, (640, 360), interpolation=cv2.INTER_AREA))
    i += 1
files, bodies = [], []
for a in range(0, len(frames), 25):
    part = frames[a:a + 25]
    body = {"ts_ms": [1_800_000_000_000 + (a + k) * 200 for k in range(len(part))], "h264": encode(part)}
    path = f"/tmp/chunk{a:04d}.json"; open(path, "w").write(json.dumps(body)); files.append(path); bodies.append(body)
det = YoloxOnnxDetector("yolox_tiny_416", 0.1); cv2.setNumThreads(1)
py, py_decode, py_total = [], 0.0, 0.0
for body in bodies:
    t = time.time(); decoded = ec2_worker.decode(body); py_decode += time.time() - t
    for _, img in decoded:
        boxes, scores = det.detect(img)
        py.append([[*(round(float(v), 1) for v in b), round(float(s), 3)] for b, s in zip(boxes, scores)])
    py_total += time.time() - t
res = subprocess.run([BIN, "detect", MODELS + "/yolox/yolox_tiny.416.dyn.onnx", *files], capture_output=True, text=True)
if res.returncode: sys.exit("Rust の検出に失敗: " + res.stderr[-800:])
out = [json.loads(x) for x in res.stdout.splitlines() if x.startswith("{")]
rs = [d for o in out for d in o["dets"]]
print(f"枚数 Python {len(py)} Rust {len(rs)}")
print(f"復号 Python {len(py)/py_decode:.0f} 枚/秒・Rust {len(rs)/sum(o['decode'] for o in out):.0f} 枚/秒、復号+検出 Python {len(py)/py_total:.1f}・Rust {len(rs)/sum(o['total'] for o in out):.1f} 枚/秒")

def iou(x, y):
    w = max(0, min(x[2], y[2]) - max(x[0], y[0])); h = max(0, min(x[3], y[3]) - max(x[1], y[1])); n = w * h
    return n / ((x[2]-x[0])*(x[3]-x[1]) + (y[2]-y[0])*(y[3]-y[1]) - n + 1e-9)
for th in (0.25, 0.35):
    hit = na = nb = 0
    for a, b in zip(py, rs):
        a = [x for x in a if x[4] >= th]; left = [x for x in b if x[4] >= th]; na += len(a); nb += len(left)
        for x in a:
            m = max(left, key=lambda y: iou(x, y), default=None)
            if m and iou(x, m) > 0.9: left.remove(m); hit += 1
    print(f"スコア {th} 以上：Python {na} 個・Rust {nb} 個、ほぼ同じ位置（重なり 0.9 超） {hit} 個")

def scene(dets):
    return {"override": PROD, "lines": LINES, "w": 640, "h": 360, "frames": [[1_800_000_000_000 + k * 200, [[d[:4], d[4]] for d in f]] for k, f in enumerate(dets)]}
compare_judge([scene(py), scene(rs)], "実際の動画")
for name, d in (("Python の検出", py), ("Rust の検出", rs)):
    e = python_judge(scene(d)); print(name, "IN", sum(x[1] == "in" for x in e), "OUT", sum(x[1] == "out" for x in e))
