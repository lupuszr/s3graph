# Learning zipper decisions in Rust

A small feed-forward network can replace the local Bekko worker during a ranked RDF walk. This is an opt-in experiment in [public_kb](examples/public_kb.rs). The ordinary planner and server defaults are unchanged.

## Scope and results

All arms start with the **same frozen E5 anchors, question vectors and path policy**. The control has 51,551 visible RDF triples in 151 sections. It covers all 150 English QALD-9 test questions, including misses and budget stops. This is a development set used repeatedly. The measurement covers the walk, decisions and answer formation after retrieval. It excludes dataset setup, model process startup, embedding, global candidate retrieval and grading. The [full DBpedia experiment](BEKKO_QUESTION_RULES.md#full-dbpedia-on-rustfs-question-rules-only) used other controllers. Its times and grades are separate.

### Local RustFS

The times are the arithmetic means of two runs in opposite arm order. Total is the sum of question timers for 150 questions. Percentiles are per question, averaged across runs. F1 is the mean of the per-question F1 scores in percentage points. An exact match requires the entire answer set. GETs count physical requests during the walk, with one additional catalog GET of 45,375 bytes per process.

| English rules | Controller | Exact | Macro F1 | Total s | p50 ms | p95 ms | GETs | Read bytes | Client MiB | Worker MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| On | Bekko 17M | 25 | 21.03 | 25.537 | 169.10 | 296.74 | 846 | 19,448,188 | 97.1 | 299.7 |
| On | MLP, pairs | 23 | 20.03 | 0.756 | 3.09 | 15.40 | 849 | 19,460,500 | 124.0 | — |
| On | MLP, imitation | 24 | 20.37 | 0.714 | 3.20 | 12.92 | 859 | 19,468,905 | 116.7 | — |
| On | Delegate | 23 | 20.03 | 0.748 | 3.14 | 13.36 | 856 | 19,437,885 | 127.9 | — |
| Off | Bekko 17M | 20 | 17.36 | 26.776 | 169.38 | 285.18 | 733 | 19,310,431 | 95.9 | 285.7 |
| Off | MLP, pairs | 19 | 16.83 | 0.704 | 2.44 | 12.29 | 770 | 19,323,088 | 120.9 | — |
| Off | MLP, imitation | 21 | 18.19 | 0.582 | 1.98 | 11.05 | 750 | 19,325,640 | 121.7 | — |
| Off | Delegate | 20 | 17.50 | 0.656 | 2.18 | 13.71 | 767 | 19,374,563 | 121.0 | — |

With rules enabled, the imitation model ran the 150 walks **35.8× faster** than Bekko. It changed nine answer sets. Only question 9 lost an exact answer. For Air China the controller found the headquarters relation and retained China instead of Beijing. It could use stronger signals about individual endpoints. Disabling the existing English question rules changed the comparison. Imitation gained question 122 (Lincoln's spouse), lost no exact matches and changed 17 answer sets. Four questions improved in F1, one got worse. A one-question swing is weak evidence about generalization.

The always-delegate control uses the same zipper and hands every menu back to the planner, which can still inspect the neighborhood. Imitation adds one exact match over that control in both settings (question 143, Berlin's area code). The pairwise model never used a completed review with rules enabled. Imitation used seven, compared with twelve for Bekko. Most of the speedup comes from removing the external decision calls. The comparison includes all costs of the local Bekko adapter, including serialization and transport. The new network still reads slightly more RDF data than Bekko. It has no separate worker and the Rust process itself uses more memory.

Client and worker numbers are the mean of separately measured process peak RSS values. On macOS we used `/usr/bin/time -l` for the Rust process and Node's `process.resourceUsage().maxRSS` for the worker. These peaks can happen at different times. We did not measure the RustFS process or system cache here. The [RustFS 1.1.0](https://github.com/rustfs/rustfs/releases/tag/1.1.0) server ran on loopback on the same Apple Silicon host. It received 152 objects (18,914,844 bytes) in a fresh temporary store. Cleanup verified zero remaining objects. Both passes used the same server and a fresh client per arm with a 64 MiB cache shared across questions. No cold server reset was attempted.

### Local disk

The disk runs had identical answer sets and range counts. We repeated both orders again after seeing a large spread for imitation with rules. We kept all four observations (1.634, 0.463, 0.472, 0.421 s). In the first, 1.048 s fell inside the decision timer. The cause is unknown. With four runs this is a descriptive comparison only.

| English rules | Controller | Exact | Macro F1 | Total s | Range s | p50 ms | p95 ms | Reads | Read bytes | Client MiB | Worker MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| On | Bekko 17M | 25 | 21.03 | 24.163 | 18.953–33.144 | 135.71 | 433.87 | 846 | 19,448,188 | 110.1 | 321.6 |
| On | MLP, pairs | 23 | 20.03 | 0.451 | 0.418–0.528 | 2.53 | 6.30 | 849 | 19,460,500 | 119.4 | — |
| On | MLP, imitation | 24 | 20.37 | 0.748 | 0.421–1.634 | 4.54 | 9.98 | 859 | 19,468,905 | 120.3 | — |
| On | Delegate | 23 | 20.03 | 0.426 | 0.396–0.445 | 2.35 | 6.07 | 856 | 19,437,885 | 126.4 | — |
| Off | Bekko 17M | 20 | 17.36 | 25.085 | 20.679–27.455 | 154.89 | 288.11 | 733 | 19,310,431 | 102.9 | 292.3 |
| Off | MLP, pairs | 19 | 16.83 | 0.334 | 0.298–0.383 | 1.62 | 5.92 | 770 | 19,323,088 | 121.6 | — |
| Off | MLP, imitation | 21 | 18.19 | 0.345 | 0.289–0.460 | 1.54 | 6.28 | 750 | 19,325,640 | 122.8 | — |
| Off | Delegate | 20 | 17.50 | 0.311 | 0.290–0.338 | 1.44 | 5.53 | 767 | 19,374,563 | 119.7 | — |

## Architecture

The [transition network](src/policy/transition.rs) implements the same choice and fact interfaces used by Bekko. Each of three heads scores one offered alternative at a time with 32 scalar inputs, 24 tanh units and one output. The total is 2,451 f32 values (9,804 bytes of parameters). Versioned JSON checkpoints include the encoder identity and dimensions. The loader checks the header, matrix sizes and numeric bounds. A borrowed index resolves displayed predicate words to existing E5 vectors. Unknown or ambiguous labels have a missing-vector signal.

* The route head selects a relation and direction or an inventory to inspect.
* The action head scores the current menu, including inspect, follow, return, finish and delegation. Both menu heads use a softmax across the offered moves and delegation.
* The fact head casts independent sigmoid votes on observed statements.

Inputs include the action kind, direction, question and label token overlap, raw and centered cosine, relative scores, focus, route length, inspected items, evidence counts and remaining turns and probes. The controller reads labels from the zipper's internal English menu protocol. It has no question-specific rules, object type lookup or full trace encoder. The existing English rules are switched independently. With rules off, the planner also loses its language-specific early exits and ASK/COUNT inference. Tokenization, frozen retrieval and the original path scorer still run. See [the ablation](BEKKO_QUESTION_RULES.md#what-changes).

The model can choose only legal actions supplied by the zipper. Rust constructs queries and verifies facts. No new RDF fields, per-instance vectors, inference service or parser are required to use the checkpoint. This borrows the idea of scoring legal transitions from a dependency parser. UDPipe itself does not run in these arms.

## Training

The [collector](examples/public_kb/policy/transition.rs) reuses [executed training walks](BEKKO_WALKS.md#what-the-model-learned-from) on a separate graph with privileged starting entities. Of 408 QALD-9 training questions, 346 supplied walks. We split by normalized root into 268 training and 78 validation questions. The collector checks IDs, text, root assignment, the pinned training file and disjointness from normalized evaluation questions. The split evaluates the new heads only. The frozen path model may have seen validation records, and RDF facts may overlap between graphs.

* Route labels come from the first relation in 199 training and 64 validation questions with usable paths. The original logs predate direct routing. Synthetic menus compare the target with the reverse direction and up to six distractors. Another menu masks the target and asks for the side to inspect.
* The [pairwise fit](src/policy/transition/fit.rs) compares actions with different observed best continuation F1 at the same prefix and unchanged fact votes. It uses 925 action pairs. A fact vote gets a target only if omitting it changes the answer score. Conflicting votes are dropped. There are 516 training votes.
* After a pilot with no completed reviews, we added an exploratory imitation target. On 678 training menus, prefer the first steps of the shortest fully correct, reviewed continuations over the remaining options. This treats even untried options as alternatives to imitate less often. They may also be correct. The resulting action set has 6,479 pairs. Both fits use 16 epochs and seed 27 with a separate fact stream seeded at 28. Their route and fact weights match exactly.

Validation on synthetic route pairs yielded 1,101/1,150 correct decisions. Fact votes scored 72/116. Action preferences scored 174/226 for pairwise and 137/226 with imitation. Predicting individual preferences better did not translate into better answers. Only the training questions supplied supervision, but the design was adjusted after looking at development results.

## Reproduce

Audit the [RustFS report](evidence/zipper-transitions/rustfs.json), [disk report](evidence/zipper-transitions/disk.json), both checkpoints and the earlier control hashes without model inference.

```sh
node benches/bekko/deliberation/check-transitions.mjs \
  evidence/zipper-transitions evidence/bekko-deliberation/udpipe-small.json
```

Use absolute paths. Prepare `PREPARED` (the small snapshot and ranked anchors), `PAYLOAD` (path model, vec and grading inputs) and `RUNTIME` (local Bekko 17M) from [the walk benchmark](BEKKO_DELIBERATION.md#reproduce). Use Node, a local RustFS binary in `RUSTFS_BIN` and OpenSSL 3 on PATH for the temporary TLS server. The trained [pairwise](evidence/zipper-transitions/pairwise.json) and [imitation](evidence/zipper-transitions/imitation.json) checkpoints can also be used directly with `policy-replay --arm rank --choice-only --transition-model PATH` and the ranked walk settings in [the driver](benches/bekko/deliberation/run.mjs). A native walk uses no Bekko or Node runtime.

To refit, use the [training preparation](BEKKO_WALKS.md#reproduce) through `trace-rollouts`. Point `TRAIN` to the QALD-9 training file and `work` to the new training directory with `trials.jsonl`. The collector and grader expect local files. Use fresh run names and output paths.

```bash
set -eu
export CARGO_TARGET_DIR="$PWD/target"
cargo build --locked --release --example public_kb
cargo build --locked --release --manifest-path benches/native/Cargo.toml --bin bench-run
export PUBLIC_KB_BIN="$CARGO_TARGET_DIR/release/examples/public_kb"
out=$(mktemp -d "$CARGO_TARGET_DIR/transition.XXXXXXXX")
export S3GRAPH_TRANSITION="$out/pairwise.json"
export S3GRAPH_IMITATION="$out/imitation.json"
fit=("$PUBLIC_KB_BIN" "$work" transition-fit "$TRAIN" "$work/trials.jsonl"
     "$PAYLOAD/model.json" "$PAYLOAD/vec")
"${fit[@]}" "$S3GRAPH_TRANSITION" > "$out/pair-fit.json"
"${fit[@]}" "$S3GRAPH_IMITATION" --demonstrations > "$out/imitate-fit.json"

"$CARGO_TARGET_DIR/release/bench-run" transitions "$PREPARED" "$PAYLOAD" \
  "$RUNTIME" "$S3GRAPH_TRANSITION" trial --rustfs "$RUSTFS_BIN" --public-kb "$PUBLIC_KB_BIN"
scripts=benches/bekko/deliberation
node "$scripts/transitions.mjs" "$PREPARED/trial-forward" "$PREPARED/trial-reverse" \
  "$out/pair-fit.json" "$out/imitate-fit.json" > "$out/rustfs.json"

for pass in one two; do
  S3GRAPH_REVERSE=0 node "$scripts/run.mjs" "$PREPARED" "$PAYLOAD" "$RUNTIME" \
    "$pass-forward" small disk --transitions
  S3GRAPH_REVERSE=1 node "$scripts/run.mjs" "$PREPARED" "$PAYLOAD" "$RUNTIME" \
    "$pass-reverse" small disk --transitions
done
node "$scripts/transitions.mjs" "$PREPARED/one-forward" "$PREPARED/one-reverse" \
  "$out/pair-fit.json" "$out/imitate-fit.json" "$PREPARED/two-forward" \
  "$PREPARED/two-reverse" > "$out/disk.json"
node "$scripts/check-transitions.mjs" "$out"
```

The [grader](benches/bekko/deliberation/transitions.mjs) checks input hashes, options, checkpoint IDs, ordered questions, budget stops and grades. It requires identical answer-set, query or candidate-query, and navigation hashes, stop reasons, review usage, reads and byte counts between repetitions. The cross-check additionally compares the two backends and verifies that only the action weights differ. All 1,200 arm-question pairs agreed across backends. Both Bekko controls reproduced all 300 answer and query hashes from the corresponding earlier runs without UDPipe.
