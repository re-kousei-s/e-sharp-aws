// 認識用 EC2 の台数を管理する Lambda（hdt-scaler）。必要な台数は、ここだけで計算する（バックエンドからは呼ばない）。
//
// 動くとき：DynamoDB の変更（Streams。認識の ON/OFF と、端末の接続の記録）と、1 分ごとの見回り。
// EC2 が止まった・スポットの回収が予告された、という EventBridge の通知でも動く（Auto Scaling が自分で気づくのは 1〜2 分後と遅いため）。
// 数える端末：認識が ON（sk=config がある）で、いまつながっているもの。1 台もなければ、S3 に何があっても起動しない。
//
//	数える端末がある → EC2 を起動する（20 秒ほど）
//	増やす           → すぐ（端末の数と、S3 のたまり具合で決める）
//	減らす           → 余っている状態が SHRINK_SEC 続いたら、1 台を残して減らす
//	0 台にする       → 端末が 1 台もない状態が GRACE_SEC 続いたら、最後の 1 台も消す（EC2 は停止ではなく削除）
//	落ちたとき       → 必要な台数と実際を毎回比べ、足りない分を補う
//
// S3 の見張り：たまりが STOP_MB か STOP_COUNT を超えたら、API Gateway の受付（POST /frames）だけを止める（スマホには 429 が返り、
// 手元にためて送り直す）。どちらも半分を下回ったら、自動で再開する。端末の一覧や管理画面は止めない。
//
// 障害の見張り（watch.go）：動いているのに映像を処理していない EC2 は入れ替え、その AZ を 15 分避けて、ほかの AZ に立てる。
// 誰も処理できない状態が DOWN_SEC 続いたら、受付を止める。処理が戻れば、自動で再開する。
//
// スポットで立てるのが基本。SPOT_WAIT_SEC たっても足りなければ、足りない分をオンデマンドで立てる。
// DynamoDB：pk=_scaler sk=state（前回の判断）/ pk=_devices・pk=端末ID sk=config（読むだけ）/ pk=_workers（起動の記録。0 台で消す）
package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"slices"
	"strings"
	"time"

	"github.com/aws/aws-lambda-go/lambda"
	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/config"
	"github.com/aws/aws-sdk-go-v2/service/apigateway"
	gwtypes "github.com/aws/aws-sdk-go-v2/service/apigateway/types"
	"github.com/aws/aws-sdk-go-v2/service/autoscaling"
	astypes "github.com/aws/aws-sdk-go-v2/service/autoscaling/types"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	ddbtypes "github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	"github.com/aws/aws-sdk-go-v2/service/s3"

	"hdt-lambda/internal/db"
)

const seenSec = 60 // 問い合わせがこれだけ途切れた端末は、つながっていないとみなす（端末は 10 秒ごとに記録される）

type scaler struct {
	Limits
	table                  db.Table
	s3                     *s3.Client
	asg                    *autoscaling.Client
	gw                     *apigateway.Client
	bucket, spot, ondemand string
	api, stage             string
	rate, burst            string // 受付のふだんの上限（1 秒あたりの回数・瞬間の回数）
	spotWait, downSec      int64
	subnets                map[string]string // AZ → サブネット
}

// result は、ログと手動で呼んだときに見るもの。
type result struct {
	Phones int            `json:"phones"`
	Queued int            `json:"queued"`
	MB     float64        `json:"mb"`
	Alive  map[string]int `json:"alive"`
	Want   map[string]int `json:"want"`
	State  State          `json:"state"`
}

// phones は、認識が ON で、いまつながっている台数。
func (a *scaler) phones(ctx context.Context, now int64) (int, error) {
	devices, err := a.table.All(ctx, "_devices", "")
	if err != nil {
		return 0, err
	}
	n := 0
	for _, d := range devices {
		if now*1000-db.Int(d, "last_seen") > seenSec*1000 {
			continue
		}
		cfg, err := a.table.Get(ctx, db.Str(d, "sk"), "config", "sk")
		if err != nil {
			return 0, err
		}
		if cfg != nil {
			n++
		}
	}
	return n, nil
}

