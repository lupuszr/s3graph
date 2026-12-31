#!/usr/bin/env bash
# Run on a disposable Linux host. Only loopback ports are used.
set -euo pipefail
umask 077
export BIN=$(pwd) HZ=$(getconf CLK_TCK) PAGE_SIZE=$(getconf PAGESIZE)
engine=$1 backend=$2 workload=$3
width=${4:-256}
batch=${5:-1024}
mode=${6:-persistent}
case "$engine:$backend" in sg:disk|sg:rustfs|hydra:disk|hydra:rustfs|fluree:disk) ;; *) exit 2;;esac
for port in 18443 17687 19090 19900; do
 if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
    echo "Port $port already in use" >&2
    exit 1
 fi
done
job=$(mktemp -d "$BIN/store.XXXXXXXX")
cd "$job"
n= storage= indexer=
stop(){ if [ -n "$1" ]; then kill -TERM "$1" 2>/dev/null || :; wait "$1" 2>/dev/null || :;fi; }
cleanup(){
 trap - EXIT
 stop "$indexer";stop "$n";stop "$storage"
 if [ "$1" != 0 ];then echo "Trial failed ($engine $backend $workload)" >&2;fi
 cd "$BIN"
 rm -rf -- "$job"
}
trap 'cleanup $?' EXIT
export HOME=$job
mkdir -p data cache
openssl rand -hex 24 >token
export GRAPH_BOLT_ADDR=127.0.0.1:17687 GRAPH_ADMIN_ADDR=127.0.0.1:19090 GRAPH_HTTP_ADDR=127.0.0.1:18443 GRAPH_NAMESPACE=bench GRAPH_ID=default GRAPH_CELL_ID=cell-0 GRAPH_CELLS=cell-0 GRAPH_NODE_ID=node-0 GRAPH_BOLT_NODE_ADDRESSES=node-0=127.0.0.1:17687 GRAPH_ADVERTISED_BOLT_ADDR=127.0.0.1:17687 GRAPH_DATA_CACHE_DIR="$PWD/cache" GRAPH_DATA_PATH=data GRAPH_USAGE_REPORT_ENABLED=false GRAPH_ALLOW_PLAINTEXT=true GRAPH_AUTH_TOKEN_FILE="$PWD/token" GRAPH_DEFAULT_PAGE_SIZE=4096
export CLOUD_PROVIDER=local LOCAL_PATH=$PWD/data
sgargs=(data)
if [ "$backend" = rustfs ];then
 mkdir tls
 openssl req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.crt -days 1 -subj /CN=graph-test-ca 2>/dev/null
 openssl req -new -newkey rsa:2048 -nodes -subj /CN=127.0.0.1 -keyout tls/rustfs_key.pem -out cert.csr 2>/dev/null
 echo 'subjectAltName=IP:127.0.0.1' >ext
 openssl x509 -req -in cert.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 1 -out tls/rustfs_cert.pem -extfile ext 2>/dev/null
 AWS_ACCESS_KEY_ID=$(openssl rand -hex 9)
 AWS_SECRET_ACCESS_KEY=$(openssl rand -hex 24)
 export AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY
 export AWS_ENDPOINT_URL_S3=https://127.0.0.1:19900 AWS_DEFAULT_REGION=us-east-1 AWS_CA_BUNDLE="$PWD/ca.crt" SSL_CERT_FILE="$PWD/ca.crt" S3GRAPH_RUSTFS=1
 export CLOUD_PROVIDER=aws AWS_ENDPOINT="$AWS_ENDPOINT_URL_S3" AWS_BUCKET=graph-test AWS_VIRTUAL_HOSTED_STYLE_REQUEST=false AWS_EC2_METADATA_DISABLED=true
 RUSTFS_TLS_PATH="$PWD/tls" RUSTFS_CONSOLE_ENABLE=false RUSTFS_REGION=us-east-1 RUSTFS_ACCESS_KEY="$AWS_ACCESS_KEY_ID" RUSTFS_SECRET_KEY="$AWS_SECRET_ACCESS_KEY" "$BIN/rustfs" server --address 127.0.0.1:19900 "$PWD/data" >storage.log 2>&1 &
 storage=$!
 for i in {1..150}; do if curl -s --cacert ca.crt "$AWS_ENDPOINT"/ >/dev/null;then break;fi;sleep 0.1;done
 curl -fsS --cacert ca.crt --aws-sigv4 aws:amz:us-east-1:s3 -u "$AWS_ACCESS_KEY_ID:$AWS_SECRET_ACCESS_KEY" -XPUT "$AWS_ENDPOINT/$AWS_BUCKET" >/dev/null
 sgargs=(bench/ --bucket "$AWS_BUCKET")
