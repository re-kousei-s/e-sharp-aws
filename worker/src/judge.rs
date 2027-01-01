//! 判定：tile_judge.py・track_judge.py・judges.py（vote と edge）の移植。順番の意味がある辞書は IndexMap（Python の dict と同じ順）。
use crate::config::Aggregator;
use crate::tracker::Person;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

#[derive(Serialize, Deserialize, Clone)]
pub struct Line {
    pub name: String,
    pub line: [[f64; 2]; 2],
}

/// 確定した通過：(経過秒, 向き, 人ID, 足元x, 足元y, 線の名前)
#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct Event {
    pub at: f64,
    pub inward: bool,
    pub id: u64,
    pub x: f64,
    pub y: f64,
    pub line: String,
}

/// Python のタプルの大小（"in" < "out"）
fn before(a: &Event, b: &Event) -> bool {
    a.at.total_cmp(&b.at)
        .then(b.inward.cmp(&a.inward))
        .then(a.id.cmp(&b.id))
        .then(a.x.total_cmp(&b.x))
        .then(a.y.total_cmp(&b.y))
        .then(a.line.cmp(&b.line))
        .is_lt()
}

pub struct Geom {
    a: [f64; 2],
    u: [f64; 2],
    n: [f64; 2],
    lo: f64,
    hi: f64,
}

impl Geom {
    pub fn new(l: &Line, (w, h): (f64, f64), extend: f64) -> Self {
        let a = [l.line[0][0] * w, l.line[0][1] * h];
        let v = [l.line[1][0] * w - a[0], l.line[1][1] * h - a[1]];
        let mut length = v[0].hypot(v[1]);
        if length == 0.0 {
            length = 1.0;
        }
        Self { a, u: [v[0] / length, v[1] / length], n: [v[1] / length, -v[0] / length], lo: -extend * length, hi: (1.0 + extend) * length }
    }
    /// (線に沿う位置, 線からの距離。IN 側が＋)
    fn project(&self, p: [f64; 2]) -> (f64, f64) {
        let d = [p[0] - self.a[0], p[1] - self.a[1]];
        (d[0] * self.u[0] + d[1] * self.u[1], d[0] * self.n[0] + d[1] * self.n[1])
    }
    pub fn measure(&self, p: [f64; 2], unit: f64) -> (f64, bool) {
        let (along, across) = self.project(p);
        (across / unit, self.lo <= along && along <= self.hi)
    }
    fn tile_of(&self, p: [f64; 2], depth: f64, gap: f64, rows: i32) -> Option<(i8, i32)> {
        let (along, across) = self.project(p);
        if !(self.lo <= along && along <= self.hi) || across.abs() < gap {
            return None;
        }
        let row = ((across.abs() - gap) / depth).floor();
        if row >= rows as f64 {
            return None;
        }
        Some((if across > 0.0 { 1 } else { -1 }, row as i32))
    }
    fn near(&self, p: [f64; 2], depth: f64, gap: f64) -> bool {
        let (along, across) = self.project(p);
        self.lo <= along && along <= self.hi && across.abs() < gap + depth
    }
}

/// 下から急に縮んだ枠か（足元が隠れた）。ref_h は (高さ, 続けて縮んだコマ数, 時刻, 上の端)
fn shrunk(ref_h: &mut IndexMap<u64, (f64, u8, f64, f64)>, id: u64, rel: f64, top: f64, h: f64, shrink: f64, shrink_top: f64, any_top: bool) -> bool {
    if let Some(r) = ref_h.get(&id).copied()
        && rel - r.2 <= 0.5
        && h < shrink * r.0
        && r.1 < 3
        && ((any_top && shrink_top <= 0.0) || (top - r.3).abs() <= shrink_top * r.0)
    {
        ref_h.insert(id, (r.0, r.1 + 1, rel, r.3));
        return true;
    }
    ref_h.insert(id, (h, 0, rel, top));
    false
}

