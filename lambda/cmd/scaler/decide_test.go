package main

import "testing"

func TestDecide(t *testing.T) {
	l := Limits{Max: 4, PerWorker: 4, Shrink: 120, Grace: 600}
	var s State
	for _, c := range []struct {
		now                           int64
		phones, queued, running, want int
		why                           string
	}{
		{0, 0, 0, 0, 0, "端末がない"},
		{0, 10, 0, 0, 3, "端末 10 台"},
		{60, 10, 200, 3, 3, "起動直後は待つ"},
		{61, 10, 200, 2, 3, "全員そろうまで待つ"},
		{120, 10, 500, 3, 4, "たまりが多いので足す"},
		{300, 10, 999, 4, 4, "上限"},
		{400, 5, 0, 4, 4, "余っても、すぐには減らさない"},
		{519, 5, 0, 4, 4, "様子見の途中"},
		{520, 5, 30, 4, 4, "追いつくまで減らさない"},
		{530, 5, 0, 4, 4, "追いついた"},
		{580, 5, 0, 4, 4, "様子見の途中"},
		{650, 5, 0, 4, 2, "余った分を減らす"},
		{660, 9, 0, 2, 3, "また増えた"},
		{700, 0, 0, 3, 3, "端末がいなくなった"},
		{820, 0, 0, 3, 1, "1 台は残す"},
		{1000, 2, 0, 1, 1, "戻ってきた"},
		{1010, 0, 0, 1, 1, "止める前の猶予"},
		{1300, 3, 0, 1, 1, "戻ってきた"},
		{1400, 0, 0, 1, 1, "猶予はやり直し"},
		{1999, 0, 0, 1, 1, "猶予の途中"},
		{2000, 0, 0, 1, 0, "止める"},
		{3000, 0, 50, 0, 0, "認識中の端末がなければ、たまっていても起動しない"},
		{3100, 1, 0, 0, 1, "起動"},
		{3200, 0, 5, 1, 1, "たまった分を処理し終えるまで残す"},
		{3900, 0, 5, 1, 1, "まだ残っている"},
		{3960, 0, 0, 1, 1, "処理し終えた"},
		{4561, 0, 0, 1, 0, "止める"},
	} {
		s = l.decide(c.now, c.phones, c.queued, c.running, s)
		if s.Target != c.want {
			t.Fatalf("%d 秒（%s）: %d 台、正しくは %d 台", c.now, c.why, s.Target, c.want)
		}
	}
}

func TestShouldClose(t *testing.T) {
	l := Limits{StopBytes: 100, StopCount: 10}
	for _, c := range []struct {
		size   int64
		count  int
		closed bool
		want   bool
	}{{99, 9, false, false}, {100, 0, false, true}, {0, 10, false, true}, {50, 0, true, true}, {0, 5, true, true}, {49, 4, true, false}} {
		if got := l.shouldClose(c.size, c.count, c.closed); got != c.want {
			t.Errorf("%+v: %v", c, got)
		}
	}
}
