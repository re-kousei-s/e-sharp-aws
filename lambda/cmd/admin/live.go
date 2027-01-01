package main

// ライブ映像は WebRTC で、スマホとブラウザが直接つなぐ。ここは接続情報（SDP）の受け渡しだけ。
//   管理画面 POST /api/live → スマホが /device/poll で気づいて POST /device/offer → 管理画面が POST /api/live/answer → スマホが /device/poll で受け取る
// 席は 1 つ（pk=_live）なので、見られるのは同時に 1 台・1 人。後から始めた人が引き継ぐ。

import (
	"context"
	"encoding/json"
	"errors"
	"regexp"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"

	"hdt-lambda/internal/db"
)

const (
	viewerTTL = 15000 // 管理画面からの問い合わせがこれだけ途切れたら、ライブを終わりにする（ミリ秒）
	maxSDP    = 60000
	maxJPEG   = 300_000
)

var base64RE = regexp.MustCompile(`^[A-Za-z0-9+/=]+$`)

// session は、いまのライブ。無ければ nil。
func (a *app) session(ctx context.Context) (db.Item, error) {
	item, err := a.table.Get(ctx, "_live", "session", "")
	if err != nil || item == nil || nowMS()-db.Int(item, "viewer_ts") > viewerTTL {
		return nil, err
	}
	return item, nil
}

func (a *app) startLive(ctx context.Context, _ query, b body) (any, error) {
	id := b.str("id")
	if _, err := a.device(ctx, id); err != nil {
		return nil, err
	}
	sid, row := randomHex(16), db.Key("_live", "session")
	row["sid"], row["camera"], row["viewer_ts"] = db.S(sid), db.S(id), db.N(nowMS())
	_, err := a.table.PutItem(ctx, &dynamodb.PutItemInput{TableName: a.table.Name, Item: row})
	return obj{"sid": sid, "ice": a.ice}, err
}

func (a *app) updateSession(ctx context.Context, sid, name string, value types.AttributeValue) (db.Item, error) {
	out, err := a.table.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: a.table.Name, Key: db.Key("_live", "session"),
		UpdateExpression: aws.String("SET " + name + " = :v"), ConditionExpression: aws.String("sid = :sid"),
		ExpressionAttributeValues: db.Item{":sid": db.S(sid), ":v": value}, ReturnValues: types.ReturnValueAllNew})
	var gone *types.ConditionalCheckFailedException
	if errors.As(err, &gone) {
		return nil, fail{409, "ライブは終了しました（別の画面が引き継いだ可能性があります）"}
	}
	if err != nil {
		return nil, err
	}
	return out.Attributes, nil
}

// optional は、無い項目を null で返すため。
func optional(item db.Item, name string) *string {
	if _, found := item[name]; !found {
		return nil
	}
	return aws.String(db.Str(item, name))
}

func (a *app) pollLive(ctx context.Context, q query, _ body) (any, error) {
	item, err := a.updateSession(ctx, q["sid"], "viewer_ts", db.N(nowMS()))
	return obj{"offer": optional(item, "offer")}, err
}

func (a *app) answerLive(ctx context.Context, _ query, b body) (any, error) {
	_, err := a.updateSession(ctx, b.str("sid"), "answer", db.S(cut(b.str("sdp"), maxSDP)))
	return ok, err
}

func (a *app) stopLive(ctx context.Context, q query, _ body) (any, error) {
	_, err := a.table.DeleteItem(ctx, &dynamodb.DeleteItemInput{TableName: a.table.Name, Key: db.Key("_live", "session"),
		ConditionExpression: aws.String("sid = :sid"), ExpressionAttributeValues: db.Item{":sid": db.S(q["sid"])}})
	var gone *types.ConditionalCheckFailedException
	if errors.As(err, &gone) { // もう別の人のもの
		err = nil
	}
	return ok, err
}

// --- 端末の側 ---

type liveRequest struct {
	SID       string          `json:"sid"`
	NeedOffer bool            `json:"need_offer"`
	Answer    *string         `json:"answer"`
	ICE       json.RawMessage `json:"ice"`
}

// devicePoll は送信ページの定期の問い合わせ（3 秒ごと）。累計・認識の ON/OFF・静止画の要求・ライブの要求をまとめて返す。
func (a *app) devicePoll(ctx context.Context, q query, _ body) (any, error) {
	id := q["camera_id"]
	item, err := a.device(ctx, id)
	if err != nil {
		return nil, err
	}
	if nowMS()-db.Int(item, "last_seen") > 8000 { // 端末は 10 秒ごとに問い合わせる
		if err := a.setTime(ctx, id, "last_seen"); err != nil {
			return nil, err
		}
	}
	snap, err := a.table.Get(ctx, id, "snapshot", "ts")
	if err != nil {
		return nil, err
	}
	c, err := a.counts(ctx, id)
	if err != nil {
		return nil, err
	}
	_, enabled, err := a.config(ctx, id)
	if err != nil {
		return nil, err
	}
	s, err := a.session(ctx)
	if err != nil {
		return nil, err
	}
	var live *liveRequest
	if s != nil && db.Str(s, "camera") == id {
		_, offered := s["offer"]
		live = &liveRequest{db.Str(s, "sid"), !offered, optional(s, "answer"), a.ice}
	}
	return obj{"now": nowMS(), "in": c.In, "out": c.Out, "enabled": enabled, "last_ts": c.LastTS,
		"snap": snap == nil || db.Int(item, "snap_req") > db.Int(snap, "ts"), "live": live}, nil
}

func (a *app) deviceSnapshot(ctx context.Context, _ query, b body) (any, error) {
	id, jpeg := b.str("camera_id"), b.str("jpeg")
	if _, err := a.device(ctx, id); err != nil {
		return nil, err
	}
	if len(jpeg) > maxJPEG || !base64RE.MatchString(jpeg) {
		return nil, fail{400, "画像が大きすぎるか、形式が違います"}
	}
	row := db.Key(id, "snapshot")
	row["jpeg"], row["ts"] = db.S(jpeg), db.N(nowMS())
	_, err := a.table.PutItem(ctx, &dynamodb.PutItemInput{TableName: a.table.Name, Item: row})
	return ok, err
}

func (a *app) deviceOffer(ctx context.Context, _ query, b body) (any, error) {
	s, err := a.session(ctx)
	if err != nil {
		return nil, err
	}
	if s == nil || db.Str(s, "sid") != b.str("sid") || db.Str(s, "camera") != b.str("camera_id") {
		return nil, fail{409, "ライブは終了しました"}
	}
	_, err = a.updateSession(ctx, b.str("sid"), "offer", db.S(cut(b.str("sdp"), maxSDP)))
	return ok, err
}