// measure は S3 にたまった（バイト数, 個数）と、端末ごとの一番古いものが届いた時刻。受付を止める量を超えたと分かったら、そこで数えるのをやめる。
func (a *scaler) measure(ctx context.Context) (size int64, count int, oldest map[string]int64, err error) {
	oldest = map[string]int64{}
	for pages := s3.NewListObjectsV2Paginator(a.s3, &s3.ListObjectsV2Input{Bucket: &a.bucket}); pages.HasMorePages(); {
		page, err := pages.NextPage(ctx)
		if err != nil {
			return 0, 0, nil, err
		}
		for _, o := range page.Contents {
			size, count = size+aws.ToInt64(o.Size), count+1
			if part := strings.Split(aws.ToString(o.Key), "/"); len(part) == 3 && o.LastModified != nil { // q/端末ID/端末ID-時刻
				if at, ok := oldest[part[1]]; !ok || o.LastModified.Unix() < at {
					oldest[part[1]] = o.LastModified.Unix()
				}
			}
		}
		if size >= a.StopBytes || count >= a.StopCount {
			break
		}
	}
	return size, count, oldest, nil
}

// leases は、端末ごとの「処理中」の札。
func (a *scaler) leases(ctx context.Context) (map[string]lease, error) {
	rows, err := a.table.All(ctx, "_leases", "")
	if err != nil {
		return nil, err
	}
	out := map[string]lease{}
	for _, r := range rows {
		instance, _, _ := strings.Cut(db.Str(r, "owner"), "#")
		out[db.Str(r, "sk")] = lease{instance, int64(db.Float(r, "until"))}
	}
	return out, nil
}

// place は、EC2 を立てる AZ を切り替える。
func (a *scaler) place(ctx context.Context, groups map[string]astypes.AutoScalingGroup, zones []string) error {
	var ids []string
	for _, z := range zones {
		ids = append(ids, a.subnets[z])
	}
	slices.Sort(ids)
	for name, g := range groups {
		now := strings.Split(aws.ToString(g.VPCZoneIdentifier), ",")
		slices.Sort(now)
		if slices.Equal(now, ids) {
			continue
		}
		if _, err := a.asg.UpdateAutoScalingGroup(ctx, &autoscaling.UpdateAutoScalingGroupInput{AutoScalingGroupName: &name,
			VPCZoneIdentifier: aws.String(strings.Join(ids, ","))}); err != nil {
			return err
		}
		fmt.Println("使う AZ を変えた", name, zones)
	}
	return nil
}

// gate は受付を止める・再開する。変わった後の状態を返す（失敗したら元のまま返し、次の回でやり直す。台数の管理は止めない）。
func (a *scaler) gate(ctx context.Context, size int64, count int, down, closed bool) bool {
	want := down || a.shouldClose(size, count, closed)
	if want == closed {
		return closed
	}
	rate, burst, word := a.rate, a.burst, "受付を再開した"
	if want {
		rate, burst, word = "0", "0", "受付を止めた"
	}
	op := func(name, value string) gwtypes.PatchOperation {
		return gwtypes.PatchOperation{Op: gwtypes.OpReplace, Path: aws.String("/~1frames/POST/throttling/" + name), Value: &value}
	}
	_, err := a.gw.UpdateStage(ctx, &apigateway.UpdateStageInput{RestApiId: &a.api, StageName: &a.stage,
		PatchOperations: []gwtypes.PatchOperation{op("rateLimit", rate), op("burstLimit", burst)}})
	if err != nil {
		fmt.Println("受付を切り替えられない", err)
		return closed
	}
	fmt.Printf("%s %.1fMB %d 個\n", word, float64(size)/1e6, count)
	return want
}

