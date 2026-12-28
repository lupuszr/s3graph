# Train two independent RDF cursor policies

The portable archive contains frozen multilingual E5 observations from a training graph, measured action outcomes and an offline PyTorch trainer. It does not require the RDF store, an E5 server or a copy of s3graph. No trained weights are included. Python is only used offline. Rust runs the exported models directly.

## V100 preflight

On the Linux GPU host, verify the companion checksum, extract the bundle and create a clean environment. The proposed environment uses the [official PyTorch 2.7.1 CUDA 11.8 wheel instructions](https://pytorch.org/get-started/previous-versions/). The CUDA smoke test on the actual host is required to confirm driver and device compatibility.

```bash
sha256sum -c s3graph-attention.tar.gz.sha256
tar -xzf s3graph-attention.tar.gz
cd s3graph-attention
nvidia-smi
python3.11 -m venv .venv
source .venv/bin/activate
python -m pip install numpy==2.0.2
python -m pip install torch==2.7.1 --index-url https://download.pytorch.org/whl/cu118
python train.py inspect --data data
python -m unittest -v test_attention
python train.py smoke --data data --device cuda --out smoke
```

Choose a fresh output directory for smoke tests. The command checks both networks on real observations using a mixed precision forward and backward pass, then validates padding invariance in float32. Its two randomly initialized exports are only for numerical parity. The unit tests disable optimizer updates and check the checkpoint round trip using synthetic data. A CPU smoke test uses `--device cpu`. The default CUDA path fails if the device is unavailable.

## Start training explicitly

```bash
python train.py train --data data --out run-v100 --action both --device cuda \
  --epochs 10 --batch 64 --lr 0.0001 --seed 27
```

The two networks run sequentially with separate optimizers and initializations. Use `--action follow` or `--action verify` for a single policy. Add `--resume` to continue from the last completed epoch. Keep the data, settings and PyTorch version fixed. The epoch count is the desired total. A new batch size requires a fresh run. Only load your own training checkpoints.

Each action directory contains the latest training state in `last.pt`, per-epoch JSON lines in `metrics.jsonl` and, on completion, the best frozen policy in `best.s3att`. Keep both metrics files. Copy only the desired frozen policies to the inference host. The model uses AdamW, gradient clipping at 1.0 and FP16 autocasting with dynamic loss scaling on CUDA. Validation runs in float32.

## What the model sees

Each policy has 2,400,385 parameters. A linear projection maps 816 features to 256 channels. An independent 128-dimensional tanh recurrent state summarizes prior steps and conditions the question. Four pre-normalized Transformer blocks use eight attention heads and a 512-wide feed-forward layer. A normalized scalar head predicts the gain of each eligible action over delegating to the existing scheduler. No parameter is shared across the two networks.

A real decision includes up to 11 past events, the question, focus, at most eight observed edges, four edges of the leading verified path, four previous answer terms and the current legal menu. Each delegation records the observed focus and a delegation marker. It is not a complete transcript of internal planner work. The first 768 values are a frozen centered E5 question or a normalized sum of available predicate, endpoint-class and endpoint-name vectors. Missing components are flagged. An unknown name or a literal can have no semantic vector. The other 48 fields encode action features, role, direction, position, consumed budget and availability. No extra graph fetch or embedding request is triggered to fill gaps.

The networks can only choose a legal Follow or Verify. Verify means asking the existing executor to check a candidate. Other choices stay with the planner. The driver compares each predicted gain, clipped to [-2, 2], against that network's validation threshold. It takes the highest strictly positive excess, otherwise it delegates. Exact ties prefer Verify and then menu order. A margin of 2 disables the action. Default replay remains unchanged.

## Training data and limits

The initial export came from the 62,024-triple training graph. It contains 268 original and 522 generated two-hop questions, 17,629 walks, 4,516 menus, 765 of them following a forced descent, and 16,073 paired action outcomes. The exporter replays the same prefix, forces one legal action and lets the scheduler finish. It compares every menu and all observation values through that decision. It samples the first, middle and last states, the first two with a Follow and one eligible state after the first forced Follow when available.

The training target is the difference from delegation in terminal reward. Reward equals answer-set F1 on a 0–1 scale minus 0.03 times the fraction of the 64-probe budget spent and 0.02 times the fraction of 128 local reads spent, each fraction capped at one. Local reads are a proxy for I/O cost. The loss combines squared error with a soft ranking objective that includes delegation at zero. Original and synthetic states each receive half the total weight when both are present.

The original 78 calibration questions and all QALD-9 evaluation labels are excluded. The independent inner split uses bytes 4 through 7 of the normalized root SHA-256 as a little-endian integer modulo five, reserving remainder zero. There are 191 fitting roots and 45 validation roots. This split controls root overlap within the export. It cannot exclude shared neighbors or overlap with upstream frozen components. Some menus offer both actions.

| Action | Fit states | Fit outcomes | States with an F1 improvement | Validation states | Validation outcomes |
| --- | ---: | ---: | ---: | ---: | ---: |
| Follow | 1,546 | 2,228 | 78 | 405 | 601 |
| Verify | 3,524 | 10,498 | 834 | 916 | 2,746 |

Only 78 fitting menus contain an F1-improving Follow. The small number of independent roots and the rarity of positive moves make overfitting a serious risk. Validation selects the highest weighted one-step gain over a fixed grid of thresholds including full delegation. The metrics report F1 delta and savings in reward units separately. These are counterfactual one-decision estimates. After training, measure complete walks with the same budgets for the planner alone, each model alone and both together. Keep the same final answer evaluator in all four arms. Report exact sets, macro F1, recall, p90, GETs, transferred bytes and RSS. The repeatedly inspected QALD set is a development benchmark.

## Rebuild from the s3graph checkout

Follow the frozen input setup in `ZIPPER_HOPS.md` and use its Bash variables `fit`, `train` and `HOPS`. Supply an existing matching paths.json or the local query encoder. The export branch exits before fitting. Use a fresh directory.

```bash
"${fit[@]}" --export-attention --multi-hop-query "$HOPS/fit/paths.json" "${train[@]}" "$HOPS/scenes"
python3 benches/bekko/attention/pack.py --data "$HOPS/scenes" --out s3graph-attention.tar.gz
```

For Rust parity, point the ignored test at the absolute smoke directory. The CLI uses the existing autonomous predicate replay with the same E5 model, learned agent and neighborhood vectors as the training graph. Append the desired flags to the Judge invocation of `policy-replay` in `benches/bekko/deliberation/recall.sh`. Omit any earlier movement model.

```bash
S3GRAPH_ATTENTION_FIXTURE="$PWD/smoke" cargo test --locked --lib matches_pytorch -- --ignored --nocapture
# Optional policy-replay arguments for the joint arm
# --transformer /absolute/run-v100/follow/best.s3att --transformer /absolute/run-v100/verify/best.s3att
```

## File formats

All numeric fields are little-endian. There are no implicit alignment bytes or padded sequence slots on disk. The loader validates each shard digest and record boundary, indexes offsets and reads arrays from read-only memory maps. The batch collator copies only the current batch, pads variable-length histories on the left and masks the live sequence on the right.

* S3SCENE1 shards begin with the eight ASCII magic bytes. Each record stores the 32-byte root digest, then history length, total token count, action count and synthetic flag as four u8 fields. A menu has 1 to 16 entries of u8 opcode, f32 F1 delta and f32 reward delta. Verify is 0 and Follow is 5. All other entries are context only. The record ends in at most 48 rows of 816 f32 values, with actions last. Shards contain at most 2,048 records. The manifest includes cumulative record counts and the encoder and input identities.
* S3ATTN01 stores eight magic bytes, u8 action, u16 encoder byte count, f32 margin, UTF-8 encoder ID, 2,400,385 row-major f32 parameters and a 32-byte SHA-256 of all preceding bytes. Parameters follow module registration order in model.py, with each linear weight before its bias. The recurrent output projection has no bias. Rust checks format, size, digest, encoder compatibility, action and finite bounds. Use trusted sources for model provenance.
