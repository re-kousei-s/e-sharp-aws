//! Python 版と突き合わせるための道具（tests/parity.py から呼ぶ）。
//!   parity judge <matrix.yaml> < 場面の JSON（1 行に 1 つ）   → 通過の JSON（1 行に 1 つ）
//!   parity detect <モデル> <本文のファイル>...                → 検出の JSON（1 行に 1 ファイル）
use anyhow::Result;
use hdt_worker::{config, detect::{Detector, round_to}, frames, pipeline::{self, Record, State, Totals}};
use serde_json::{Value, json};
use std::io::BufRead;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args[1] == "judge" {
        let yaml = std::fs::read_to_string(&args[2])?;
        for line in std::io::stdin().lock().lines() {
            let scene: Value = serde_json::from_str(&line?)?;
            let over = scene["override"].as_str().unwrap_or("");
            let agg = config::load(&yaml, over)?;
            let (w, h) = (scene["w"].as_u64().unwrap() as usize, scene["h"].as_u64().unwrap() as usize);
            let frames: Vec<(i64, Vec<([f64; 4], f64)>)> = serde_json::from_value(scene["frames"].clone())?;
            let (mut blob, mut totals, mut out) = (None::<Vec<u8>>, Totals::default(), vec![]);
            // 本番と同じく 25 枚ごとに、状態を保存して読み直す
            for part in frames.chunks(25) {
                let records: Vec<Record> = part.iter().map(|(ts_ms, dets)| Record { ts_ms: *ts_ms, w, h, dets: dets.clone() }).collect();
                let mut state = State::load(blob.as_deref());
                for c in pipeline::advance(&agg, over, &scene["lines"], &mut state, &mut totals, &records, || 0)? {
                    out.push(json!([c.ts_ms, c.dir, c.track_id, c.line]));
                }
                blob = Some(state.save()?);
            }
            println!("{}", Value::Array(out));
        }
    } else {
        let mut det = Detector::new(&args[2], 0.1)?;
        for file in &args[3..] {
            let t = std::time::Instant::now();
            let images = frames::decode(&std::fs::read(file)?)?;
            let decode = t.elapsed().as_secs_f64();
            let mut all = vec![];
            for (_, img) in &images {
                all.push(det.detect(img)?.into_iter().map(|(b, s)| { let b = b.map(|v| round_to(v, 1)); json!([b[0], b[1], b[2], b[3], round_to(s, 3)]) }).collect::<Vec<_>>());
            }
            println!("{}", json!({"dets": all, "decode": decode, "total": t.elapsed().as_secs_f64()}));
        }
    }
    Ok(())
}
