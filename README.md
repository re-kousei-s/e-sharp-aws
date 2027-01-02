# e-sharp-aws

スマホの映像から、線を越えた人（IN / OUT）を数える仕組みの AWS 側。

![構成図](dev-docs/img/architecture-live.png)

スマホは映像を 15 秒ずつ送る。映像は API Gateway から S3 に入り、EC2 が人を見つけて数え、結果を DynamoDB に書く。EC2 は、認識中の端末がある間だけ動く（0〜10 台、自動で増減）。

なぜこの構成か、どれだけさばけるか、いくらかかるかは [dev-docs](dev-docs/README.md) にある。

## 始め方

いるもの：[Task](https://taskfile.dev)・[AWS CLI](https://aws.amazon.com/cli/)・Docker（Go・Rust・Terraform は Docker の中で動くので、入れなくてよい）

```sh
aws configure          # または aws sso login。IAM・Lambda・EC2・S3 などを作れる権限がいる
task deploy            # ビルドして AWS に置く。初めは 10 分ほど。変更の一覧が出るので yes と答える
```

終わると、管理画面と送信ページの URL、トークンが出る（あとで見るときは `task urls`）。

1. 管理画面を開き、管理画面のトークンを入れて、端末を追加し、線を引く。
2. スマホで送信ページを開き、端末のトークンを入れて、端末を選ぶ。
3. 管理画面で「認識を開始」を押す。EC2 が起動し、30 秒ほどで数え始める。

止めるときは「認識を停止」を押す。10 分たつと EC2 は 0 台になる。

> [!NOTE]
> Terraform は、書き方と組み立ての確認（`task check`）まで済んでいる。何もないアカウントに置いて動かすところは、まだ試していない。いま動いている環境は、同じ構成を手で作ったもの。

## よく使うもの

| コマンド | すること |
|---|---|
| `task plan` | 置くと何が変わるかを見る |
| `task deploy` | ビルドして置く（更新も同じ） |
| `task check` | テスト |
| `task monitor:key` → `task monitor:up` | 監視ツールを http://localhost:18100 で動かす（鍵を作るのは 1 回だけ） |
| `task loadtest VIDEO=/path/people.mp4 PHONES=10` | 負荷試験（料金がかかる）。中身は `tools/loadtest.sh` で、接続先を `.env` に書けば、単独でも動く（`-h` で使い方） |
| `task destroy` | AWS に置いたものと記録を、すべて消す |

設定は `terraform/terraform.tfvars` に書く（Git には入らない）。項目は [terraform/variables.tf](terraform/variables.tf) にある。

```hcl
name        = "myevent"   # 資源の名前の頭
max_workers = 20          # EC2 の上限。1 台で端末 15 台
```

Terraform の状態（`terraform/terraform.tfstate`）は手元に置かれ、トークンも入っている。なくすと更新も削除もできなくなるので、複数人で使うなら [S3 に置く設定](https://developer.hashicorp.com/terraform/language/backend/s3)に変える。

## フォルダ

| フォルダ | 内容 |
|---|---|
| `lambda/` | Go の Lambda。`scaler`（台数と障害の見張り）・`admin`（管理画面と API）・`authorize`（端末トークンの確認） |
| `worker/` | EC2 で動く認識ワーカー（Rust） |
| `worker-python/` | 前の Python 版。追跡のしかたを確かめるときの見本 |
| `web/` | スマホで開く、試験用の送信ページ |
| `monitor/` | いまの様子を構成図に重ねて見せるツール。`/cost` で費用の試算（月の件数・平均デバイス数・平均時間から、内訳とグラフを出す） |
| `terraform/` | AWS に置くものの定義 |
| `config/matrix.yaml` | 追跡と判定の設定 |
| `diagrams/` | 構成図の元（drawio）。`old/` は、前に使っていた構成 |
| `dev-docs/` | 開発の記録 |

管理画面（`lambda/cmd/admin/admin.html`）はビルド済みのもの。元の React のコードは [technical-verification](https://github.com/re-kousei-s/technical-verification) の `backend/admin` にある。
