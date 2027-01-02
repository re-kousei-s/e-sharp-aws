//! EC2 の認識ワーカー（worker/serverless/ec2_worker.py と app.py の判定の部分の Rust 版）。
//! S3 の q/<端末ID>/ に置かれた映像を、担当札を取りながら古い順に処理する。AWS に触る部分は aws/。
//! 状態は、属性 rs（zlib(bincode)）に置く。Python 版の blob（pickle）とは互換がない。
mod aws;

use anyhow::{Context, Result, anyhow};
use aws::{Aws, imds, now_ms};
use hdt_worker::{config::{self, Aggregator}, detect::{Detector, round_to}, frames, pipeline::{self, Record, State}};
use std::{collections::{HashSet, VecDeque}, env, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant}};
use tokio::sync::Mutex;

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
        // ふだんは、札を返さずに期限切れを待つ（書き込みを減らす）。この端末の映像がまだ残っているときは、手の空いた
        // ほかの EC2 が取れるように、すぐ返す（返さないと、たまった分を 1 台が抱え込む）
        let more = matches!(&result, Ok(Some(done)) if keys.back() != Some(done));
        if more || result.is_err() || failed.is_some() || lease.contains_key("failed") {
            self.aws.give(camera, failed.as_ref().map(|f| (f.0.as_str(), f.1))).await?;
        }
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
        let fresh: Vec<_> = images.iter().filter(|(ts_ms, _)| now_ms() - ts_ms <= self.stale_ms).collect();
        let found = detector.detect(&fresh.iter().map(|(_, img)| img).collect::<Vec<_>>())?;
        let records: Vec<_> = fresh.iter().zip(found).map(|((ts_ms, img), f)| {
            let dets = f.into_iter().map(|(b, score)| (b.map(|v| round_to(v, 1)), round_to(score, 3))).collect();
            Record { ts_ms: *ts_ms, w: img.w, h: img.h, dets }
        }).collect();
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
        if totals.frames == row.totals.frames {
            return self.aws.rewrite(camera, &row).await; // 前に状態まで書けている映像。通過の記録を書く前に落ちていたかもしれないので、書き直す
        }
        let blob = state.save().context("状態を保存できない")?;
        self.aws.save(camera, row, &totals, blob, &crossings).await?;
        for c in crossings {
            println!("通過 {camera} {} {}", c.dir.to_uppercase(), c.line);
        }
        Ok(())
    }
}

/// この EC2 の中で分け合う、処理待ちの一覧。S3 の一覧は 1 回ごとに料金がかかるので、まとめて 1 つだけ取る。
#[derive(Default)]
struct Board {
    todo: Vec<(String, VecDeque<String>)>,
    busy: HashSet<String>, // 処理中の端末
    listed: Option<Instant>,
}

impl Board {
    async fn next(&mut self, aws: &Aws, every: Duration) -> Result<Option<(String, VecDeque<String>)>> {
        if self.listed.is_none_or(|t| t.elapsed() >= every) {
            self.todo = aws.pending().await?;
            self.todo.retain(|f| !self.busy.contains(&f.0));
            self.listed = Some(Instant::now());
        }
        if self.todo.is_empty() {
            return Ok(None);
        }
        let job = self.todo.remove(0);
        self.busy.insert(job.0.clone());
        Ok(Some(job))
    }

    /// 処理し終えた。done は処理したキー。残りがあれば後ろに回して、ほかの端末を先にする。
    /// done がなければ、ほかの EC2 が担当中か失敗なので、次の一覧でまた見る
    fn finish(&mut self, camera: String, mut keys: VecDeque<String>, done: Option<String>) {
        self.busy.remove(&camera);
        let Some(done) = done else { return };
        while keys.pop_front().is_some_and(|k| k != done) {}
        if !keys.is_empty() {
            self.todo.push((camera, keys));
        }
    }
}

async fn run(ctx: Ctx, mut detector: Detector, board: Arc<Mutex<Board>>, stop: Arc<AtomicBool>) {
    println!("ready");
    if let Err(e) = ctx.aws.report_ready().await {
        println!("起動の記録に失敗 {e:?}");
    }
    let every = Duration::from_secs_f64(var("LIST_SEC", "5").parse().unwrap_or(5.0));
    while !stop.load(Ordering::Relaxed) {
        let job = board.lock().await.next(&ctx.aws, every).await;
        let result = match job {
            Ok(Some((camera, keys))) => {
                let done = ctx.work(&mut detector, &camera, &keys).await;
                let (done, result) = match done {
                    Ok(d) => (d, Ok(())),
                    Err(e) => (None, Err(e)),
                };
                board.lock().await.finish(camera, keys, done);
                result
            }
            Ok(None) => {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok(())
            }
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            println!("S3 か DynamoDB に失敗 {}", format!("{e:?}").chars().take(300).collect::<String>());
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
    let board = Arc::new(Mutex::new(Board::default()));
    let workers: Vec<_> = (0..procs)
        .map(|i| {
            let bucket = env::var("FRAMES_BUCKET").expect("FRAMES_BUCKET");
            let ctx = Ctx {
                aws: Aws::new(&cfg, var("TABLE", "hdt"), bucket, format!("{instance}#{i}")),
                stale_ms: var("STALE_MS", "2700000").parse().unwrap_or(2_700_000), over: over.clone(), agg: agg.clone(),
            };
            let (stop, board, model, handle) = (stop.clone(), board.clone(), model.clone(), tokio::runtime::Handle::current());
            // 検出は CPU を使い続けるので、1 つずつ別のスレッドで動かす
            std::thread::spawn(move || -> Result<()> {
                let detector = Detector::new(&model, min_score)?;
                handle.block_on(run(ctx, detector, board, stop));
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
