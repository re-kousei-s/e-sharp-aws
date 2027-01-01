#!/bin/sh
# EC2 向けのビルド。使い方：./build.sh 出力先のフォルダ  → hdt-worker
set -eu
cd "$(dirname "$0")"
out=$(mkdir -p "$1" && cd "$1" && pwd)
docker build -q -t hdt-rust-build - < Dockerfile >/dev/null
docker run --rm -v "$PWD":/src:ro -v hdt-rust-target:/target -v hdt-rust-cargo:/usr/local/cargo/registry -v "$out":/out -w /src hdt-rust-build sh -c "cargo build --release --locked --target x86_64-unknown-linux-gnu && cp /target/x86_64-unknown-linux-gnu/release/hdt-worker /target/x86_64-unknown-linux-gnu/release/parity /out/ && chown $(id -u):$(id -g) /out/hdt-worker /out/parity"
ls -l "$out"