#[derive(Serialize, Deserialize, Default)]
struct Counted {
    last_dir: IndexMap<u64, [Option<f64>; 2]>,
}
impl Counted {
    /// 同じ人・同じ向きは、same 秒に 1 回だけ
    fn count(&mut self, new: &mut Vec<Event>, same: f64, side: i8, id: u64, p: [f64; 2], line: &str, at: f64) {
        let d = (side > 0) as usize;
        let last = self.last_dir.entry(id).or_default();
        if same > 0.0 && (at - last[d].unwrap_or(-1e9)).abs() <= same {
            return;
        }
        last[d] = Some(at);
        new.push(Event { at, inward: side > 0, id, x: p[0], y: p[1], line: line.to_string() });
    }
}

// ---- タイル判定 ----

#[derive(Serialize, Deserialize, Clone)]
struct Step {
    side: i8,
    row: i32,
    near: bool,
    born_front: Option<i32>,
    pt: [f64; 2],
    tent: Option<(f64, i8, [f64; 2], i8)>,
    hidden: bool,
    prev: Option<Box<Step>>,
}
impl Step {
    fn new(side: i8, row: i32, born_front: Option<i32>, pt: [f64; 2]) -> Self {
        Self { side, row, near: row >= 1, born_front, pt, tent: None, hidden: false, prev: None }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct TileJudge {
    steps: IndexMap<(u64, usize), Step>,
    seen: IndexMap<u64, f64>,
    ref_h: IndexMap<u64, (f64, u8, f64, f64)>,
    born_near: IndexMap<(u64, usize), Option<i32>>,
    counted: Counted,
    t0: Option<f64>,
    rel: f64,
}

impl TileJudge {
    fn update(&mut self, c: &Aggregator, lines: &[Line], frame: (f64, f64), t: f64, tracks: &[Person]) -> Vec<Event> {
        let s = &c.tiles;
        let (depth, gap) = (s.depth * frame.1, s.gap * frame.1);
        let geoms: Vec<Geom> = lines.iter().map(|l| Geom::new(l, frame, s.extend)).collect();
        let appear_row = s.appear_row.min(s.rows - 1);
        let t0 = *self.t0.get_or_insert(t);
        let rel = t - t0;
        self.rel = rel;
        let mut new = vec![];
        for p in tracks {
            let (id, [x1, y1, x2, y2]) = (p.id, p.bx);
            let first = !self.seen.contains_key(&id);
            self.seen.insert(id, rel);
            let pt = [(x1 + x2) / 2.0, y2];
            if first {
                for (k, g) in geoms.iter().enumerate() {
                    let tile = g.tile_of(pt, depth, gap, s.rows);
                    let born = if g.near(pt, depth, gap) && tile.is_none() { Some(-1) } else { tile.and_then(|t| (t.1 <= s.born_row).then_some(t.1)) };
                    self.born_near.insert((id, k), born);
                }
            }
            let hidden = shrunk(&mut self.ref_h, id, rel, y1, y2 - y1, s.shrink, s.shrink_top, true);
            for (k, g) in geoms.iter().enumerate() {
                let Some((side, row)) = g.tile_of(pt, depth, gap, s.rows) else { continue };
                let name = &lines[k].name;
                let key = (id, k);
                let Some(st) = self.steps.get_mut(&key) else {
                    if !hidden {
                        let born = self.born_near.get(&key).copied().flatten();
                        self.steps.insert(key, Step::new(side, row, born, pt));
                    }
                    continue;
                };
                if side != st.side {
                    if st.tent.is_some_and(|tent| side == tent.3) {
                        // 仮の通過のまま、元の側へ引き返した
                        let mut old = st.prev.take().expect("仮の通過には、前の記憶がある");
                        old.row = row;
                        old.pt = pt;
                        *st = *old;
                    } else {
                        let mut next = Step::new(side, row, None, pt);
                        next.tent = Some((rel, side, pt, st.side));
                        next.hidden = hidden;
                        next.prev = Some(Box::new(st.clone()));
                        *st = next;
                        if row >= 1 && !hidden {
                            let (at, side, p, _) = st.tent.take().unwrap();
                            self.counted.count(&mut new, s.same_seconds, side, id, p, name, at);
                        }
                    }
                } else if !hidden {
                    if st.tent.is_some_and(|tent| row >= 1 || rel - tent.0 >= s.hold_seconds) {
                        let (at, side, p, _) = st.tent.take().unwrap();
                        self.counted.count(&mut new, s.same_seconds, side, id, p, name, at);
                    }
                    if let Some(born) = st.born_front
                        && row >= appear_row
                        && row > born
                    {
                        self.counted.count(&mut new, s.same_seconds, side, id, pt, name, rel);
                        st.born_front = None;
                    }
                    st.near = st.near || row >= 1;
                    st.row = row;
                    st.pt = pt;
                }
            }
        }
        let (seen, counted) = (&self.seen, &mut self.counted);
        self.steps.retain(|&(id, k), st| {
            if rel - seen.get(&id).copied().unwrap_or(rel) <= s.vanish_seconds {
                return true;
            }
            if let Some((at, side, p, _)) = st.tent {
                if s.hidden_vanish || !st.hidden {
                    counted.count(&mut new, s.same_seconds, side, id, p, &lines[k].name, at);
                }
            } else if st.row == 0 && st.near {
                counted.count(&mut new, s.same_seconds, -st.side, id, st.pt, &lines[k].name, rel);
            }
            false
        });
        let gone: Vec<u64> = self.seen.iter().filter(|(_, at)| rel - **at > s.forget_seconds).map(|(i, _)| *i).collect();
        for id in gone {
            self.seen.shift_remove(&id);
            self.ref_h.shift_remove(&id);
            self.counted.last_dir.shift_remove(&id);
            for k in 0..lines.len() {
                self.born_near.shift_remove(&(id, k));
            }
        }
        new
    }
}

// ---- 軌跡の判定 ----

#[derive(Serialize, Deserialize, Default)]
struct State {
    hist: VecDeque<(f64, f64, [f64; 2])>,
    side: Option<i8>,
    far: f64,
    born: bool,
    born_s: f64,
    tent: Option<(f64, i8, [f64; 2])>,
    last: Option<(f64, [f64; 2])>,
}

#[derive(Serialize, Deserialize, Default)]
struct TrackJudge {
    states: IndexMap<(u64, usize), State>,
    seen: IndexMap<u64, f64>,
    ref_h: IndexMap<u64, (f64, u8, f64, f64)>,
    counted: Counted,
    t0: Option<f64>,
    rel: f64,
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 }
}

impl TrackJudge {
    fn update(&mut self, c: &Aggregator, lines: &[Line], frame: (f64, f64), t: f64, tracks: &[Person]) -> Vec<Event> {
        let s = &c.track;
        let geoms: Vec<Geom> = lines.iter().map(|l| Geom::new(l, frame, s.extend)).collect();
        let t0 = *self.t0.get_or_insert(t);
        let rel = t - t0;
        self.rel = rel;
        let mut new = vec![];
        for p in tracks {
            let (id, [x1, y1, x2, y2]) = (p.id, p.bx);
            let first = !self.seen.contains_key(&id);
            self.seen.insert(id, rel);
            let pt = [(x1 + x2) / 2.0, y2];
            let hidden = shrunk(&mut self.ref_h, id, rel, y1, y2 - y1, s.shrink, s.shrink_top, false);
            for (k, g) in geoms.iter().enumerate() {
                let (d, inside) = g.measure(pt, frame.1);
                let st = self.states.entry((id, k)).or_default();
                let name = &lines[k].name;
                if first && inside && d.abs() < s.born_dist {
                    st.born = true;
                    st.born_s = d.abs();
                }
                let (mut med, mut cand) = (0.0, None);
                if inside && !hidden {
                    st.last = Some((d, pt));
                    st.hist.push_back((rel, d, pt));
                    while rel - st.hist[0].0 > s.win_seconds + 1e-6 {
                        st.hist.pop_front();
                    }
                    med = median(st.hist.iter().map(|h| h.1).collect());
                    cand = (med.abs() >= s.margin).then_some(if med > 0.0 { 1i8 } else { -1 });
                }
                if let Some((at, side, p)) = st.tent {
                    if cand == Some(-side) {
                        st.tent = None;
                        st.side = Some(-side);
                    } else if rel - at >= s.confirm_seconds {
                        st.tent = None;
                        self.counted.count(&mut new, s.same_seconds, side, id, p, name, at);
                    }
                }
                let Some(cand) = cand else { continue };
                match st.side {
                    None => {
                        st.side = Some(cand);
                        st.far = med.abs();
                        continue_checks(s, st, cand, med, &mut self.counted, &mut new, id, pt, name, rel);
                    }
                    Some(side) if cand != side && st.tent.is_none() => {
                        let (at, p) = st.hist.iter().find(|h| (h.1 > 0.0) == (cand > 0)).map_or((rel, pt), |h| (h.0, h.2));
                        st.tent = Some((at, cand, p));
                        st.side = Some(cand);
                        st.far = med.abs();
                        st.born = false;
                    }
                    Some(_) => continue_checks(s, st, cand, med, &mut self.counted, &mut new, id, pt, name, rel),
                }
            }
        }
        let (seen, counted) = (&self.seen, &mut self.counted);
        self.states.retain(|&(id, k), st| {
            let last_seen = seen.get(&id).copied().unwrap_or(rel);
            if rel - last_seen <= s.vanish_seconds {
                return true;
            }
            let name = &lines[k].name;
            if let Some((at, side, p)) = st.tent {
                counted.count(&mut new, s.same_seconds, side, id, p, name, at);
            } else if let (Some(side), Some((d, p))) = (st.side, st.last) {
                let d = d * side as f64;
                if (st.far >= s.approach_from && d < s.near_dist) || d <= -s.margin {
                    counted.count(&mut new, s.same_seconds, -side, id, p, name, last_seen);
                }
            }
            false
        });
        let gone: Vec<u64> = self.seen.iter().filter(|(_, at)| rel - **at > s.forget_seconds).map(|(i, _)| *i).collect();
        for id in gone {
            self.seen.shift_remove(&id);
            self.ref_h.shift_remove(&id);
            self.counted.last_dir.shift_remove(&id);
        }
        new
    }
}

#[allow(clippy::too_many_arguments)]
fn continue_checks(s: &crate::config::Track, st: &mut State, cand: i8, med: f64, counted: &mut Counted, new: &mut Vec<Event>, id: u64, pt: [f64; 2], name: &str, rel: f64) {
    st.far = st.far.max(med.abs());
    if st.born && st.side == Some(cand) && med.abs() >= s.appear_dist && med.abs() - st.born_s >= s.appear_gain {
        counted.count(new, s.same_seconds, cand, id, pt, name, rel);
        st.born = false;
    }
}

// ---- まとめ（種類の選択・vote・edge） ----

#[derive(Serialize, Deserialize, Default)]
pub struct Judge {
    tile: TileJudge,
    track: TrackJudge,
    pending: [Vec<Event>; 2],
}

impl Judge {
    pub fn update(&mut self, c: &Aggregator, lines: &[Line], frame: (f64, f64), t: f64, tracks: &[Person]) -> Vec<Event> {
        let kept: Vec<Person>;
        let tracks = if c.edge > 0.0 {
            kept = tracks.iter().filter(|p| p.bx[3] < c.edge * frame.1).copied().collect();
            &kept[..]
        } else {
            tracks
        };
        match c.kind.as_str() {
            "tile" => return self.tile.update(c, lines, frame, t, tracks),
            "track" => return self.track.update(c, lines, frame, t, tracks),
            _ => {}
        }
        let mut new = vec![];
        for i in 0..2 {
            let found = if i == 0 { self.tile.update(c, lines, frame, t, tracks) } else { self.track.update(c, lines, frame, t, tracks) };
            for e in found {
                let other = &mut self.pending[1 - i];
                match other.iter().position(|o| o.id == e.id && o.inward == e.inward && (o.at - e.at).abs() <= c.vote_seconds) {
                    Some(at) => {
                        let hit = other.remove(at);
                        new.push(if before(&e, &hit) { e } else { hit });
                    }
                    None => self.pending[i].push(e),
                }
            }
        }
        for (i, rel) in [self.tile.rel, self.track.rel].into_iter().enumerate() {
            self.pending[i].retain(|e| rel - e.at <= c.vote_seconds + 3.0);
        }
        new
    }
}
