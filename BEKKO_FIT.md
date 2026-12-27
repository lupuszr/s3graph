# Training Bekko 17M for the RDF zipper

The [follow-up with executed walks](BEKKO_WALKS.md) measures how the same heads behave when training rewards come from verified answer sets.

The unmodified 17M checkpoint gave the best answers in this comparison. Training both output layers reduced median time by 9.2% and lost four exact answers. The experiment leaves the default weights and the Rust planner unchanged.

## Live results

All four variants used the same [plain tool loop](BEKKO.md#experiment), 64 probes and up to four action choices per question. Every run scored all 150 English QALD-9 questions against the same 51,551-triple DBpedia slice with 1,459 prepared anchors, frozen E5 vectors and a fixed ranker. This is a repeatedly used development benchmark. Its scope excludes encoding new questions, fetching new anchors and searching the entire DBpedia index.

| Trained weights | Exact / 150 | Macro F1 × 100 | Total s | P95 ms | Model calls | GETs | Client / model / RustFS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| None | 25 | 21.48 | 13.011 | 152.8 | 568 | 945 | 101.8 / 293.9 / 123.5 |
| Choice only | 24 | 20.81 | 12.107 | 141.8 | 519 | 946 | 98.2 / 283.8 / 123.9 |
| Noul only | 23 | 20.59 | 12.659 | 144.9 | 561 | 945 | 118.0 / 302.8 / 120.4 |
| Both | 21 | 19.70 | 11.813 | 140.3 | 490 | 946 | 97.8 / 301.6 / 119.9 |

Each row shows medians of three live runs in varied order on the same Mac with a private HTTPS RustFS 1.1.0 server. A fresh client and CPU model process started each run. Total time sums the 150 question timers including local model calls. Opening the catalog added one GET and 45,375 bytes per run. Model startup and warmup are excluded. Question reads transferred 20,175,755 bytes for the original and Noul runs and 20,183,625 bytes for Choice and both. Client RSS is the process peak. Model and storage RSS are sampled peaks at roughly 230 ms intervals. They may peak at different times. The small timing sample has overlapping ranges.

Every repetition for a given variant reproduced its answers, verified queries and decisions. Disk replay reproduced all 600 answer sets and action histories. The original run also reproduced the earlier [17M plain decision log](evidence/bekko/17-plain.jsonl) byte for byte after removing timings and request bodies.

## What changed

Of 146 questions that reached the action model, 100 changed their first move with both heads trained. The controller issued 118 deferrals instead of 51 and followed 48 edges instead of 90. It used a reviewed answer on 28 questions instead of 13. Twelve final answer sets changed. Four lost F1, eight tied and none improved. The number of storage requests hardly moved.

* Berlin's telephone code became its area in square kilometres. Both models saw the correct relation at the outset.
* An answer about Elon Musk's claim to fame became his net worth.
* The Air China answer added a district alongside Beijing.
* The Intel answer kept Gordon Moore and dropped Robert Noyce.

Choice alone fixed the Batman question but hurt the Berlin and Yenisei answers. The simulated tasks favor deciding on a single reviewed value. They do not establish that a review preserves all valid bindings. A future experiment should use real training-set neighborhoods with confusing sibling predicates and reward complete answer sets. The current experiment cannot establish the effect of training the encoder.

## Training

The [example builder](benches/bekko/fit/examples.mjs) reads the public QALD-9 training split. It filters by normalized English text against the 150 evaluation questions before using any labels. Nine overlaps and three duplicate texts were removed. A strict single-triple SELECT recognizer skipped 280 other entries. The remaining 116 split by normalized focus name into 92 training and 24 validation questions. The validation questions supplied no training distractors. The split does not guarantee disjoint predicates or paraphrases.

Each question yields four simulated choices and two binary votes. The positive edge uses the first answer binding and the direction from the training query. Alternative predicates, reverse edges, labels and review histories are synthetic. The 368 action and 184 binary training decisions contain no evaluation traces. Validation used the same generator on the other 24 questions. Choice improved from 18/96 to 66/96 and Noul from 29/48 to 32/48 on these simulated decisions. The end-to-end results above show why this validation metric alone is insufficient.

The [trainer](benches/bekko/fit/fit.mjs) uses the pinned [Bekko 17M](https://huggingface.co/hotchpotch/bekko-system-one-v0-17m) ONNX encoder on four CPU threads. It exposes the shared input to the native Choice and Noul layers and checks the original logits to within 0.0001. Each task fits 256 FP32 weights with listwise softmax cross-entropy. The shared per-task bias cancels in softmax. The encoder, biases and Score layer stay frozen. Both means applying the two independently trained heads in one checkpoint.

Full-batch Adam used learning rate 0.002, 120 steps and squared-distance penalties to the initial weights of 0.1, 1 and 10. Minimum validation cross-entropy selected step 120 for Choice and 95 for Noul, both at 0.1. A second fit in a clean dependency directory reproduced the same 512 weights byte for byte. Fitting, feature extraction and checkpoint verification took 16.9 s with 493 MiB peak RSS on the first run. The exported ONNX files retain the base model size of 29,023,607 bytes. The stored [weights](evidence/bekko-fit/heads.json) need only 10,947 bytes with JSON and hashes.

## Reproduce

Prepare an absolute directory `D` as in the [original run](BEKKO.md#run-locally). From the repository root, replay all four recorded policies with no model installation.

```bash
cargo build --locked --release --example public_kb
bash benches/bekko/fit/replay.sh "$D" replay-fit
```

For local training use Node.js 24 and a new output directory. The loader pins both dataset hashes. Only the text list from the evaluation split is needed for exclusion.

```bash
runtime="$PWD/target/bekko-fit"
fit=benches/bekko/fit
bash benches/bekko/setup.sh "$runtime" 17
npm ci --prefix "$fit" --ignore-scripts --no-audit --no-fund
node --test "$fit/fit.test.mjs"
curl -fsSL https://raw.githubusercontent.com/ag-sc/QALD/master/9/data/qald-9-train-multilingual.json -o "$runtime/train.json"
node "$fit/fit.mjs" "$runtime" "$runtime/train.json" "$D/english.json" "$runtime/learned"
```

To serve a checkpoint choose `choice`, `noul` or `both`. Use `evidence/bekko-fit/heads.json` for the recorded weights or `$runtime/learned/heads.json` for a fresh fit. For the original checkpoint omit the final digest argument to the server.

```bash
digest=$(node "$fit/export.mjs" "$runtime/17" evidence/bekko-fit/heads.json both)
node "$runtime/serve.mjs" "$runtime" "$runtime/17" 18171 "$digest"
```

The protocol ID identifies the model family. The adapter checks the base SHA-256, checks the derivative against the requested digest and prints the selected digest at startup. In a second shell use a new output name for every run. Add `--rustfs` to policy-replay for the [isolated RustFS setup](ANSWER_COST.md#reproduce).

```bash
bin="$PWD/target/release/examples/public_kb"
out=fit-both
"$bin" "$D" policy-replay "$PWD/evidence/policy/model.json" vec "$out" \
  --arm rank --max-probes 64 --predicates --choice-only \
  --explore backtrack --on-defer inspect --tools plain --bekko-17m 127.0.0.1:18171
"$bin" "$D" grade-live qald-test.json "$out/rows.jsonl" "$out/graded"
```

See [training splits and metrics](evidence/bekko-fit/training.json), [input hashes and medians](evidence/bekko-fit/summary.json), [all 12 live runs](evidence/bekko-fit/runs.json), [paired differences](evidence/bekko-fit/paired.json) and [per-question timing, I/O and answer fingerprints](evidence/bekko-fit/questions.csv.gz).
