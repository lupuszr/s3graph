#!/usr/bin/env bash
# Run on a disposable Linux machine with rootful Docker and nsenter.
set -euo pipefail
umask 077
bin="$PWD"
engine=$1 backend=$2 workload=$3 width=${4:-256} batch=${5:-1024}
[[ $backend == disk ]]
case "$engine" in neo4j|memgraph|kuzu) ;; *) exit 2;; esac
job=$(mktemp -d "$bin/property.XXXXXXXX")
cd "$job"
mkdir data
cid=
stop() {
  if [[ -n $cid ]]; then
    docker stop -t 90 "$cid" >/dev/null
    local code
    code=$(docker inspect -f '{{.State.ExitCode}}' "$cid")
    if [[ $code != 0 && $code != 143 ]]; then
      echo "Abnormal database exit $code" >&2
      return 1
    fi
    docker rm -v "$cid" >/dev/null
    cid=
  fi
}
cleanup(){
  trap - EXIT
  cd "$bin"
  if [[ -n $cid ]]; then
    docker logs --tail 20 "$cid" >&2 || true
    docker rm -fv "$cid" >/dev/null
  fi
  if [[ $engine == kuzu ]]; then rm -rf -- "$job"; else sudo rm -rf -- "$job"; fi
}
trap cleanup EXIT
export HZ=$(getconf CLK_TCK) PAGE_SIZE=$(getconf PAGESIZE)
client(){
  if [[ $engine == kuzu ]]; then
    (export PIDS=$BASHPID LD_LIBRARY_PATH="$bin"; exec "$bin/graph-property" kuzu "$1" "$width" "$batch")
  else
    sudo nsenter -t "$pid" -n -- runuser -u "$(id -un)" -- env HZ="$HZ" PAGE_SIZE="$PAGE_SIZE" PIDS="$pid" LD_LIBRARY_PATH="$bin" "$bin/graph-property" "$engine" "$1" "$width" "$batch"
  fi
}
start(){
  local comm
  case "$engine" in
    kuzu) return;;
    memgraph)
      comm=memgraph
      flags=()
      if [[ ${MEMGRAPH_SYNC_EACH:-0} == 1 ]]; then
        flags+=(--storage-wal-file-flush-every-n-tx=1)
      fi
      sudo chown 101:103 data
      cid=$(docker run --network none -d -v "$PWD/data:/var/lib/memgraph" memgraph/memgraph:3.15.0 --telemetry-enabled=false --bolt-address=127.0.0.1 --bolt-port=17687 --storage-snapshot-on-exit=true --storage-wal-enabled=true "${flags[@]}")
      ;;
    neo4j)
      comm=java
      sudo chown 7474:7474 data
      cid=$(docker run --network none --hostname localhost -d -v "$PWD/data:/data" -e NEO4J_AUTH=none -e NEO4J_server_default__listen__address=127.0.0.1 -e NEO4J_server_bolt_listen__address=127.0.0.1:17687 -e NEO4J_server_http_enabled=false -e NEO4J_server_memory_heap_initial__size=256m -e NEO4J_server_memory_heap_max__size=768m -e NEO4J_server_memory_pagecache_size=256m neo4j:2026.11.0-community)
      ;;
  esac
  for _ in {1..180}; do
    pid=$(docker top "$cid" -eo pid,comm | awk -v p="$comm" '$2==p {print $1}'|tail -1)
    if [[ -n $pid ]] && client ready >health.log 2>&1; then sleep 0.4; return; fi
    sleep 0.25
  done
  tail -6 health.log >&2
  return 1
}
start
case "$workload" in
  probe) client probe;;
  write) client write; stop; start; client check;;
  path) client load; stop; start; client read;;
  *) exit 2;;
esac
stop
bytes=$(sudo du -sB1 data | cut -f1)
printf '{"allocated_bytes":%s}\n' "$bytes"
