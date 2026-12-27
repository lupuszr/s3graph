# Smaller decision models for the RDF zipper

The [17M fine-tuning experiment](BEKKO_FIT.md) compares the original checkpoint with three trained variants on the same inputs.

This benchmark runs both public Bekko System One v0 checkpoints without training. The [Rust client](src/zipper/decision.rs) supplies the same choice and binary questions to each provider. The [benchmark adapter](benches/bekko/serve.mjs) runs the official Node CPU inference code locally. Ordinary s3graph builds, SPARQL queries and the server need neither Node nor a model.

## Experiment

The workload reuses the [Tev1 navigation benchmark](ZIPPER_TOOLS.md). Each treatment sees the same 150 English QALD-9 development questions, 1,459 frozen anchor hits, E5 vectors, learned ranking policy and DBpedia slice of 51,551 visible triples. There are 151 RDF objects and one catalog totaling 18,914,844 bytes. The measurements cover answer selection with prepared inputs. They exclude E5 inference, fresh entity retrieval and a full DBpedia scan.

The Rust zipper has 64 probes and up to four action choices per question. A choice can delegate to the planner. The first deferral may trigger one planner-selected lookahead. Each run has a fresh 64 MiB reader cache shared by its 150 questions. The 30 s question deadline includes local decision calls. Calls may contain up to 16 binary questions. The adapter evaluates each binary question independently in order with the official Noul head and Yes/No criteria. Choice candidates use one shared prefix. This preserves the question, RDF descriptions and choice set, while tokenization and tensor execution differ between providers.

| Mode | Decision policy |
|---|---|
| rank | Rust planner with the existing E5-based ranker and no external decision model. |
| inspect | Model selects exploration actions. Rust verifies candidate paths. |
| narrow | Same exploration as inspect. Filter the verified one-hop winner with independent fact scores. |
| contextual | Same final filter with recent history, relation schema and remaining budget. |
| plain | Inspect and score observed statements during the walk. Binary votes receive the question, focus and fact. |
| context | Same tools with current zipper observations also supplied to binary votes. |

Both final filters permit one additional page probe and review at most 16 facts. The in-loop modes share the existing page. The model never generates SPARQL. A selected action can lose to a different verified candidate. A review can change the result only when the winning source, plan and reviewed relation agree. See the [controller](src/zipper/agent/directions/explore/tools.rs) for completeness rules.

## Results

**Bekko 17M with in-loop review and no history in the binary vote was the strongest Bekko configuration.** It improved two answers over the ranker alone. The planner and the action chooser still had history. Adding history to the binary scorer removed both gains. The 68M checkpoint did not improve the exact count over the ranker in any mode. The best earlier Tev1 configuration retained a higher macro F1. All comparisons are exploratory on a repeatedly used development set.

The table shows the first live run of every model and mode. For the ranker alone it shows the median of three fresh RustFS runs. Model RSS is sampled during the client run.

