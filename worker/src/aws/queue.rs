//! S3 の映像の一覧・取得・削除と、端末ごとの担当札（DynamoDB の pk=_leases）。
use super::{Aws, n, now, s};
use anyhow::Result;
use aws_sdk_dynamodb::types::{AttributeValue as A, ReturnValue};
use std::collections::{HashMap, VecDeque};

// 担当札の期限（秒）。書き込みの回数を減らすため、ふつうは返さずに期限切れを待つ。次の映像（15 秒後）までに切れる長さにして、
// ほかの EC2 も取れるようにする。処理が期限を過ぎて重なっても、状態の書き込みの条件で二重には数えない
const LEASE: f64 = 14.0;

impl Aws {
    /// {端末ID: 古い順のキー}。端末は、一番古い映像が古い順。
    pub async fn pending(&self) -> Result<Vec<(String, VecDeque<String>)>> {
        let mut found: Vec<(String, VecDeque<String>)> = vec![];
        let mut pages = self.s3.list_objects_v2().bucket(&self.bucket).prefix("q/").into_paginator().send();
        while let Some(page) = pages.next().await {
            for key in page?.contents().iter().filter_map(|o| o.key()) {
                let Some(camera) = key.split('/').nth(1) else { continue };
                match found.iter_mut().find(|f| f.0 == camera) {
                    Some(f) => f.1.push_back(key.into()),
                    None => found.push((camera.into(), VecDeque::from([key.into()]))),
                }
            }
        }
        found.sort_by_key(|f| f.1[0].rsplit('-').next().and_then(|t| t.parse::<i64>().ok()).unwrap_or(0));
        Ok(found)
    }

    /// 札を取る。ほかの EC2 が持っていれば None（同じ EC2 の中の取り合いは main.rs の Board で防ぐ）
    pub async fn take(&self, camera: &str) -> Result<Option<HashMap<String, A>>> {
        let res = self.ddb.update_item().table_name(&self.table).key("pk", s("_leases")).key("sk", s(camera))
            .update_expression("SET #o = :o, #u = :u").condition_expression("attribute_not_exists(#u) OR #u < :n OR begins_with(#o, :i)")
            .expression_attribute_names("#o", "owner").expression_attribute_names("#u", "until")
            .expression_attribute_values(":o", s(&self.owner)).expression_attribute_values(":u", n(now() + LEASE)).expression_attribute_values(":n", n(now())).expression_attribute_values(":i", s(format!("{}#", self.owner.split('#').next().unwrap_or_default())))
            .return_values(ReturnValue::AllNew).send().await;
        match res {
            Ok(r) => Ok(Some(r.attributes.unwrap_or_default())),
            Err(e) if e.as_service_error().is_some_and(|e| e.is_conditional_check_failed_exception()) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// 札を返す。failed = (キー, 回数) なら、自分も含めて少し待たせて記録する
    pub async fn give(&self, camera: &str, failed: Option<(&str, i64)>) -> Result<()> {
        let mut req = self.ddb.update_item().table_name(&self.table).key("pk", s("_leases")).key("sk", s(camera))
            .condition_expression("#o = :o").expression_attribute_names("#o", "owner").expression_attribute_names("#u", "until")
            .expression_attribute_values(":o", s(&self.owner));
        req = match failed {
            Some((key, count)) => req.update_expression("SET #u = :z, #o = :w, failed = :k, fails = :c")
                .expression_attribute_values(":z", n(now() + 2.0)).expression_attribute_values(":k", s(key)).expression_attribute_values(":c", n(count)).expression_attribute_values(":w", s("-")),
            // 返した時刻を残す。hdt-scaler が、働いている EC2 を見分けるのに使う
            None => req.update_expression("SET #u = :z REMOVE failed, fails").expression_attribute_values(":z", n(now())),
        };
        match req.send().await {
            Ok(_) => Ok(()),
            Err(e) if e.as_service_error().is_some_and(|e| e.is_conditional_check_failed_exception()) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// 映像を読む。ほかのワーカーが処理して消えていれば None
    pub async fn read(&self, key: &str) -> Result<Option<Vec<u8>>> {
        match self.s3.get_object().bucket(&self.bucket).key(key).send().await {
            Ok(o) => Ok(Some(o.body.collect().await?.to_vec())),
            Err(e) if e.as_service_error().is_some_and(|e| e.is_no_such_key()) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn remove(&self, key: &str) -> Result<()> {
        self.s3.delete_object().bucket(&self.bucket).key(key).send().await?;
        Ok(())
    }
}
