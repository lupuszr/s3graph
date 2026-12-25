#!/usr/bin/env bash
# Fetch only the pinned patterns and a bounded prefix, never the entire dump.
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p target/wdbench/Queries
cd target/wdbench
base=https://raw.githubusercontent.com/MillenniumDB/WDBench/6767ee2612ad0cde510c3e2791f4ad7acf7794ab
tmp=$(mktemp -d ./fetch.XXXXXXXX)
trap 'rm -rf "$tmp"' EXIT
fetch() {
    curl --fail --location --silent --show-error --retry 3 --max-time 90 \
        --proto '=https' --max-filesize 1048576 "$@"
}
for name in single_bgps multiple_bgps paths opts c2rpqs; do
    fetch "$base/Queries/$name.txt" -o "$tmp/$name.txt"
    mv "$tmp/$name.txt" Queries/
done
if [[ ${1:-} == --queries-only ]]; then
    exit 0
fi
code=$(fetch --range 0-1048575 https://ndownloader.figshare.com/files/34816081 \
    -o "$tmp/prefix.bz2" --write-out '%{http_code}')
[[ $code == 206 ]] || { echo "Expected a partial response, got HTTP $code" >&2; exit 1; }
mv "$tmp/prefix.bz2" .
