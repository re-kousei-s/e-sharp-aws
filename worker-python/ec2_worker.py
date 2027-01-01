"""EC2 の認識ワーカー。S3 に置かれた 5 秒ぶんの映像を古い順に取り、検出・追跡・線の判定をして DynamoDB に書く。

映像の置き場所：q/<端末ID>/<端末ID>-<先頭の撮影時刻>（API Gateway が、本文をそのまま置く）。中身は 2 種類：
  {"ts_ms": [撮影時刻, …], "h264": base64}        … H.264（Annex B）。先頭は必ずキーフレームで、1 つだけでデコードできる
  {"frames": [{"ts_ms", "jpeg": base64}, …]}       … JPEG（H.264 にできないブラウザ用）

分担：端末ごとの担当札（DynamoDB の pk=_leases）を取れたプロセスだけが、その端末の一番古い映像を 1 つ処理する。
  状態・人数・通過を 1 回で保存 → 映像を消す → 札を返す。途中で落ちたら、札の期限（LEASE 秒）が切れて、ほかのワーカーが続きをする。
  期限が切れたあとに元のワーカーが生き返っても、app._judge_camera の条件付きの書き込みが断るので、二重には数えない。
S3 と DynamoDB へは、無料のゲートウェイ型エンドポイントを通る。CPU の数だけプロセスを立てる。
"""
import base64
import json
import multiprocessing as mp
import os
import signal
import time
import urllib.error
import urllib.request

BUCKET = os.environ["FRAMES_BUCKET"]
STALE_MS = int(os.environ.get("STALE_MS", str(45 * 60_000)))  # これより古い映像は捨てる（起動を待つ間にたまった分は捨てない長さ）
LEASE = 30           # 担当札の期限（秒）。1 つの処理は 2〜3 秒
LIST_SEC = float(os.environ.get("LIST_SEC", "3"))  # 一覧を取り直す間隔。一覧は 1 回ごとに料金がかかる
MAX_FAILS = 5        # これだけ失敗した映像は諦める（後ろの映像が止まり続けないように）
MAX_FRAMES = 60      # 1 つに入れてよい枚数


class Shelf:
    """S3 の映像と担当札。"""

    def __init__(self, app, s3, owner):
        self.ddb, self.table, self.s3, self.owner = app.ddb, app.TABLE, s3, owner

    def pending(self):
        """{端末ID: [キー（古い順）]}。端末は、一番古い映像が古い順。"""
        found = {}
        for page in self.s3.get_paginator("list_objects_v2").paginate(Bucket=BUCKET, Prefix="q/"):
            for o in page.get("Contents", []):  # 一覧は名前の順 ＝ 端末ごとに撮影順
                found.setdefault(o["Key"].split("/")[1], []).append(o["Key"])
        return dict(sorted(found.items(), key=lambda kv: kv[1][0].rsplit("-", 1)[-1]))

    def _key(self, camera_id):
        return {"pk": {"S": "_leases"}, "sk": {"S": camera_id}}

    def take(self, camera_id):
        """札を取る。ほかが持っていれば None、取れたら前回までの失敗の記録を返す。"""
        now = time.time()
        try:
            return self.ddb.update_item(
                TableName=self.table, Key=self._key(camera_id), UpdateExpression="SET #o = :o, #u = :u",
                ConditionExpression="attribute_not_exists(#u) OR #u < :n", ExpressionAttributeNames={"#o": "owner", "#u": "until"},
                ExpressionAttributeValues={":o": {"S": self.owner}, ":u": {"N": str(now + LEASE)}, ":n": {"N": str(now)}},
                ReturnValues="ALL_NEW")["Attributes"]
        except self.ddb.exceptions.ConditionalCheckFailedException:
            return None

    def give(self, camera_id, wait=0.0, failed=None):
        """札を返す。自分の札でなくなっていたら何もしない。failed=(キー, 回数)"""
        item = {":z": {"N": str(time.time() + wait if wait else 0)}, ":o": {"S": self.owner}}
        expr = "SET #u = :z REMOVE failed, fails"
        if failed:
            expr = "SET #u = :z, failed = :k, fails = :c"
            item.update({":k": {"S": failed[0]}, ":c": {"N": str(failed[1])}})
        try:
            self.ddb.update_item(TableName=self.table, Key=self._key(camera_id), UpdateExpression=expr, ConditionExpression="#o = :o",
                                 ExpressionAttributeNames={"#o": "owner", "#u": "until"}, ExpressionAttributeValues=item)
        except self.ddb.exceptions.ConditionalCheckFailedException:
            pass

    def work(self, camera_id, keys, handle):
        """この端末の一番古い映像を 1 つ処理する。処理したら、そのキーを返す。"""
        lease = self.take(camera_id)
        if lease is None:
            return None
        wait, failed = 0.0, None
        try:
            for key in keys:
                try:
                    text = self.s3.get_object(Bucket=BUCKET, Key=key)["Body"].read()
                except self.s3.exceptions.NoSuchKey:
                    continue  # 一覧を取ったあとで、ほかのワーカーが処理した
                try:
                    handle(camera_id, text)
                except Exception as e:  # noqa: BLE001
                    fails = int(lease["fails"]["N"]) + 1 if lease.get("failed", {}).get("S") == key else 1
                    print("失敗", camera_id, fails, type(e).__name__, str(e)[:300], flush=True)
                    if fails < MAX_FAILS:
                        wait, failed = 2.0, (key, fails)
                        return None
                    print("諦めて捨てた", key, flush=True)
                self.s3.delete_object(Bucket=BUCKET, Key=key)
                return key
            return None
        finally:
            self.give(camera_id, wait, failed)


