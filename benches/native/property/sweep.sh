#!/usr/bin/env bash
# Run in the directory with graph-http.sh, property.sh and the Linux binaries.
set -euo pipefail
umask 077
mkdir results
failures=0

one() {
    local engine=$1 backend=$2 workload=$3 width=$4 round=$5 batch=1024
    local label="results/$workload-$width-$engine-$backend-persistent-$round"
    local runner=property.sh
    if [[ $width == 10000 ]]; then batch=1000; fi
    case "$engine" in hydra|sg|fluree) runner=graph-http.sh;; esac
    echo "$(date +%T) start $label" | tee -a results/runs
    if timeout -k 60 500 bash "$runner" "$engine" "$backend" "$workload" "$width" "$batch" \
       >"$label.jsonl" 2>"$label.log"; then
        touch "$label.ok"
        echo "$(date +%T) ok $label" | tee -a results/runs
    else
        touch "$label.fail"
        echo "$(date +%T) FAIL $label" | tee -a results/runs
        tail -10 "$label.log" >&2
        failures=$((failures+1))
    fi
}

for row in '1 memgraph kuzu sg neo4j' '2 neo4j sg kuzu memgraph' '3 kuzu neo4j memgraph sg'; do
    read -r -a group <<< "$row"
    i=${group[0]}
    for engine in "${group[@]:1}"; do
        one "$engine" disk write 256 "$i"
        one "$engine" disk path 256 "$i"
        if [[ $engine == sg ]]; then
            one sg rustfs write 256 "$i"
            one sg rustfs path 256 "$i"
        fi
    done
    if [[ $i == 1 ]]; then
        for engine in memgraph kuzu neo4j; do one "$engine" disk path 10000 1; done
    fi
done

for i in 4 5 6; do MEMGRAPH_SYNC_EACH=1 one memgraph disk write 256 "$i"; done
for backend in disk rustfs; do GRAPH_HTTP_COUNTERS=1 GRAPH_HTTP_QUERY_TIMEOUT_MS=90000 one sg "$backend" path 10000 1; done

for i in 1 2 3; do
    for workload in write path; do
        one fluree disk "$workload" 256 "$i"
        one hydra disk "$workload" 256 "$i"
        one hydra rustfs "$workload" 256 "$i"
    done
done

if (( failures )); then
    echo "$failures incomplete trials. Inspect the .fail markers and logs." >&2
    exit 1
fi
