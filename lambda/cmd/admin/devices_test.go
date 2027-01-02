package main

import "testing"

func TestPasses(t *testing.T) {
	for _, c := range []struct {
		data, first string
		n           int
	}{
		{`{"ts_ms":1}`, `{"ts_ms":1}`, 1},               // 前の形
		{`[{"ts_ms":1},{"ts_ms":2}]`, `{"ts_ms":2}`, 2}, // 15 秒ぶんをまとめた形。新しい順にする
	} {
		got, err := passes(c.data)
		if err != nil || len(got) != c.n || string(got[0]) != c.first {
			t.Errorf("%s → %s %v", c.data, got, err)
		}
	}
	if _, err := passes(`[{`); err == nil {
		t.Error("壊れた記録でエラーにならない")
	}
}
