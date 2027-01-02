//! YOLOX の人の検出（OpenVINO の C API）。worker/common/detector_yolox.py の RECT + openvino と同じ前処理・後処理。
use anyhow::{Context, Result, anyhow};
use openvino::{Core, DeviceType, ElementType, InferRequest, RwPropertyKey, Shape, Tensor};
use std::{collections::HashMap, path::Path};

const SIZE: usize = 416;
pub const BATCH: usize = 4; // 入力の大きさを決めたモデルは、この枚数をまとめて認識する（1 枚ずつより 2 割ほど速い）

pub struct Image {
    pub w: usize,
    pub h: usize,
    pub bgr: Vec<u8>,
}

struct Net {
    // request はモデルより先に捨てる（宣言の順に捨てられる）
    request: InferRequest,
    _compiled: openvino::CompiledModel,
}

pub struct Detector {
    nets: HashMap<(usize, usize), Option<Net>>, // (縦, 横) → 大きさを決めた 4 枚用のモデル。ファイルがない大きさは None
    any: Option<Net>,                           // どの大きさでも使える 1 枚用のモデル
    core: Core,                                 // モデルより後に捨てる
    model: String,
    min_score: f32,
}

/// cv2.resize の INTER_LINEAR（8 ビット、固定小数 11 ビット）と同じ計算
fn resize(src: &Image, dw: usize, dh: usize) -> Vec<u8> {
    let taps = |s: usize, d: usize| -> Vec<(usize, usize, i32, i32)> {
        let scale = 1.0 / (d as f64 / s as f64);
        (0..d)
            .map(|x| {
                let mut f = ((x as f64 + 0.5) * scale - 0.5) as f32;
                let mut i = f.floor() as isize;
                f -= i as f32;
                if i < 0 {
                    (i, f) = (0, 0.0);
                }
                if i >= s as isize - 1 {
                    (i, f) = (s as isize - 1, 0.0);
                }
                let i = i as usize;
                (i, (i + 1).min(s - 1), ((1.0 - f) * 2048.0).round_ties_even() as i32, (f * 2048.0).round_ties_even() as i32)
            })
            .collect()
    };
    let (xs, ys) = (taps(src.w, dw), taps(src.h, dh));
    let row = |y: usize, out: &mut [i32]| {
        let line = &src.bgr[y * src.w * 3..];
        for (x, &(a, b, wa, wb)) in xs.iter().enumerate() {
            for c in 0..3 {
                out[x * 3 + c] = line[a * 3 + c] as i32 * wa + line[b * 3 + c] as i32 * wb;
            }
        }
    };
    let mut out = vec![0u8; dw * dh * 3];
    let (mut r0, mut r1) = (vec![0i32; dw * 3], vec![0i32; dw * 3]);
    for (y, &(a, b, wa, wb)) in ys.iter().enumerate() {
        row(a, &mut r0);
        row(b, &mut r1);
        for (x, v) in out[y * dw * 3..(y + 1) * dw * 3].iter_mut().enumerate() {
            *v = ((((wa * (r0[x] >> 4)) >> 16) + ((wb * (r1[x] >> 4)) >> 16) + 2) >> 2).clamp(0, 255) as u8;
        }
    }
    out
}

/// 枠 xyxy（元の画像の座標）とスコア
pub type Found = Vec<([f32; 4], f32)>;

/// 入力の大きさ：(縮めた横, 縮めた縦, 32 の倍数にそろえた縦, 同じく横, 縮尺)
fn fit(img: &Image) -> (usize, usize, usize, usize, f64) {
    let r = SIZE as f64 / img.w.max(img.h) as f64;
    let (nw, nh) = ((img.w as f64 * r).round_ties_even() as usize, (img.h as f64 * r).round_ties_even() as usize);
    (nw, nh, nh.div_ceil(32) * 32, nw.div_ceil(32) * 32, r)
}

/// 画像 1 枚を、モデルの入力の 1 枚ぶん（BGR の順に 3 面）に書く
fn fill(img: &Image, data: &mut [f32]) {
    let (nw, nh, height, width, _) = fit(img);
    let small = resize(img, nw, nh);
    data.fill(114.0);
    for y in 0..nh {
        for x in 0..nw {
            for c in 0..3 {
                data[c * height * width + y * width + x] = small[(y * nw + x) * 3 + c] as f32;
            }
        }
    }
}

/// モデルの出力の 1 枚ぶん（候補の数 × 85）を、枠にする
fn boxes(out: &[f32], img: &Image, min_score: f32) -> Found {
    let (_, _, height, width, r) = fit(img);
    let mut found = vec![];
    let mut i = 0;
    for stride in [8usize, 16, 32] {
        for gy in 0..height / stride {
            for gx in 0..width / stride {
                let o = &out[i * 85..i * 85 + 85];
                i += 1;
                let score = o[4] * o[5];
                if score < min_score {
                    continue;
                }
                let s = stride as f32;
                let (cx, cy) = ((o[0] + gx as f32) * s, (o[1] + gy as f32) * s);
                let (w, h) = (o[2].exp() * s, o[3].exp() * s);
                let r = r as f32;
                found.push(([(cx - w / 2.0) / r, (cy - h / 2.0) / r, (cx + w / 2.0) / r, (cy + h / 2.0) / r], score));
            }
        }
    }
    nms(found, min_score, 0.5)
}

