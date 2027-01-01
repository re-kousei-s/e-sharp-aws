//! EC2 のインスタンス情報（IMDSv2）。
use std::time::Duration;

/// EC2 のインスタンス情報。通知がない（404）か EC2 の外なら None
pub async fn imds(path: &str) -> Option<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn call(req: String) -> Option<String> {
        let mut c = tokio::net::TcpStream::connect("169.254.169.254:80").await.ok()?;
        c.write_all(req.as_bytes()).await.ok()?;
        let mut res = String::new();
        c.read_to_string(&mut res).await.ok()?;
        let (head, body) = res.split_once("\r\n\r\n")?;
        head.split_whitespace().nth(1).filter(|s| *s == "200")?;
        Some(body.to_string())
    }
    let within = |req| tokio::time::timeout(Duration::from_secs(1), call(req));
    let token = within("PUT /latest/api/token HTTP/1.1\r\nHost: 169.254.169.254\r\nX-aws-ec2-metadata-token-ttl-seconds: 300\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()).await.ok()??;
    within(format!("GET /latest/meta-data/{path} HTTP/1.1\r\nHost: 169.254.169.254\r\nX-aws-ec2-metadata-token: {token}\r\nConnection: close\r\n\r\n")).await.ok()?
}

