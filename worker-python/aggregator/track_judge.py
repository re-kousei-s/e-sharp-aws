"""③ 判定（軌跡）：人ごとに、足元の「線からの距離」の動きを追い、どちらの側にいるかを、直近の数コマの中央値で決める。

タイル判定（tile_judge.py）との違い
  タイル判定は、コマごとに「どのタイルを踏んだか」で決める。足元が 1 コマでも線の向こうへ跳ぶと、反対側を踏んだことになる。
  ここでは、直近 win_seconds 秒のコマの中央値で側を決めるので、1 コマだけ跳んだ点では、側が変わらない。
  （コマ数でなく秒で決めるので、1 秒あたりの枚数が変わっても、判断の速さは変わらない）

線からの距離 s（画面の高さに対する割合。IN 側が＋、OUT 側が −）
  ─────────────── s = +appear_dist  ← 扉のそばで現れた人が、ここまで離れたら「扉から出てきた」
  ─────────────── s = +near_dist    ← この内側で消えた人は、「扉に入った」かもしれない
  ･･････････････  s = ±margin       ← ここより線に近い点では、側を決めない（足元のぶれ）
  ━━━━━━━━━━━━━━━ 線（s = 0）
     （扉の中：写らない）

数える決まり（人ごと・線ごと）
  1. 越えた：中央値の側が、前に決まっていた側と逆になった → 仮の通過。confirm_seconds そのまま、または消えたら確定。
     確定する前に、元の側へ戻ったら、数えない（線の上のうろうろ・足元のぶれ）。
  2. 扉に入った：vanish_seconds 見えなくなった人のうち、次のどちらか → 反対側へ通過（扉の中は写らないので、消えたことが証拠）。
     ・線から approach_from より遠くまで来たことがあり、最後に見えたのが near_dist の内側
     ・最後に見えた足元が、線の向こう側（margin より向こう。越えて 1〜2 コマで消えた人は、中央値が変わる前に消える）
     「最後に見えた」は、線の範囲の中で、足元が隠れていなかった最後のコマ（範囲の外へ出てから消えた人も、ここで数える）
  3. 扉から出た：線から born_dist の内側で初めて見えた人が、そのあと appear_dist 以上、かつ、現れた所より appear_gain 以上、離れた
     → その側への通過（扉の前で立っていただけの人は、数えない）。
守り
  A. 枠が、直前のコマの shrink 倍未満に、上の端をほぼ動かさずに下から縮んだコマ（足元が隠れた）は、使わない。
  B. 同じ人の、同じ向きの通過は、線が違っても、same_seconds 秒に 1 回だけ数える。
"""

from collections import deque

import numpy as np

from common.tiling import line_to_px


class LineGeom:
    """線 1 本ぶんの、距離の測り方。座標は画素。"""

    def __init__(self, start, end, unit, extend=0.25):
        self.a = np.array(start, float)
        v = np.array(end, float) - self.a
        self.length = float(np.hypot(*v)) or 1.0
        self.u = v / self.length  # 線に沿う向き
        self.n = np.array([v[1], -v[0]]) / self.length  # IN 側の向き（タイル判定と同じ）
        self.unit = unit  # 距離の単位（画素。画面の高さ）
        self.lo, self.hi = -extend * self.length, (1 + extend) * self.length

    def measure(self, pt):
        """(線からの距離 s（単位：画面の高さ。IN 側が＋）, 線の範囲の中か) を返す。"""
        d = np.asarray(pt, float) - self.a
        along = float(d @ self.u)
        return float(d @ self.n) / self.unit, self.lo <= along <= self.hi


