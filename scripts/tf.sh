#!/bin/sh
# Terraform を docker で動かす（入れなくてよいように）。AWS の鍵は、AWS CLI のいまのログインから、そのつど渡す。
set -eu
cd "$(dirname "$0")/.."
creds=""
case "$1" in
  fmt | init | validate | test) ;;
  *) creds=$(aws configure export-credentials --format env-no-export) || { echo "先に aws configure か aws sso login でログインしてください" >&2; exit 1; } ;;
esac
file=$(mktemp); trap 'rm -f "$file"' EXIT
printf '%s\n' "$creds" > "$file"
env | grep '^TF_VAR_' >> "$file" || true
tty=""; [ -t 0 ] && [ -t 1 ] && tty="-it"
docker run --rm $tty -u "$(id -u):$(id -g)" -e HOME=/tmp --env-file "$file" -v "$PWD:/src" -w /src/terraform hashicorp/terraform:1.14 "$@"
