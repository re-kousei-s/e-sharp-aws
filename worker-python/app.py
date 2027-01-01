"""サーバーレスの認可・推論・判定・集計（Lambda。イメージは 1 つで、CMD でハンドラーを分ける）。

  スマホ ─POST（640 の JPEG を 5 枚まとめて 1 回）→ API Gateway の REST API（認可：authorize）→ SQS FIFO① → infer → SageMaker
         → SQS FIFO② → judge ⇄ DynamoDB（端末の設定・追跡と判定の状態・通過の記録）

受信の POST：ヘッダー x-device-token・x-camera-id（メッセージグループ）・x-batch-id（重複の排除）、
本文 {"frames": [{"ts_ms", "jpeg": base64}]}。API Gateway が、本文をそのまま 1 つのメッセージにする。
DynamoDB の表（1 つ）：pk=端末ID、sk="config"（線）/ "state"（追跡と判定の状態、IN/OUT の累計）/ "x#<時刻>#<番号>"（通過）
"""

import base64
import hmac
import json
import os
import pickle
import time
import zlib
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal

import boto3
from botocore.config import Config

TABLE = os.environ.get("TABLE", "hdt")
STALE_MS = int(os.environ.get("STALE_MS", "8000"))  # これより古いフレームは、推論せずに捨てる
PARALLEL = int(os.environ.get("PARALLEL", "2"))  # 1 回の呼び出しで、SageMaker を同時に呼ぶ数

sqs = boto3.client("sqs")
ddb = boto3.client("dynamodb")
sm = boto3.client("sagemaker-runtime", config=Config(retries={"max_attempts": 6, "mode": "adaptive"}, read_timeout=15))


def _now_ms():
    return int(time.time() * 1000)


def _config(camera_id):
    item = ddb.get_item(TableName=TABLE, Key={"pk": {"S": camera_id}, "sk": {"S": "config"}}).get("Item")
    return json.loads(item["data"]["S"]) if item else None


def _message(i, camera_id, ts_ms, body):
    return {"Id": str(i), "MessageBody": body, "MessageGroupId": camera_id, "MessageDeduplicationId": f"{camera_id}-{ts_ms}",
            "MessageAttributes": {"camera_id": {"DataType": "String", "StringValue": camera_id},
                                  "ts_ms": {"DataType": "Number", "StringValue": str(ts_ms)}}}


def _send(queue_url, entries):
    res = sqs.send_message_batch(QueueUrl=queue_url, Entries=entries)
    if res.get("Failed"):
        raise RuntimeError(f"SQS に送れない: {res['Failed'][:1]}")


def _attr(record, name):
    return record["messageAttributes"][name]["stringValue"]


def _reply(status, payload):
    return {"statusCode": status, "headers": {"content-type": "application/json"}, "body": json.dumps(payload, ensure_ascii=False)}


# --- ① 認可と集計 --------------------------------------------------------------

def _token_ok(headers):
    return hmac.compare_digest((headers or {}).get("x-device-token", ""), os.environ["DEVICE_TOKEN"])


def authorize(event, _context):
    """API Gateway（REST API）の TOKEN 認可。結果は API Gateway が 5 分キャッシュするので、毎回は呼ばれない。"""
    ok = _token_ok({"x-device-token": event.get("authorizationToken", "")})
    api_arn = event["methodArn"].split("/")[0]  # キャッシュが他のパスでも使えるように、API 全体を対象にする
    return {"principalId": "device", "policyDocument": {"Version": "2012-10-17", "Statement": [
        {"Action": "execute-api:Invoke", "Effect": "Allow" if ok else "Deny", "Resource": f"{api_arn}/*"}]}}


def summary(event, _context):
    """関数 URL の GET ?camera_id= … 累計と通過の一覧。"""
    if not _token_ok(event.get("headers")):
        return _reply(401, {"error": "token"})
    return _reply(200, _summary((event.get("queryStringParameters") or {}).get("camera_id", "")))


def _summary(camera_id):
    items = ddb.query(TableName=TABLE, KeyConditionExpression="pk = :p", ExpressionAttributeValues={":p": {"S": camera_id}},
                      ProjectionExpression="sk, #d, n_in, n_out, frames, last_ts, lag_max", ExpressionAttributeNames={"#d": "data"})["Items"]
    out = {"in": 0, "out": 0, "frames": 0, "last_ts": 0, "lag_max_ms": 0, "crossings": []}
    for it in items:
        sk = it["sk"]["S"]
        if sk == "state":
            out.update({"in": int(it["n_in"]["N"]), "out": int(it["n_out"]["N"]), "frames": int(it["frames"]["N"]),
                        "last_ts": int(it["last_ts"]["N"]), "lag_max_ms": int(it["lag_max"]["N"])})
        elif sk.startswith("x#"):
            out["crossings"].append(json.loads(it["data"]["S"]))
    return out


# --- ② 推論 -------------------------------------------------------------------