def main(stop):
    import boto3
    import cv2
    from botocore.config import Config

    import app  # 線の判定と状態の保存は、Lambda と同じコード
    from common.detector_yolox import YoloxOnnxDetector

    cv2.setNumThreads(1)
    signal.signal(signal.SIGTERM, lambda *_: stop.set())
    detector = YoloxOnnxDetector("yolox_tiny_416", float(os.environ.get("MIN_SCORE", "0.1")))
    s3 = boto3.client("s3", config=Config(connect_timeout=3, read_timeout=20, retries={"total_max_attempts": 3}))
    shelf = Shelf(app, s3, f"{_imds('instance-id') or 'local'}#{os.getpid()}")
    print("ready", flush=True)
    _report(app, shelf.owner)
    todo, listed = {}, 0.0
    while not stop.is_set():
        try:
            if time.time() - listed >= LIST_SEC:
                todo, listed = shelf.pending(), time.time()
            done = False
            for camera_id in list(todo):
                key = shelf.work(camera_id, todo[camera_id], lambda c, t: process(app, detector, c, t))
                if key:
                    rest = todo.pop(camera_id)
                    rest = rest[rest.index(key) + 1:]
                    if rest:
                        todo[camera_id] = rest  # 後ろに回して、ほかの端末を先にする
                    done = True
                    break
                todo.pop(camera_id)  # ほかのワーカーが担当中。次の一覧でまた見る
            if not done:
                stop.wait(max(0.05, listed + LIST_SEC - time.time()))
        except Exception as e:  # noqa: BLE001
            print("S3 か DynamoDB に失敗", type(e).__name__, str(e)[:200], flush=True)
            todo = {}
            stop.wait(1)


def _report(app, owner):
    """いつ使えるようになったかを残す（外に出られないサブネットなので、ログの代わりに DynamoDB に書く）。"""
    with open("/proc/uptime") as fp:
        uptime = float(fp.read().split()[0])
    try:
        app.ddb.put_item(TableName=app.TABLE, Item={"pk": {"S": "_workers"}, "sk": {"S": owner}, "ts": {"N": str(app._now_ms())},
                                                    "uptime": {"N": f"{uptime:.1f}"}})
    except Exception as e:  # noqa: BLE001
        print("起動の記録に失敗", type(e).__name__, str(e)[:200], flush=True)


