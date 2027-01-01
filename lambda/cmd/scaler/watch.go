package main

import (
	"maps"
	"slices"
)

// EC2 やアベイラビリティーゾーン（AZ）の障害の見張り。
// EC2 は動いているように見えても、映像を処理していないことがある（AZ の中だけ通信が切れた、など）ので、実際の仕事ぶりで判断する。
const (
	oldSec   = 90  // 映像がこれだけ待たされ、誰も手を付けていなければ、おかしい
	startSec = 120 // 起動してこれだけは、判断しない
	quietSec = 60  // これだけ何も処理していない EC2 は、手が空いている
	avoidSec = 900 // 壊れた EC2 がいた AZ を、これだけ避ける
)

// worker は動いている EC2、lease は「この端末の映像はいま自分が処理中」という札（worker/src/aws/queue.rs）。時刻は秒。
type worker struct{ ID, Zone string }
type lease struct {
	Instance string
	Until    int64
}

// watch は、壊れている EC2 を返し、避ける AZ と、誰も処理できていない時間（DownSince）を更新する。AWS を触らない計算だけ。
// oldest は端末ごとの一番古い映像が S3 に届いた時刻、leases は端末ごとの札、zones は使える AZ の全部。
func (s State) watch(now int64, workers []worker, oldest map[string]int64, leases map[string]lease, zones []string) (State, []string) {
	busy, working := map[string]int64{}, false
	for _, l := range leases {
		busy[l.Instance] = max(busy[l.Instance], l.Until)
		working = working || l.Until > now-quietSec
	}
	waiting := false // 手の空いている EC2 が取れるのに、誰も取っていない映像がある
	for camera, at := range oldest {
		waiting = waiting || now-at > oldSec && leases[camera].Until < now-quietSec/2
	}

	seen, avoid := map[string]int64{}, map[string]int64{}
	for zone, until := range s.Avoid {
		if until > now {
			avoid[zone] = until
		}
	}
	var stuck []string
	for _, w := range workers {
		seen[w.ID] = now
		if at, ok := s.Seen[w.ID]; ok {
			seen[w.ID] = at
		}
		if waiting && now-seen[w.ID] >= startSec && busy[w.ID] < now-quietSec {
			stuck = append(stuck, w.ID)
			avoid[w.Zone] = now + avoidSec
		}
	}
	if !slices.ContainsFunc(zones, func(z string) bool { return avoid[z] == 0 }) { // 全部を避けたら、どこにも立てられない
		clear(avoid)
	}
	s.Seen, s.Avoid = seen, avoid

	if s.Target == 0 || working || len(workers) > 0 && !waiting {
		s.DownSince = 0
	} else if s.DownSince == 0 {
		s.DownSince = now
	}
	return s, stuck
}

// open は、いま EC2 を立ててよい AZ。
func (s State) open(zones []string) []string {
	return slices.DeleteFunc(slices.Clone(zones), func(z string) bool { _, ok := s.Avoid[z]; return ok })
}

func zoneNames(subnets map[string]string) []string { return slices.Sorted(maps.Keys(subnets)) }
