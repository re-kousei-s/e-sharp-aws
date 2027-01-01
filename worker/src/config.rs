//! 追跡と判定の設定（config/matrix.yaml の aggregator。環境変数 AGG_OVERRIDE で上書き）。Python 版の app.py と同じ決め方。
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize, Clone)]
#[serde(default)]
pub struct Tracker {
    pub max_dist: f64,
    pub lost_seconds: f64,
    pub min_score: f64,
    pub size_ratio: f64,
    pub predict: bool,
    pub predict_max_seconds: f64,
    pub assign: String,
    pub low_score: f64,
    pub near_lost_seconds: f64,
    pub near_dist: f64,
}
impl Default for Tracker {
    fn default() -> Self {
        Self { max_dist: 0.8, lost_seconds: 1.0, min_score: 0.25, size_ratio: 0.0, predict: false, predict_max_seconds: 0.6, assign: "greedy".into(), low_score: 0.0, near_lost_seconds: 0.0, near_dist: 0.07 }
    }
}

/// 頭でつなぐ追跡（head.rs）の設定。aggregator.head。aggregator.tracker の mode を head にすると使う
#[derive(Deserialize, Clone)]
#[serde(default)]
pub struct Head {
    pub max_dist: f64,            // 同じ人とみなす、頭の位置のずれの上限（身長の何倍か）
    pub size: f64,                // 大きさの違いを、どれだけ距離に足すか
    pub cover: f64,               // 足元の幅のこの割合以上が覆われていたら、隠れたとみなす
    pub lost_seconds: f64,
    pub near_lost_seconds: f64,
    pub predict_max_seconds: f64,
    pub min_score: f64,           // 新しい人とみなすスコア
    pub keep_score: f64,          // 追っている人につなぐスコア
}
impl Default for Head {
    fn default() -> Self {
        Self { max_dist: 0.6, size: 0.2, cover: 0.5, lost_seconds: 1.0, near_lost_seconds: 0.5, predict_max_seconds: 0.5, min_score: 0.25, keep_score: 0.2 }
    }
}

#[derive(Deserialize, Clone)]
#[serde(default)]
pub struct Tiles {
    pub rows: i32,
    pub depth: f64,
    pub gap: f64,
    pub extend: f64,
    pub vanish_seconds: f64,
    pub shrink: f64,
    pub shrink_top: f64,
    pub hidden_vanish: bool,
    pub same_seconds: f64,
    pub appear_row: i32,
    pub born_row: i32,
    pub hold_seconds: f64,
    pub forget_seconds: f64,
}
impl Default for Tiles {
    fn default() -> Self {
        Self { rows: 3, depth: 0.06, gap: 0.02, extend: 0.25, vanish_seconds: 0.4, shrink: 0.7, shrink_top: 0.1, hidden_vanish: true, same_seconds: 2.0, appear_row: 1, born_row: 0, hold_seconds: 2.0, forget_seconds: 10.0 }
    }
}

#[derive(Deserialize, Clone)]
#[serde(default)]
pub struct Track {
    pub win_seconds: f64,
    pub margin: f64,
    pub near_dist: f64,
    pub approach_from: f64,
    pub born_dist: f64,
    pub appear_dist: f64,
    pub appear_gain: f64,
    pub confirm_seconds: f64,
    pub vanish_seconds: f64,
    pub extend: f64,
    pub shrink: f64,
    pub shrink_top: f64,
    pub same_seconds: f64,
    pub forget_seconds: f64,
}
impl Default for Track {
    fn default() -> Self {
        Self { win_seconds: 0.5, margin: 0.01, near_dist: 0.07, approach_from: 0.07, born_dist: 0.13, appear_dist: 0.07, appear_gain: 0.02, confirm_seconds: 0.6, vanish_seconds: 0.4, extend: 0.25, shrink: 0.7, shrink_top: 0.1, same_seconds: 2.0, forget_seconds: 10.0 }
    }
}

#[derive(Clone)]
pub struct Aggregator {
    pub tracker: Tracker,
    pub head: Option<Head>, // あれば、頭でつなぐ追跡を使う
    pub tiles: Tiles,
    pub track: Track,
    pub kind: String,
    pub edge: f64,
    pub vote_seconds: f64,
}

/// matrix.yaml の文字列と AGG_OVERRIDE（空なら上書きなし）から作る。移植していない設定は、黙って無視せずに失敗する。
pub fn load(yaml: &str, over: &str) -> Result<Aggregator> {
    let root: Value = serde_yaml::from_str(yaml).context("matrix.yaml を読めない")?;
    let mut agg = root.get("aggregator").cloned().context("aggregator がない")?;
    if !over.is_empty() {
        let over: serde_json::Map<String, Value> = serde_json::from_str(over).context("AGG_OVERRIDE を読めない")?;
        for (section, values) in over {
            let mut merged = agg.get(&section).and_then(Value::as_object).cloned().unwrap_or_default();
            merged.extend(values.as_object().context("AGG_OVERRIDE の値は辞書")?.clone());
            agg[section.as_str()] = Value::Object(merged);
        }
    }
    let section = |name: &str| agg.get(name).cloned().unwrap_or_else(|| Value::Object(Default::default()));
    let (tracker, tiles, track): (Tracker, Tiles, Track) =
        (serde_json::from_value(section("tracker"))?, serde_json::from_value(section("tiles"))?, serde_json::from_value(section("track"))?);
    let head = match section("tracker").get("mode").and_then(Value::as_str).unwrap_or("center") {
        "center" => None,
        "head" => Some(serde_json::from_value(section("head"))?),
        other => bail!("追跡の種類 {other} はない"),
    };
    let judge = section("judge");
    let kind = judge.get("type").and_then(Value::as_str).unwrap_or("tile").to_string();
    let foot = judge.get("foot").and_then(Value::as_str).unwrap_or("none");
    if !["tile", "track", "vote"].contains(&kind.as_str()) {
        bail!("判定の種類 {kind} はない");
    }
    if foot != "none" || tracker.assign != "greedy" || tracker.low_score > 0.0 {
        bail!("Rust 版は、foot・assign: optimal・low_score に対応していない");
    }
    Ok(Aggregator { tracker, head, tiles, track, kind, edge: judge.get("edge").and_then(Value::as_f64).unwrap_or(0.0), vote_seconds: section("vote").get("vote_seconds").and_then(Value::as_f64).unwrap_or(2.0) })
}
