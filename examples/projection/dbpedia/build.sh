#!/bin/sh
# Run sequentially. Each projection has a separate name and index.
# Providers may cache repeated model inputs. Execute from the repository root.
set -eu
dir=$1
model=$2
current=$3
previous=${4:-}
model_id=$(printf '[]' | "$model" | jq -er '.model | select(type=="string" and length>0)')
build_projection() {
    engine=$1
    name=$2
    pin=$3
    echo "Building $name"
    "$engine" tx "$dir/db" --embedder "$model" projection create "urn:rank:$name" \
        --graph urn:dbpedia:facts --ontology urn:dbpedia:ontology --ontology-version "$pin" \
        --model "$model_id" --id "create-$name" >"$dir/$name.json"
    cat "$dir/$name.json"
}
if [ -n "$previous" ]; then build_projection "$previous" previous 1; fi
build_projection "$current" automatic 1
build_projection "$current" templates 2
build_projection "$current" english 3
if [ -n "$previous" ]; then build_projection "$previous" previous-en 3; fi
# Add the same annotations to the language-filtered ontology last. Capture
# its new version because the two previous-renderer runs are optional.
awk -F '\t' '
BEGIN {print "INSERT DATA { GRAPH <urn:dbpedia:ontology> {"}
{printf "<http://dbpedia.org/ontology/%s> <urn:s3graph:vector:template> \"%s\" .\n", $1,$4}
END {print "}}"}' examples/projection/dbpedia/tasks.tsv >"$dir/combined.ru"
pin=$("$current" tx "$dir/db" update --id english-annotations "$dir/combined.ru" | jq -er .version)
build_projection "$current" templates-en "$pin"
