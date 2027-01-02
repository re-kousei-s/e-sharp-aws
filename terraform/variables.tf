# 値は terraform.tfvars か、環境変数 TF_VAR_<名前> で変える。

variable "name" {
  description = "資源の名前の頭。同じアカウントに 2 つ立てるときは変える"
  type        = string
  default     = "esharp"
  validation {
    condition     = can(regex("^[a-z][a-z0-9-]{1,20}$", var.name))
    error_message = "英小文字で始め、英小文字・数字・ハイフンで 2〜21 文字にする。"
  }
}

variable "region" {
  type    = string
  default = "ap-northeast-1"
}

variable "zones" {
  description = "ワーカーを置くアベイラビリティーゾーン（region の後ろの文字）"
  type        = list(string)
  default     = ["a", "c", "d"]
}

variable "instance_types" {
  description = "ワーカーの型。ビルドが Sapphire Rapids 向けなので、c7i・m7i 系にする"
  type        = list(string)
  default     = ["c7i-flex.large", "m7i-flex.large"]
}

variable "max_workers" {
  description = "ワーカーの台数の上限"
  type        = number
  default     = 10
}

variable "phones_per_worker" {
  description = "1 台のワーカーが受け持つ端末の数"
  type        = number
  default     = 15
}

variable "grace_seconds" {
  description = "認識中の端末がなくなってから、最後の 1 台を消すまでの秒数"
  type        = number
  default     = 600
}

variable "stop_count" {
  description = "S3 にたまった映像がこの数を超えたら、受け付けを止める"
  type        = number
  default     = 20000
}

variable "stop_mb" {
  description = "S3 にたまった映像がこの大きさ（MB）を超えたら、受け付けを止める"
  type        = number
  default     = 5000
}

variable "down_seconds" {
  description = "誰も映像を処理できない状態がこれだけ続いたら、受け付けを止める"
  type        = number
  default     = 600
}

variable "shrink_seconds" {
  description = "余ったワーカーを、1 台を残して減らすまでの秒数"
  type        = number
  default     = 120
}
