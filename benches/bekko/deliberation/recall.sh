#!/usr/bin/env bash
# Run from the repository root with absolute paths to the frozen inputs.
set -eo pipefail
umask 077
export LC_ALL=C
: "${PREPARED:?}" "${PAYLOAD:?}" "${ROUTES:?}" "${NAMES:?}"
kb=${KB:-${CARGO_TARGET_DIR:-$PWD/target}/release/examples/public_kb}
out=${OUT:-$(mktemp -d "${CARGO_TARGET_DIR:-$PWD/target}/recall.XXXXXXXX")}
mkdir "$out/trial"
echo "Writing results to $out"
hash=$(node -p 'require(process.argv[1]).digest' "$ROUTES/manifest.json")
pred=${PREDICATES:-$ROUTES/predicates-$hash/pred.bin}
receipt=${PREDICATE_RECEIPT:-$(dirname "$pred")/build.json}
pred_hash=$(node -p 'require(process.argv[1]).digest' "$receipt")
pool=${POOL:-$PREPARED/pool.jsonl}
model=${ANSWER:-$PWD/evidence/zipper-recall/answer.json}
receipt=${TRAINING_RECEIPT:-$PWD/evidence/zipper-recall/training.json}
test -s "$model" && test -s "$receipt" || exit 1
if test -n "${STEERING:-}"; then
  test -z "${SELECTOR:-}" && test -s "$STEERING/model.json" || exit 1
  if test -n "${ACTOR_CRITIC:-}"; then
    test -s "$ACTOR_CRITIC/model.json" || exit 1
  fi
else
  test -z "${ACTOR_CRITIC:-}" || { echo 'Set STEERING to the linear reference directory' >&2; exit 1; }
  test -s "$pool" || exit 1
fi
store=(--require-sections 3080 --rustfs)
if test "${DISK_CONTROL:-0}" = 1; then
  store=(--require-sections 151)
fi
if test "$(uname)" = Darwin; then
  timer=(/usr/bin/time -l)
else
  timer=(/usr/bin/time -f '%e %U %S %M')
fi
arms=(baseline keep beam pool judge combined repeat)
if test -n "${HOPS:-}"; then
  : "${ACTOR_CRITIC:?}"
  test -s "$HOPS/fit/model.json" && test -s "$HOPS/guided/model.json" || exit 1
  node benches/bekko/deliberation/hops-fixed.mjs --freeze "$HOPS" "$out"
  arms=(previous linear_judge previous_judge steer both guided guided_judge fixed fixed_judge teacher teacher_judge)
  arms+=(fit-follow_only_judge guided-follow_only_judge)
  if test "${HOPS_ABLATE:-0}" = 1; then
    test "${DISK_CONTROL:-0}" = 1 || exit 1
    arms=({fit,guided}-{no_follow,no_verify,no_stop,follow_only}_judge)
  fi
elif test -n "${ACTOR_CRITIC:-}"; then
  arms=(judge baseline linear linear_judge steer both)
elif test -n "${STEERING:-}"; then
  arms=(baseline judge steer both)
elif test -n "${SELECTOR:-}"; then
  arms=(baseline judge keep beam pool single)
fi
for arm in "${arms[@]}"; do
  trial="$out/trial/$arm"
  flags=()
  case "$arm" in keep|combined) flags+=(--retain-answers);; esac
  case "$arm" in beam|combined) flags+=(--path-beam 3);; esac
  case "$arm" in pool|combined) flags+=(--anchor-pool "$pool");; esac
  case "$arm" in judge|combined|both|*_judge) flags+=(--answer-model "$model");; esac
  case "$arm" in
    fit-*_judge|guided-*_judge) flags+=(--actor-critic "$out/$arm.json");;
    linear|linear_judge) flags+=(--steering "$STEERING/model.json");;
    previous|previous_judge) flags+=(--actor-critic "$ACTOR_CRITIC/model.json");;
    fixed|fixed_judge) flags+=(--actor-critic "$out/fit-fixed.json");;
    teacher|teacher_judge) flags+=(--actor-critic "$out/guided-fixed.json");;
    guided|guided_judge) flags+=(--actor-critic "$HOPS/guided/model.json");;
    steer|both)
      if test -n "${HOPS:-}"; then
        flags+=(--actor-critic "$HOPS/fit/model.json")
      elif test -n "${ACTOR_CRITIC:-}"; then
        flags+=(--actor-critic "$ACTOR_CRITIC/model.json")
      else
        flags+=(--steering "$STEERING/model.json")
      fi;;
  esac
  if test "$arm" = single; then flags+=(--selector "$SELECTOR"); fi
  echo "$arm"
  "${timer[@]}" "$kb" "$PREPARED" policy-replay "$PAYLOAD/model.json" "$PAYLOAD/vec" "$trial" \
    --arm rank --max-probes 64 --predicates --choice-only --explore backtrack \
    --on-defer inspect --tools plain --max-gets 8192 --max-bytes 268435456 --seconds 90 \
    --entity-routes --verified-exit --choose-first --exploration-reads 128 --direct-first \
    --batch-expansion --transition-model "$PWD/evidence/zipper-transitions/imitation.json" \
    --learned-agent "$PWD/evidence/zipper-learning/all.json" --neighborhood-vectors "$NAMES" \
    --prepared-routes "$ROUTES/routes.bin" --routes-sha256 "$hash" \
    --predicate-index "$pred" --predicate-sha256 "$pred_hash" \
    "${store[@]}" "${flags[@]}" 2>"$trial.log"
  "$kb" "$PREPARED" grade-live "$PAYLOAD/qald-test.json" "$trial/rows.jsonl" "$trial/graded"
done
if test -n "${HOPS:-}" && test "${HOPS_ABLATE:-0}" = 1; then
  node benches/bekko/deliberation/hops-mask.mjs "$out/trial" "$HOPS" > "$out/masks.json"
  exit
fi
if test -n "${HOPS:-}"; then
  node benches/bekko/deliberation/hops.mjs "$out/trial" "$HOPS" > "$out/report.json"
  exit
fi
if test -n "${ACTOR_CRITIC:-}"; then
  node benches/bekko/deliberation/steering.mjs --neural "$out/trial" "$ACTOR_CRITIC" > "$out/report.json"
  exit
elif test -n "${STEERING:-}"; then
  node benches/bekko/deliberation/steering.mjs "$out/trial" "$STEERING" > "$out/report.json"
  exit
fi
if test -n "${SELECTOR:-}"; then
  candidates=("$out/trial/baseline" "$out/trial/judge")
  for arm in two five; do
    if test "$arm" = five; then candidates+=("$out/trial/keep" "$out/trial/beam" "$out/trial/pool"); fi
    trial="$out/trial/$arm"
    "${timer[@]}" "$kb" "$PREPARED" select-answers "$PAYLOAD/model.json" "$PAYLOAD/vec" \
      "$SELECTOR" "$trial" "${candidates[@]}" 2>"$trial.log"
    "$kb" "$PREPARED" grade-live "$PAYLOAD/qald-test.json" "$trial/rows.jsonl" "$trial/graded"
  done
  node benches/bekko/deliberation/selector.mjs "$out/trial" "$SELECTOR" > "$out/report.json"
  exit
fi
node benches/bekko/deliberation/recall.mjs "$out/trial" "$receipt" "$pool" \
  "$PREPARED/seeds.jsonl" > "$out/report.json"
