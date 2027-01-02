package main

// State は、次の回まで覚えておくこと（DynamoDB の pk=_scaler sk=state に JSON で置く）。時刻は秒。
type State struct {
	Target     int   `json:"target"`
	GrownAt    int64 `json:"grown_at"`
	LowSince   int64 `json:"low_since"`
	ShortSince int64 `json:"short_since"`
	Closed     bool  `json:"closed"`
	// 障害の見張り（watch.go）
	Seen      map[string]int64 `json:"seen,omitempty"`       // EC2 ごとの、動き始めたのに気づいた時刻
	Avoid     map[string]int64 `json:"avoid,omitempty"`      // 避けている AZ と、その期限
	DownSince int64            `json:"down_since,omitempty"` // 誰も処理できなくなった時刻
	// 監視ツール（../monitor）に見せるための設定。判断には使わない
	Max       int   `json:"max"`
	StopBytes int64 `json:"stop_bytes"`
	StopCount int   `json:"stop_count"`
}

// Limits は、台数と受付の上限。
type Limits struct {
	Max       int   // EC2 の上限
	PerWorker int   // EC2 1 台で受け持つ端末の数。実力は毎秒 約 78 枚（1 台 毎秒 4 枚で 19 台ぶん）。起動中にたまった分を追いつく余裕を見て 15 台で割る
	Shrink    int64 // 余っている状態がこれだけ続いたら、1 台までは減らす（秒）
	Grace     int64 // 端末が 1 台もない状態がこれだけ続いたら、最後の 1 台も消す（秒）
	StopBytes int64
	StopCount int
}

// backlog は 1 台あたりのたまり（1 つ = 15 秒ぶん、1 台で毎秒 約 1 個）。これより多ければ増やす。
// 15 台ぶんが起動を 1 分待つと 60 個ほどたまるが、1 台で追いつけるので、それより多くする。
const backlog = 50

// decide は、欲しい台数（Target）を決めた次の状態を返す。AWS を触らない計算だけ。
func (l Limits) decide(now int64, phones, queued, running int, s State) State {
	need := (phones + l.PerWorker - 1) / l.PerWorker
	if s.Target > 0 && queued > 0 { // 動いている間は、たまった分を処理し終えるまで残す
		need = max(need, 1)
	}
	// 全員が起動し終えて 1 分たっても、たまりが多ければ 1 台足す
	if s.Target > 0 && running >= s.Target && queued > backlog*s.Target && now-s.GrownAt > 60 {
		need = max(need, s.Target+1)
	}
	// ふだん残っているのは、1 端末につき 1〜2 個まで。それより多い間は、追いつくまで減らさない
	if queued > 2*phones && phones > 0 {
		need = max(need, s.Target)
	}
	need = min(need, l.Max)
	switch {
	case need > s.Target:
		s.Target, s.GrownAt, s.LowSince = need, now, 0
	case need == s.Target:
		s.LowSince = 0
	case s.LowSince == 0:
		s.LowSince = now
	case need == 0 && now-s.LowSince >= l.Grace:
		s.Target, s.LowSince = 0, 0
	case s.Target > max(need, 1) && now-s.LowSince >= l.Shrink:
		s.Target = max(need, 1)
		if need > 0 {
			s.LowSince = 0
		}
	}
	return s
}

// shouldClose は、受付を止めておくべきか。半分を下回るまで再開しないのは、止める・戻すを細かく繰り返さないため。
func (l Limits) shouldClose(size int64, count int, closed bool) bool {
	if closed {
		return size*2 >= l.StopBytes || count*2 >= l.StopCount
	}
	return size >= l.StopBytes || count >= l.StopCount
}