| Model | Mode | Exact / 150 | Macro F1 × 100 | Total s | P95 ms | Client MiB | Model MiB | RustFS MiB | GETs |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Ranker only | rank | 23 | 20.48 | 0.786 | 12.9 | 115.8 | — | — | 946 |
| Bekko 17M | inspect | 23 | 20.48 | 7.509 | 94.7 | 118.9 | 299.7 | 116.3 | 939 |
| Bekko 68M | inspect | 23 | 20.38 | 31.998 | 486.6 | 90.1 | 935.1 | 113.9 | 934 |
| Tev1 0.8B | inspect | 25 | 22.26 | 62.109 | 644.3 | 67.0 | 1287.4 | 144.7 | 939 |
| Bekko 17M | narrow | 23 | 20.48 | 11.643 | 145.7 | 117.7 | 291.3 | 78.7 | 939 |
| Bekko 68M | narrow | 22 | 19.30 | 49.296 | 781.3 | 81.2 | 864.8 | 75.7 | 934 |
| Tev1 0.8B | narrow | 25 | 21.56 | 92.658 | 1118.0 | 67.8 | 1281.4 | 106.5 | 939 |
| Bekko 17M | contextual | 23 | 20.48 | 13.255 | 216.7 | 95.3 | 318.5 | 121.8 | 939 |
| Bekko 68M | contextual | 23 | 20.15 | 62.769 | 1114.3 | 81.6 | 905.6 | 117.9 | 934 |
| Tev1 0.8B | contextual | 25 | 22.43 | 100.119 | 1102.5 | 69.6 | 1276.5 | 172.0 | 939 |
| Bekko 17M | plain | 25 | 21.48 | 12.839 | 155.8 | 105.8 | 310.3 | 73.9 | 945 |
| Bekko 68M | plain | 23 | 20.48 | 85.247 | 898.4 | 75.7 | 972.9 | 86.7 | 936 |
| Tev1 0.8B | plain | 24 | 20.86 | 115.745 | 1394.7 | 84.5 | 1277.8 | 117.5 | 939 |
| Bekko 17M | context | 23 | 20.48 | 13.164 | 151.8 | 103.6 | 288.7 | 147.3 | 945 |
| Bekko 68M | context | 23 | 20.03 | 87.349 | 906.4 | 77.1 | 779.8 | 140.2 | 936 |
| Tev1 0.8B | context | 23 | 21.17 | 122.592 | 1380.6 | 78.4 | 1277.6 | 135.8 | 939 |

For 17M plain we ran two additional live passes with a freshly installed adapter, a new private RustFS bucket and a fresh process per run. All three returned identical answer sets and the same sequence of 568 requests. The totals were 12.84, 14.49 and 13.05 s. Median model RSS was 296.4 MiB. The earlier Tev1 plain run took 115.74 s with a sampled model peak of 1,277.8 MiB. Over the three Bekko passes the median sampled model CPU time was 48.5 CPU seconds, with four ONNX threads. Tev1's host CPU time omits any GPU work. The data do not establish an energy saving.

### What changed

