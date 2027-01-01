package main

import "testing"

func TestWhy(t *testing.T) {
	for cause, want := range map[string]string{
		"a user request explicitly set group desired capacity changing the desired capacity from 1 to 2.  an instance was started": "台数管理が 1 台 → 2 台 に変えた",
		"an instance was launched in response to an unhealthy instance needing to be replaced.":                                    "EC2 が落ちた（入れ替え）",
		"an instance was taken out of service in response to an EC2 spot interruption notice.":                                     "スポットが回収された",
		"?": "そのほか",
	} {
		if got := why(cause); got != want {
			t.Errorf("%s → %s", cause, got)
		}
	}
}

func TestParseReport(t *testing.T) {
	id, r, ok := parseReport(5, "REPORT RequestId: ab-1\tDuration: 128.41 ms\tBilled Duration: 129 ms\tMemory Size: 256 MB\tMax Memory Used: 40 MB\t\n")
	if !ok || id != "ab-1" || r.MS != 128.41 || r.Failed || r.End != 5 {
		t.Error(id, r, ok)
	}
	if _, r, _ = parseReport(5, "REPORT RequestId: ab-2\tDuration: 3000.00 ms\tBilled Duration: 3000 ms\tStatus: timeout"); !r.Failed {
		t.Error("時間切れを失敗と数えていない")
	}
	if _, _, ok = parseReport(5, "START RequestId: x"); ok {
		t.Error("REPORT 以外を数えた")
	}
}
