//! AWS に触るコードは、このフォルダだけに置く。
mod imds;
mod queue;
mod table;

pub use imds::imds;

use aws_sdk_dynamodb::{Client as Ddb, types::AttributeValue as A};
use aws_sdk_s3::Client as S3;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Aws {
    ddb: Ddb,
    s3: S3,
    table: String,
    bucket: String,
    /// このワーカーの名前（担当札の持ち主）
    pub owner: String,
}

impl Aws {
    pub fn new(cfg: &aws_config::SdkConfig, table: String, bucket: String, owner: String) -> Self {
        Self { ddb: Ddb::new(cfg), s3: S3::new(cfg), table, bucket, owner }
    }
}

pub async fn load_config() -> aws_config::SdkConfig {
    aws_config::load_from_env().await
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}
fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}
fn s(v: impl Into<String>) -> A {
    A::S(v.into())
}
fn n(v: impl ToString) -> A {
    A::N(v.to_string())
}
