#!/bin/sh
# Check unrelated query shapes on existing local datasets with the same binary.
set -eu
runner=$1
fixtures=$2
snapshot=$3
source_dir=$4
for trial in 1 2 3 4 5; do
    case "$trial" in
        2|4) variants="on off";;
        *) variants="off on";;
    esac
    for variant in $variants; do
        set -- --trial "$trial"
        if [ "$variant" = on ]; then set -- "$@" --graph-index --subject-cache --prune-optional; fi
        "$runner" pair "$fixtures/real" "$@"
        for size in n1000 n10000; do
            for view in fixed variable union; do
                "$runner" pair "$fixtures/$size" --view "$view" "$@"
            done
        done
        for query in fixed variable; do
            case "$query" in
                fixed) expected=15247a2c20e8621ee3ddaa73f87a041671a5165b25a5f6d5ded262dafe5c893d;;
                variable) expected=81df32fed42a21f86057bd9cb0e447ffc5f027aea5634a2316d1ec794c1d4600;;
            esac
            "$runner" pair "$snapshot" "$@" --answer-sha256 "$expected" --query-file "$source_dir/$query.rq"
        done
    done
done
