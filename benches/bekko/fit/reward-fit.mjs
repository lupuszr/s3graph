// Fit four choice heads from exactly the same model-driven interventions.
// The encoder, binary voter and runtime stay frozen throughout the experiment.
import assert from "node:assert/strict";
import { createReadStream } from "node:fs";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createHash } from "node:crypto";
import { createInterface } from "node:readline";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { sha } from "./examples.mjs";
import { base, parse, patch, expose, size } from "./model.mjs";
import { dot, learn } from "./learn.mjs";
import { arms, comparisons, guards, prices } from "./rewards.mjs";

const [runtime, path, heldOut, previous, out] = process.argv.slice(2);
assert(
  out,
  "Usage: node reward-fit.mjs RUNTIME POLICY_JSONL ENGLISH_JSON PREVIOUS_TRAINING_JSON NEW_DIR",
);
const started = performance.now();
const exclude = await readFile(heldOut);
const prior = JSON.parse(await readFile(previous));
assert.equal(prior.base, base);
assert.equal(
  sha(exclude),
  "423fb92d055c2e6c166e6d2f5943fbe3b3f5d80fd220ea72ea9d1da6349a5f1a",
);
const check = guards(JSON.parse(exclude), prior.split);
const bytes = await readFile(resolve(runtime, "17/model.onnx"));
const { model, heads } = parse(bytes);
const source = pathToFileURL(resolve(runtime, "src") + "/");
const { loadModel } = await import(new URL("node.js", source));
const { renderDecision } = await import(new URL("decision.js", source));
const { feedsFor, tokenize } = await import(new URL("core.js", source));
const rt = await loadModel(resolve(runtime, "17"));
assert.deepEqual(rt.manifest.tasks, ["choice", "noul", "score"]);
const feature = expose(model);
const options = { executionProviders: ["cpu"], intraOpNumThreads: 4 };
const session = await rt.ort.InferenceSession.create(feature.bytes, options);
const checks = [],
  rows = [];
let maxError = 0;
const trainHash = createHash("sha256");
const stats = {
  questions: 0,
  walks: 0,
  menus: 0,
  withFinish: 0,
  extracted: 0,
  references: 0,
  withBetter: 0,
  withLoss: 0,
};
const input = path === "-" ? process.stdin : createReadStream(path);
input.on("data", (chunk) => trainHash.update(chunk));
const lines = createInterface({ input, crlfDelay: Infinity });
for await (const line of lines) {
  const q = JSON.parse(line);
  check.add(q);
  stats.questions++;
  stats.walks += q.runs.length;
  stats.references += Number(q.runs[0].exact);
  stats.withBetter += Number(q.runs.some((run) => run.f1 > q.runs[0].f1));
  stats.withLoss += Number(q.runs.some((run) => run.f1 < q.runs[0].f1));
  for (const menu of q.menus) {
    stats.menus++;
    stats.withFinish += Number(
      menu.input.paths.some((x) => x.startsWith("Finish via ")),
    );
    const { example, pairs } = comparisons(menu, q.runs);
    if (!pairs.length) continue;
    const { criteria } = example;
    const feeds = feedsFor(
      tokenize(renderDecision(example), rt.tokenizer, rt.manifest),
      rt.ort,
      rt.manifest,
    );
    const outputs = await session.run(feeds);
    const v = outputs[feature.name];
    assert.deepEqual(v.dims, [criteria.length, size]);
    const vectors = criteria.map((_, i) =>
      v.data.slice(i * size, (i + 1) * size),
    );
    for (const [i, vec] of vectors.entries()) {
      const logit = dot(vec, heads.choice.weight) + heads.choice.bias;
      maxError = Math.max(
        maxError,
        Math.abs(logit - outputs.logits.data[i * 3]),
      );
    }
    if (checks.length < 6) checks.push({ feeds, vectors });
    stats.extracted++;
    for (const { indices, deltas } of pairs) {
      rows.push({
        id: q.id,
        valid: q.valid,
        vectors: indices.map((i) => vectors[i]),
        finish: indices.map((i) =>
          criteria[i].description.startsWith("Finish via "),
        ),
        deltas,
      });
    }
  }
  if (stats.questions % 25 === 0)
    console.log(stats.questions, stats.extracted, rows.length);
}
check.finish();
await session.release();
assert(maxError < 0.0001);
const extracted = performance.now();
const report = {
  prices,
  base,
  stats,
  training_sha256: trainHash.digest("hex"),
  excluded_text_file_sha256: sha(exclude),
  train: prior.split.train,
  validation: prior.split.validation,
  maxError,
  extract_ms: extracted - started,
  arms: {},
};
await mkdir(out);
for (const [name, mode] of Object.entries(arms)) {
  const summary = { mode };
  const data = (valid) => {
    const selected = rows.filter(
      (r) => r.valid === valid && r.deltas[name] !== undefined,
    );
    assert(selected.length);
    const sum = selected.reduce((s, r) => s + Math.abs(r.deltas[name]), 0);
    const part = selected.map((r) => {
      const d = r.deltas[name],
        y = Number(d < 0);
      return {
        y,
        vectors: r.vectors,
        weight: (Math.abs(d) * selected.length) / sum,
      };
    });
    summary[valid ? "validation" : "train"] = {
      questions: new Set(selected.map((r) => r.id)).size,
      pairs: selected.length,
      total_weight: sum,
      prefer_finish: selected.filter(
        (r) => r.finish[Number(r.deltas[name] < 0)],
      ).length,
      reject_finish: selected.filter(
        (r) => r.finish[Number(r.deltas[name] > 0)],
      ).length,
      changes_from_best: selected.filter(
        (r) => Math.sign(r.deltas[name]) !== Math.sign(r.deltas.best ?? 0),
      ).length,
    };
    return part;
  };
  const start = performance.now();
  const { weights, original, fitted } = learn(
    heads.choice.weight,
    data(false),
    data(true),
  );
  const trained = { choice: weights };
  const checkpoint = patch(bytes, heads, trained, "choice");
  const hashes = { choice: sha(checkpoint) };
  const changed = await rt.ort.InferenceSession.create(checkpoint, options);
  for (const { feeds, vectors } of checks) {
    const before = (await rt.session.run(feeds)).logits.data;
    const after = (await changed.run(feeds)).logits.data;
    for (const [j, v] of vectors.entries()) {
      assert.equal(before[3 * j + 1], after[3 * j + 1]);
      assert.equal(before[3 * j + 2], after[3 * j + 2]);
      assert(
        Math.abs(dot(v, weights) + heads.choice.bias - after[3 * j]) < 0.0001,
      );
    }
  }
  await changed.release();
  report.arms[name] = {
    ...summary,
    original,
    fitted,
    hashes,
    fit_and_verify_ms: performance.now() - start,
  };
  await writeFile(
    resolve(out, name + ".json"),
    JSON.stringify({ base, hashes, trained }) + "\n",
  );
  console.log(name, summary.train, summary.validation, hashes);
}
await rt.release();
report.elapsed_ms = performance.now() - started;
report.peak_rss_kib = process.resourceUsage().maxRSS;
await writeFile(
  resolve(out, "training.json"),
  JSON.stringify(report, null, 2) + "\n",
);
