package main

import (
	"slices"
	"testing"
)

func TestWatch(t *testing.T) {
	zones := []string{"a", "c", "d"}
	a, c := worker{"i-a", "a"}, worker{"i-c", "c"}
	old, fresh := map[string]int64{"P1": 800}, map[string]int64{"P1": 990}
	const now = 1000
	started := map[string]int64{"i-a": 500, "i-c": 500}
	for _, x := range []struct {
		why     string
		workers []worker
		seen    map[string]int64
		oldest  map[string]int64
		leases  map[string]lease
		avoid   map[string]int64
		stuck   []string
		open    []string
		down    bool
	}{
		{"ふつうに処理中", []worker{a}, started, fresh, map[string]lease{"P1": {"i-a", 1005}}, nil, nil, zones, false},
		{"映像がなく、手が空いている", []worker{a}, started, nil, nil, nil, nil, zones, false},
		{"たまっているが、処理は続いている", []worker{a, c}, started, old, map[string]lease{"P1": {"i-a", 1005}}, nil, nil, zones, false},
		{"止まっている", []worker{a}, started, old, map[string]lease{"P1": {"i-a", 850}}, nil, []string{"i-a"}, []string{"c", "d"}, true},
		{"片方だけ止まっている", []worker{a, c}, started, old, map[string]lease{"P2": {"i-c", 1005}}, nil, []string{"i-a"}, []string{"c", "d"}, false},
		{"起動したばかり", []worker{a}, map[string]int64{"i-a": 950}, old, nil, nil, nil, zones, true},
		{"1 台もいない", nil, nil, old, nil, nil, nil, zones, true},
		{"避けている途中", []worker{c}, started, fresh, map[string]lease{"P1": {"i-c", 1005}}, map[string]int64{"a": 1500}, nil, []string{"c", "d"}, false},
		{"避ける時間が過ぎた", []worker{c}, started, fresh, map[string]lease{"P1": {"i-c", 1005}}, map[string]int64{"a": 1000}, nil, zones, false},
		{"全部を避けることになったら、全部使う", []worker{a}, started, old, nil, map[string]int64{"c": 1500, "d": 1500}, []string{"i-a"}, zones, true},
	} {
		s, stuck := State{Target: 1, Seen: x.seen, Avoid: x.avoid}.watch(now, x.workers, x.oldest, x.leases, zones)
		if !slices.Equal(stuck, x.stuck) || !slices.Equal(s.open(zones), x.open) || (s.DownSince > 0) != x.down {
			t.Errorf("%s: 壊れた %v 使う AZ %v 止まっている %v", x.why, stuck, s.open(zones), s.DownSince)
		}
	}
	// 止まり始めの時刻は、動き出すまで覚えておく。0 台でよいときは数えない
	if s, _ := (State{Target: 1, DownSince: 400}).watch(now, nil, old, nil, zones); s.DownSince != 400 {
		t.Error(s.DownSince)
	}
	if s, _ := (State{DownSince: 400}).watch(now, nil, old, nil, zones); s.DownSince != 0 {
		t.Error(s.DownSince)
	}
}
