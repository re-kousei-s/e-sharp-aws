//! 受け取った本文（H.264 か JPEG）を、[(撮影時刻, 画像)] にする。
use crate::detect::Image;
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use openh264::{decoder::Decoder, formats::YUVSource};
use serde_json::Value;

const MAX_FRAMES: usize = 100; // 送信ページは 15 秒ぶん（60 枚）を 1 つにまとめる

/// BT.601（限られた範囲）の YUV 4:2:0 → BGR。ffmpeg の bgr24 への変換にそろえる
fn to_bgr(yuv: &impl YUVSource) -> Image {
    let (w, h) = yuv.dimensions();
    let (ys, us, vs) = yuv.strides();
    let mut bgr = vec![0u8; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            let c = 298 * (yuv.y()[y * ys + x] as i32 - 16);
            let d = yuv.u()[(y / 2) * us + x / 2] as i32 - 128;
            let e = yuv.v()[(y / 2) * vs + x / 2] as i32 - 128;
            let p = &mut bgr[(y * w + x) * 3..][..3];
            p[0] = ((c + 516 * d + 128) >> 8).clamp(0, 255) as u8;
            p[1] = ((c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8;
            p[2] = ((c + 409 * e + 128) >> 8).clamp(0, 255) as u8;
        }
    }
    Image { w, h, bgr }
}

pub fn h264(data: &[u8]) -> Result<Vec<Image>> {
    let mut decoder = Decoder::new()?;
    let mut images = vec![];
    for nal in openh264::nal_units(data) {
        if let Some(frame) = decoder.decode(nal)? {
            images.push(to_bgr(&frame));
        }
        if images.len() > MAX_FRAMES {
            bail!("枚数が多すぎる");
        }
    }
    for frame in decoder.flush_remaining()? {
        images.push(to_bgr(&frame));
    }
    Ok(images)
}

fn jpeg(data: &[u8]) -> Result<Image> {
    use zune_jpeg::{JpegDecoder, zune_core::{colorspace::ColorSpace, options::DecoderOptions}};
    let mut dec = JpegDecoder::new_with_options(data, DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGR));
    let bgr = dec.decode()?;
    let (w, h) = dec.dimensions().context("大きさがない")?;
    Ok(Image { w, h, bgr })
}

pub fn decode(body: &[u8]) -> Result<Vec<(i64, Image)>> {
    let body: Value = serde_json::from_slice(body)?;
    let stamp = |v: &Value| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).context("時刻がない");
    let mut out = vec![];
    if let Some(h) = body.get("h264") {
        let stamps = body["ts_ms"].as_array().context("ts_ms がない")?.iter().map(stamp).collect::<Result<Vec<_>>>()?;
        if !(1..=MAX_FRAMES).contains(&stamps.len()) {
            bail!("枚数が範囲外: {}", stamps.len());
        }
        let images = self::h264(&STANDARD.decode(h.as_str().context("h264 がない")?)?)?;
        if images.len() < stamps.len() {
            bail!("枚数が合わない: 時刻 {}・映像 {}", stamps.len(), images.len());
        }
        out.extend(stamps.into_iter().zip(images));
    } else {
        for f in body["frames"].as_array().context("frames がない")?.iter().take(MAX_FRAMES) {
            let data = STANDARD.decode(f["jpeg"].as_str().context("jpeg がない")?)?;
            if let Ok(img) = jpeg(&data) {
                out.push((stamp(&f["ts_ms"])?, img));
            }
        }
    }
    out.sort_by_key(|f| f.0);
    Ok(out)
}
