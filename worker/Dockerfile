# EC2（Amazon Linux 2023、c7i・m7i の Sapphire Rapids）で動くワーカーを作る。glibc の古い Debian でビルドする。
FROM rust:1-bullseye
RUN sed -i 's|http://|https://|g' /etc/apt/sources.list && apt-get update && apt-get install -y --no-install-recommends nasm
ENV RUSTFLAGS="-C target-cpu=sapphirerapids" CARGO_TARGET_DIR=/target
