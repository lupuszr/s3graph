#!/usr/bin/env bash
# Install the optional local benchmark runtime under a fresh directory.
set -euo pipefail
if [[ $# -lt 1 || $# -gt 2 || -z $1 || -e $1 || ( $# == 2 && $2 != 17 ) ]]; then
  echo 'Usage: bash setup.sh NEW_DIRECTORY [17]' >&2
  exit 2
fi
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$1"/{src,17,68}
cd "$1"
cp "$here"/{package.json,package-lock.json,serve.mjs} .
npm ci --ignore-scripts --omit=optional --no-audit --no-fund
download() {
  curl --proto '=https' --proto-redir '=https' --fail --silent --show-error \
    --location --retry 2 "$1" -o "$2"
  printf '%s  %s\n' "$3" "$2" | shasum -a 256 -c -
}
rev=02806a8f2c6d8e608538f2d84a178bb5c44d7ee2
src="https://raw.githubusercontent.com/hotchpotch/bekko-system-one/$rev/browser/src"
download "$src/node.js" src/node.js 195ccdeb3ec4d2b8cafe7947517491c87abcd36f333d290baddf89b62a7ef0bc
download "$src/decision.js" src/decision.js cc28b7302b90ed3f6dd06c39ac01c8329682fe593d647784462dd3a1e5e44cff
download "$src/core.js" src/core.js 281422bbbba4b9bdf355f85ecd04b0335ae259f01c7ff7479020bcc222cfdfe5
download "$src/default-model.js" src/default-model.js 0d4b43e02afeccf36d70fd804e7d225dee6c18b719f63130c198165ffb063c3f
checkpoint() {
  local url="https://huggingface.co/hotchpotch/bekko-system-one-v0-${1}m/resolve/$2/onnx_browser"
  download "$url/manifest.json" "$1/manifest.json" "$3"
  download "$url/tokenizer.json" "$1/tokenizer.json" dd8374bb8bd74c2112989a24697e0ba494c6258ed758c0701a62957e67d38cea
  download "$url/tokenizer_config.json" "$1/tokenizer_config.json" 6459575245dbb8f85afefb89547b4a0c88b45934810483c806f885b1a5ad801d
  download "$url/model.onnx" "$1/model.onnx" "$4"
}
checkpoint 17 b886a1f9b91f4e8368d7830080d52d955e2c8dfa \
  f8f3b0c8a7287ca58cf18a27376c68ef45adc834270e06cdc7f3d5952e5c5476 \
  1a27d9ce0f44ddb8e3247aec245e3c05e2425996d5ff0def114a093c58c464de
if [[ ${2:-} == 17 ]]; then exit 0; fi
checkpoint 68 ab7685f23e5edbc1acb12ced4f2c4e12591efa69 \
  4889c2b2ffea857ad33d7577473cdb8ea82495a5d08c9ed3afe6b9cfa96f8759 \
  3b121d68a67f9678a1272a08f24dd2ccffb276f92f39a3f77953b30290cbc3e1