- The 17M plain loop changed seven answer sets relative to rank. It improved F1 on two questions and reduced it on none. For Berlin's telephone code it chose areaCode (030) over area (891.7). For the headquarters of Air China it kept Beijing and rejected the country and district.
- In the full context loop, 17M chose Back on 6 of 71 offers and Discard on 9 of 125. The 68M model chose Back on 13 of 74 offers and discarded 29 times. The earlier Tev1 loop selected neither action. More use of these actions did not improve final F1. On the Yenisei question, the planner retained both countries even though 17M preferred river mouth. For Fort Knox, the 68M review rejected Kentucky.
- The same four questions received no exploration decision in the context runs. For the other 146, the first action request matched across all three models. Subsequent decisions can expose different neighborhoods. Within each checkpoint the three post-search configurations (inspect, narrow, contextual) had identical candidate queries. The two filters voted on identical ordered facts.
- Results are per question. The existing grader can give credit for a coincidentally correct count or penalize a date spelling. The earlier [Tev1 cases](ZIPPER_TOOLS.md#decisions-and-errors) illustrate both effects.

The 88 recorded passes contain 13,200 graded executions across the same 150 questions. Twelve passes ran live Bekko, 60 replayed the ten Bekko treatments three times each on disk and RustFS, ten replayed the five older Tev1 traces once per backend and six used the ranker alone. Replays reproduced candidate and emitted queries, sorted answers, vote and event fingerprints and ordered request hashes. This checks the planner and data paths. Replays do not measure live inference.

## How to read the timings

Each Bekko treatment ran once with live inference on a Mac over an isolated loopback HTTPS RustFS 1.1.0 instance. Each started a fresh model process, loaded the checkpoint and warmed up each head on a synthetic input before starting the Rust process. The run order was context, inspect, contextual, plain, narrow with alternating checkpoint order. The Tev1 figures are from the earlier [live Ollama runs](evidence/zipper-tools/runs.json). We replayed the Tev1 decisions through the current executable to check parity. Comparisons with Tev1 reflect the model, runtime and hardware execution path together. They are indicative single-run times on a shared machine.

Question time includes inference, HTTP and decision logging. The total is the sum across questions and excludes opening, writing the final rows and grading. P95 is sorted question 143 of 150. GET counts exclude one 45,375-byte catalog GET. Each temporary RustFS bucket was verified empty and removed. A local loopback request to a model is separate from a storage GET.

macOS time -l supplied client CPU and peak RSS. We sampled the serving processes separately roughly every 230 ms during the client run. The model column sums Ollama and its worker for Tev1 or measures Node with ONNX Runtime for Bekko. These are sampled peaks, excluding load time, and can miss short spikes. The individual Bekko runs also include the Node lifetime peak from process.resourceUsage, including model load. Concurrent peaks are not additive. GPU memory was not isolated. The ONNX files use INT8 token embeddings and FP32 transformer blocks and heads. File size does not predict peak RSS.

## Run locally

Prepare an absolute directory `D` following [the direction benchmark](DIRECTIONS.md#reproduce). Run from the repository root. Replaying recorded decisions needs only Rust and the prepared inputs. Use a new output directory name each time.

```bash
cargo build --locked --release --example public_kb
bash benches/bekko/replay.sh "$D" replay-bekko
```

For live inference, install Node.js 22 or newer, npm, curl and shasum. The setup script writes pinned runtime files and both checkpoints into a new directory. It downloads from npm, the [upstream runtime](https://github.com/hotchpotch/bekko-system-one/tree/02806a8f2c6d8e608538f2d84a178bb5c44d7ee2/browser) and the [17M](https://huggingface.co/hotchpotch/bekko-system-one-v0-17m) and [68M](https://huggingface.co/hotchpotch/bekko-system-one-v0-68m) repositories. Inference runs locally with four CPU threads and Node.js 24.11.1 in our measurements.

```bash
runtime="$PWD/target/bekko-runtime"
bash benches/bekko/setup.sh "$runtime"
node "$runtime/serve.mjs" "$runtime" "$runtime/17" 18171
```

In another shell run the full loop. Use the port reported at startup if you requested port zero. Stop the bridge with Ctrl-C to report its counters. For 68M use the directory ending in /68 and change the option to `--bekko-68m`. The client and adapter reject a mismatched checkpoint.

```bash
bin="$PWD/target/release/examples/public_kb"
weights="$PWD/evidence/policy/model.json"
"$bin" "$D" policy-replay "$weights" vec run-17 \
    --arm rank --max-probes 64 --predicates --choice-only \
    --explore backtrack --on-defer inspect --tools context \
    --bekko-17m 127.0.0.1:18171
"$bin" "$D" grade-live qald-test.json run-17/rows.jsonl run-17/graded
```

For other modes use the flags in [summary.json](evidence/bekko/summary.json), replacing the decision log argument and file with the live option and address. Add `--rustfs` to policy-replay or the replay script with the [private loopback setup](ANSWER_COST.md#reproduce). The raw live request logs contain RDF labels. Keep private inputs and logs local.

## Evidence

- [Inputs, versions, configurations and medians](evidence/bekko/summary.json) and [individual runs](evidence/bekko/runs.json)
- [Per-question scores, timing, I/O and fingerprints](evidence/bekko/questions.csv.gz) and [paired changes](evidence/bekko/paired.json)
- [Actions and changed answers relative to rank](evidence/bekko/impact.json) and [selected execution traces](evidence/bekko/examples.json)
- Decision files in [the evidence directory](evidence/bekko) contain the hash of each complete request and the numeric output. A missing input fails replay. Use fresh live decisions after changing a prompt, runtime or checkpoint.
