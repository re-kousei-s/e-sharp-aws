"""② 追跡：検出の枠に、人ごとの ID を付ける。距離だけで決める（見た目・人の状態管理は、使わない）。

1 フレームごとに、次の 3 つだけを行う。
  1. 前のフレームまでの人（最後に見えた枠）と、今回の枠の、中心どうしの距離を測る（その人の枠の高さで割る）。
  2. 距離の近い組から順に、同じ人とみなす（max_dist 倍より遠い組は、つながない）。
  3. 残った枠のうち、スコアが min_score 以上のものは、新しい人とする。lost_seconds 見えなかった人は、忘れる。

足せるもの（既定はどれも使わない。matrix.yaml の aggregator.tracker で切り替える）
  size_ratio … 枠の高さが、この倍より大きく変わる組は、つながない（奥の小さく写った人と、手前の人を取り違えない）。0 で使わない。
  predict    … 前の 2 回の位置から、速さを出して、今の位置を予想してから距離を測る（すれ違う 2 人を、取り違えにくくする）。
               予想は、見えなかった時間ぶんも進める（ただし predict_max_seconds まで）。
  low_score  … 相手がいない人を、このスコア以上（min_score 未満）の枠でもつなぐ（ByteTrack の考え方）。0 で使わない。
  near_lost_seconds … 線のそば（足元が near_dist の内側）で見えなくなった人は、lost_seconds でなく、この秒数だけ待つ。0 で使わない。
               扉に入った人の ID が、直後に出てきた別の人へ引き継がれるのを防ぐ。lines と frame_size を渡したときだけ働く。
  assign     … greedy（近い組から順に決める）/ optimal（距離の合計が一番小さい組み合わせ。scipy を使う）。
"""

import numpy as np

from aggregator.track_judge import LineGeom
from common.tiling import line_to_px

try:
    from scipy.optimize import linear_sum_assignment
except ImportError:  # scipy がなければ、greedy だけ
    linear_sum_assignment = None