def infer(event, _context):
    """1 メッセージ（数枚）を取り出して SageMaker で並行に推論し、撮影順に次のキューへ 1 枚ずつ積む。

    一部の失敗は、その枚だけ諦める。1 枚も推論できなかったメッセージは、順番を保つために、同じ端末の後ろごと戻す。
    """
    def run(frame):
        try:
            res = sm.invoke_endpoint(EndpointName=os.environ["ENDPOINT"], ContentType="image/jpeg", Body=base64.b64decode(frame["jpeg"]))
            return json.loads(res["Body"].read())
        except Exception as e:  # noqa: BLE001
            print("推論に失敗", type(e).__name__, str(e)[:200])
            return None

    failed, blocked, known = [], set(), {}
    with ThreadPoolExecutor(PARALLEL) as pool:
        for record in event["Records"]:  # 受け取った順＝端末ごとの撮影順
            camera_id = record["attributes"]["MessageGroupId"]
            if camera_id in blocked:
                failed.append({"itemIdentifier": record["messageId"]})
                continue
            if camera_id not in known:
                known[camera_id] = _config(camera_id) is not None
            if not known[camera_id]:
                print("未登録の端末を捨てた", camera_id)
                continue
            try:
                frames = sorted(((int(f["ts_ms"]), f) for f in json.loads(record["body"])["frames"][:10]), key=lambda x: x[0])
            except (ValueError, KeyError, TypeError):
                print("本文を読めないので捨てた", camera_id)
                continue
            fresh = [(ts, f) for ts, f in frames if _now_ms() - ts <= STALE_MS]
            if len(fresh) < len(frames):
                print(f"古いフレームを捨てた: {len(frames) - len(fresh)}")
            results = list(pool.map(run, [f for _, f in fresh]))
            entries = [_message(i, camera_id, ts, json.dumps({k: r[k] for k in ("w", "h", "dets")}))
                       for i, ((ts, _), r) in enumerate(zip(fresh, results)) if r is not None]
            if entries:
                _send(os.environ["DETS_QUEUE"], entries)
            elif fresh:
                blocked.add(camera_id)
                failed.append({"itemIdentifier": record["messageId"]})
    return {"batchItemFailures": failed}


# --- ③ 追跡と判定 --------------------------------------------------------------

def judge(event, _context):
    groups = {}
    for record in event["Records"]:
        groups.setdefault(_attr(record, "camera_id"), []).append(record)
    failed = []
    for camera_id, records in groups.items():
        try:
            _judge_camera(camera_id, records)
        except Exception as e:  # noqa: BLE001
            print("判定に失敗", camera_id, type(e).__name__, str(e)[:300])
            failed += [{"itemIdentifier": r["messageId"]} for r in records]
    return {"batchItemFailures": failed}


def _judge_camera(camera_id, records):
    import yaml

    from aggregator.judges import make_judge
    from aggregator.simple_tracker import SimpleTracker

    cfg = _config(camera_id)
    if cfg is None:
        return
    with open("matrix.yaml") as fp:
        agg = yaml.safe_load(fp)["aggregator"]
    # matrix.yaml は手元のシステムと共有なので、ここだけの調整は環境変数で上書きする（例 {"tracker": {"lost_seconds": 2.4}, "judge": {"type": "vote"}}）
    override = os.environ.get("AGG_OVERRIDE", "")
    for section, values in json.loads(override or "{}").items():
        agg[section] = {**agg.get(section, {}), **values}
    key = {"pk": {"S": camera_id}, "sk": {"S": "state"}}
    item = ddb.get_item(TableName=TABLE, Key=key, ConsistentRead=True).get("Item")
    # 状態は、このコードだけが書く（pickle を読むのは、自分が書いたものに限る）
    blob = item["blob"]["B"] if item else None
    state = pickle.loads(zlib.decompress(blob) if blob[:1] == b"\x78" else blob) if item else {"sig": None}  # 圧縮していない古い状態も読める
    n_in, n_out, frames, last_ts, lag_max = (int(item[k]["N"]) if item else 0 for k in ("n_in", "n_out", "frames", "last_ts", "lag_max"))

    crossings = []
    for record in records:
        ts_ms = int(_attr(record, "ts_ms"))
        if ts_ms <= last_ts:
            continue  # 処理済み（再配達）
        p = json.loads(record["body"])
        sig = (json.dumps(cfg["lines"]), p["w"], p["h"], override)
        if state["sig"] != sig:  # 最初か、線・画面の大きさ・調整の値が変わった
            state = {"sig": sig, "tracker": SimpleTracker(**agg["tracker"], lines=cfg["lines"], frame_size=(p["w"], p["h"])),
                     "judge": make_judge(cfg["lines"], p["w"], p["h"], agg, None, None)}
        t = ts_ms / 1000.0
        dets = p["dets"]
        tracks = state["tracker"].update([d[:4] for d in dets], [d[4] for d in dets], t)
        for i, e in enumerate(state["judge"].update(t, tracks)):
            direction, track_id, name = e[1], int(e[2]), e[5]
            n_in += direction == "in"
            n_out += direction == "out"
            crossings.append((f"x#{ts_ms}#{i}", {"ts_ms": ts_ms, "dir": direction, "track_id": track_id, "line": name}))
        state["judge"].events.clear()  # 状態が増え続けないように
        last_ts, frames, lag_max = ts_ms, frames + 1, max(lag_max, _now_ms() - ts_ms)

    writes = [{"Put": {"TableName": TABLE, "Item": {
        **key, "blob": {"B": zlib.compress(pickle.dumps(state))}, "n_in": {"N": str(n_in)}, "n_out": {"N": str(n_out)},
        "frames": {"N": str(frames)}, "last_ts": {"N": str(last_ts)}, "lag_max": {"N": str(Decimal(lag_max))}},
        # 読んだあとに別のワーカーが書いていたら、書かずに失敗する（二重に数えない）
        **({"ConditionExpression": "last_ts = :old", "ExpressionAttributeValues": {":old": item["last_ts"]}} if item
           else {"ConditionExpression": "attribute_not_exists(pk)"})}}]
    writes += [{"Put": {"TableName": TABLE, "Item": {"pk": {"S": camera_id}, "sk": {"S": sk}, "data": {"S": json.dumps(x, ensure_ascii=False)}}}}
               for sk, x in crossings]
    ddb.transact_write_items(TransactItems=writes)  # 状態と通過を、まとめて書く（二重に数えない）
    for _, x in crossings:
        print("通過", camera_id, x["dir"].upper(), x["line"])
