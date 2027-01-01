//! DynamoDB の表：線の設定・追跡と判定の状態・通過の記録・ワーカーの起動の記録。
use super::{Aws, n, now_ms, s};
use anyhow::{Context, Result};
use aws_sdk_dynamodb::{primitives::Blob, types::{AttributeValue as A, Put, TransactWriteItem}};
use hdt_worker::pipeline::{Crossing, Totals};
use std::collections::HashMap;

/// 読んだ状態。seen は読んだときの last_ts（書くときの条件にする）
pub struct Row {
    pub totals: Totals,
    pub blob: Option<Vec<u8>>,
    seen: Option<A>,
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
        let num = |k: &str| item.as_ref().and_then(|i| i.get(k)).and_then(|v| v.as_n().ok()).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
        Ok(Row {
            totals: Totals { n_in: num("n_in"), n_out: num("n_out"), frames: num("frames"), last_ts: num("last_ts"), lag_max: num("lag_max") },
            blob: item.as_ref().and_then(|i| i.get("rs")).and_then(|v| v.as_b().ok()).map(|b| b.as_ref().to_vec()),
            seen: item.as_ref().and_then(|i| i.get("last_ts")).cloned(),
        })
    }

    /// 状態と通過をまとめて書く（まとめて書くと料金が 2 倍なので、通過がなければ状態だけを書く）。読んだあとに別のワーカーが書いていたら失敗する（二重に数えない）
    pub async fn save(&self, camera: &str, row: Row, totals: &Totals, blob: Vec<u8>, crossings: &[Crossing]) -> Result<()> {
        const SAME: &str = "last_ts = :old";
        const NEW: &str = "attribute_not_exists(pk)";
        let mut put = Put::builder().table_name(&self.table).item("pk", s(camera)).item("sk", s("state")).item("rs", A::B(Blob::new(blob)))
            .item("n_in", n(totals.n_in)).item("n_out", n(totals.n_out)).item("frames", n(totals.frames)).item("last_ts", n(totals.last_ts)).item("lag_max", n(totals.lag_max));
        put = match row.seen {
            Some(old) => put.condition_expression(SAME).expression_attribute_values(":old", old),
            None => put.condition_expression(NEW),
        };
        let put = put.build()?;
        if crossings.is_empty() {
            self.ddb.put_item().table_name(&self.table).set_item(Some(put.item)).set_condition_expression(put.condition_expression)
                .set_expression_attribute_values(put.expression_attribute_values).send().await?;
            return Ok(());
        }
        let mut writes = vec![TransactWriteItem::builder().put(put).build()];
        for c in crossings {
            let data = serde_json::json!({"ts_ms": c.ts_ms, "dir": c.dir, "track_id": c.track_id, "line": c.line});
            let put = Put::builder().table_name(&self.table).item("pk", s(camera)).item("sk", s(&c.key)).item("data", s(data.to_string())).build()?;
            writes.push(TransactWriteItem::builder().put(put).build());
        }
        self.ddb.transact_write_items().set_transact_items(Some(writes)).send().await?;
        Ok(())
    }

    /// いつ使えるようになったかを残す（外に出られないサブネットなので、ログの代わりに DynamoDB に書く）
    pub async fn report_ready(&self) -> Result<()> {
        let uptime = std::fs::read_to_string("/proc/uptime").ok().and_then(|t| t.split_whitespace().next().map(String::from)).unwrap_or_default();
        self.ddb.put_item().table_name(&self.table).item("pk", s("_workers")).item("sk", s(&self.owner)).item("ts", n(now_ms())).item("uptime", n(uptime)).send().await?;
        Ok(())
    }
}