impl Detector {
    /// model は、どの大きさでも使えるモデル（….dyn.onnx）。大きさを決めたモデル（….縦x横.b4.onnx）が隣にあれば、そちらを使う
    pub fn new(model: &str, min_score: f32) -> Result<Self> {
        let mut core = Core::new().map_err(|e| anyhow!("OpenVINO を読み込めない: {e}"))?;
        core.set_property(&DeviceType::CPU, &RwPropertyKey::HintPerformanceMode, "LATENCY")?;
        core.set_property(&DeviceType::CPU, &RwPropertyKey::InferenceNumThreads, "1")?;
        let mut d = Self { nets: HashMap::new(), any: None, core, model: model.into(), min_score };
        if !d.fixed(256, 416)? {
            d.any()?; // 16:9 の横向き（ふだんの映像）は、先に準備しておく
        }
        Ok(d)
    }

    fn load(&mut self, path: &str) -> Result<Net> {
        let net = self.core.read_model_from_file(path, "").with_context(|| format!("モデルを読めない: {path}"))?;
        let mut compiled = self.core.compile_model(&net, DeviceType::CPU)?;
        Ok(Net { request: compiled.create_infer_request()?, _compiled: compiled })
    }

    fn any(&mut self) -> Result<&mut Net> {
        if self.any.is_none() {
            self.any = Some(self.load(&self.model.clone())?);
        }
        Ok(self.any.as_mut().unwrap())
    }

    /// この大きさ専用のモデルを用意する。なければ false
    fn fixed(&mut self, height: usize, width: usize) -> Result<bool> {
        if !self.nets.contains_key(&(height, width)) {
            let path = self.model.replace(".dyn.", &format!(".{height}x{width}.b{BATCH}."));
            let net = if path != self.model && Path::new(&path).exists() { Some(self.load(&path)?) } else { None };
            self.nets.insert((height, width), net);
        }
        Ok(self.nets[&(height, width)].is_some())
    }

    /// 画像ごとの枠。大きさが同じものが続く間は、まとめて認識する
    pub fn detect(&mut self, images: &[&Image]) -> Result<Vec<Found>> {
        let mut all = vec![];
        for same in images.chunk_by(|a, b| (a.w, a.h) == (b.w, b.h)) {
            let (_, _, height, width, _) = fit(same[0]);
            let fixed = self.fixed(height, width)?;
            let batch = if fixed { BATCH } else { 1 };
            let min_score = self.min_score;
            let net = if fixed { self.nets.get_mut(&(height, width)).unwrap().as_mut().unwrap() } else { self.any()? };
            let size = 3 * height * width;
            for part in same.chunks(batch) {
                let mut input = Tensor::new(ElementType::F32, &Shape::new(&[batch as i64, 3, height as i64, width as i64])?)?;
                let data = input.get_data_mut::<f32>()?;
                data.fill(114.0); // 端数のときの余りは、何も写っていない画像にする
                for (img, d) in part.iter().zip(data.chunks_exact_mut(size)) {
                    fill(img, d);
                }
                net.request.set_input_tensor(&input)?;
                net.request.infer()?;
                let output = net.request.get_output_tensor()?;
                let shape = output.get_shape()?;
                anyhow::ensure!(shape.get_dimensions().first() == Some(&(batch as i64)), "モデルの出力の枚数が違う: {:?}", shape.get_dimensions());
                let out = output.get_data::<f32>()?; // (枚数, 候補の数, 85)
                all.extend(part.iter().zip(out.chunks_exact(out.len() / batch)).map(|(img, o)| boxes(o, img, min_score)));
            }
        }
        Ok(all)
    }
}

/// cv2.dnn.NMSBoxes と同じ：スコアの高い順に、残した枠との重なりが iou 以下のものを残す
fn nms(mut found: Vec<([f32; 4], f32)>, min_score: f32, iou: f64) -> Vec<([f32; 4], f32)> {
    found.retain(|d| d.1 > min_score);
    found.sort_by(|a, b| b.1.total_cmp(&a.1));
    let area = |b: &[f32; 4]| (b[2] - b[0]) as f64 * (b[3] - b[1]) as f64;
    let mut kept: Vec<([f32; 4], f32)> = vec![];
    for d in found {
        let overlaps = kept.iter().any(|k| {
            let w = (d.0[2].min(k.0[2]) - d.0[0].max(k.0[0])).max(0.0) as f64;
            let h = (d.0[3].min(k.0[3]) - d.0[1].max(k.0[1])).max(0.0) as f64;
            w * h / (area(&d.0) + area(&k.0) - w * h) > iou
        });
        if !overlaps {
            kept.push(d);
        }
    }
    kept
}

/// Python の round(v, n) と同じ丸め
pub fn round_to(v: f32, n: usize) -> f64 {
    format!("{:.*}", n, v as f64).parse().unwrap_or(0.0)
}