func (a *scaler) groups(ctx context.Context) (map[string]astypes.AutoScalingGroup, error) {
	out, err := a.asg.DescribeAutoScalingGroups(ctx, &autoscaling.DescribeAutoScalingGroupsInput{AutoScalingGroupNames: []string{a.spot, a.ondemand}})
	if err != nil {
		return nil, err
	}
	groups := map[string]astypes.AutoScalingGroup{}
	for _, g := range out.AutoScalingGroups {
		groups[*g.AutoScalingGroupName] = g
	}
	for _, name := range []string{a.spot, a.ondemand} {
		if _, ok := groups[name]; !ok { // 無いまま進むと 0 台と間違える
			return nil, fmt.Errorf("Auto Scaling グループ %s がありません", name)
		}
	}
	return groups, nil
}

// replace は、落ちた（落ちる）EC2 を Auto Scaling に伝えて、すぐ代わりを立てさせる。減らしている途中のものには何もしない。
func (a *scaler) replace(ctx context.Context, id string) (string, error) {
	groups, err := a.groups(ctx)
	if err != nil {
		return "", err
	}
	for _, g := range groups {
		for _, i := range g.Instances {
			if aws.ToString(i.InstanceId) != id || i.LifecycleState != astypes.LifecycleStateInService {
				continue
			}
			_, err := a.asg.SetInstanceHealth(ctx, &autoscaling.SetInstanceHealthInput{InstanceId: &id,
				HealthStatus: aws.String("Unhealthy"), ShouldRespectGracePeriod: aws.Bool(false)})
			if err != nil {
				return "", err
			}
			fmt.Println("代わりを頼んだ", id)
			return "replaced", nil
		}
	}
	return "ignored", nil
}

func (a *scaler) patrol(ctx context.Context) (*result, error) {
	now := time.Now().Unix()
	item, err := a.table.Get(ctx, "_scaler", "state", "")
	if err != nil {
		return nil, err
	}
	var s State
	if item != nil {
		if err := json.Unmarshal([]byte(db.Str(item, "data")), &s); err != nil {
			return nil, fmt.Errorf("前回の状態を読めない: %w", err)
		}
	}
	version := db.Int(item, "version")
	size, queued, oldest, err := a.measure(ctx)
	if err != nil {
		return nil, err
	}
	groups, err := a.groups(ctx)
	if err != nil {
		return nil, err
	}
	alive, running := map[string]int{}, 0
	var workers []worker
	for name, g := range groups {
		alive[name] = 0
		for _, i := range g.Instances {
			if i.LifecycleState == astypes.LifecycleStateInService {
				alive[name]++
				running++
				workers = append(workers, worker{aws.ToString(i.InstanceId), aws.ToString(i.AvailabilityZone)})
			}
		}
	}
	phones, err := a.phones(ctx, now)
	if err != nil {
		return nil, err
	}
	s = a.decide(now, phones, queued, running, s)
	zones, stuck := zoneNames(a.subnets), []string(nil)
	leases, err := a.leases(ctx)
	if err != nil {
		return nil, err
	}
	s, stuck = s.watch(now, workers, oldest, leases, zones)
	s.Max, s.StopBytes, s.StopCount = a.Max, a.StopBytes, a.StopCount

	// スポットが足りない状態が続いたら、足りない分だけオンデマンド。スポットが戻ったら、オンデマンドを減らす
	if alive[a.spot] >= s.Target {
		s.ShortSince = 0
	} else if s.ShortSince == 0 {
		s.ShortSince = now
	}
	want := map[string]int{a.spot: s.Target, a.ondemand: 0}
	if s.ShortSince > 0 && now-s.ShortSince >= a.spotWait {
		want[a.ondemand] = s.Target - alive[a.spot]
	}

	s.Closed = a.gate(ctx, size, queued, s.DownSince > 0 && now-s.DownSince >= a.downSec, s.Closed)
	data, err := json.Marshal(s)
	if err != nil {
		return nil, err
	}
	row := db.Key("_scaler", "state")
	row["data"], row["version"] = db.S(string(data)), db.N(version+1)
	if _, err := a.table.PutItem(ctx, &dynamodb.PutItemInput{TableName: a.table.Name, Item: row,
		ConditionExpression:       aws.String("attribute_not_exists(version) OR version = :v"),
		ExpressionAttributeValues: db.Item{":v": db.N(version)}}); err != nil {
		return nil, err
	}
	if len(zones) > 0 { // 先に AZ を切り替える。代わりが同じところに立たないように
		if err := a.place(ctx, groups, s.open(zones)); err != nil {
			return nil, err
		}
	}
	for _, id := range stuck {
		fmt.Println("処理していない EC2 を入れ替える", id)
		if _, err := a.replace(ctx, id); err != nil {
			return nil, err
		}
	}
	for name, n := range want {
		if int(aws.ToInt32(groups[name].DesiredCapacity)) == n {
			continue
		}
		if _, err := a.asg.SetDesiredCapacity(ctx, &autoscaling.SetDesiredCapacityInput{AutoScalingGroupName: &name,
			DesiredCapacity: aws.Int32(int32(n)), HonorCooldown: aws.Bool(false)}); err != nil {
			return nil, err
		}
	}
	if s.Target == 0 && running == 0 {
		old, err := a.table.All(ctx, "_workers", "")
		if err != nil {
			return nil, err
		}
		for _, w := range old {
			if err := a.table.Delete(ctx, "_workers", db.Str(w, "sk")); err != nil {
				return nil, err
			}
		}
	}
	return &result{phones, queued, math.Round(float64(size)/1e5) / 10, alive, want, s}, nil
}

