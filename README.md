# e-sharp-aws：人の通過（IN/OUT）を数える仕組みの AWS 側

スマホ → API Gateway → S3 → EC2（プライベートサブネット、スポット） → DynamoDB。EC2 の台数は Lambda `hdt-scaler` が決める。

| フォルダ | 内容 |
|---|---|
| `lambda/` | Go の Lambda（`scaler`：台数と S3 の見張り、`admin`：管理画面の API と画面、`authorize`：端末トークンの確認） |
| `worker/` | EC2 の認識ワーカー（Rust）。**今、本番で動いているのはこれ**。AWS に触るコードは `src/aws/` |
| `worker-python/` | 前の Python 版（戻すとき用と、突き合わせの基準） |
| `web/` | 試験用の送信ページ |
| `monitor/` | 実際の台数などを構成図に重ねて見るツール（AWS CLI を使う） |
| `tools/` | 負荷試験など |
| `config/matrix.yaml` | 追跡と判定の設定 |
| `diagrams/` | 構成図（`architecture-live`：今の構成、`architecture-ec2`：製品版の予定。`old/` は SQS・SageMaker を使っていた頃の古い図） |

## ビルドとテスト
```sh
cd lambda && go test ./... && ./build.sh 出力先        # Lambda の zip
cd worker && ./build.sh 出力先                          # EC2（Sapphire Rapids）向けのワーカー
cd worker && cargo build --release && docker build -t hdt-fast-test - < tests/Dockerfile && VIDEO=/path/to/people.mp4 sh tests/parity.sh   # Python 版との突き合わせ
```

## 含まれないもの
- 検出モデル：YOLOX の公式 releases の `yolox_tiny.onnx` を `models/yolox/yolox_tiny.416.onnx` に置く。
- 管理画面（`lambda/cmd/admin/admin.html`）の元の React のコードは、元のリポジトリの `backend/admin`。ここにはビルドしたものだけがある。
- トークンや鍵（`.env`）。
- AWS の資源を作る定義（IaC）。資源は手で作ってある。

## 注意
- Rust 版と Python 版は、DynamoDB の状態の形式に互換がない。切り替えるときは、各端末のリセットがいる。
- `tools/`・`web/` と `worker/hdt-worker.service` には、今の環境の URL やバケット名が書いてある。
