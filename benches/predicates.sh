#!/bin/sh
# Each worker opens an independent reader, checks two SELECT multisets and exits.
# Order rotates across variants. Only this run's receipts can be cleaned up.
set -eu
runner=$1
source_dir=$2
base=$3
mode=${4:-local}
backends=local
variants="original presence local frequent"
owned=""
cleanup() {
    for name in $owned; do
        if [ -e "$base/$name/minio.receipt" ]; then
            "$runner" cleanup "$base/$name" > "$base/$name-cleanup.json"
        fi
    done
}
case "$mode" in
    --minio)
        test "$AWS_ENDPOINT_URL_S3" = https://127.0.0.1:9000
        trap cleanup EXIT
        trap 'exit 1' HUP INT TERM
        for name in $variants; do
            test ! -e "$base/$name/minio.receipt"
            owned="$name $owned"
            "$runner" stage "$base/$name" > "$base/$name-stage.json"
        done
        backends='local minio'
        ;;
    local) ;;
    *) exit 2 ;;
esac
for round in 1 2 3 4 5; do
    case "$round" in
        1) order="$variants";;
        2) order="presence local frequent original";;
        3) order="local frequent original presence";;
        4) order="frequent original presence local";;
        5) order="frequent local presence original";;
    esac
    case "$round" in
        2|4) queries='fixed variable'; if [ "$mode" = --minio ]; then backends='minio local'; fi;;
        *) queries='variable fixed'; if [ "$mode" = --minio ]; then backends='local minio'; fi;;
    esac
    for backend in $backends; do
        set --
        if [ "$backend" = minio ]; then set -- --minio; fi
        for query in $queries; do
            case "$query" in
                fixed) expected=15247a2c20e8621ee3ddaa73f87a041671a5165b25a5f6d5ded262dafe5c893d;;
                variable) expected=81df32fed42a21f86057bd9cb0e447ffc5f027aea5634a2316d1ec794c1d4600;;
            esac
            for name in $order; do
                "$runner" pair "$base/$name" --trial "$round" --cache-mib 32 "$@" \
                    --query-file "$source_dir/$query.rq" --answer-sha256 "$expected"
            done
        done
    done
done
