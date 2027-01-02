//! DynamoDB の表：線の設定・追跡と判定の状態・通過の記録・ワーカーの起動の記録。
use super::{Aws, n, now_ms, s};
use anyhow::{Context, Result};
use aws_sdk_dynamodb::{primitives::Blob, types::AttributeValue as A};
use hdt_worker::pipeline::{Crossing, Totals};
use std::collections::HashMap;

/// 読んだ状態。seen は読んだときの last_ts（書くときの条件にする）
pub struct Row {
    pub totals: Totals,
    pub blob: Option<Vec<u8>>,
    seen: Option<A>,
    last: Option<(String, String)>, // 最後に処理した映像の通過（sk, data）
}

impl Aws {
    async fn get(&self, pk: &str, sk: &str) -> Result<Option<HashMap<String, A>>> {
        Ok(self.ddb.get_item().table_name(&self.table).key("pk", s(pk)).key("sk", s(sk)).consistent_read(true).send().await?.item)
    }

    /// 端末の線の JSON。登録されていない（認識 OFF の）端末は None
    pub async fn lines(&self, camera: &str) -> Result<Option<serde_json::Value>> {
        let Some(cfg) = self.get(camera, "config").await? else { return Ok(None) };
        let data: serde_json::Value = serde_json::from_str(cfg.get("data").and_then(|v| v.as_s().ok()).context("線がない")?)?;
        Ok(Some(data["lines"].clone()))
    }

    pub async fn state(&self, camera: &str) -> Result<Row> {
        let item = self.get(camera, "state").await?;
        let text = |k: &str| item.as_ref().and_then(|i| i.get(k)).and_then(|v| v.as_s().ok()).cloned();
        let num = |k: &str| item.as_ref().and_then(|i| i.get(k)).and_then(|v| v.as_n().ok()).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
        Ok(Row {
            totals: Totals { n_in: num("n_in"), n_out: num("n_out"), frames: num("frames"), last_ts: num("last_ts"), lag_max: num("lag_max") },
            blob: item.as_ref().and_then(|i| i.get("rs")).and_then(|v| v.as_b().ok()).map(|b| b.as_ref().to_vec()),
            seen: item.as_ref().and_then(|i| i.get("last_ts")).cloned(),
            last: text("xk").zip(text("x")),
        })
    }

    /// 状態を書いてから、通過の記録を書く。2 つをトランザクションにすると料金が 2 倍なので、分けて書く。
    /// 状態には、この映像の通過（x・xk）も入れておく。記録を書く前に落ちても、映像は S3 に残っているので、次に処理した人が rewrite で書き直せる。
    /// 読んだあとに別のワーカーが状態を書いていたら失敗する（二重に数えない）
    pub async fn save(&self, camera: &str, row: Row, totals: &Totals, blob: Vec<u8>, crossings: &[Crossing]) -> Result<()> {
        let list: Vec<_> = crossings.iter().map(|c| serde_json::json!({"ts_ms": c.ts_ms, "dir": c.dir, "track_id": c.track_id, "line": c.line})).collect();
        let last = crossings.first().map(|c| (c.key.clone(), serde_json::Value::from(list).to_string()));
        let mut put = self.ddb.put_item().table_name(&self.table).item("pk", s(camera)).item("sk", s("state")).item("rs", A::B(Blob::new(blob)))
            .item("n_in", n(totals.n_in)).item("n_out", n(totals.n_out)).item("frames", n(totals.frames)).item("last_ts", n(totals.last_ts)).item("lag_max", n(totals.lag_max));
        if let Some((key, data)) = &last {
            put = put.item("xk", s(key)).item("x", s(data));
        }
        put = match row.seen {
            Some(old) => put.condition_expression("last_ts = :old").expression_attribute_values(":old", old),
            None => put.condition_expression("attribute_not_exists(pk)"),
        };
        put.send().await?;
        self.record(camera, &last).await
    }

    /// 最後に書いた状態の、通過の記録を書き直す（同じ場所に同じ中身なので、何度書いてもよい）
    pub async fn rewrite(&self, camera: &str, row: &Row) -> Result<()> {
        self.record(camera, &row.last).await
    }

    /// 通過の記録。映像 1 つ（15 秒）ぶんを、1 件にまとめる。sk は最初の通過の x#時刻#番号、data は通過の配列（古い順）
    async fn record(&self, camera: &str, last: &Option<(String, String)>) -> Result<()> {
        if let Some((key, data)) = last {
            self.ddb.put_item().table_name(&self.table).item("pk", s(camera)).item("sk", s(key)).item("data", s(data)).send().await?;
        }
        Ok(())
    }

    /// いつ使えるようになったかを残す（外に出られないサブネットなので、ログの代わりに DynamoDB に書く）
    pub async fn report_ready(&self) -> Result<()> {
        let uptime = std::fs::read_to_string("/proc/uptime").ok().and_then(|t| t.split_whitespace().next().map(String::from)).unwrap_or_default();
        self.ddb.put_item().table_name(&self.table).item("pk", s("_workers")).item("sk", s(&self.owner)).item("ts", n(now_ms())).item("uptime", n(uptime)).send().await?;
        Ok(())
    }
}
