#!/bin/sh
# Run on a quiet client. Alternate the planner and backend order each round.
set -eu
lateral=$1
hash=$2
base=$3
for round in 1 2 3; do
  case "$round" in
    1) plans='lateral hash'; sources='local minio'; views='variable fixed union';;
    2) plans='hash lateral'; sources='minio local'; views='fixed union variable';;
    3) plans='lateral hash'; sources='local minio'; views='union variable fixed';;
  esac
  for dataset in n1000 n10000; do
    for backend in $sources; do
      for plan in $plans; do
        set --
        if [ "$backend" = minio ]; then set -- --minio; fi
        bin=$lateral
        if [ "$plan" = hash ]; then bin=$hash; set -- "$@" --full; fi
        for view in $views; do
          "$bin" pair "$base/$dataset" "$@" --trial "$round" --view "$view"
        done
      done
    done
  done
done