class SimpleTracker:
    near_lost_seconds, near_dist, geoms = 0.0, 0.07, ()  # 保存してあった古い状態（pickle）には、これらの属性がない

    def __init__(self, max_dist=0.8, lost_seconds=1.0, min_score=0.25, size_ratio=0.0, predict=False,
                 predict_max_seconds=0.6, assign="greedy", low_score=0.0,
                 near_lost_seconds=0.0, near_dist=0.07, lines=None, frame_size=None, **_ignored):
        self.max_dist = max_dist  # 同じ人とみなす距離の上限（枠の高さの何倍か）
        self.lost_seconds = lost_seconds  # 見えなくなってから、同じ ID で待つ秒数
        self.min_score = min_score  # これより低いスコアの枠は、使わない
        self.size_ratio = float(size_ratio or 0.0)
        self.predict = bool(predict)
        self.predict_max_seconds = predict_max_seconds
        self.assign = assign if linear_sum_assignment is not None else "greedy"
        self.low_score = float(low_score or 0.0)
        self.near_lost_seconds = float(near_lost_seconds or 0.0)
        self.near_dist = near_dist  # 線のそばとみなす距離（画面の高さに対する割合。判定の near_dist と同じ測り方）
        if self.near_lost_seconds > 0 and lines and frame_size:
            self.geoms = [LineGeom(*line_to_px(item["line"], *frame_size), frame_size[1]) for item in lines]
        self.people = {}  # ID → (最後に見えた枠 [x1, y1, x2, y2], 最後に見えた時刻)
        self.velocity = {}  # ID → 中心の速さ [vx, vy]（画素/秒。predict のとき）
        self.next_id = 0

    def _center(self, pid, t):
        """この人の、今の時刻での（予想の）中心。"""
        pb, pt = self.people[pid]
        c = (pb[:2] + pb[2:]) / 2
        if self.predict and pid in self.velocity:
            c = c + self.velocity[pid] * min(t - pt, self.predict_max_seconds)
        return c

    def _wait(self, box):
        """この枠で見えなくなった人を、同じ ID で待つ秒数。"""
        foot = ((box[0] + box[2]) / 2, box[3])
        for geom in self.geoms:
            s, inside = geom.measure(foot)
            if inside and abs(s) < self.near_dist:
                return min(self.near_lost_seconds, self.lost_seconds)
        return self.lost_seconds

    def update(self, boxes, scores, t):
        """boxes は [[x1, y1, x2, y2], ...]、scores は各枠のスコア、t は時刻（秒）。
        このフレームの [[ID, x1, y1, x2, y2, スコア], ...] を返す。"""
        self.people = {i: p for i, p in self.people.items() if t - p[1] <= self._wait(p[0]) + 1e-6}
        self.velocity = {i: v for i, v in self.velocity.items() if i in self.people}
        dets = [(np.asarray(b, float), float(s)) for b, s in zip(boxes, scores) if s >= self.min_score]

        # 1. 全部の組の距離（人の枠の中心どうし）
        pairs = []
        for pid, (pb, _) in self.people.items():
            pc, ph = self._center(pid, t), max(pb[3] - pb[1], 1.0)
            for j, (b, _) in enumerate(dets):
                if self.size_ratio > 0:
                    r = max(b[3] - b[1], 1.0) / ph
                    if r > self.size_ratio or r < 1 / self.size_ratio:
                        continue  # 大きさが違いすぎる：別の人
                d = float(np.hypot(*((b[:2] + b[2:]) / 2 - pc))) / ph
                if d <= self.max_dist:
                    pairs.append((d, pid, j))

        # 2. 組を決める
        matched = []
        if self.assign == "optimal" and pairs:
            pids = sorted({p for _, p, _ in pairs})
            js = sorted({j for _, _, j in pairs})
            big = 1e6
            cost = np.full((len(pids), len(js)), big)
            for d, pid, j in pairs:
                cost[pids.index(pid), js.index(j)] = d
            for a, b in zip(*linear_sum_assignment(cost)):
                if cost[a, b] < big:
                    matched.append((pids[a], js[b]))
        else:  # 近い組から順に、つなぐ
            used_p, used_d = set(), set()
            for d, pid, j in sorted(pairs):
                if pid in used_p or j in used_d:
                    continue
                used_p.add(pid)
                used_d.add(j)
                matched.append((pid, j))

        # 2'. 相手がいない人は、低いスコアの枠でつなぎ続ける（新しい人は、低いスコアからは作らない）
        low_score = getattr(self, "low_score", 0.0)  # 保存してあった古い状態には、この属性がない
        if low_score > 0:
            low = [(np.asarray(b, float), float(s)) for b, s in zip(boxes, scores) if low_score <= s < self.min_score]
            taken, cand = {p for p, _ in matched}, []
            for pid, (pb, _) in self.people.items():
                if pid in taken:
                    continue
                pc, ph = self._center(pid, t), max(pb[3] - pb[1], 1.0)
                for k, (b, _) in enumerate(low):
                    d = float(np.hypot(*((b[:2] + b[2:]) / 2 - pc))) / ph
                    if d <= self.max_dist / 2:  # 低いスコアは当てにならないので、近いものだけ
                        cand.append((d, pid, k))
            used_k = set()
            for d, pid, k in sorted(cand):
                if pid in taken or k in used_k:
                    continue
                taken.add(pid)
                used_k.add(k)
                matched.append((pid, len(dets)))
                dets.append(low[k])

        out, used_d = [], set()
        for pid, j in matched:
            used_d.add(j)
            if self.predict:
                pb, pt = self.people[pid]
                dt = t - pt
                if 0 < dt <= self.predict_max_seconds:
                    v = ((dets[j][0][:2] + dets[j][0][2:]) / 2 - (pb[:2] + pb[2:]) / 2) / dt
                    old = self.velocity.get(pid)
                    self.velocity[pid] = v if old is None else 0.5 * old + 0.5 * v  # なめらかにする
            self.people[pid] = (dets[j][0], t)
            out.append([pid, *dets[j][0].tolist(), dets[j][1]])

        # 3. 残った枠は、新しい人
        for j, (b, s) in enumerate(dets):
            if j in used_d:
                continue
            pid = self.next_id
            self.next_id += 1
            self.people[pid] = (b, t)
            out.append([pid, *b.tolist(), s])
        return out
