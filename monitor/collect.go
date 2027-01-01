package main

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"os"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"
)

const (
	fastEvery = 5 * time.Second  // EC2 の数と、Lambda の実行ログ
	slowEvery = 10 * time.Second // スマホ・S3・台数管理の判断
	pastEvery = time.Minute      // CloudWatch（読むたびに少し料金がかかる）・Lambda の一覧・EC2 の増減の記録
	idleAfter = 20 * time.Second // 画面からの読み込みがこれだけ途切れたら、休む
	logWindow = 10 * time.Minute // Lambda の実行ログを覚えておく長さ
	minutes   = 60               // グラフの長さ
	maxKeys   = 5000             // S3 は、ここまでしか数えない
)

// live は、いまの構成で使っている Lambda（実行ログを読む）。ほかは、止めてある昔の構成のもの。
// 画面の中では hdt-… の名前で扱い、AWS に聞くときだけ、実際の名前（NAME-…）にする。
var live = []string{"hdt-admin", "hdt-auth", "hdt-scaler"}

var prefix = env("NAME", "hdt")

func realName(name string) string { return prefix + strings.TrimPrefix(name, "hdt") }

type phone struct {
	ID       string `json:"id"`
	Name     string `json:"name"`
	LastSeen int64  `json:"last_seen"`
	Enabled  bool   `json:"enabled"`
	In       int64  `json:"in"`
	Out      int64  `json:"out"`
	LastTS   int64  `json:"last_ts"` // 処理し終えた、一番新しい映像の撮影時刻
	Queued   int    `json:"queued"`
	Worker   string `json:"worker"` // 最後に処理した EC2
}

type instance struct {
	ID     string `json:"id"`
	Name   string `json:"name"`
	Type   string `json:"type"`
	Zone   string `json:"zone"`
	State  string `json:"state"` // pending・running・shutting-down・stopping・stopped
	Spot   bool   `json:"spot"`
	Worker bool   `json:"worker"` // 認識用（Auto Scaling のもの）
	Ready  bool   `json:"ready"`  // 認識のプログラムが動き始めた
	Since  int64  `json:"since"`
}

type queue struct {
	Count  int   `json:"count"`
	Bytes  int64 `json:"bytes"`
	Oldest int64 `json:"oldest"`
	More   bool  `json:"more"` // 数えきれなかった
}

// run は Lambda の 1 回の実行。
type run struct {
	End    int64   `json:"end"`
	MS     float64 `json:"ms"`
	Failed bool    `json:"failed"`
}

type activity struct {
	At     int64  `json:"at"`
	ID     string `json:"id"`
	Up     bool   `json:"up"`
	Spot   bool   `json:"spot"`
	OK     bool   `json:"ok"`
	Failed bool   `json:"failed"`
	Why    string `json:"why"`
}

type history struct {
	Start      int64                           `json:"start"` // 値の最初の 1 分
	Functions  map[string]map[string][]float64 `json:"functions"`
	API        map[string][]float64            `json:"api"`
	Activities []activity                      `json:"activities"` // EC2 の増減（新しい順）
}

// data は画面に渡すもの。
type data struct {
	Now       int64             `json:"now"`
	Ready     bool              `json:"ready"` // ひととおり読み終えた
	Errors    map[string]string `json:"errors"`
	Instances []instance        `json:"instances"`
	Runs      map[string][]run  `json:"runs"` // 直近 10 分の実行
	Phones    []phone           `json:"phones"`
	PhonesAt  int64             `json:"phones_at"` // スマホを読んだ時刻。接続中かは、この時刻との差で決める
	Queue     queue             `json:"queue"`
	Scaler    json.RawMessage   `json:"scaler"`
	History   *history          `json:"history"`
	LambdaAll []string          `json:"lambda_all"`
}

type collector struct {
	mu       sync.Mutex
	d        data
	done     map[string]bool
	lastLook time.Time
	wake     chan struct{}
	waiting  map[string]int  // 端末ごとの、S3 にある映像の数
	started  map[string]bool // 認識のプログラムが動き始めた EC2
	seen     map[string]bool // 数え終えた実行ログ

	table, bucket, apiName, stage, spot, ondemand string
}