func (a *scaler) handle(ctx context.Context, e struct {
	Source string `json:"source"`
	Detail struct {
		InstanceID string `json:"instance-id"`
	} `json:"detail"`
}) (any, error) {
	if e.Source == "aws.ec2" {
		return a.replace(ctx, e.Detail.InstanceID)
	}
	for range 3 {
		out, err := a.patrol(ctx)
		var raced *ddbtypes.ConditionalCheckFailedException
		if errors.As(err, &raced) { // 同時に動いたほかの回が先に決めた。新しい状態で計算し直す
			time.Sleep(500 * time.Millisecond)
			continue
		}
		if err != nil {
			return nil, err
		}
		line, _ := json.Marshal(out)
		fmt.Println(string(line))
		return out, nil
	}
	return "busy", nil
}

func main() {
	cfg, err := config.LoadDefaultConfig(context.Background())
	if err != nil {
		panic(err)
	}
	subnets := map[string]string{}
	for _, x := range strings.Split(db.Env("SUBNETS", ""), ",") { // ap-northeast-1a=subnet-xxx,…
		if zone, id, ok := strings.Cut(x, "="); ok {
			subnets[zone] = id
		}
	}
	a := &scaler{
		Limits: Limits{Max: db.EnvInt("MAX_WORKERS", 4), PerWorker: db.EnvInt("PHONES_PER_WORKER", 10), Shrink: int64(db.EnvInt("SHRINK_SEC", 120)), Grace: int64(db.EnvInt("GRACE_SEC", 600)),
			StopBytes: int64(db.EnvInt("STOP_MB", 5000)) * 1e6, StopCount: db.EnvInt("STOP_COUNT", 20000)},
		table: db.New(cfg), s3: s3.NewFromConfig(cfg), asg: autoscaling.NewFromConfig(cfg), gw: apigateway.NewFromConfig(cfg),
		bucket: db.Must("FRAMES_BUCKET"), spot: db.Must("ASG_SPOT"), ondemand: db.Must("ASG_ONDEMAND"),
		api: db.Must("API_ID"), stage: db.Env("STAGE", "v1"), rate: db.Env("RATE", "100"), burst: db.Env("BURST", "50"),
		spotWait: int64(db.EnvInt("SPOT_WAIT_SEC", 180)), downSec: int64(db.EnvInt("DOWN_SEC", 600)), subnets: subnets,
	}
	lambda.Start(a.handle)
}
