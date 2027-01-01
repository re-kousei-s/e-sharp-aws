"""N 台ぶんの端末を同時に真似て、H.264（15 秒ずつ）を実時間で送り、判定まで届いた枚数と遅れを測る。引数：台数 動画の周回数 終わってから待つ秒数"""
import base64, json, os, sys, threading, time, urllib.request, urllib.error
import cv2, av
from fractions import Fraction

env = dict(l.strip().split("=", 1) for l in open("/env") if "=" in l)
ADMIN = env["HDT_ADMIN_URL"].rstrip("/")
LINES = [{"name": "線1", "line": [[0.5555, 0.5068], [0.1397, 1]]}, {"name": "線2", "line": [[0.6522, 0.4482], [0.5873, 0.5377]]}]

def call(url, method="GET", body=None, headers=None, raw=False):
    req = urllib.request.Request(url, method=method, data=body if raw else (None if body is None else json.dumps(body).encode()),
                                 headers={"content-type": "application/json", **(headers or {})})
    data = urllib.request.urlopen(req, timeout=20).read()
    return data if raw else json.loads(data)

def admin(path, method="GET", body=None):
    for i in range(5):   # 混んでいるときは、Lambda の同時実行の上限で断られることがある
        try:
            return call(ADMIN + path, method, body, {"x-admin-token": env["HDT_ADMIN_TOKEN"]})
        except urllib.error.HTTPError as e:
            if e.code not in (429, 502, 503) or i == 4: raise
            time.sleep(1 + i)

KBPS = 500
PRE = int(os.environ.get("PRE", "0"))
def encode(fr):
    c = av.CodecContext.create("libx264", "w"); c.width, c.height, c.pix_fmt = 640, 360, "yuv420p"
    c.time_base = Fraction(1, 5); c.framerate = Fraction(5); c.bit_rate = KBPS * 1000; c.gop_size = 1000; c.max_b_frames = 0; c.thread_count = 1
    c.options = {"preset": "ultrafast", "profile": "baseline", "tune": "zerolatency", "maxrate": f"{KBPS}k", "bufsize": f"{KBPS}k"}
    out = b""
    for k, x in enumerate(fr):
        v = av.VideoFrame.from_ndarray(x, format="bgr24"); v.pts = k
        for p in c.encode(v): out += bytes(p)
    for p in c.encode(None): out += bytes(p)
    return base64.b64encode(out).decode()

cap = cv2.VideoCapture(os.environ.get("VIDEO", "/video.mp4"))
step = max(1, round(cap.get(cv2.CAP_PROP_FPS) / 5))
raw, i = [], 0
while True:
    ok, f = cap.read()
    if not ok: break
    if i % step == 0: raw.append(cv2.resize(f, (640, 360), interpolation=cv2.INTER_AREA))
    i += 1
G = 75   # 送信ページと同じ 15 秒ぶん
groups = [(encode(raw[a:a + G]), len(raw[a:a + G])) for a in range(0, len(raw), G)]
frames = raw
print(f"frames={len(raw)} groups={len(groups)} avg_b64={sum(len(g[0]) for g in groups)/len(groups)/1000:.0f}KB", flush=True)

def poll(cam, stop, stats):   # 実際の送信ページと同じ、10 秒ごとの問い合わせ
    while not stop.is_set():
        try: call(ADMIN + "/device/poll?camera_id=" + cam, headers={"x-device-token": env["HDT_TOKEN"]})
        except Exception as e: stats["poll_err"] = stats.get("poll_err", 0) + 1
        stop.wait(10)

def send(cam, delay, loops, stats):
    time.sleep(delay)
    start = time.time(); n = 0
    for data, count in groups * loops:
        start_ms = int(start * 1000) + n * 200
        time.sleep(max(0, start + (n + count - 1) / 5 - time.time()))
        body = json.dumps({"ts_ms": [start_ms + k * 200 for k in range(count)], "h264": data}).encode()
        for attempt in range(4):
            t = time.time()
            try:
                call(os.environ.get("API") or env["HDT_API"], "POST", body, {"x-device-token": env["HDT_TOKEN"], "x-camera-id": cam, "x-batch-id": f"{cam}-{start_ms}"}, raw=True)
                stats["sent"] += count; stats["post_ms"].append((time.time() - t) * 1000); break
            except Exception as e:
                stats["errors"].append(str(e)[:80]); time.sleep(1)
        n += count

def run(n, loops, wait):
    cams = [f"LOAD-{i+1:02d}" for i in range(n)]
    for c in cams:
        admin("/api/devices", "POST", {"id": c, "name": f"負荷試験 {c}", "floor": 9})
        admin("/api/lines", "PUT", {"id": c, "lines": LINES})
        admin("/api/reset", "POST", {"id": c})
        admin("/api/enabled", "PUT", {"id": c, "enabled": not PRE})
    stats = {c: {"sent": 0, "errors": [], "post_ms": []} for c in cams}
    stop = threading.Event(); t0 = time.time()
    polls = [threading.Thread(target=poll, args=(c, stop, stats[c])) for c in cams]
    threads = [threading.Thread(target=send, args=(c, 15 * k / n, loops, stats[c])) for k, c in enumerate(cams)]
    for t in polls: t.start()
    if PRE:   # 認識 OFF のままつないでおき、あとで ON にする（設置 → 認識を開始、の流れ）
        time.sleep(PRE)
        t0 = time.time()
        for c in cams: admin("/api/enabled", "PUT", {"id": c, "enabled": True})
    for t in threads: t.start()
    print(f"START {t0:.0f}", flush=True)
    done = 0; total = n * len(raw) * loops; end = t0 + len(raw) * loops / 5 + wait
    while time.time() < end and done < total:
        time.sleep(5)
        try: devs = {d["id"]: d for d in admin("/api/devices")["devices"]}
        except Exception as e: print("poll", e, flush=True); continue
        now = time.time(); done = sum(devs[c]["frames"] for c in cams); sent = sum(s["sent"] for s in stats.values())
        behind = max(now - devs[c]["last_ts"] / 1000 if devs[c]["last_ts"] else now - t0 for c in cams)
        print(f"t={now-t0:4.0f}s 送信 {sent} 判定 {done} 一番遅い端末の遅れ {behind:.0f}s", flush=True)
    for t in threads: t.join()
    stop.set()
    devs = {d["id"]: d for d in admin("/api/devices")["devices"]}
    post = sorted(x for s in stats.values() for x in s["post_ms"])
    print("RESULT " + json.dumps({"sent": sum(s["sent"] for s in stats.values()), "judged": sum(devs[c]["frames"] for c in cams),
        "post_median_ms": round(post[len(post) // 2]), "post_max_ms": round(post[-1]), "post_errors": sum(len(s["errors"]) for s in stats.values()),
        "poll_err": sum(s.get("poll_err", 0) for s in stats.values()), "errors": [e for s in stats.values() for e in s["errors"]][:3],
        "per_device": [[c, devs[c]["frames"], round(devs[c]["lag_max_ms"] / 1000), devs[c]["in"], devs[c]["out"]] for c in cams]}, ensure_ascii=False), flush=True)

try:
    run(int(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3]))
finally:
    for d in admin("/api/devices")["devices"]:
        if d["id"].startswith("LOAD-"):
            admin(f"/api/devices?id={d['id']}", "DELETE")
    print("cleanup done", flush=True)
