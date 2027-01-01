#!/bin/sh
# Fetch public weights and the two pinned first shards only.
set -eu
dir=${1:?usage: download.sh OUTPUT_DIR}
base=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$dir/model"
cd "$dir"
while read -r digest file; do
    case "$file" in
        model/*) url="https://huggingface.co/Qwen/Qwen3-Embedding-0.6B/resolve/97b0c614be4d77ee51c0cef4e5f07c00f9eb65b3/${file#model/}" ;;
        *) url="https://huggingface.co/datasets/rmanluo/RoG-webqsp/resolve/c0632533135a06f8c5d536b420deec5fcb5c58f3/data/$file" ;;
    esac
    if [ ! -f "$file" ]; then
        tmp=$(mktemp "$file.XXXXXX")
        trap 'rm -f "$tmp"' EXIT
        curl -fsSL --retry 2 "$url" -o "$tmp"
        printf '%s  %s\n' "$digest" "$tmp" | shasum -a 256 -c -
        mv "$tmp" "$file"
        trap - EXIT
    fi
done < "$base/inputs.sha256"
shasum -a 256 -c "$base/inputs.sha256"
