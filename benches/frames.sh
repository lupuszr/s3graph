#!/bin/sh
# Rotate all five layouts through every position, one fresh process per pair.
set -eu
runner=$1
source_dir=$2
base=$3
backend=${4:-disk}
owned=""
cleanup() {
    for name in $owned; do
        if [ -e "$base/$name/minio.receipt" ]; then
            "$runner" cleanup "$base/$name" > "$base/$backend-$name-cleanup.json"
        fi
    done
}
set --
case "$backend" in
    disk) ;;
    rustfs|minio)
        if [ "$backend" = rustfs ]; then
            test "$S3GRAPH_RUSTFS" = 1
        else
            test -z "${S3GRAPH_RUSTFS+x}"
            test "$AWS_ENDPOINT_URL_S3" = https://127.0.0.1:9000
        fi
        set -- "--$backend"
        trap cleanup EXIT
        trap 'exit 1' HUP INT TERM
        for name in f512 f16 f32 f64 f128; do
            test ! -e "$base/$name/minio.receipt"
            owned="$name $owned"
            "$runner" stage "$base/$name" > "$base/$backend-$name-stage.json"
        done
        ;;
    *) exit 2;;
esac
for round in 1 2 3 4 5; do
    case "$round" in
        1) order='f512 f16 f32 f64 f128';;
        2) order='f16 f32 f64 f128 f512';;
        3) order='f32 f64 f128 f512 f16';;
        4) order='f64 f128 f512 f16 f32';;
        5) order='f128 f512 f16 f32 f64';;
    esac
    case "$round" in
        2|4) queries='fixed variable';;
        *) queries='variable fixed';;
    esac
    for query in $queries; do
        case "$query" in
            fixed) expected=15247a2c20e8621ee3ddaa73f87a041671a5165b25a5f6d5ded262dafe5c893d;;
            variable) expected=81df32fed42a21f86057bd9cb0e447ffc5f027aea5634a2316d1ec794c1d4600;;
        esac
        for name in $order; do
            "$runner" pair "$base/$name" --trial "$round" --cache-mib "${CACHE_MIB:-32}" "$@" \
                --query-file "$source_dir/$query.rq" --answer-sha256 "$expected"
        done
    done
done
