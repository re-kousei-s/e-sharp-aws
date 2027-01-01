// 管理画面の Lambda（hdt-admin、関数 URL）。画面（admin.html を埋め込み）と API を 1 つで受け持つ。
//
//	/api/…    … 管理画面から（ヘッダー x-admin-token）
//	/device/… … 送信ページ・アプリから（ヘッダー x-device-token）
//
// DynamoDB（表 hdt）：
//
//	pk=_devices sk=端末ID（name, floor, last_seen, snap_req） … API Gateway の GET /cameras もここを読む
//	pk=端末ID sk=config（線。認識 ON）/ config_off（認識 OFF。ワーカーは config が無い端末の映像を捨てる）
//	pk=端末ID sk=snapshot（線の編集の背景）/ state・x#…（認識用の EC2 が書く累計と通過）
package main

import (
	"context"
	"crypto/subtle"
	_ "embed"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/aws/aws-lambda-go/events"
	"github.com/aws/aws-lambda-go/lambda"
	"github.com/aws/aws-sdk-go-v2/config"

	"hdt-lambda/internal/db"
)

//go:embed admin.html
var page string

const defaultICE = `[{"urls":["stun:stun.cloudflare.com:3478","stun:stun.l.google.com:19302"]}]`

type app struct {
	table                   db.Table
	ice                     json.RawMessage
	adminToken, deviceToken string
}

// fail は、画面に出すメッセージつきの失敗。ほかの error は 500 になる。
type fail struct {
	status  int
	message string
}

func (f fail) Error() string { return f.message }

type obj = map[string]any
type query = map[string]string

var ok = obj{"ok": true}

// body は受け取った JSON。
type body map[string]json.RawMessage

// str は文字列の項目を読む。無い・文字列でないときは空。
func (b body) str(name string) string {
	var v string
	_ = json.Unmarshal(b[name], &v)
	return v
}

type route func(context.Context, query, body) (any, error)

func (a *app) routes() map[string]route {
	return map[string]route{
		"GET /api/devices": a.listDevices, "POST /api/devices": a.saveDevice, "DELETE /api/devices": a.deleteDevice,
		"GET /api/device": a.getDevice, "PUT /api/lines": a.saveLines, "PUT /api/enabled": a.setEnabled,
		"POST /api/reset": a.resetCounts, "GET /api/crossings": a.listCrossings, "POST /api/snapshot": a.requestSnapshot,
		"POST /api/live": a.startLive, "GET /api/live": a.pollLive, "DELETE /api/live": a.stopLive, "POST /api/live/answer": a.answerLive,
		"GET /device/poll": a.devicePoll, "POST /device/snapshot": a.deviceSnapshot, "POST /device/offer": a.deviceOffer,
	}
}

func reply(status int, v any) events.LambdaFunctionURLResponse {
	data, err := json.Marshal(v)
	if err != nil {
		status, data = 500, []byte(`{"error":"応答を作れません"}`)
	}
	return events.LambdaFunctionURLResponse{StatusCode: status, Body: string(data),
		Headers: map[string]string{"content-type": "application/json", "cache-control": "no-store"}}
}

func (a *app) handle(ctx context.Context, e events.LambdaFunctionURLRequest) (events.LambdaFunctionURLResponse, error) {
	method, path := e.RequestContext.HTTP.Method, e.RawPath
	if method == "GET" && (path == "/" || path == "") {
		return events.LambdaFunctionURLResponse{StatusCode: 200, Body: page,
			Headers: map[string]string{"content-type": "text/html; charset=utf-8", "cache-control": "no-store"}}, nil
	}
	run, found := a.routes()[method+" "+path]
	if !found {
		return reply(404, obj{"error": "not found"}), nil
	}
	header, secret := "x-device-token", a.deviceToken
	if strings.HasPrefix(path, "/api/") {
		header, secret = "x-admin-token", a.adminToken
	}
	if subtle.ConstantTimeCompare([]byte(e.Headers[header]), []byte(secret)) != 1 {
		return reply(401, obj{"error": "トークンが違います"}), nil
	}
	raw := []byte(e.Body)
	if e.IsBase64Encoded {
		var err error
		if raw, err = base64.StdEncoding.DecodeString(e.Body); err != nil {
			return reply(400, obj{"error": "本文を読めません"}), nil
		}
	}
	b := body{}
	if len(raw) > 0 {
		if err := json.Unmarshal(raw, &b); err != nil || b == nil {
			return reply(400, obj{"error": "本文を読めません"}), nil
		}
	}
	out, err := run(ctx, e.QueryStringParameters, b)
	var f fail
	if errors.As(err, &f) {
		return reply(f.status, obj{"error": f.message}), nil
	}
	if err != nil {
		fmt.Println("失敗", method, path, err)
		return reply(500, obj{"error": "サーバーで失敗しました"}), nil
	}
	return reply(200, out), nil
}

func nowMS() int64 { return time.Now().UnixMilli() }

func main() {
	cfg, err := config.LoadDefaultConfig(context.Background())
	if err != nil {
		panic(err)
	}
	a := &app{table: db.New(cfg),
		ice:        json.RawMessage(db.Env("ICE_SERVERS", defaultICE)),
		adminToken: db.Must("ADMIN_TOKEN"), deviceToken: db.Must("DEVICE_TOKEN")}
	lambda.Start(a.handle)
}
