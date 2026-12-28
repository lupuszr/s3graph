#!/usr/bin/env bash
# Fetch the pinned public DBpedia snapshot. Only retain the subset of labels
# used by the first 100,000 records. Optional argument 2 is the local archive.
set -euo pipefail
export LC_ALL=C
dir=$1
mkdir -p "$dir"
base=https://downloads.dbpedia.org/2016-10
download() { curl --fail --silent --show-error --location "$1"; }
download "$base/dbpedia_2016-10.nt" >"$dir/dbpedia_2016-10.nt"
if [[ $# -ge 2 ]]; then
    bzcat "$2"
else
    download "$base/core-i18n/en/mappingbased_objects_en.ttl.bz2" | bzcat
fi | sed -n '1,100001p' >"$dir/slice.nt"
download "$base/core-i18n/en/labels_en.ttl.bz2" | bzcat |
    awk 'NR==FNR { used[$1]=1;used[$3]=1;next } $1 in used' "$dir/slice.nt" - >"$dir/labels.nt"
cd "$dir"
shasum -a 256 -c - <<'EOF'
2f0dc5b3f9fc570716e11d3428fb2a5468b1aae73b2903c1067feb28e26672f3  dbpedia_2016-10.nt
e45aaed809f7294289faf2e8fbca707f7fcd81e3b672ad70d3be9ca48fa1fcb1  slice.nt
08e51ba33bb8524b2e372c63298ff4ede47af8050defdd0f533afa378b592b6e  labels.nt
EOF
