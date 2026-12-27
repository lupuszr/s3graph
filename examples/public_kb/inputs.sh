#!/usr/bin/env bash
# Fetch public source archives only. No model calls or uploads.
set -euo pipefail
manifest="$(cd "$(dirname "$0")" && pwd)/inputs.sha256"
case "${2:-all}" in
    all) ;;
    --search)
        source_manifest="$manifest"
        manifest=$(mktemp)
        trap 'rm -f "$manifest"' EXIT
        grep -E '  (2016-10-|qald-test\.json)' "$source_manifest" > "$manifest"
        echo "2f0dc5b3f9fc570716e11d3428fb2a5468b1aae73b2903c1067feb28e26672f3  ontology.nt" >> "$manifest"
        ;;
    *) echo 'Expected --search or no option' >&2; exit 1 ;;
esac
mkdir -p "${1:?provide a working directory}"
cd "$1"
while read -r digest file; do
    case "$file" in
        ontology.nt) url=https://downloads.dbpedia.org/2016-10/dbpedia_2016-10.nt ;;
        qald-test.json) url=https://raw.githubusercontent.com/ag-sc/QALD/master/9/data/qald-9-test-multilingual.json ;;
        qrels-v2.txt|queries-v2.txt) url="https://raw.githubusercontent.com/iai-group/DBpedia-Entity/master/collection/v2/$file" ;;
        201?-10-*.ttl.bz2) url="https://downloads.dbpedia.org/${file:0:7}/core-i18n/en/${file:8}" ;;
        *) echo "Unexpected file $file" >&2; exit 1 ;;
    esac
    if [[ ! -e "$file" ]]; then
        curl --fail --silent --show-error --location --retry 2 "$url" --output "$file.part"
        printf '%s  %s\n' "$digest" "$file.part" | shasum -a 256 --check
        mv "$file.part" "$file"
    fi
done < "$manifest"
shasum -a 256 --check "$manifest"
