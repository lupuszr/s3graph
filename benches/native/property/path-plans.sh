#!/usr/bin/env bash
# Separate profiling control. Does not contribute HTTP latency samples.
set -euo pipefail
mkdir -p runs
check_plan() {
  local f=$1 width=$2 batch=$3
  if [[ $f == original ]]; then cp baseline s3graph; else cp optimized s3graph; fi
  echo "Checking $f at width $width"
  S3GRAPH_BENCH_PATHS="$f" timeout -k 10 120 bash graph-http.sh sg disk path-plan "$width" "$batch" \
    > "runs/$f-$width.diag"
}
for f in original a b c ab ac d abcd; do check_plan "$f" 256 1024; done
for f in original abcd; do check_plan "$f" 10000 1000; done
