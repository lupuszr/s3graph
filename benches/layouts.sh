#!/bin/sh
# Counterbalance order effects across pairs. Run after staging.
set -eu
bin=$1
base=$2
for n in 1 2 3 4 5 6 7 8; do
  case "$n" in
    1|5) sequence='a b d c';;
    2|6) sequence='b c a d';;
    3|7) sequence='c d b a';;
    4|8) sequence='d a c b';;
  esac
  for backend in local minio; do
    set --
    if [ "$backend" = minio ]; then set -- --minio; fi
    for key in $sequence; do
      case "$key" in
        a) "$bin" pair "$base/real" "$@" --trial "$n";;
        b) "$bin" pair "$base/real" "$@" --trial "$n" --copy;;
        c) "$bin" pair "$base/aligned" "$@" --trial "$n";;
        d) "$bin" pair "$base/aligned" "$@" --trial "$n" --copy;;
      esac
    done
  done
done
