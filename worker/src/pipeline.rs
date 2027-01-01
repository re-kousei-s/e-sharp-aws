//! 1 台ぶんの状態を、検出の結果で進める（AWS を知らない計算だけ）。
use crate::{config::Aggregator, head::HeadTracker, judge::{Judge, Line}, tracker::Tracker};
use anyhow::Result;
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

#[derive(Serialize, Deserialize, Default)]
pub struct State {
    sig: String,
    tracker: Tracker,
    judge: Judge,
    head: HeadTracker, // 最後に足した。前の版の状態は長さが足りず読めないので、追跡だけ最初からになる（累計は残る）
}

impl State {
    /// 読めない状態（版が違う・ない）は、最初からにする
    pub fn load(blob: Option<&[u8]>) -> Self {
        blob.and_then(|b| {
            let mut raw = vec![];
            ZlibDecoder::new(b).read_to_end(&mut raw).ok()?;
            bincode::deserialize(&raw).ok()
        })
        .unwrap_or_default()
    }
    pub fn save(&self) -> Result<Vec<u8>> {
        let mut z = ZlibEncoder::new(vec![], Compression::default());
        z.write_all(&bincode::serialize(self)?)?;
        Ok(z.finish()?)
    }
}

#[derive(Clone, Default)]
pub struct Totals {
    pub n_in: i64,
    pub n_out: i64,
    pub frames: i64,
    pub last_ts: i64,
    pub lag_max: i64,
}

pub struct Record {
    pub ts_ms: i64,
    pub w: usize,
    pub h: usize,
    pub dets: Vec<([f64; 4], f64)>,
}

pub struct Crossing {
    pub key: String,
    pub ts_ms: i64,
    pub dir: &'static str,
    pub track_id: u64,
    pub line: String,
}

/// lines は端末の線の JSON、over は AGG_OVERRIDE。now は遅れの計算に使う今の時刻（ミリ秒）
pub fn advance(agg: &Aggregator, over: &str, lines: &serde_json::Value, state: &mut State, totals: &mut Totals, records: &[Record], now: impl Fn() -> i64) -> Result<Vec<Crossing>> {
    let parsed: Vec<Line> = serde_json::from_value(lines.clone())?;
    let mut out = vec![];
    for r in records {
        if r.ts_ms <= totals.last_ts {
            continue; // 処理済み（再配達）
        }
        let sig = serde_json::to_string(&(lines, r.w, r.h, over))?;
        if state.sig != sig {
            *state = State { sig, ..Default::default() }; // 最初か、線・画面の大きさ・調整の値が変わった
        }
        let frame = (r.w as f64, r.h as f64);
        let t = r.ts_ms as f64 / 1000.0;
        let tracks = match &agg.head {
            Some(s) => state.head.update(s, &parsed, frame, &r.dets, t),
            None => state.tracker.update(&agg.tracker, &parsed, frame, &r.dets, t),
        };
        for (i, e) in state.judge.update(agg, &parsed, frame, t, &tracks).into_iter().enumerate() {
            totals.n_in += e.inward as i64;
            totals.n_out += !e.inward as i64;
            out.push(Crossing { key: format!("x#{}#{i}", r.ts_ms), ts_ms: r.ts_ms, dir: if e.inward { "in" } else { "out" }, track_id: e.id, line: e.line });
        }
        totals.last_ts = r.ts_ms;
        totals.frames += 1;
        totals.lag_max = totals.lag_max.max(now() - r.ts_ms);
    }
    Ok(out)
}
