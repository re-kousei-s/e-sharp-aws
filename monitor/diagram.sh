#!/bin/sh
# 構成図（../diagrams/architecture-live.drawio）を、この監視ツールに埋め込む SVG にする。docker がいる。
# 監視ツールは、図の部品の ID（sc・s3v・ec21 など）を目印に状態を重ねるので、drawio で直すときも ID は変えない。
set -eu
cd "$(dirname "$0")"
work=$(mktemp -d "$(pwd)/.diagram.XXXX")
trap 'rm -rf "$work"' EXIT
cp ../diagrams/architecture-live.drawio "$work/in.drawio"
docker run --rm --network none -v "$work:/data" rlespinasse/drawio-desktop-headless:latest -x -f svg -o /data/out.svg /data/in.drawio
python3 - "$work/out.svg" diagram.svg <<'PY'
import re, sys
s = open(sys.argv[1], encoding="utf-8").read()
s = s[s.index("<svg"):]
s = re.sub(r"<image\b[^>]*?(/>|>.*?</image>)", "", s, flags=re.S)  # 古いソフト向けの、文字を画像にした控え（9 割を占める）
s = re.sub(r"light-dark\((rgb\([^)]*\)|[^,()]*), *(?:[^()]|\([^()]*\))*\)", r"\1", s)  # 明るい配色だけにする
s = re.sub(r'(<svg[^>]*?) width="[^"]*" height="[^"]*"', r'\1 id="diagram"', s, count=1)
s = re.sub(r'id="ge-svg-[^"]*"', "", s, count=1)
open(sys.argv[2], "w", encoding="utf-8").write(s)
ids = re.findall(r'data-cell-id="([^"]+)"', s)
print(len(s) // 1000, "KB", "部品", len(ids))
missing = {"phone", "admin", "auth", "rest", "s3v", "sc", "ddb", "asg", "ec21", "ec22", "ec23", "ec24"} - set(ids)
if missing:
    sys.exit(f"監視ツールが使う部品がありません: {sorted(missing)}")
PY
