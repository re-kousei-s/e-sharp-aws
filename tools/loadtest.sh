#!/bin/sh
# 負荷試験：スマホ N 台を真似て映像を送り、全部数え終わるか、どれだけ遅れるかを測る。いるもの：docker
# 本物の AWS に送るので、料金がかかる。終わると（Ctrl+C でも）試験用の端末 LOAD-xx は自動で消える。
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)

usage() {
  cat <<'T'
使い方： tools/loadtest.sh [-n 台数] [-t 分] [-v 動画] [-y]
         tools/loadtest.sh clean      途中で止まって残った LOAD-xx の端末を消す

  -n  スマホの台数（1〜100、初めは 10）
  -t  送る時間（分、初めは 3）
  -v  人が映った動画（初めは build/loadtest.mp4）
  -w  送り終わってから、数え終わるのを待つ最大の秒数（初めは 180）
  -y  確認を聞かずに始める

接続先は .env（HDT_ENV=ファイル で変えられる）に書く。Git には入らない：
  HDT_ADMIN_URL= 管理画面の URL
  HDT_ADMIN_TOKEN= 管理画面のトークン
  HDT_TOKEN= 端末のトークン
  HDT_API= 映像を送る先（…/frames）
T
}
die() { echo "$1" >&2; exit 2; }
number() { case "$2" in '' | *[!0-9]* | 0*) die "$1 は 1 以上の整数で指定してください（$2）" ;; esac; }

phones=10 minutes=3 wait=180 yes="" video="$root/build/loadtest.mp4" clean=""
if [ "${1:-}" = clean ]; then clean=1; shift; fi
while getopts n:t:v:w:yh o; do
  case "$o" in
    n) phones=$OPTARG ;; t) minutes=$OPTARG ;; v) video=$OPTARG ;; w) wait=$OPTARG ;; y) yes=1 ;;
    h) usage; exit 0 ;; *) usage >&2; exit 2 ;;
  esac
done
shift $((OPTIND - 1)); [ $# = 0 ] || { usage >&2; exit 2; }
number -n "$phones"; number -t "$minutes"; number -w "$wait"
[ "$phones" -le 100 ] || die "台数は 100 までです"

env=${HDT_ENV:-$root/.env}
[ -r "$env" ] || die "接続先のファイル $env がありません。書き方は tools/loadtest.sh -h"
for k in HDT_ADMIN_URL HDT_ADMIN_TOKEN HDT_TOKEN HDT_API; do grep -q "^$k=." "$env" || die "$env に $k がありません"; done

docker build -q -t hdt-load-test -f "$root/tools/Dockerfile" "$root/tools" >/dev/null
# 名前を 1 つに決めて、2 つ同時に動かないようにする（後の方が、先の方の端末を消してしまうため）
run() { docker run --rm --init --name hdt-loadtest -u "$(id -u):$(id -g)" -e HOME=/tmp --env-file "$env" -v "$root/tools/load_test.py:/load_test.py:ro" "$@"; }
if [ -n "$clean" ]; then run hdt-load-test python -u -B /load_test.py clean; exit; fi

[ -r "$video" ] || die "動画 $video がありません。-v で指定してください"
video=$(realpath "$video")
ec2=$(((phones + 14) / 15))
# 1 台 1 時間 約 1.7 円 ＋ 終わってから EC2 が消えるまでの約 10 分（EC2 1 台 1 時間 約 6.5 円）。切り上げ
yen=$(((phones * minutes * 17 + ec2 * 10 * 65 + 599) / 600))
echo "スマホ $phones 台 × $minutes 分。EC2 は $ec2 台ほど立ち上がる見込み。料金は約 $yen 円（目安）"
if [ -z "$yes" ]; then
  printf '始めますか？ [y/N] '; read -r a || a=""
  case "$a" in y | Y | yes) ;; *) echo "やめました"; exit 1 ;; esac
fi
mkdir -p "$root/build/loadtest"; log="$root/build/loadtest/$(date +%Y%m%d-%H%M%S)_${phones}台_${minutes}分.log"
# tee をはさんでも、成功・失敗を返す
trap : INT
{ trap : INT; code=0; run -v "$video:/video.mp4:ro" hdt-load-test python -u -B /load_test.py "$phones" "${minutes}m" "$wait" || code=$?; echo "$code" > "$log.code"; } 2>&1 | (trap '' INT; tee "$log")
code=$(cat "$log.code" 2>/dev/null || echo 1); rm -f "$log.code"
echo "記録： $log"
exit "$code"
