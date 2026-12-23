#!/bin/sh
# Four catalogs x eight reader settings x five fresh cold/repeat pairs.
set -eu
runner=$1
base=$2
query=$3
backend=${4:-disk}
case "$(basename "$query")" in
    partition.rq)
        answer=ffa18944bf291d0a5db1dc212ac4101650f4696105f8926d40f2a54114b6439a
        ordered=90178800791b85bebde947aadc5ffc2164d83144c3bccae02acfc7bfb8e1786c
        ;;
    dense.rq)
        answer=290c213729f2c7760086d0ca03a6275256a755af9b2e42ec02e36b2e9f20f4ea
        ordered=1ee48ab7e05fd1e8fe922a5e4e6352cd15da0697b470dd9c48d1e1052fbdcba5
        ;;
    rare) test -d "$query";;
    *) echo 'Expected partition.rq, dense.rq or rare directory' >&2; exit 2;;
esac
owned=""
cleanup() {
    for name in $owned; do
        if [ -e "$base/$name/minio.receipt" ]; then
            "$runner" cleanup "$base/$name" > "$base/$backend-$name-cleanup.json"
        fi
    done
}
case "$backend" in
    disk) ;;
    rustfs|minio)
        if [ "$backend" = rustfs ]; then
            test "$S3GRAPH_RUSTFS" = 1
        else
            test -z "${S3GRAPH_RUSTFS+x}"
            test "$AWS_ENDPOINT_URL_S3" = https://127.0.0.1:9000
        fi
        trap cleanup EXIT
        trap 'exit 1' HUP INT TERM
        for name in frequent bloom presence local; do
            test ! -e "$base/$name/minio.receipt"
            owned="$name $owned"
            "$runner" stage "$base/$name" > "$base/$backend-$name-stage.json"
        done
        ;;
    *) exit 2;;
esac

for trial in 1 2 3 4 5; do
    case "$trial" in
        1) modes="frequent bloom presence local"; variants="off subject prune both";;
        2) modes="bloom presence local frequent"; variants="subject both off prune";;
        3) modes="presence local frequent bloom"; variants="prune off both subject";;
        4) modes="local frequent bloom presence"; variants="both prune subject off";;
        5) modes="local presence bloom frequent"; variants="off prune subject both";;
    esac
    if [ "$(basename "$query")" = rare ]; then
        set -- --graph-index --subject-cache --prune-optional
        if [ "$backend" != disk ]; then set -- "$@" "--$backend"; fi
        for predicate in containedInPlace isPartOf touristType; do
            case "$predicate" in
                containedInPlace) answer=1052210548874a47ef85a6fb8011a9dd39eda86e5ade3bd391af64dde03d1dc9;;
                isPartOf) answer=c3f91c02b327c6dfa9f56d9fae624eff6d4a5b5243801f278403fdd99b760e28;;
                touristType) answer=15cb959218e41181d057e18a6bd89f02f107afd5b94f43a047856932cffd3e18;;
            esac
            for name in $modes; do
                "$runner" pair "$base/$name" --trial "$trial" "$@" \
                    --query-file "$query/$predicate.rq" --answer-sha256 "$answer"
            done
        done
        continue
    fi
    for variant in $variants; do
        set --
        if [ "$backend" != disk ]; then set -- "--$backend"; fi
        case "$variant" in
            subject|both) set -- "$@" --subject-cache;;
        esac
        case "$variant" in
            prune|both) set -- "$@" --prune-optional;;
        esac
        # Alternate graph routing within each pair of configurations.
        case "$trial" in 2|4) routes="indexed scan";; *) routes="scan indexed";; esac
        for name in $modes; do
            for route in $routes; do
                flag=""
                if [ "$route" = indexed ]; then flag=--graph-index; fi
                "$runner" pair "$base/$name" --trial "$trial" "$@" $flag \
                    --query-file "$query" --answer-sha256 "$answer" --ordered-sha256 "$ordered"
            done
        done
    done
done
