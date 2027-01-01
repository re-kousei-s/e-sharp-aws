"""検証用の動画を、640×360・5fps の JPEG にして、5 枚（1 秒分）ずつ実時間でAPI Gateway へ送り、結果を出す。

  docker run --rm --env-file .env --entrypoint python -v $PWD/tools:/s:ro \
    -v $PWD/_unused/data/videos/hard:/v:ro hdt-worker-mediapipe /s/send_test.py TEST-1 /v/hard_in12_out12.mp4
"""

import base64
import json
import os
import sys
import time
import urllib.request

import cv2

URL, API, TOKEN = os.environ["HDT_URL"], os.environ["HDT_API"], os.environ["HDT_TOKEN"]  # 集計の URL・受信の URL・端末トークン
camera_id, video = sys.argv[1], sys.argv[2]


def call(url, data=None, headers=None):
    req = urllib.request.Request(url, data=data, headers={"x-device-token": TOKEN, "content-type": "application/json", **(headers or {})})
    body = urllib.request.urlopen(req, timeout=20).read()
    return json.loads(body) if data is None else body  # POST の返事は、SQS の XML（読まない）


cap = cv2.VideoCapture(video)
step = max(1, round(cap.get(cv2.CAP_PROP_FPS) / 5))
jpegs, i = [], 0
while True:
    ok, f = cap.read()
    if not ok:
        break
    if i % step == 0:
        jpegs.append(cv2.imencode(".jpg", cv2.resize(f, (640, 360), interpolation=cv2.INTER_AREA), [cv2.IMWRITE_JPEG_QUALITY, 80])[1].tobytes())
    i += 1

before = call(f"{URL}?camera_id={camera_id}")
start, sent_bytes, post_ms = time.time(), 0, []
start_ms = int(start * 1000)
for n in range(0, len(jpegs), 5):
    group = jpegs[n:n + 5]
    # 撮影時刻は、動画の時間軸に合わせる。その 5 枚が撮り終わる時刻まで待ってから送る
    time.sleep(max(0, start + (n + len(group) - 1) / 5 - time.time()))
    body = json.dumps({"frames": [{"ts_ms": start_ms + (n + k) * 200, "jpeg": base64.b64encode(j).decode()}
                                                          for k, j in enumerate(group)]}).encode()
    t = time.time()
    call(API, body, {"x-camera-id": camera_id, "x-batch-id": f"{camera_id}-{start_ms + n * 200}"})
    post_ms.append((time.time() - t) * 1000)
    sent_bytes += len(body)
time.sleep(20)
after = call(f"{URL}?camera_id={camera_id}")

mine = [x for x in after["crossings"] if x["ts_ms"] >= start_ms]
print(f"送った枚数={len(jpegs)} 判定まで届いた枚数={after['frames'] - before['frames']} 送信量={sent_bytes / 1e6:.1f}MB "
      f"JPEG 平均={sum(map(len, jpegs)) / len(jpegs) / 1000:.1f}KB")
print(f"POST の往復 中央値={sorted(post_ms)[len(post_ms) // 2]:.0f}ms 最大={max(post_ms):.0f}ms / 撮影から判定までの最大の遅れ={after['lag_max_ms']}ms")
print(f"IN={sum(x['dir'] == 'in' for x in mine)} OUT={sum(x['dir'] == 'out' for x in mine)}（正解 IN 12 / OUT 12）")
print("EVENTS=" + json.dumps([[round((x['ts_ms'] - start_ms) / 1000, 1), x['dir'], x['track_id'], x['line']] for x in mine], ensure_ascii=False))
