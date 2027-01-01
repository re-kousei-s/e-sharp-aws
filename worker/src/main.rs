//! EC2 の認識ワーカー（worker/serverless/ec2_worker.py と app.py の判定の部分の Rust 版）。
//! S3 の q/<端末ID>/ に置かれた映像を、担当札を取りながら古い順に処理する。AWS に触る部分は aws/。
//! 状態は、属性 rs（zlib(bincode)）に置く。Python 版の blob（pickle）とは互換がない。
mod aws;

use anyhow::{Context, Result, anyhow};
use aws::{Aws, imds, now_ms};
use hdt_worker::{config::{self, Aggregator}, detect::{Detector, round_to}, frames, pipeline::{self, Record, State}};
use std::{collections::VecDeque, env, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant}};

const MAX_FAILS: i64 = 5;

struct Ctx {
    aws: Aws,
    stale_ms: i64,
    over: String,
    agg: Aggregator,
}

fn var(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}

impl Ctx {
    /// この端末の一番古い映像を 1 つ処理する。処理したら、そのキーを返す。
    async fn work(&self, detector: &mut Detector, camera: &str, keys: &VecDeque<String>) -> Result<Option<String>> {
        let Some(lease) = self.aws.take(camera).await? else { return Ok(None) };
        let mut failed: Option<(String, i64)> = None;
        let result: Result<Option<String>> = async {
            for key in keys {
                let Some(body) = self.aws.read(key).await? else { continue }; // ほかのワーカーが処理した
                if let Err(e) = self.process(detector, camera, &body).await {
                    let same = lease.get("failed").and_then(|v| v.as_s().ok()) == Some(key);
                    let fails = if same { lease.get("fails").and_then(|v| v.as_n().ok()).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0) + 1 } else { 1 };
                    println!("失敗 {camera} {fails} {}", format!("{e:?}").chars().take(300).collect::<String>());
                    if fails < MAX_FAILS {
                        failed = Some((key.clone(), fails));
                        return Ok(None);
                    }
                    println!("諦めて捨てた {key}");
                }
                self.aws.remove(key).await?;
                return Ok(Some(key.clone()));
            }
            Ok(None)
        }
        .await;
        self.aws.give(camera, failed.as_ref().map(|f| (f.0.as_str(), f.1))).await?;
        result
    }

    async fn process(&self, detector: &mut Detector, camera: &str, body: &[u8]) -> Result<()> {
        if self.aws.lines(camera).await?.is_none() {
            return Ok(()); // 認識 OFF の端末の映像は、検出もしない
        }
        let images = match frames::decode(body) {
            Ok(f) => f,
            Err(e) => {
                println!("本文を読めないので捨てた {camera} {e}"); // 壊れた本文は、配り直しても直らない
                return Ok(());
            }
        };
        let mut records = vec![];
        for (ts_ms, img) in &images {
            if now_ms() - ts_ms > self.stale_ms {
                continue;
            }
            let dets = detector.detect(img)?.into_iter().map(|(b, score)| (b.map(|v| round_to(v, 1)), round_to(score, 3))).collect();
            records.push(Record { ts_ms: *ts_ms, w: img.w, h: img.h, dets });
        }
        if records.len() < images.len() {
            println!("古い映像を捨てた {camera}: {} 枚", images.len() - records.len());
        }
        if records.is_empty() {
            return Ok(());
        }
        // 検出の間に認識が OFF になった・線が変わったことがあるので、読み直す
        let Some(lines) = self.aws.lines(camera).await? else { return Ok(()) };
        let row = self.aws.state(camera).await?;
        let mut state = State::load(row.blob.as_deref()); // 読めなければ、累計だけ引き継いで追跡をやり直す
        let mut totals = row.totals.clone();
        let crossings = pipeline::advance(&self.agg, &self.over, &lines, &mut state, &mut totals, &records, now_ms)?;
        let blob = state.save().context("状態を保存できない")?;
        self.aws.save(camera, row, &totals, blob, &crossings).await?;
        for c in crossings {
            println!("通過 {camera} {} {}", c.dir.to_uppercase(), c.line);
        }
        Ok(())
    }
}