func newCollector() *collector {
	c := &collector{d: data{Errors: map[string]string{}, Runs: map[string][]run{}, Scaler: json.RawMessage("{}"),
		Instances: []instance{}, Phones: []phone{}, LambdaAll: []string{}},
		done: map[string]bool{}, started: map[string]bool{}, seen: map[string]bool{}, wake: make(chan struct{}, 1),
		table: env("TABLE", prefix), bucket: os.Getenv("FRAMES_BUCKET"), apiName: env("API_NAME", prefix+"-ingest-rest"),
		stage: env("STAGE", "v1"), spot: env("ASG_SPOT", prefix+"-worker-spot"), ondemand: env("ASG_ONDEMAND", prefix+"-worker-ondemand")}
	go c.loop()
	return c
}

// watched は、画面が読みに来た印。休んでいたら起こす。
func (c *collector) watched() {
	c.mu.Lock()
	c.lastLook = time.Now()
	c.mu.Unlock()
	select {
	case c.wake <- struct{}{}:
	default:
	}
}

func (c *collector) snapshot() data {
	c.mu.Lock()
	defer c.mu.Unlock()
	d := c.d
	d.Now, d.Ready = time.Now().UnixMilli(), len(c.done) == len(c.jobs())
	d.Errors, d.Runs = map[string]string{}, map[string][]run{}
	for k, v := range c.d.Errors {
		d.Errors[k] = v
	}
	for k, v := range c.d.Runs {
		d.Runs[k] = slices.Clone(v)
	}
	d.Instances = slices.Clone(c.d.Instances)
	for i := range d.Instances {
		d.Instances[i].Ready = c.started[d.Instances[i].ID]
	}
	d.Phones = slices.Clone(c.d.Phones)
	for i := range d.Phones {
		d.Phones[i].Queued = c.waiting[d.Phones[i].ID]
	}
	return d
}

type job struct {
	name  string
	every time.Duration
	run   func(context.Context) error
}

func (c *collector) jobs() []job {
	list := []job{{"EC2", fastEvery, c.ec2}, {"スマホと台数管理", slowEvery, c.dynamo}, {"S3", slowEvery, c.s3},
		{"CloudWatch", pastEvery, c.past}, {"Lambda の一覧", pastEvery, c.functions}}
	for _, name := range live {
		list = append(list, job{name + " のログ", fastEvery, func(ctx context.Context) error { return c.logs(ctx, name) }})
	}
	return list
}

func (c *collector) loop() {
	next, busy := map[string]time.Time{}, map[string]bool{}
	tick := time.NewTicker(time.Second)
	for {
		select {
		case <-tick.C:
		case <-c.wake:
		}
		c.mu.Lock()
		if time.Since(c.lastLook) < idleAfter {
			for _, j := range c.jobs() {
				if busy[j.name] || time.Now().Before(next[j.name]) {
					continue
				}
				busy[j.name], next[j.name] = true, time.Now().Add(j.every)
				go func() {
					err := j.run(context.Background())
					c.mu.Lock()
					defer c.mu.Unlock()
					busy[j.name] = false
					if err == nil {
						c.done[j.name] = true
						delete(c.d.Errors, j.name)
						return
					}
					if c.d.Errors[j.name] != err.Error() {
						log.Println(err)
					}
					c.d.Errors[j.name] = err.Error()
				}()
			}
		}
		c.mu.Unlock()
	}
}

// ec2 は、いまある EC2（消えたものは除く）。
func (c *collector) ec2(ctx context.Context) error {
	var out struct {
		Reservations []struct {
			Instances []struct {
				InstanceID   string `json:"InstanceId"`
				InstanceType string
				LaunchTime   time.Time
				Lifecycle    string `json:"InstanceLifecycle"`
				State        struct{ Name string }
				Placement    struct{ AvailabilityZone string }
				Tags         []struct{ Key, Value string }
			}
		}
	}
	if err := aws(ctx, &out, "ec2", "describe-instances", "--filters", "Name=instance-state-name,Values=pending,running,shutting-down,stopping,stopped"); err != nil {
		return err
	}
	list := []instance{}
	for _, r := range out.Reservations {
		for _, i := range r.Instances {
			x := instance{ID: i.InstanceID, Type: i.InstanceType, Zone: i.Placement.AvailabilityZone, State: i.State.Name,
				Spot: i.Lifecycle == "spot", Since: i.LaunchTime.UnixMilli()}
			for _, t := range i.Tags {
				switch t.Key {
				case "Name":
					x.Name = t.Value
				case "aws:autoscaling:groupName":
					x.Worker = t.Value == c.spot || t.Value == c.ondemand
				}
			}
			list = append(list, x)
		}
	}
	slices.SortFunc(list, func(x, y instance) int { return cmp.Or(cmp.Compare(x.Since, y.Since), cmp.Compare(x.ID, y.ID)) })
	c.mu.Lock()
	c.d.Instances = list
	c.mu.Unlock()
	return nil
}

