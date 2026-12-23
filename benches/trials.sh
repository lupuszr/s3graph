#!/bin/sh
# Usage: sh benches/trials.sh work/lateral work/hash work > results.jsonl
# Each invocation is a new query process. Stage the four datasets first.
set -eu
lateral=$1
hash=$2
base=$3
for round in 1 2 3; do
  for backend in local minio; do
    set --
    if [ "$backend" = minio ]; then set -- --minio; fi
    for dataset in real aligned; do
      "$lateral" pair "$base/$dataset" "$@" --trial "$round"
      "$lateral" pair "$base/$dataset" "$@" --trial "$round" --copy
    done
    for dataset in n1000 n10000; do
      for view in fixed variable union default; do
        "$lateral" pair "$base/$dataset" "$@" --trial "$round" --view "$view"
      done
    done
  done
done
for backend in local minio; do
  set --
  if [ "$backend" = minio ]; then set -- --minio; fi
  for dataset in n1000 n10000; do
    for view in fixed variable union; do
      "$hash" pair "$base/$dataset" "$@" --trial 1 --view "$view" --full
    done
  done
  "$lateral" pair "$base/real" "$@" --single
done
for dataset in raw packed; do
  "$lateral" pair "$base/$dataset"
done
for case_name in BOMSmall BOMDense; do
  "$lateral" pair "$base/n1000" --view union --case "$case_name"
done
