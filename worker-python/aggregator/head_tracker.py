"""② 追跡（頭でつなぐ版）。worker/src/head.rs と同じ計算で、突き合わせ（worker/tests/parity.py）の基準に使う。説明は head.rs の先頭。"""
import math

DEFAULTS = dict(max_dist=0.6, size=0.2, cover=0.5, lost_seconds=1.0, near_lost_seconds=0.5, predict_max_seconds=0.5, min_score=0.25, keep_score=0.2)


def hidden(dets, i, cover):
    a, spans = dets[i][0], []
    for j, (b, s) in enumerate(dets):
        if j != i and b[3] > a[3] + 0.04 * (a[3] - a[1]) and b[1] < a[3] and s >= 0.3:
            left, right = max(a[0], b[0]), min(a[2], b[2])
            if right > left:
                spans.append((left, right))
    covered, end = 0.0, -math.inf
    for left, right in sorted(spans):
        covered += max(0.0, right - max(left, end))
        end = max(end, right)
    return covered >= cover * (a[2] - a[0])


class HeadTracker:
    def __init__(self, lines, frame_size, **settings):
        self.s = {**DEFAULTS, **settings}
        self.min_h = 20 / 1080 * frame_size[1]
        self.people, self.next_id, self.lines = {}, 0, []
        for item in lines:
            (ax, ay), (bx, by) = [(x * frame_size[0], y * frame_size[1]) for x, y in item["line"]]
            n = max(math.hypot(bx - ax, by - ay), 1e-9)
            self.lines.append((ax, ay, (bx - ax) / n, (by - ay) / n, n))

    def _wait(self, p):
        best = (math.inf, math.inf)
        for ax, ay, ux, uy, n in self.lines:
            dx, dy = p["x"] - ax, p["foot"] - ay
            along = dx * ux + dy * uy
            found = ((dx * uy - dy * ux) / p["h"], max(0.0, -along, along - n) / p["h"])
            if math.hypot(*found) < math.hypot(*best):
                best = found
        near = abs(best[0]) < 0.25 and best[1] < 0.5 and not p["hidden"]
        return self.s["near_lost_seconds"] if near else self.s["lost_seconds"]

    def update(self, boxes, scores, t):
        s = self.s
        dets = [(list(map(float, b)), float(v)) for b, v in zip(boxes, scores) if v >= s["keep_score"]]
        hid = [hidden(dets, i, s["cover"]) for i in range(len(dets))]
        self.people = {i: p for i, p in self.people.items() if t - p["t"] <= self._wait(p) + 1e-6}
        pairs = []
        for i, p in self.people.items():
            dt = min(t - p["t"], s["predict_max_seconds"])
            px, py = p["x"] + p["vx"] * dt, p["top"] + p["vtop"] * dt
            for j, (b, _) in enumerate(dets):
                d = math.hypot((b[0] + b[2]) / 2 - px, b[1] - py) / p["h"]
                if not hid[j] and not p["hidden"]:
                    d += s["size"] * abs(math.log(max(b[3] - b[1], 1e-3) / p["h"]))
                if d <= s["max_dist"] + 0.3 * (t - p["t"] - 0.2):
                    pairs.append((d, i, j))
        used_p, used_d, out = set(), set(), []
        for _, i, j in sorted(pairs):
            if i in used_p or j in used_d:
                continue
            used_p.add(i)
            used_d.add(j)
            (b, score), p = dets[j], self.people[i]
            dt, x, foot = max(t - p["t"], 1e-3), (b[0] + b[2]) / 2, b[3]
            if p["seen"] and hid[j]:
                foot = max(b[3], p["foot"] + p["vfoot"] * dt * 0.8)
                p["vfoot"] *= 0.8
            elif p["seen"]:
                p["vfoot"] = 0.5 * p["vfoot"] + 0.5 * (foot - p["foot"]) / dt
            p["vx"] = 0.5 * p["vx"] + 0.5 * (x - p["x"]) / dt
            p["vtop"] = 0.5 * p["vtop"] + 0.5 * (b[1] - p["top"]) / dt
            p.update(x=x, foot=foot, top=b[1], h=max(foot - b[1], self.min_h), t=t, hidden=hid[j], seen=p["seen"] or not hid[j])
            out.append([i, b[0], b[1], b[2], foot, score])
        for j, (b, score) in enumerate(dets):
            if j in used_d or score < s["min_score"] or b[3] - b[1] <= self.min_h:
                continue
            self.people[self.next_id] = dict(x=(b[0] + b[2]) / 2, foot=b[3], top=b[1], h=b[3] - b[1], vx=0.0, vtop=0.0, vfoot=0.0, t=t, hidden=hid[j], seen=not hid[j])
            out.append([self.next_id, *b, score])
            self.next_id += 1
        return out