fi
if [ "$engine" = fluree ];then
 "$BIN/fluree" init >init.log 2>&1
 "$BIN/fluree" create bench --direct >>init.log 2>&1
fi
start(){
 local health=http://127.0.0.1:18443/health
 case "$engine" in
 sg)
    case "$mode" in persistent) extra=--persistent-reverse-index;; ram) extra=--reverse-index;; *)exit 2;; esac
    options=()
    if [[ -n ${GRAPH_HTTP_QUERY_TIMEOUT_MS:-} ]]; then
      options+=(--query-timeout-ms "$GRAPH_HTTP_QUERY_TIMEOUT_MS")
    fi
    "$BIN/s3graph" serve "${sgargs[@]}" --bind 127.0.0.1:18443 --shared-inserts "$extra" "${options[@]}" >node.log 2>&1 &
    n=$!
    health=http://127.0.0.1:18443/health;;
 hydra)
    LD_LIBRARY_PATH="$BIN" "$BIN/graph-node" >node.log 2>&1 &
    n=$!
    health=http://127.0.0.1:19090/readyz;;
 fluree)
    "$BIN/fluree" server run --listen-addr 127.0.0.1:18443 --log-level warn >node.log 2>&1 &
    n=$!;;
 esac
 export PIDS="$n${storage:+,$storage}"
 for i in {1..450}; do
   if ! kill -0 "$n" 2>/dev/null; then return 1;fi
   if curl -fs --max-time 1 "$health" >/dev/null; then sleep 0.4; return;fi
   sleep 0.1
 done
 return 1
}
# Capture process counters outside the timed read phase.
metrics() {
  if [[ $engine == sg && ${GRAPH_HTTP_COUNTERS:-0} == 1 ]]; then
    curl -fsS --max-time 5 http://127.0.0.1:18443/metrics |
      awk -v stage="$1" '
        BEGIN {printf "{\"counters\":\"%s\"",stage}
        /^s3graph_(s3_gets|queries|rdf_reads|rdf_read_bytes|rdf_cache_hits|storage_read_bytes|query_timeouts|result_rows|workspace_spills)_total / {
          printf ",\"%s\":%s",$1,$2
        }
        END {print "}"}
      '
  fi
}
client(){ kill -0 "$n"; "$BIN/graph_http" "$engine" "$1" "$width" "$batch"; }
start
case "$workload" in
 probe) client probe;;
 write) client write;stop "$n";n=;start;client check;;
 path-plan)
  [[ $engine == sg && $backend == disk ]]
  client load
  stop "$n";n=
  # Untimed diagnostics. Reopen this store for each spelling of the same walk.
  echo 'SELECT ?id WHERE { GRAPH <urn:edges> { <urn:v:1> <urn:follows>/<urn:follows>/<urn:follows>/<urn:follows>/<urn:follows> ?id } }' >slash.rq
  echo 'SELECT ?id WHERE { GRAPH <urn:edges> {
    <urn:v:1> <urn:follows> ?a . ?a <urn:follows> ?b . ?b <urn:follows> ?c .
    ?c <urn:follows> ?d . ?d <urn:follows> ?id } }' >explicit.rq
  for style in slash explicit; do
    "$BIN/s3graph" tx data query "$style.rq" > "$BIN/runs/$S3GRAPH_BENCH_PATHS-$width-$style.plan"
  done
  printf '{"data_bytes":%s}\n' "$(find data -type f -printf '%s\n'|awk '{s+=$1}END{print s}')";;
 path|direct)
  client load
  stop "$n";n=
  if [ "$engine" = hydra ];then
    : >index.log
    LD_LIBRARY_PATH="$BIN" "$BIN/graph-indexer" >index.log 2>&1 &
    indexer=$!
    for i in {1..300};do
      if grep -q "graph index generation published" index.log 2>/dev/null;then break;fi
      if ! kill -0 "$indexer" 2>/dev/null;then break;fi
      sleep 0.1
    done
    sleep 0.3
    stop "$indexer";indexer=
    grep -q "graph index generation published" index.log
    grep -q "\"edge_count\":$((width*20))," index.log
    printf '{"indexed_edges":%s}\n' "$((width*20))"

  fi
  start
  metrics before
  if [ "$workload" = direct ]; then client direct; else client read; fi
  metrics after;;
 *)exit 2;;
esac
stop "$n";n=
stop "$storage";storage=
if [ "$engine" = fluree ];then dir=.fluree;else dir=data;fi
printf '{"allocated_bytes":%s,"cache_bytes":%s,"files":%s}\n' "$(du -sB1 "$dir"|cut -f1)" "$(du -sB1 cache|cut -f1)" "$(find "$dir" -type f|wc -l)"