def decode(body):
    """本文を [(撮影時刻, 画像)] にする。"""
    import cv2
    import numpy as np

    if "h264" not in body:
        out = []
        for f in body["frames"][:MAX_FRAMES]:
            img = cv2.imdecode(np.frombuffer(base64.b64decode(f["jpeg"]), np.uint8), cv2.IMREAD_COLOR)
            if img is not None:
                out.append((int(f["ts_ms"]), img))
        return out
    import av

    stamps = [int(t) for t in body["ts_ms"]]
    if not 1 <= len(stamps) <= MAX_FRAMES:
        raise ValueError(f"枚数が範囲外: {len(stamps)}")
    dec = av.CodecContext.create("h264", "r")
    dec.thread_count = 1
    data = base64.b64decode(body["h264"])
    images = []
    for packet in [*dec.parse(data), *dec.parse(None), None]:
        for frame in dec.decode(packet):
            if len(images) < len(stamps):
                images.append(frame.to_ndarray(format="bgr24"))
    if len(images) != len(stamps):
        raise ValueError(f"枚数が合わない: 時刻 {len(stamps)}・映像 {len(images)}")
    return list(zip(stamps, images))


def process(app, detector, camera_id, text):
    if app._config(camera_id) is None:  # 登録されていない（認識 OFF の）端末
        return
    try:
        frames = sorted(decode(json.loads(text)), key=lambda f: f[0])
    except Exception as e:  # noqa: BLE001  壊れた本文は、配り直しても直らない
        print("本文を読めないので捨てた", camera_id, type(e).__name__, str(e)[:200], flush=True)
        return
    records = []
    for ts, img in frames:
        if app._now_ms() - ts > STALE_MS:
            continue
        boxes, scores = detector.detect(img)
        h, w = img.shape[:2]
        dets = [[*(round(float(v), 1) for v in b[:4]), round(float(s), 3)] for b, s in zip(boxes, scores)]
        records.append({"body": json.dumps({"w": w, "h": h, "dets": dets}), "messageAttributes": {"ts_ms": {"stringValue": str(ts)}}})
    if len(records) < len(frames):
        print(f"古い映像を捨てた {camera_id}: {len(frames) - len(records)} 枚", flush=True)
    if records:
        app._judge_camera(camera_id, records)


def _imds(path):
    base = "http://169.254.169.254/latest/"
    try:
        req = urllib.request.Request(base + "api/token", method="PUT", headers={"X-aws-ec2-metadata-token-ttl-seconds": "300"})
        token = urllib.request.urlopen(req, timeout=1).read().decode()
        req = urllib.request.Request(base + "meta-data/" + path, headers={"X-aws-ec2-metadata-token": token})
        return urllib.request.urlopen(req, timeout=1).read().decode()
    except (urllib.error.URLError, OSError):
        return None  # 通知がない（404）か、EC2 の外


if __name__ == "__main__":
    ctx = mp.get_context("spawn")
    stop = ctx.Event()
    signal.signal(signal.SIGTERM, lambda *_: stop.set())
    procs = [ctx.Process(target=main, args=(stop,)) for _ in range(int(os.environ.get("PROCS", os.cpu_count())))]
    for p in procs:
        p.start()
    while all(p.is_alive() for p in procs) and not stop.is_set():
        if _imds("spot/instance-action"):  # スポットの回収の予告（2 分前）。新しい映像を受け取るのをやめて、ほかのワーカーに譲る
            print("スポットの回収の予告", flush=True)
            stop.set()
            for p in procs:
                p.join(30)
            time.sleep(300)  # systemd に立て直させない（このまま回収される）
        time.sleep(5)
    asked = stop.is_set()
    stop.set()
    for p in procs:
        p.join(20)
        if p.is_alive():
            p.terminate()
    raise SystemExit(0 if asked else 1)  # 1 つでも勝手に落ちたら、systemd に立て直させる
