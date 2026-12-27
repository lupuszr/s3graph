import { readFile, writeFile, mkdir } from "node:fs/promises";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";
import { sha, split, examples } from "./examples.mjs";
import { parse, expose, patch, base, size, tasks } from "./model.mjs";
import { parseWalks, matchOrders } from "./walks.mjs";
import { learn, dot } from "./learn.mjs";
const [runtime, trainPath, heldOut, out, mode] = process.argv.slice(2);
assert(
  out && (mode === undefined || mode === "--walks" || mode === "--matched"),
  "Usage: node fit.mjs RUNTIME TRAIN_OR_TRACES ENGLISH_QUESTIONS NEW_DIRECTORY [--walks|--matched]",
);
const start = performance.now();
const train = await readFile(trainPath),
  exclude = await readFile(heldOut);
if (!mode)
  assert.equal(
    sha(train),
    "1f85913e6d62a0a55d52b6b70ccb3e828aeaa5e79cd888d270d2a251417bdb9c",
  );
assert.equal(
  sha(exclude),
  "423fb92d055c2e6c166e6d2f5943fbe3b3f5d80fd220ea72ea9d1da6349a5f1a",
);
const { training, validation, stats } = mode
  ? parseWalks(train, JSON.parse(exclude))
  : split(JSON.parse(train).questions, JSON.parse(exclude));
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
const rows = [],
  checks = [];
let maxError = 0;
for (const q of [...training, ...validation]) {
  for (const example of q.samples ?? examples(q, training)) {
    const { task, y } = example;
    const request = renderDecision(example);
    const tokens = tokenize(request, rt.tokenizer, rt.manifest);
    const feeds = feedsFor(tokens, rt.ort, rt.manifest);
    const r = await session.run(feeds),
      values = r[feature.name];
    assert.deepEqual(values.dims, [example.criteria.length, size]);
    const vectors = example.criteria.map((_, j) =>
      values.data.slice(j * size, (j + 1) * size),
    );
    const offset = tasks.indexOf(task);
    const { weight, bias } = heads[task];
    for (const [j, x] of vectors.entries())
      maxError = Math.max(
        maxError,
        Math.abs(dot(x, weight) + bias - r.logits.data[3 * j + offset]),
      );
    if (rows.length < 6) checks.push({ feeds, vectors });
    if (example.pairs) {
      for (const [win, lose] of example.pairs)
        rows.push({
          task,
          y: 0,
          vectors: [vectors[win], vectors[lose]],
          pair: [win, lose].map(
            (i) => example.criteria[i].description.split(" ")[0],
          ),
          valid: q.valid,
        });
    } else rows.push({ task, y, vectors, valid: q.valid });
  }
}
await session.release();
assert(maxError < 0.0001);
const extracted = performance.now();
const trained = {},
  metrics = {},
  hashes = {};
for (const task of tasks) {
  const data = rows.filter((r) => r.task === task);
  assert(
    data.some((r) => r.valid) && data.some((r) => !r.valid),
    "empty training or validation task",
  );
  if (mode === "--matched" && task === "choice")
    stats.matching = matchOrders(data.filter((r) => !r.valid));
  const { weights, ...result } = learn(
    heads[task].weight,
    data.filter((r) => !r.valid),
    data.filter((r) => r.valid),
  );
  trained[task] = weights;
  metrics[task] = result;
}
const learned = performance.now();
for (const mode of [...tasks, "both"]) {
  const b = patch(bytes, heads, trained, mode);
  hashes[mode] = sha(b);
  const changed = await rt.ort.InferenceSession.create(b, options);
  for (const { feeds, vectors } of checks) {
    const original = (await rt.session.run(feeds)).logits.data;
    const logits = (await changed.run(feeds)).logits.data;
    for (let j = 0; j < vectors.length; j++) {
      assert.equal(original[3 * j + 2], logits[3 * j + 2]);
      for (const [i, task] of tasks.entries()) {
        const index = 3 * j + i;
        if (mode === task || mode === "both")
          assert(
            Math.abs(
              dot(vectors[j], trained[task]) + heads[task].bias - logits[index],
            ) < 0.0001,
          );
        else assert.equal(original[index], logits[index]);
      }
    }
  }
  await changed.release();
}
await rt.release();
await mkdir(out);
const summary = {
  supervision: mode ? "real-walks" : "simulated",
  base,
  hashes,
  training_sha256: sha(train),
  excluded_text_file_sha256: sha(exclude),
  split: stats,
  metrics,
  maxError,
  extract_ms: extracted - start,
  learn_ms: learned - extracted,
  total_ms: performance.now() - start,
  peak_rss_kib: process.resourceUsage().maxRSS,
};
await writeFile(
  resolve(out, "heads.json"),
  JSON.stringify({ base, hashes, trained }) + "\n",
);
await writeFile(
  resolve(out, "training.json"),
  JSON.stringify(summary, null, 2) + "\n",
);
console.log(metrics, hashes);