var reportRE = regexp.MustCompile(`^REPORT RequestId: (\S+)\s+Duration: ([\d.]+) ms`)

// parseReport は、Lambda が 1 回終わるごとに出すログ（REPORT …）を読む。
func parseReport(at int64, message string) (id string, r run, ok bool) {
	m := reportRE.FindStringSubmatch(message)
	if m == nil {
		return "", run{}, false
	}
	ms, _ := strconv.ParseFloat(m[2], 64)
	return m[1], run{End: at, MS: ms, Failed: strings.Contains(message, "Status: error") || strings.Contains(message, "Status: timeout")}, true
}

// logs は、Lambda の実行を実行ログから数える。CloudWatch の回数は 1〜3 分遅れるが、ログは数秒で出る。
func (c *collector) logs(ctx context.Context, name string) error {
	now := time.Now()
	from := now.Add(-logWindow)
	c.mu.Lock()
	if old := c.d.Runs[name]; c.done[name+" のログ"] && len(old) > 0 { // 2 回目からは、新しい分だけ（遅れて届くものがあるので、30 秒重ねる）
		if t := time.UnixMilli(old[len(old)-1].End).Add(-30 * time.Second); t.After(from) {
			from = t
		}
	}
	c.mu.Unlock()
	var out struct {
		Events []struct {
			Timestamp int64  `json:"timestamp"`
			Message   string `json:"message"`
		} `json:"events"`
	}
	err := aws(ctx, &out, "logs", "filter-log-events", "--log-group-name", "/aws/lambda/"+realName(name), "--filter-pattern", `"REPORT RequestId"`,
		"--start-time", strconv.FormatInt(from.UnixMilli(), 10), "--max-items", "5000")
	if err != nil && !strings.Contains(err.Error(), "ResourceNotFoundException") { // 一度も動いていなければ、ログの入れ物がまだない
		return err
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	runs := c.d.Runs[name]
	for _, e := range out.Events {
		if id, r, ok := parseReport(e.Timestamp, e.Message); ok && !c.seen[id] {
			c.seen[id] = true
			runs = append(runs, r)
		}
	}
	slices.SortFunc(runs, func(x, y run) int { return cmp.Compare(x.End, y.End) })
	oldest := now.Add(-logWindow).UnixMilli()
	c.d.Runs[name] = slices.DeleteFunc(runs, func(r run) bool { return r.End < oldest })
	if len(c.seen) > 50000 { // 増え続けないように。覚え直しになるので、実行の記録も作り直す
		c.seen, c.d.Runs = map[string]bool{}, map[string][]run{}
		for _, n := range live {
			delete(c.done, n+" のログ")
		}
	}
	return nil
}

// dynamo は、スマホ・台数管理の判断・EC2 の担当。
func (c *collector) dynamo(ctx context.Context) error {
	var base struct{ Items []row }
	if err := aws(ctx, &base, "dynamodb", "execute-statement", "--consistent-read", "--statement",
		fmt.Sprintf(`SELECT pk, sk, "data", "name", last_seen, "owner" FROM "%s" WHERE pk IN ('_devices', '_scaler', '_workers', '_leases')`, c.table)); err != nil {
		return err
	}
	scaler, started, holder, phones := json.RawMessage("{}"), map[string]bool{}, map[string]string{}, []phone{}
	for _, r := range base.Items {
		sk := r["sk"].S
		switch r["pk"].S {
		case "_scaler":
			if json.Valid([]byte(r["data"].S)) {
				scaler = json.RawMessage(r["data"].S)
			}
		case "_workers": // <インスタンスID>#<プロセス>
			id, _, _ := strings.Cut(sk, "#")
			started[id] = true
		case "_leases":
			holder[sk], _, _ = strings.Cut(r["owner"].S, "#")
		case "_devices":
			phones = append(phones, phone{ID: sk, Name: r["name"].S, LastSeen: r.num("last_seen")})
		}
	}
	for part := range slices.Chunk(phones, 50) { // 1 回に 100 行まで
		var keys []map[string]map[string]string
		for _, p := range part {
			for _, sk := range []string{"config", "state"} {
				keys = append(keys, map[string]map[string]string{"pk": {"S": p.ID}, "sk": {"S": sk}})
			}
		}
		request, err := json.Marshal(map[string]any{c.table: map[string]any{"Keys": keys, "ProjectionExpression": "pk, sk, n_in, n_out, last_ts"}})
		if err != nil {
			return err
		}
		var got struct{ Responses map[string][]row }
		if err := aws(ctx, &got, "dynamodb", "batch-get-item", "--request-items", string(request)); err != nil {
			return err
		}
		for _, r := range got.Responses[c.table] {
			for i := range part {
				if p := &part[i]; p.ID != r["pk"].S {
					continue
				} else if r["sk"].S == "config" { // 認識 OFF の端末は config が無い
					p.Enabled = true
				} else {
					p.In, p.Out, p.LastTS = r.num("n_in"), r.num("n_out"), r.num("last_ts")
				}
			}
		}
	}
	slices.SortFunc(phones, func(x, y phone) int { return cmp.Compare(x.Name, y.Name) })
	c.mu.Lock()
	defer c.mu.Unlock()
	for i := range phones {
		phones[i].Worker = holder[phones[i].ID]
	}
	c.d.Phones, c.d.PhonesAt, c.d.Scaler, c.started = phones, time.Now().UnixMilli(), scaler, started
	return nil
}

// s3 は映像のたまり。名前は q/<端末ID>/<端末ID>-<撮影時刻>
func (c *collector) s3(ctx context.Context) error {
	var out struct {
		Contents []struct {
			Key  string
			Size int64
		}
		NextToken string
	}
	if err := aws(ctx, &out, "s3api", "list-objects-v2", "--bucket", c.bucket, "--prefix", "q/", "--max-items", strconv.Itoa(maxKeys)); err != nil {
		return err
	}
	q, by := queue{Count: len(out.Contents), More: out.NextToken != ""}, map[string]int{}
	for _, o := range out.Contents {
		q.Bytes += o.Size
		if p := strings.Split(o.Key, "/"); len(p) == 3 {
			by[p[1]]++
		}
		if ts, err := strconv.ParseInt(o.Key[strings.LastIndex(o.Key, "-")+1:], 10, 64); err == nil && (q.Oldest == 0 || ts < q.Oldest) {
			q.Oldest = ts
		}
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	c.d.Queue, c.waiting = q, by
	return nil
}

func (c *collector) functions(ctx context.Context) error {
	var names []string
	if err := aws(ctx, &names, "lambda", "list-functions", "--query", "Functions[].FunctionName"); err != nil {
		return err
	}
	for i, n := range names { // 画面の中の名前にそろえる
		if j := slices.IndexFunc(live, func(l string) bool { return realName(l) == n }); j >= 0 {
			names[i] = live[j]
		}
	}
	slices.Sort(names)
	c.mu.Lock()
	c.d.LambdaAll = names
	c.mu.Unlock()
	return nil
}

// past は、直近 60 分の回数（CloudWatch）と、EC2 の増減の記録。
func (c *collector) past(ctx context.Context) error {
	end := time.Now().Truncate(time.Minute).Add(time.Minute)
	h := &history{Start: end.Add(-minutes * time.Minute).UnixMilli(), Functions: map[string]map[string][]float64{}, API: map[string][]float64{}}
	var wg sync.WaitGroup
	var metricsErr, activitiesErr error
	wg.Go(func() { metricsErr = c.metrics(ctx, h, end) })
	wg.Go(func() { h.Activities, activitiesErr = c.activities(ctx) })
	wg.Wait()
	if err := errors.Join(metricsErr, activitiesErr); err != nil {
		return err
	}
	c.mu.Lock()
	c.d.History = h
	c.mu.Unlock()
	return nil
}

func (c *collector) metrics(ctx context.Context, h *history, end time.Time) error {
	type dim struct{ Name, Value string }
	var queries []any
	var targets [][]float64
	add := func(namespace, metric, stat string, dims ...dim) []float64 {
		values := make([]float64, minutes)
		queries = append(queries, map[string]any{"Id": fmt.Sprintf("m%d", len(queries)), "MetricStat": map[string]any{
			"Metric": map[string]any{"Namespace": namespace, "MetricName": metric, "Dimensions": dims}, "Period": 60, "Stat": stat}})
		targets = append(targets, values)
		return values
	}
	for _, f := range live {
		h.Functions[f] = map[string][]float64{}
		for _, name := range []string{"Invocations", "Errors", "Throttles"} {
			h.Functions[f][strings.ToLower(name)] = add("AWS/Lambda", name, "Sum", dim{"FunctionName", realName(f)})
		}
	}
	for key, name := range map[string]string{"count": "Count", "e4xx": "4XXError", "e5xx": "5XXError"} {
		h.API[key] = add("AWS/ApiGateway", name, "Sum", dim{"ApiName", c.apiName}, dim{"Stage", c.stage})
	}
	text, err := json.Marshal(queries)
	if err != nil {
		return err
	}
	start := end.Add(-minutes * time.Minute)
	var out struct {
		MetricDataResults []struct {
			ID         string `json:"Id"`
			Timestamps []time.Time
			Values     []float64
		}
	}
	if err := aws(ctx, &out, "cloudwatch", "get-metric-data", "--start-time", start.UTC().Format(time.RFC3339), "--end-time", end.UTC().Format(time.RFC3339),
		"--metric-data-queries", string(text)); err != nil {
		return err
	}
	for _, r := range out.MetricDataResults {
		n, err := strconv.Atoi(strings.TrimPrefix(r.ID, "m"))
		if err != nil || n < 0 || n >= len(targets) {
			continue
		}
		for i, t := range r.Timestamps {
			if at := int(t.Sub(start) / time.Minute); at >= 0 && at < minutes && i < len(r.Values) {
				targets[n][at] = r.Values[i]
			}
		}
	}
	return nil
}

var (
	instanceRE = regexp.MustCompile(`i-[0-9a-f]{8,}`)
	desiredRE  = regexp.MustCompile(`desired capacity from (\d+) to (\d+)`)
)

// why は、Auto Scaling の英語の理由を短い日本語にする。
func why(cause string) string {
	low := strings.ToLower(cause)
	switch {
	case strings.Contains(low, "spot") && strings.Contains(low, "interrupt"):
		return "スポットが回収された"
	case strings.Contains(low, "unhealthy") || strings.Contains(low, "health check") || strings.Contains(low, "health-check"):
		return "EC2 が落ちた（入れ替え）"
	}
	if m := desiredRE.FindAllStringSubmatch(cause, -1); m != nil {
		last := m[len(m)-1]
		return fmt.Sprintf("台数管理が %s 台 → %s 台 に変えた", last[1], last[2])
	}
	return "そのほか"
}

// activities は EC2 の増減の記録（新しい順、グループごとに 50 件まで）。
func (c *collector) activities(ctx context.Context) ([]activity, error) {
	list := []activity{}
	for _, group := range []string{c.spot, c.ondemand} {
		var out struct {
			Activities []struct {
				Description, Cause, StatusCode, StatusMessage string
				StartTime                                     time.Time
			}
		}
		if err := aws(ctx, &out, "autoscaling", "describe-scaling-activities", "--auto-scaling-group-name", group, "--max-items", "50"); err != nil {
			return nil, err
		}
		for _, a := range out.Activities {
			x := activity{At: a.StartTime.UnixMilli(), ID: instanceRE.FindString(a.Description), Up: strings.HasPrefix(a.Description, "Launching"),
				Spot: group == c.spot, OK: a.StatusCode == "Successful", Failed: a.StatusCode == "Failed", Why: why(a.Cause)}
			if x.Failed { // 起動できない理由（スポットの空きがない、など）は、そのまま見せる
				x.Why = a.StatusMessage
			}
			list = append(list, x)
		}
	}
	slices.SortStableFunc(list, func(x, y activity) int { return cmp.Compare(y.At, x.At) })
	return list, nil
}