async fn run(ctx: Ctx, mut detector: Detector, stop: Arc<AtomicBool>) {
    println!("ready");
    if let Err(e) = ctx.aws.report_ready().await {
        println!("起動の記録に失敗 {e:?}");
    }
    let list_sec = Duration::from_secs_f64(var("LIST_SEC", "3").parse().unwrap_or(3.0));
    let (mut todo, mut listed): (Vec<(String, VecDeque<String>)>, Option<Instant>) = (vec![], None);
    while !stop.load(Ordering::Relaxed) {
        let step: Result<()> = async {
            if listed.is_none_or(|t| t.elapsed() >= list_sec) {
                todo = ctx.aws.pending().await?;
                listed = Some(Instant::now());
            }
            while !todo.is_empty() {
                let (camera, mut keys) = todo.remove(0);
                if let Some(key) = ctx.work(&mut detector, &camera, &keys).await? {
                    while keys.pop_front().is_some_and(|k| k != key) {}
                    if !keys.is_empty() {
                        todo.push((camera, keys)); // 後ろに回して、ほかの端末を先にする
                    }
                    return Ok(());
                }
                // ほかのワーカーが担当中。次の一覧でまた見る
            }
            let rest = listed.map_or(Duration::ZERO, |t| list_sec.saturating_sub(t.elapsed()));
            tokio::time::sleep(rest.max(Duration::from_millis(50))).await;
            Ok(())
        }
        .await;
        if let Err(e) = step {
            println!("S3 か DynamoDB に失敗 {}", format!("{e:?}").chars().take(300).collect::<String>());
            todo.clear();
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let over = var("AGG_OVERRIDE", "");
    let agg = config::load(&std::fs::read_to_string("matrix.yaml").context("matrix.yaml がない")?, &over)?;
    let model = format!("{}/yolox/yolox_tiny.416.dyn.onnx", var("MODELS_DIR", "/models"));
    let min_score: f32 = var("MIN_SCORE", "0.1").parse()?;
    let procs: usize = var("PROCS", "2").parse()?;
    let instance = imds("instance-id").await.unwrap_or_else(|| "local".into());
    let cfg = aws::load_config().await;
    let stop = Arc::new(AtomicBool::new(false));
    let workers: Vec<_> = (0..procs)
        .map(|i| {
            let bucket = env::var("FRAMES_BUCKET").expect("FRAMES_BUCKET");
            let ctx = Ctx {
                aws: Aws::new(&cfg, var("TABLE", "hdt"), bucket, format!("{instance}#{i}")),
                stale_ms: var("STALE_MS", "2700000").parse().unwrap_or(2_700_000), over: over.clone(), agg: agg.clone(),
            };
            let (stop, model, handle) = (stop.clone(), model.clone(), tokio::runtime::Handle::current());
            // 検出は CPU を使い続けるので、1 つずつ別のスレッドで動かす
            std::thread::spawn(move || -> Result<()> {
                let detector = Detector::new(&model, min_score)?;
                handle.block_on(run(ctx, detector, stop));
                Ok(())
            })
        })
        .collect();
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut ticks = 0;
    loop {
        tokio::select! {
            _ = term.recv() => break,
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
        if workers.iter().any(|w| w.is_finished()) {
            break; // 1 つでも勝手に落ちたら、systemd に立て直させる
        }
        ticks += 1;
        if ticks % 5 == 0 && imds("spot/instance-action").await.is_some() {
            println!("スポットの回収の予告");
            stop.store(true, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_secs(300)).await; // このまま回収される
        }
    }
    let asked = !workers.iter().any(|w| w.is_finished());
    stop.store(true, Ordering::Relaxed);
    tokio::task::spawn_blocking(move || {
        for w in workers {
            match w.join() {
                Ok(Err(e)) => println!("{e:?}"),
                _ => {}
            }
        }
    })
    .await?;
    if asked { Ok(()) } else { Err(anyhow!("ワーカーが止まった")) }
}
