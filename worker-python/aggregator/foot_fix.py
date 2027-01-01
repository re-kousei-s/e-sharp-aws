"""③ 判定の前段：足元の点を直してから、判定に渡す（判定の種類によらず、前に挟める）。

手前の人に足元を隠されると、枠の下の端が上がり、足元の点が線の奥へ跳ぶ。これが数えすぎの主な原因。
ここでは、枠の下の端（y2）だけを直す。判定は、直った枠を、ふつうの枠として受け取る。

やり方（mode）
  head   … 頭の位置から、身長（枠の高さ）を予想する。カメラは動かないので、画面の同じ高さに頭がある人は、ほぼ同じ身長に写る。
           全身が写っている枠から「頭の高さ → 枠の高さ」を自動で覚えていき（正解は要らない）、
           予想より大きく縮んだ枠で、かつ、手前の人の枠が下の端に重なっているとき（足元を隠す人がいる）だけ、
           足元が隠れたとみなして、y2 を「頭 ＋ 予想の高さ」に置き換える。
           （手前に人がいないのに短い枠は、扉の中で体の一部しか写っていない人など。直すと、足元を扉の外へ出してしまう）
  median … 人ごとに、直近 median_frames コマの足元の y の中央値を使う（1〜2 コマだけ跳んだ点を、無視する）。
  head+median … head で直してから、median でならす。
"""

from collections import deque

import numpy as np


class HeightModel:
    """画面の高さ（頭の y）ごとの、全身の枠の高さ。帯に分けて、帯ごとに最近の値の中央値を持つ。"""

    def __init__(self, frame_h, bins=12, keep=60, min_samples=8):
        self.frame_h = frame_h
        self.bins = bins
        self.samples = [deque(maxlen=keep) for _ in range(bins)]  # 帯ごとの、全身の枠の高さ（画素）
        self.min_samples = min_samples

    def _bin(self, top):
        return int(min(max(top / self.frame_h, 0.0), 0.999) * self.bins)

    def add(self, top, height):
        self.samples[self._bin(top)].append(height)

    def predict(self, top):
        """頭の y から、全身の枠の高さを予想する。覚えた量が足りない帯は、隣の帯から近い順に探す。足りなければ None。"""
        b = self._bin(top)
        for d in range(self.bins):
            for k in (b - d, b + d):
                if 0 <= k < self.bins and len(self.samples[k]) >= self.min_samples:
                    return float(np.median(self.samples[k]))
        return None


class FootFix:
    """端末 1 台ぶんの、足元の直し。"""

    def __init__(self, frame_w, frame_h, mode="head", ratio=0.75, median_frames=3, edge=0.97, min_aspect=1.6,
                 bins=12, keep=60, min_samples=8, forget_seconds=10.0, occluder=True, overlap=0.3, **_ignored):
        self.frame_w, self.frame_h = frame_w, frame_h
        self.modes = set(str(mode).split("+"))
        self.ratio = ratio  # 予想の高さのこの倍より低い枠を、足元が隠れたとみなす
        self.edge = edge  # 枠の下の端が、画面の高さのこの割合より下なら、画面の下で切れた枠（覚えない）
        self.min_aspect = min_aspect  # 縦 ÷ 横 がこれ以上の枠だけ、全身として覚える（しゃがむ・横向きの腕を広げた枠を除く）
        self.model = HeightModel(frame_h, bins, keep, min_samples)
        self.recent = {}  # 人ID → 直近の足元の y（median 用）
        self.seen = {}  # 人ID → 最後に見えた時刻
        self.median_frames = int(median_frames)
        self.occluder = occluder  # 手前の人が重なっているときだけ直す
        self.overlap = overlap  # 手前の人の枠が、この人の枠の幅のこの割合以上、横に重なっていること
        self.forget_seconds = forget_seconds
        self.fixed = 0  # 直した枠の数（確認用）

    def _hidden_by(self, tracks, me):
        """手前（足元がより下）の人の枠が、この人の枠の下の端に重なっているか。"""
        _tid, x1, y1, x2, y2, _s = me
        w = max(x2 - x1, 1.0)
        for o in tracks:
            if o is me:
                continue
            ox1, oy1, ox2, oy2 = o[1:5]
            if oy2 > y2 + 0.02 * self.frame_h and oy1 < y2 and min(x2, ox2) - max(x1, ox1) >= self.overlap * w:
                return True
        return False

    def apply(self, t, tracks):
        """tracks = [[人ID, x1, y1, x2, y2, スコア], ...] を受け取り、足元（y2）を直した同じ形のリストを返す。"""
        out = []
        for me in tracks:
            tid, x1, y1, x2, y2, score = me
            h, w = y2 - y1, max(x2 - x1, 1.0)
            if "head" in self.modes:
                full = y2 < self.edge * self.frame_h and h / w >= self.min_aspect
                pred = self.model.predict(y1)
                if pred is not None and h < self.ratio * pred and (not self.occluder or self._hidden_by(tracks, me)):
                    y2 = y1 + pred  # 足元が隠れた（または画面の下で切れた）：頭から足元を置く
                    self.fixed += 1
                elif full and (pred is None or h >= self.ratio * pred) and not self._hidden_by(tracks, me):
                    self.model.add(y1, h)  # 全身が写っている枠だけ覚える
            if "median" in self.modes:
                q = self.recent.setdefault(int(tid), deque(maxlen=self.median_frames))
                q.append(y2)
                y2 = float(np.median(q))
            self.seen[int(tid)] = t
            out.append([tid, x1, y1, x2, y2, score])
        for tid in [i for i, s in self.seen.items() if t - s > self.forget_seconds]:
            del self.seen[tid]
            self.recent.pop(tid, None)
        return out
