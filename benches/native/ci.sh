#!/usr/bin/env bash
# The base checkout owns the workload and thresholds. All data stays on loopback.
set -euo pipefail
storage=$1
work=$RUNNER_TEMP
out=$GITHUB_WORKSPACE/evidence
mkdir -p "$out"
case "$PROFILE" in
  pr|main|nightly|weekly) ;;
  *) echo 'Unknown profile' >&2; exit 1;;
esac
servers=(--storage "$storage")
case "$storage" in
  disk) ;;
  rustfs|install-rustfs)
    if [[ ! -x $work/rustfs ]]; then
      curl --fail --location --retry 3 --max-time 300 -o "$work/rustfs.zip" \
        https://github.com/rustfs/rustfs/releases/download/1.1.0/rustfs-linux-x86_64-gnu-v1.1.0.zip
      echo "09ff3c593fea638645f071605716335203fc10c4fa6ee7b3855dc3be14819068  $work/rustfs.zip" | sha256sum --check
      unzip -j "$work/rustfs.zip" rustfs -d "$work"
      chmod +x "$work/rustfs"
    fi
    if [[ $storage == install-rustfs ]]; then exit 0; fi
    servers+=(--s3-bin "$work/rustfs")
    ;;
  minio)
    if [[ ! -x $work/minio ]]; then
      git init -q "$work/minio-src"
      (
        cd "$work/minio-src"
        git fetch --depth 1 https://github.com/minio/minio.git 07c3a429bfed433e49018cb0f78a52145d4bedeb
        git checkout -q --detach FETCH_HEAD
        go build -mod=readonly -o "$work/minio" .
      )
    fi
    servers+=(--s3-bin "$work/minio")
    ;;
  *) exit 2;;
esac

# Keep every argument separate. One process owns the disposable RustFS and
# passes it between sequential suites without exporting an endpoint or keys.
rustfs_job=("$work/bench-run" rustfs-job)
suite() {
  local name=$1
  shift
  local args=(--profile "$PROFILE" "${servers[@]}" --base "$work/base" --candidate "$work/candidate"
              --samples "$out/$storage-$name.jsonl" "$@")
  if [[ $storage == rustfs && $name != isolated ]]; then
    rustfs_job+=(-- "${args[@]}")
  else
    "$work/bench-run" suite "${args[@]}"
  fi
}
run_rustfs_job() {
  if [[ $storage == rustfs ]]; then
    "${rustfs_job[@]}"
  fi
}

if [[ $storage == disk ]]; then
  suite core
  if [[ $PROFILE != pr ]]; then
    suite multi --clients 16 --operations 256 --instances 4 --operation concurrent,multi --rounds 3 --observe
    suite streaming --operation stream --stream-mib 20 --rounds 3 --observe
  fi
  if [[ $PROFILE == nightly || $PROFILE == weekly ]]; then
    for layout in small fragmented medium zipf; do
      suite "layout-$layout" --layout "$layout" --operation layout --rounds 3 --observe
    done
    if [[ $PROFILE == weekly ]]; then
      for layout in large history; do
        suite "layout-$layout" --layout "$layout" --operation layout --rounds 1 --observe
      done
      suite sustained --operation concurrent,multi --clients 64 --instances 4 --operations 4096 --rounds 1 --observe
    fi
    for strategy in no-optimizations no-io-joins no-reuse singleflight rdf-cache-{0,16,32,64,256}; do
      suite "$strategy" --operation select,join,aggregate,named --strategy "$strategy" --rounds 3 --observe
    done
    for strategy in independent serial no-write-cache; do
      suite "$strategy" --operation workflow,concurrent,update --strategy "$strategy" --rounds 3 --observe
    done
  fi
  exit 0
fi

# HTTP 204, receipts and SELECT parity always gate. Collect noisy object-store
# timings separately from the disk comparison while hosted variance is calibrated.
if [[ $storage == rustfs && ( $PROFILE == pr || $PROFILE == main ) ]]; then
  # Omitting --operation includes every case in the same catalog as disk.
  suite core --rounds 3 --observe --latency-ms 25
else
  # Scheduled runs cover the full catalog at 0 ms and selected cases at extra delays.
  suite core --operation insert/one,select/sp,workflow,concurrent/distributed \
    --rounds 3 --observe --latency-ms 25
fi
if [[ $PROFILE == pr ]]; then run_rustfs_job; exit 0; fi
suite mixed --operation concurrent,multi --clients 16 --instances 4 --operations 80 --observe --rounds 3
if [[ $PROFILE == main ]]; then run_rustfs_job; exit 0; fi

suite all --rounds 3 --observe
for delay in 5 100; do
  suite "delay-$delay" --latency-ms "$delay" --operation workflow,select/sp,insert/one --rounds 3 --observe
done
for strategy in serial independent no-write-cache; do
  suite "$strategy" --operation workflow,concurrent/hot,concurrent/graphs --strategy "$strategy" --rounds 3 --observe
done

# Server experiments land separately. Never relabel a default run as an experiment.
for bin in base candidate; do "$work/$bin" serve --help > "$work/$bin.flags"; done
modes_queued=false
for strategy in inline packed delta graph-log graph-writer local-wal async-wal; do
  case $strategy in
    inline) flag=s3-head-log-kib ;;
    packed) flag=packed-head-checkpoint ;;
    delta) flag=s3-delta-objects ;;
    graph-log) flag=s3-graph-log ;;
    graph-writer) flag=s3-graph-writers ;;
    *) flag=s3-wal ;;
  esac
  if ! grep -Fq -- "--$flag" "$work/base.flags" || ! grep -Fq -- "--$flag" "$work/candidate.flags"; then
    echo "Skipped $strategy on $storage. Both builds must support --$flag." >> "$GITHUB_STEP_SUMMARY"
    continue
  fi
  if [[ $modes_queued == false ]]; then
    modes_queued=true
    suite modes --operation concurrent/graphs,concurrent/hot,multi/owners --latency-ms 25 --rounds 3 --observe
  fi
  ops=workflow,concurrent/graphs,concurrent/hot
  if [[ $strategy == graph-writer ]]; then ops=$ops,concurrent/distributed,multi/owners; fi
  suite "$strategy" --strategy "$strategy" --operation "$ops" --latency-ms 25 --rounds 3 --observe
done

run_rustfs_job
# Retain a small, fresh-process control for per-store RSS and disk usage.
if [[ $storage == rustfs ]]; then
  suite isolated --operation insert/bulk,stream,concurrent/graphs --rounds 3 --observe
fi
