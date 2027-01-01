//! 追跡：worker/aggregator/simple_tracker.py の移植（greedy のみ）。
use crate::config::Tracker as Settings;
use crate::judge::{Geom, Line};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

/// [人ID, x1, y1, x2, y2, スコア]
#[derive(Clone, Copy)]
pub struct Person {
    pub id: u64,
    pub bx: [f64; 4],
    pub score: f64,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Tracker {
    people: IndexMap<u64, ([f64; 4], f64)>,
    velocity: IndexMap<u64, [f64; 2]>,
    next_id: u64,
}

fn center(b: &[f64; 4]) -> [f64; 2] {
    [(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0]
}

impl Tracker {
    /// dets は (枠, スコア)。t は時刻（秒）。
    pub fn update(&mut self, s: &Settings, lines: &[Line], frame: (f64, f64), dets: &[([f64; 4], f64)], t: f64) -> Vec<Person> {
        let geoms: Vec<Geom> = if s.near_lost_seconds > 0.0 { lines.iter().map(|l| Geom::new(l, frame, 0.25)).collect() } else { vec![] };
        let wait = |b: &[f64; 4]| {
            let foot = [(b[0] + b[2]) / 2.0, b[3]];
            for g in &geoms {
                let (d, inside) = g.measure(foot, frame.1);
                if inside && d.abs() < s.near_dist {
                    return s.near_lost_seconds.min(s.lost_seconds);
                }
            }
            s.lost_seconds
        };
        self.people.retain(|_, p| t - p.1 <= wait(&p.0) + 1e-6);
        let people = &self.people;
        self.velocity.retain(|i, _| people.contains_key(i));
        let dets: Vec<_> = dets.iter().filter(|d| d.1 >= s.min_score).copied().collect();

        let mut pairs: Vec<(f64, u64, usize)> = vec![];
        for (&pid, &(pb, pt)) in &self.people {
            let mut pc = center(&pb);
            if s.predict && let Some(v) = self.velocity.get(&pid) {
                let dt = (t - pt).min(s.predict_max_seconds);
                pc = [pc[0] + v[0] * dt, pc[1] + v[1] * dt];
            }
            let ph = (pb[3] - pb[1]).max(1.0);
            for (j, (b, _)) in dets.iter().enumerate() {
                if s.size_ratio > 0.0 {
                    let r = (b[3] - b[1]).max(1.0) / ph;
                    if r > s.size_ratio || r < 1.0 / s.size_ratio {
                        continue;
                    }
                }
                let c = center(b);
                let d = (c[0] - pc[0]).hypot(c[1] - pc[1]) / ph;
                if d <= s.max_dist {
                    pairs.push((d, pid, j));
                }
            }
        }
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        let (mut used_p, mut used_d, mut matched) = (std::collections::HashSet::new(), vec![false; dets.len()], vec![]);
        for (_, pid, j) in pairs {
            if used_p.contains(&pid) || used_d[j] {
                continue;
            }
            used_p.insert(pid);
            used_d[j] = true;
            matched.push((pid, j));
        }

        let mut out = vec![];
        for (pid, j) in matched {
            let (b, score) = dets[j];
            if s.predict {
                let (pb, pt) = self.people[&pid];
                let dt = t - pt;
                if 0.0 < dt && dt <= s.predict_max_seconds {
                    let (n, o) = (center(&b), center(&pb));
                    let v = [(n[0] - o[0]) / dt, (n[1] - o[1]) / dt];
                    let v = match self.velocity.get(&pid) {
                        Some(old) => [0.5 * old[0] + 0.5 * v[0], 0.5 * old[1] + 0.5 * v[1]],
                        None => v,
                    };
                    self.velocity.insert(pid, v);
                }
            }
            self.people.insert(pid, (b, t));
            out.push(Person { id: pid, bx: b, score });
        }
        for (j, &(b, score)) in dets.iter().enumerate() {
            if used_d[j] {
                continue;
            }
            let pid = self.next_id;
            self.next_id += 1;
            self.people.insert(pid, (b, t));
            out.push(Person { id: pid, bx: b, score });
        }
        out
    }
}
