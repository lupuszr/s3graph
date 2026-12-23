#!/bin/sh
# Usage: sh benches/run.sh work/run inputs [--minio]
# Refuse to reuse an existing directory or overwrite evidence.
set -eu
umask 077
work=$1
inputs=$2
mode=${3:-local}
case "$mode" in local|--minio) ;; *) exit 2 ;; esac
mkdir "$work"
bin=$work/lateral
out=$work/evidence
mkdir "$out"
sh benches/build.sh "$work"
"$bin" prepare "$inputs" "$work/prepared" > "$out/prepare.jsonl"
for d in real raw packed aligned; do
  set --
  case "$d" in
    raw) set -- --codec raw;;
    packed) set -- --codec packed-v1;;
    aligned) set -- --aligned;;
  esac
  "$bin" real "$work/prepared" "$work/$d" --frame-terms 512 "$@" > "$out/build-$d.json"
  "$bin" verify "$work/$d" "$work/prepared" >> "$out/verified.jsonl"
done
for n in 1000 10000; do
  "$bin" synthetic "$n" "$work/n$n" --frame-terms 512 > "$out/build-$n.json"
done
"$bin" small "$work/prepared" > "$out/small.jsonl"
for map in hash tree tree hash hash tree tree hash hash tree; do
  "$bin" prefixes "$work/prepared" "$map" >> "$out/prefixes.jsonl"
done
"$bin" criterion "$work/real" > "$out/criterion.txt" 2>&1
if [ "$mode" = local ]; then
  "$bin" pair "$work/real" > "$out/local.jsonl"
  for n in 1000 10000; do
    for view in variable fixed union default; do
      "$bin" pair "$work/n$n" --view "$view" >> "$out/local.jsonl"
    done
  done
  exit 0
fi
datasets='real aligned raw packed n1000 n10000'
cleanup() {
  failed=0
  for d in $datasets; do
    if [ -f "$work/$d/minio.receipt" ]; then
      "$bin" cleanup "$work/$d" > "$out/cleanup-$d.json" || failed=1
    fi
  done
  return "$failed"
}
trap cleanup EXIT
trap 'exit 1' INT TERM
for d in $datasets; do
  "$bin" stage "$work/$d" > "$out/stage-$d.json"
done
sh benches/trials.sh "$bin" "$work/hash" "$work" > "$out/trials.jsonl"
sh benches/layouts.sh "$bin" "$work" > "$out/layouts.jsonl"
sh benches/codecs.sh "$bin" "$work" > "$out/codecs.jsonl"
sh benches/named.sh "$bin" "$work/hash" "$work" > "$out/named.jsonl"
cleanup
trap - EXIT INT TERM
"$bin" report "$out" > "$out/summary.json"
