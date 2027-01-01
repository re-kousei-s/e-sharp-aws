//! S3 の映像の一覧・取得・削除と、端末ごとの担当札（DynamoDB の pk=_leases）。
use super::{Aws, n, now, s};
use anyhow::Result;
use aws_sdk_dynamodb::types::{AttributeValue as A, ReturnValue};
use std::collections::{HashMap, VecDeque};

const LEASE: f64 = 30.0; // 担当札の期限（秒）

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

    /// 札を取る。ほかが持っていれば None
    pub async fn take(&self, camera: &str) -> Result<Option<HashMap<String, A>>> {
        let res = self.ddb.update_item().table_name(&self.table).key("pk", s("_leases")).key("sk", s(camera))
            .update_expression("SET #o = :o, #u = :u").condition_expression("attribute_not_exists(#u) OR #u < :n")
            .expression_attribute_names("#o", "owner").expression_attribute_names("#u", "until")
            .expression_attribute_values(":o", s(&self.owner)).expression_attribute_values(":u", n(now() + LEASE)).expression_attribute_values(":n", n(now()))
            .return_values(ReturnValue::AllNew).send().await;
        match res {
            Ok(r) => Ok(Some(r.attributes.unwrap_or_default())),
            Err(e) if e.as_service_error().is_some_and(|e| e.is_conditional_check_failed_exception()) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// 札を返す。failed = (キー, 回数) なら、少し待たせて記録する
    pub async fn give(&self, camera: &str, failed: Option<(&str, i64)>) -> Result<()> {
        let mut req = self.ddb.update_item().table_name(&self.table).key("pk", s("_leases")).key("sk", s(camera))
            .condition_expression("#o = :o").expression_attribute_names("#o", "owner").expression_attribute_names("#u", "until")
            .expression_attribute_values(":o", s(&self.owner));
        req = match failed {
            Some((key, count)) => req.update_expression("SET #u = :z, failed = :k, fails = :c")
                .expression_attribute_values(":z", n(now() + 2.0)).expression_attribute_values(":k", s(key)).expression_attribute_values(":c", n(count)),
            None => req.update_expression("SET #u = :z REMOVE failed, fails").expression_attribute_values(":z", n(0)),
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
