package main

import (
	"bytes"
	"cmp"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"unicode/utf8"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"

	"hdt-lambda/internal/db"
)

var idRE = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9_-]{0,31}$`)

// defaultLines は、新しい端末に持たせる仮の線。
const defaultLines = `[{"id": "l1", "name": "線1", "line": [[0.1, 0.6], [0.9, 0.6]]}]`

type line struct {
	ID   string       `json:"id"`
	Name string       `json:"name"`
	Line [][2]float64 `json:"line"`
}

type counts struct {
	In     int64 `json:"in"`
	Out    int64 `json:"out"`
	Frames int64 `json:"frames"`
	LastTS int64 `json:"last_ts"`
	LagMax int64 `json:"lag_max_ms"`
}

type device struct {
	ID       string `json:"id"`
	Name     string `json:"name"`
	Floor    int64  `json:"floor"`
	LastSeen int64  `json:"last_seen"`
	Enabled  bool   `json:"enabled"`
	counts
}

func deviceInfo(item db.Item) device {
	return device{ID: db.Str(item, "sk"), Name: db.Str(item, "name"), Floor: db.Int(item, "floor"), LastSeen: db.Int(item, "last_seen")}
}

func (a *app) device(ctx context.Context, id string) (db.Item, error) {
	if idRE.MatchString(id) {
		if item, err := a.table.Get(ctx, "_devices", id, ""); err != nil || item != nil {
			return item, err
		}
	}
	return nil, fail{404, "端末がありません"}
}

// config は（線, 認識が ON か）。線は、書いたときの JSON のまま返す（ワーカーは、線が変わると追跡をやり直すため）。
func (a *app) config(ctx context.Context, id string) (json.RawMessage, bool, error) {
	for _, sk := range []string{"config", "config_off"} {
		item, err := a.table.Get(ctx, id, sk, "")
		if err != nil {
			return nil, false, err
		}
		if item != nil {
			var data struct{ Lines json.RawMessage }
			if err := json.Unmarshal([]byte(db.Str(item, "data")), &data); err != nil {
				return nil, false, fmt.Errorf("%s の線を読めない: %w", id, err)
			}
			return data.Lines, sk == "config", nil
		}
	}
	return nil, false, nil
}

func (a *app) putLines(ctx context.Context, id string, lines json.RawMessage, enabled bool) error {
	row := db.Key(id, "config_off")
	if enabled {
		row = db.Key(id, "config")
	}
	row["data"] = db.S(`{"lines": ` + string(lines) + `}`)
	_, err := a.table.PutItem(ctx, &dynamodb.PutItemInput{TableName: a.table.Name, Item: row})
	return err
}

func (a *app) counts(ctx context.Context, id string) (counts, error) {
	item, err := a.table.Get(ctx, id, "state", "n_in, n_out, frames, last_ts, lag_max")
	return counts{db.Int(item, "n_in"), db.Int(item, "n_out"), db.Int(item, "frames"), db.Int(item, "last_ts"), db.Int(item, "lag_max")}, err
}

// devices は全端末（階・名前の順）。端末が増えても遅くならないように、並べて読む。
func (a *app) devices(ctx context.Context) ([]device, error) {
	items, err := a.table.All(ctx, "_devices", "")
	if err != nil {
		return nil, err
	}
	out, errs := make([]device, len(items)), make([]error, len(items))
	var wg sync.WaitGroup
	slots := make(chan struct{}, 16)
	for i, item := range items {
		wg.Go(func() {
			slots <- struct{}{}
			defer func() { <-slots }()
			d := deviceInfo(item)
			if d.counts, errs[i] = a.counts(ctx, d.ID); errs[i] == nil {
				_, d.Enabled, errs[i] = a.config(ctx, d.ID)
			}
			out[i] = d
		})
	}
	wg.Wait()
	for _, err := range errs {
		if err != nil {
			return nil, err
		}
	}
	slices.SortStableFunc(out, func(x, y device) int { return cmp.Or(cmp.Compare(x.Floor, y.Floor), cmp.Compare(x.Name, y.Name)) })
	return out, nil
}

func (a *app) listDevices(ctx context.Context, _ query, _ body) (any, error) {
	list, err := a.devices(ctx)
	return obj{"devices": list, "now": nowMS()}, err
}

func parseFloor(raw json.RawMessage) (int64, error) {
	if raw == nil {
		return 1, nil
	}
	if n, err := strconv.ParseInt(strings.Trim(string(raw), "\" "), 10, 32); err == nil {
		return n, nil
	}
	return 0, fail{400, "階は整数"}
}

func (a *app) saveDevice(ctx context.Context, _ query, b body) (any, error) {
	id, name := b.str("id"), strings.TrimSpace(b.str("name"))
	floor, err := parseFloor(b["floor"])
	if err != nil {
		return nil, err
	}
	if id == "" { // 新しい端末。ID は、こちらで決める
		id = fmt.Sprintf("F%d-%s", max(floor, -floor), strings.ToUpper(randomHex(2)))
		name = cmp.Or(name, id)
	}
	if !idRE.MatchString(id) {
		return nil, fail{400, "ID は英数字・-・_ の 32 文字まで（先頭は英数字）"}
	}
	if n := utf8.RuneCountInString(name); n < 1 || n > 40 {
		return nil, fail{400, "名前は 1〜40 文字"}
	}
	if _, err := a.table.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: a.table.Name, Key: db.Key("_devices", id),
		UpdateExpression: aws.String("SET #n = :n, floor = :f"), ExpressionAttributeNames: map[string]string{"#n": "name"},
		ExpressionAttributeValues: db.Item{":n": db.S(name), ":f": db.N(floor)}}); err != nil {
		return nil, err
	}
	lines, _, err := a.config(ctx, id)
	if err == nil && lines == nil { // 新しい端末は、仮の線を 1 本持たせて、停止のまま待たせる（管理画面で開始するまで送らない）
		err = a.putLines(ctx, id, json.RawMessage(defaultLines), false)
	}
	return obj{"ok": true, "id": id}, err
}

func (a *app) deleteDevice(ctx context.Context, q query, _ body) (any, error) {
	id := q["id"]
	if _, err := a.device(ctx, id); err != nil {
		return nil, err
	}
	for _, k := range [][2]string{{"_devices", id}, {id, "config"}, {id, "config_off"}, {id, "snapshot"}} {
		if err := a.table.Delete(ctx, k[0], k[1]); err != nil {
			return nil, err
		}
	}
	return ok, a.reset(ctx, id)
}

// passes は、1 件の記録の中の通過（新しい順）。data は通過の配列（15 秒ぶん、古い順）。前の形は、1 件に通過が 1 つ。
func passes(data string) ([]json.RawMessage, error) {
	if !strings.HasPrefix(data, "[") {
		return []json.RawMessage{json.RawMessage(data)}, nil
	}
	var list []json.RawMessage
	err := json.Unmarshal([]byte(data), &list)
	slices.Reverse(list)
	return list, err
}

// crossings は、1 台の通過の記録（新しい順）。
func (a *app) crossings(ctx context.Context, id string, limit int) ([]db.Item, error) {
	out, err := a.table.Query(ctx, &dynamodb.QueryInput{TableName: a.table.Name, KeyConditionExpression: aws.String("pk = :p AND begins_with(sk, :x)"),
		ScanIndexForward: aws.Bool(false), Limit: aws.Int32(int32(limit)), ExpressionAttributeValues: db.Item{":p": db.S(id), ":x": db.S("x#")}})
	if err != nil {
		return nil, err
	}
	return out.Items, nil
}

func (a *app) getDevice(ctx context.Context, q query, _ body) (any, error) {
	item, err := a.device(ctx, q["id"])
	if err != nil {
		return nil, err
	}
	out := struct {
		device
		Lines      json.RawMessage   `json:"lines"`
		Now        int64             `json:"now"`
		Crossings  []json.RawMessage `json:"crossings"`
		SnapshotTS int64             `json:"snapshot_ts"`
		Snapshot   string            `json:"snapshot,omitempty"`
	}{device: deviceInfo(item), Crossings: []json.RawMessage{}}
	if out.Lines, out.Enabled, err = a.config(ctx, out.ID); err != nil {
		return nil, err
	}
	if out.Lines == nil {
		out.Lines = json.RawMessage("[]")
	}
	if out.counts, err = a.counts(ctx, out.ID); err != nil {
		return nil, err
	}
	rows, err := a.crossings(ctx, out.ID, 50)
	if err != nil {
		return nil, err
	}
	for _, r := range rows {
		list, err := passes(db.Str(r, "data"))
		if err != nil {
			return nil, err
		}
		out.Crossings = append(out.Crossings, list...)
	}
	out.Crossings = out.Crossings[:min(50, len(out.Crossings))]
	snap, err := a.table.Get(ctx, out.ID, "snapshot", "")
	if err != nil {
		return nil, err
	}
	if snap != nil {
		out.SnapshotTS = db.Int(snap, "ts")
		if q["since"] != strconv.FormatInt(out.SnapshotTS, 10) { // 変わったときだけ画像を返す
			out.Snapshot = db.Str(snap, "jpeg")
		}
	}
	out.Now = nowMS()
	return out, nil
}

type crossing struct {
	ID        string `json:"id"`
	CameraID  string `json:"camera_id"`
	Name      string `json:"name"`
	Floor     int64  `json:"floor"`
	TS        int64  `json:"ts_ms"`
	Direction string `json:"direction"`
	TrackID   int64  `json:"track_id"`
	LineName  string `json:"line_name"`
}

// listCrossings は通過の記録（新しい順）。camera_id が無ければ、全端末ぶん。
func (a *app) listCrossings(ctx context.Context, q query, _ body) (any, error) {
	limit, err := strconv.Atoi(cmp.Or(q["limit"], "100"))
	if err != nil {
		return nil, fail{400, "limit は整数"}
	}
	limit = max(1, min(limit, 200))
	var items []db.Item
	if only := q["camera_id"]; only != "" {
		item, err := a.device(ctx, only)
		if err != nil {
			return nil, err
		}
		items = []db.Item{item}
	} else if items, err = a.table.All(ctx, "_devices", ""); err != nil {
		return nil, err
	}
	rows := []crossing{}
	for _, item := range items {
		d := deviceInfo(item)
		found, err := a.crossings(ctx, d.ID, limit)
		if err != nil {
			return nil, err
		}
		for _, it := range found {
			list, err := passes(db.Str(it, "data"))
			if err != nil {
				return nil, err
			}
			for i, one := range list {
				var c struct {
					TS      int64  `json:"ts_ms"`
					Dir     string `json:"dir"`
					TrackID int64  `json:"track_id"`
					Line    string `json:"line"`
				}
				if err := json.Unmarshal(one, &c); err != nil {
					return nil, err
				}
				rows = append(rows, crossing{fmt.Sprintf("%s#%s#%d", d.ID, db.Str(it, "sk"), i), d.ID, d.Name, d.Floor, c.TS, c.Dir, c.TrackID, c.Line})
			}
		}
	}
	slices.SortStableFunc(rows, func(x, y crossing) int { return cmp.Compare(y.TS, x.TS) })
	return obj{"crossings": rows[:min(limit, len(rows))]}, nil
}

// cleanLines は、送られてきた線を確かめて、保存する形にそろえる。
func cleanLines(raw json.RawMessage) (json.RawMessage, error) {
	var in []json.RawMessage
	if err := json.Unmarshal(raw, &in); err != nil || len(in) < 1 || len(in) > 12 {
		return nil, fail{400, "線は 1〜12 本"}
	}
	out := make([]line, len(in))
	for i, one := range in {
		var l struct {
			Name string
			Line [][]float64
		}
		if err := json.Unmarshal(one, &l); err != nil || len(l.Line) != 2 || len(l.Line[0]) != 2 || len(l.Line[1]) != 2 {
			return nil, fail{400, "線の形式が違います"}
		}
		pts := [][2]float64{{round4(l.Line[0][0]), round4(l.Line[0][1])}, {round4(l.Line[1][0]), round4(l.Line[1][1])}}
		for _, v := range []float64{pts[0][0], pts[0][1], pts[1][0], pts[1][1]} {
			if v < 0 || v > 1 || pts[0] == pts[1] {
				return nil, fail{400, "線は画面の中に、長さのあるものを引いてください"}
			}
		}
		out[i] = line{fmt.Sprintf("l%d", i+1), cut(cmp.Or(l.Name, fmt.Sprintf("線%d", i+1)), 20), pts}
	}
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	err := enc.Encode(out)
	return bytes.TrimSpace(buf.Bytes()), err
}

func (a *app) saveLines(ctx context.Context, _ query, b body) (any, error) {
	id := b.str("id")
	if _, err := a.device(ctx, id); err != nil {
		return nil, err
	}
	_, enabled, err := a.config(ctx, id)
	if err != nil {
		return nil, err
	}
	lines, err := cleanLines(b["lines"])
	if err != nil {
		return nil, err
	}
	return ok, a.putLines(ctx, id, lines, enabled)
}

func (a *app) setEnabled(ctx context.Context, _ query, b body) (any, error) {
	id := b.str("id")
	var enabled bool
	if err := json.Unmarshal(b["enabled"], &enabled); err != nil {
		return nil, fail{400, "enabled は true か false"}
	}
	if _, err := a.device(ctx, id); err != nil {
		return nil, err
	}
	lines, _, err := a.config(ctx, id)
	if err != nil {
		return nil, err
	}
	if lines == nil {
		lines = json.RawMessage(defaultLines)
	}
	if err := a.putLines(ctx, id, lines, enabled); err != nil {
		return nil, err
	}
	old := "config"
	if enabled {
		old = "config_off"
	}
	return ok, a.table.Delete(ctx, id, old)
}

func (a *app) reset(ctx context.Context, id string) error {
	rows, err := a.table.All(ctx, id, "x#")
	if err != nil {
		return err
	}
	for _, r := range rows {
		if err := a.table.Delete(ctx, id, db.Str(r, "sk")); err != nil {
			return err
		}
	}
	return a.table.Delete(ctx, id, "state")
}

func (a *app) resetCounts(ctx context.Context, _ query, b body) (any, error) {
	if _, err := a.device(ctx, b.str("id")); err != nil {
		return nil, err
	}
	return ok, a.reset(ctx, b.str("id"))
}

// setTime は、端末の項目 name に今の時刻を書く。
func (a *app) setTime(ctx context.Context, id, name string) error {
	_, err := a.table.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: a.table.Name, Key: db.Key("_devices", id),
		UpdateExpression: aws.String("SET " + name + " = :t"), ExpressionAttributeValues: db.Item{":t": db.N(nowMS())}})
	return err
}

func (a *app) requestSnapshot(ctx context.Context, _ query, b body) (any, error) {
	if _, err := a.device(ctx, b.str("id")); err != nil {
		return nil, err
	}
	return ok, a.setTime(ctx, b.str("id"), "snap_req")
}

// round4 は小数 4 桁に丸める。
func round4(v float64) float64 {
	r, _ := strconv.ParseFloat(strconv.FormatFloat(v, 'f', 4, 64), 64)
	return r
}

// cut は先頭の n 文字。
func cut(s string, n int) string {
	if r := []rune(s); len(r) > n {
		return string(r[:n])
	}
	return s
}

func randomHex(n int) string {
	b := make([]byte, n)
	rand.Read(b)
	return hex.EncodeToString(b)
}
