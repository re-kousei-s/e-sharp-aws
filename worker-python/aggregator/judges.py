"""③ 判定を、設定で選んで作る。どの判定も update(t, tracks) → その回に確定した通過、.events、.debug の同じ形なので、差し替えられる。

選び方（matrix.yaml の aggregator.judge。端末ごとに変えたいときは、cameras.yaml の端末に judge: を書くと、上書きできる）
  type: tile   … タイル判定（tile_judge.py。設定は aggregator.tiles）
        track  … 軌跡の判定（track_judge.py。設定は aggregator.track）
        vote   … タイルと軌跡の両方を動かし、同じ人・同じ向きの通過を、両方が vote_seconds 秒以内に出したときだけ数える（設定は aggregator.vote）
  foot: none   … 足元を直さない
        head / median / head+median … 判定の前に、足元を直す（foot_fix.py。設定は aggregator.foot）
  edge: 0      … 枠の下の端が、画面の高さのこの割合以上の人（画面の下で足元が切れた人）を、判定に使わない。0 で使わない
"""

from aggregator.foot_fix import FootFix
from aggregator.tile_judge import TileJudge
from aggregator.track_judge import TrackJudge

JUDGES = {"tile": (TileJudge, "tiles"), "track": (TrackJudge, "track")}  # 種類 → (クラス, matrix.yaml の設定の名前)
KINDS = (*JUDGES, "vote")


class VoteJudge:
    """タイルと軌跡の両方が、同じ人（追跡ID）・同じ向きの通過を出したときだけ数える。片方だけの数えすぎを消す。
    数える時刻と点は、先に出したほう。線は問わない（線が近いと、判定によって先に越える線が違うことがある）。"""

    def __init__(self, judges, vote_seconds=2.0):
        self.judges = judges
        self.vote_seconds = vote_seconds
        self.pending = [[] for _ in judges]  # 判定ごとの、まだ相手が見つかっていない通過
        self.events = []

    @property
    def debug(self):
        return self.judges[-1].debug

    def update(self, t, tracks):
        new = []
        for i, judge in enumerate(self.judges):
            for e in judge.update(t, tracks):
                other = self.pending[1 - i]
                hit = next((o for o in other if o[2] == e[2] and o[1] == e[1] and abs(o[0] - e[0]) <= self.vote_seconds), None)
                if hit is None:
                    self.pending[i].append(e)
                else:
                    other.remove(hit)
                    new.append(min(hit, e))  # 先に出したほうの時刻・点
        now = max((j.events[-1][0] for j in self.judges if j.events), default=0.0)
        for i, judge in enumerate(self.judges):  # 古くなった片方だけの通過は、捨てる
            ref = getattr(judge, "rel", now)
            self.pending[i] = [e for e in self.pending[i] if ref - e[0] <= self.vote_seconds + 3.0]
        self.events.extend(new)
        return new


class FootFixed:
    """足元を直してから、判定に渡す（判定と同じ形で使える）。"""

    def __init__(self, judge, fix):
        self.judge, self.fix = judge, fix

    def update(self, t, tracks):
        return self.judge.update(t, self.fix.apply(t, tracks))

    @property
    def events(self):
        return self.judge.events

    @property
    def debug(self):
        return self.judge.debug


class EdgeSkipped:
    """画面の下で足元が切れた人を除いてから、判定に渡す（足元の点が画面の端に張り付き、線を越えたように見えるため）。"""

    def __init__(self, judge, limit):
        self.judge, self.limit = judge, limit  # limit は画素

    def update(self, t, tracks):
        return self.judge.update(t, [x for x in tracks if x[4] < self.limit])

    @property
    def events(self):
        return self.judge.events

    @property
    def debug(self):
        return self.judge.debug


def judge_choice(aggregator_cfg, override=None):
    """使う判定の (種類, 足元の直し方)。override は、端末ごとの上書き（{"type": …, "foot": …}）。"""
    sel = {"type": "tile", "foot": "none", **(aggregator_cfg.get("judge") or {}), **(override or {})}
    if sel["type"] not in KINDS:
        raise ValueError(f"判定の種類 {sel['type']!r} はない（{', '.join(KINDS)} のどれか）")
    return sel["type"], sel["foot"]


def make_judge(lines, frame_w, frame_h, aggregator_cfg, override=None, params=None):
    """判定を作る。aggregator_cfg は matrix.yaml の aggregator。params は、判定の設定の上書き（評価用）。"""
    kind, foot = judge_choice(aggregator_cfg, override)
    if kind == "vote":
        members = [cls(lines, frame_w, frame_h, **(aggregator_cfg.get(section) or {})) for cls, section in JUDGES.values()]
        judge = VoteJudge(members, **{**(aggregator_cfg.get("vote") or {}), **(params or {})})
    else:
        cls, section = JUDGES[kind]
        judge = cls(lines, frame_w, frame_h, **{**(aggregator_cfg.get(section) or {}), **(params or {})})
    if foot and foot != "none":
        judge = FootFixed(judge, FootFix(frame_w, frame_h, mode=foot, **(aggregator_cfg.get("foot") or {})))
    edge = float({**(aggregator_cfg.get("judge") or {}), **(override or {})}.get("edge") or 0)
    if edge > 0:
        judge = EdgeSkipped(judge, edge * frame_h)
    return judge
