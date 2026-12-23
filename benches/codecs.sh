#!/bin/sh
# Each object uses the same prefix, front coding and Zstd settings.
set -eu
bin=$1
base=$2
for n in 1 2 3; do
  case "$n" in
    1) sequence='raw packed real';;
    2) sequence='packed real raw';;
    3) sequence='real raw packed';;
  esac
  for backend in local minio; do
    set --
    if [ "$backend" = minio ]; then set -- --minio; fi
    for key in $sequence; do
      "$bin" pair "$base/$key" "$@" --trial "$n"
    done
  done
done
