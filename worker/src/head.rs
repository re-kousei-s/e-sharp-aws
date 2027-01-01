//! 追跡（頭でつなぐ版）：人が重なる場面で、足元が手前の人に隠れて「線を越えた」ように見えるのを防ぐ。
//!   ・人のつなぎは、隠れにくい頭（枠の上の端の中央）の位置と、その動きのベクトルで決める。
//!   ・足元が手前の人に隠れたコマは、足元を信じず、それまでの動きのベクトルで進める。
//! 距離は、その人の枠の高さの何倍か。worker-python/aggregator/head_tracker.py と同じ計算（tests/parity.py で突き合わせる）。
use crate::{config::Head as Settings, judge::Line, tracker::Person};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const MIN_HEIGHT: f64 = 20.0 / 1080.0; // 画面の高さに対する割合。これより小さい枠は、新しい人にしない

#[derive(Serialize, Deserialize, Clone)]
struct One {
    x: f64,
    foot: f64,
    top: f64,
    h: f64,
    vx: f64,
    vtop: f64,
    vfoot: f64,
    t: f64,
    hidden: bool,
    seen: bool, // 隠れていない足元を、一度でも見たか
}

#[derive(Serialize, Deserialize, Default)]
pub struct HeadTracker {
    people: IndexMap<u64, One>,
    next_id: u64,
}

/// 枠の下の辺の cover 以上が、より手前（足元が下）の人の枠に覆われているか
fn hidden(dets: &[([f64; 4], f64)], i: usize, cover: f64) -> bool {
    let a = dets[i].0;
    let mut spans: Vec<(f64, f64)> = dets
        .iter()
        .enumerate()
        .filter(|&(j, (b, s))| j != i && b[3] > a[3] + 0.04 * (a[3] - a[1]) && b[1] < a[3] && *s >= 0.3)
        .map(|(_, (b, _))| (a[0].max(b[0]), a[2].min(b[2])))
        .filter(|(l, r)| r > l)
        .collect();
    spans.sort_by(|p, q| p.0.total_cmp(&q.0).then(p.1.total_cmp(&q.1)));
    let (mut covered, mut end) = (0.0, f64::NEG_INFINITY);
    for (l, r) in spans {
        covered += (r - l.max(end)).max(0.0);
        end = end.max(r);
    }
    covered >= cover * (a[2] - a[0])
}

/// いちばん近い線からの (距離, 線の端からのはみ出し)。単位は身長
fn nearest(lines: &[Line], (w, h): (f64, f64), p: &One) -> (f64, f64) {
    let mut best: Option<(f64, f64)> = None;
    for l in lines {
        let (a, b) = ([l.line[0][0] * w, l.line[0][1] * h], [l.line[1][0] * w, l.line[1][1] * h]);
        let n = (b[0] - a[0]).hypot(b[1] - a[1]).max(1e-9);
        let (ux, uy, dx, dy) = ((b[0] - a[0]) / n, (b[1] - a[1]) / n, p.x - a[0], p.foot - a[1]);
        let along = dx * ux + dy * uy;
        let found = ((dx * uy - dy * ux) / p.h, 0f64.max(-along).max(along - n) / p.h);
        if best.is_none_or(|b| found.0.hypot(found.1) < b.0.hypot(b.1)) {
            best = Some(found);
        }
    }
    best.unwrap_or((f64::INFINITY, f64::INFINITY))
}

impl HeadTracker {
    /// dets は (枠, スコア)。返す枠の下の端は、予測した足元。
    pub fn update(&mut self, s: &Settings, lines: &[Line], frame: (f64, f64), dets: &[([f64; 4], f64)], t: f64) -> Vec<Person> {
        let min_h = MIN_HEIGHT * frame.1;
        let dets: Vec<_> = dets.iter().filter(|d| d.1 >= s.keep_score).copied().collect();
        let hid: Vec<bool> = (0..dets.len()).map(|i| hidden(&dets, i, s.cover)).collect();
        self.people.retain(|_, p| {
            let (d, off) = nearest(lines, frame, p);
            // 線のそばで、隠れずに消えた人は、扉に入ったとみて早めに忘れる（次に出てくる人と取り違えない）
            let wait = if d.abs() < 0.25 && off < 0.5 && !p.hidden { s.near_lost_seconds } else { s.lost_seconds };
            t - p.t <= wait + 1e-6
        });
        let mut pairs: Vec<(f64, u64, usize)> = vec![];
        for (&id, p) in &self.people {
            let dt = (t - p.t).min(s.predict_max_seconds);
            let (px, py) = (p.x + p.vx * dt, p.top + p.vtop * dt);
            for (j, (b, _)) in dets.iter().enumerate() {
                let mut d = ((b[0] + b[2]) / 2.0 - px).hypot(b[1] - py) / p.h;
                if !hid[j] && !p.hidden {
                    d += s.size * ((b[3] - b[1]).max(1e-3) / p.h).ln().abs();
                }
                if d <= s.max_dist + 0.3 * (t - p.t - 0.2) {
                    pairs.push((d, id, j));
                }
            }
        }
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        let (mut used_p, mut used_d, mut out) = (HashSet::new(), vec![false; dets.len()], vec![]);
        for (_, id, j) in pairs {
            if used_p.contains(&id) || used_d[j] {
                continue;
            }
            used_p.insert(id);
            used_d[j] = true;
            let (b, score) = dets[j];
            let p = self.people.get_mut(&id).unwrap();
            let (dt, x, mut foot) = ((t - p.t).max(1e-3), (b[0] + b[2]) / 2.0, b[3]);
            if p.seen && hid[j] {
                foot = b[3].max(p.foot + p.vfoot * dt * 0.8);
                p.vfoot *= 0.8;
            } else if p.seen {
                p.vfoot = 0.5 * p.vfoot + 0.5 * (foot - p.foot) / dt;
            }
            p.vx = 0.5 * p.vx + 0.5 * (x - p.x) / dt;
            p.vtop = 0.5 * p.vtop + 0.5 * (b[1] - p.top) / dt;
            p.seen |= !hid[j];
            (p.x, p.foot, p.top, p.h, p.t, p.hidden) = (x, foot, b[1], (foot - b[1]).max(min_h), t, hid[j]);
            out.push(Person { id, bx: [b[0], b[1], b[2], foot], score });
        }
        for (j, &(b, score)) in dets.iter().enumerate() {
            if used_d[j] || score < s.min_score || b[3] - b[1] <= min_h {
                continue;
            }
            let id = self.next_id;
            self.next_id += 1;
            self.people.insert(id, One { x: (b[0] + b[2]) / 2.0, foot: b[3], top: b[1], h: b[3] - b[1], vx: 0.0, vtop: 0.0, vfoot: 0.0, t, hidden: hid[j], seen: !hid[j] });
            out.push(Person { id, bx: b, score });
        }
        out
    }
}