class _State:
    """人 1 人・線 1 本ぶんの記憶。"""
    __slots__ = ("hist", "side", "far", "born", "born_s", "tent", "last_s", "last_pt", "last_in")

    def __init__(self):
        self.hist = deque()  # 直近 win_seconds 秒の (時刻, s, 足元の点)。足元が隠れたコマと、線の範囲の外のコマは入れない
        self.side = None  # 決まっている側（+1＝IN 側、−1＝OUT 側）
        self.far = 0.0  # 今の側で、線から一番遠かった距離
        self.born = False  # 線のそばで初めて見えた（扉から出てきたかもしれない）
        self.born_s = 0.0  # 初めて見えた所の距離（絶対値）
        self.tent = None  # 仮の通過 (時刻, 新しい側, 足元の点)
        self.last_s, self.last_pt = None, None  # 線の範囲の中で、足元が隠れずに見えた最後のコマの、距離・足元
        self.last_in = False  # last_s があるか


class TrackJudge:
    """端末 1 台ぶんの判定（軌跡）。update(t, tracks) の形は、タイル判定と同じ。"""

    def __init__(self, lines, frame_w, frame_h, win_seconds=0.5, margin=0.01, near_dist=0.07, approach_from=0.07,
                 born_dist=0.13, appear_dist=0.07, appear_gain=0.02, confirm_seconds=0.6, vanish_seconds=0.4,
                 extend=0.25, shrink=0.7, shrink_top=0.1, same_seconds=2.0, forget_seconds=10.0, **_ignored):
        self.names = [item["name"] for item in lines]
        self.lines = [LineGeom(*line_to_px(item["line"], frame_w, frame_h), frame_h, extend) for item in lines]
        self.frame_size = (frame_w, frame_h)
        self.win_seconds, self.margin = win_seconds, margin
        self.near_dist, self.approach_from = near_dist, approach_from
        self.born_dist, self.appear_dist, self.appear_gain = born_dist, appear_dist, appear_gain
        self.confirm_seconds, self.vanish_seconds = confirm_seconds, vanish_seconds
        self.shrink, self.shrink_top = shrink, shrink_top
        self.same_seconds, self.forget_seconds = same_seconds, forget_seconds
        self.states = {}  # (人ID, 線の番号) → _State
        self.seen = {}  # 人ID → 最後に見えた時刻
        self.ref_h = {}  # 人ID → (使ったコマの枠の高さ, 続けて縮んでいたコマ数, 時刻, 上の端)
        self.last_dir = {}  # 人ID → {向き: 最後に数えた時刻}
        self.t0 = None
        self.rel = 0.0
        self.events = []  # 確定した通過：(経過秒, "in"/"out", 人ID, 足元x, 足元y, 線の名前)
        self.debug = []  # 画面に出す用

    def _shrunk(self, tid, top, h):
        """守り A（タイル判定と同じ）：枠が、直前のコマより、上の端をほぼ動かさずに、下から急に縮んだか。"""
        ref = self.ref_h.get(tid)
        if (ref is not None and self.rel - ref[2] <= 0.5 and h < self.shrink * ref[0] and ref[1] < 3
                and abs(top - ref[3]) <= self.shrink_top * ref[0]):
            self.ref_h[tid] = (ref[0], ref[1] + 1, self.rel, ref[3])
            return True
        self.ref_h[tid] = (h, 0, self.rel, top)
        return False

    def _count(self, new, side, tid, pt, k, at):
        """通過を数える（守り B）。"""
        d = "in" if side > 0 else "out"
        last = self.last_dir.setdefault(tid, {})
        if self.same_seconds > 0 and abs(at - last.get(d, -1e9)) <= self.same_seconds:
            return
        last[d] = at
        new.append((at, d, tid, float(pt[0]), float(pt[1]), self.names[k]))

    def _step(self, new, st, tid, k, s, pt, inside, hidden, first):
        """1 コマぶん、人 1 人・線 1 本の記憶を進める。"""
        rel = self.rel
        if first and inside and abs(s) < self.born_dist:
            st.born, st.born_s = True, abs(s)  # 決まり 3 の候補：線のそばで初めて見えた
        valid = inside and not hidden  # 守り A・線の範囲の外のコマは、側の判断に使わない
        med, cand = 0.0, None
        if valid:
            st.last_s, st.last_pt, st.last_in = s, pt, True
            st.hist.append((rel, s, pt))
            while rel - st.hist[0][0] > self.win_seconds + 1e-6:
                st.hist.popleft()
            med = float(np.median([h[1] for h in st.hist]))
            cand = (1 if med > 0 else -1) if abs(med) >= self.margin else None

        if st.tent is not None:  # 仮の通過の途中
            t_at, new_side, t_pt = st.tent
            if cand == -new_side:  # 元の側へ戻った：数えない
                st.tent, st.side = None, -new_side
            elif rel - t_at >= self.confirm_seconds:  # 戻らずに時間がたった（線の範囲の外へ進んだ人も含む）：確定
                st.tent = None
                self._count(new, new_side, tid, t_pt, k, t_at)
        if cand is None:
            return
        if st.side is None:
            st.side, st.far = cand, abs(med)
        elif cand != st.side and st.tent is None:  # 決まり 1：中央値の側が逆になった
            # 越えた時刻・点は、新しい側の点が続き始めたコマ
            run = [h for h in st.hist if (h[1] > 0) == (cand > 0)]
            t_at, t_pt = (run[0][0], run[0][2]) if run else (rel, pt)
            st.tent = (t_at, cand, t_pt)
            st.side, st.far, st.born = cand, abs(med), False
            return
        st.far = max(st.far, abs(med))
        if st.born and cand == st.side and abs(med) >= self.appear_dist and abs(med) - st.born_s >= self.appear_gain:
            self._count(new, st.side, tid, pt, k, rel)  # 決まり 3：扉のそばで現れて、離れていった
            st.born = False

    def update(self, t, tracks):
        """1 フレームの追跡の結果 tracks = [[人ID, x1, y1, x2, y2, スコア], ...] を渡す。このフレームで確定した通過のリストを返す。"""
        if self.t0 is None:
            self.t0 = t
        self.rel = rel = t - self.t0
        self.debug, new = [], []
        w, h = self.frame_size
        for tid, x1, y1, x2, y2, _score in tracks:
            tid = int(tid)
            first = tid not in self.seen
            self.seen[tid] = rel
            pt = ((x1 + x2) / 2, y2)
            hidden = self._shrunk(tid, y1, y2 - y1)
            shown = []
            for k, geom in enumerate(self.lines):
                s, inside = geom.measure(pt)
                st = self.states.get((tid, k))
                if st is None:
                    st = self.states[(tid, k)] = _State()
                self._step(new, st, tid, k, s, pt, inside, hidden, first)
                if inside and abs(s) < 0.3:
                    shown.append([self.names[k], st.side or 0, round(abs(s), 3), abs(s) < self.near_dist, 0])
            # 画面用：タイル判定と同じ形 [ID, 足元x, 足元y, 0, 0, 0, [[線の名前, 側, 線からの距離, 線のそばか, 0], ...]]
            self.debug.append([tid, round(pt[0] / w, 4), round(pt[1] / h, 4), 0.0, 0.0, 0.0, shown])

        # 見えなくなった人
        for (tid, k), st in list(self.states.items()):
            gone = rel - self.seen.get(tid, rel)
            if gone <= self.vanish_seconds:
                continue
            if st.tent is not None:  # 越えて、そのまま消えた：確定
                t_at, new_side, t_pt = st.tent
                self._count(new, new_side, tid, t_pt, k, t_at)
            elif (st.side is not None and st.last_s is not None and st.last_in
                  and ((st.far >= self.approach_from and st.last_s * st.side < self.near_dist) or st.last_s * st.side <= -self.margin)):
                self._count(new, -st.side, tid, st.last_pt, k, self.seen[tid])  # 決まり 2：線のそばまで来て、消えた
            del self.states[(tid, k)]
        for tid in [i for i, s in self.seen.items() if rel - s > self.forget_seconds]:
            del self.seen[tid]
            self.ref_h.pop(tid, None)
            self.last_dir.pop(tid, None)

        self.events.extend(new)
        return new
