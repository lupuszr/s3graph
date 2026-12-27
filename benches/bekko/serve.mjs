// A loopback-only adapter for the QALD benchmark. All inference stays local.
import { createServer } from "node:http";
import { resolve } from "node:path";
import { readFile } from "node:fs/promises";
import { createHash } from "node:crypto";
import { pathToFileURL } from "node:url";
import { strict as assert } from "node:assert";

const [runtime, directory, port = "0", checkpoint] = process.argv.slice(2);
if (!directory || !/^\d+$/.test(port)) {
  throw Error(
    "Usage: node serve.mjs BROWSER_DIRECTORY MODEL_DIRECTORY [PORT] [TUNED_SHA256]",
  );
}
const base = pathToFileURL(resolve(runtime, "src") + "/");
const { loadModel } = await import(new URL("node.js", base));
const { renderDecision } = await import(new URL("decision.js", base));
const { predict } = await import(new URL("core.js", base));
const sha = {
  17: "1a27d9ce0f44ddb8e3247aec245e3c05e2425996d5ff0def114a093c58c464de",
  68: "3b121d68a67f9678a1272a08f24dd2ccffb276f92f39a3f77953b30290cbc3e1",
};
const manifest = JSON.parse(
  await readFile(resolve(directory, "manifest.json"), "utf8"),
);
const size = Object.keys(sha).find((n) => sha[n] === manifest.model_sha256);
assert(size && manifest.model_file === "model.onnx");
const id = "bekko-v0:" + size + "m";
async function verify(name, hash) {
  const { createReadStream } = await import("node:fs");
  const h = createHash("sha256");
  for await (const chunk of createReadStream(resolve(directory, name)))
    h.update(chunk);
  assert.equal(h.digest("hex"), hash);
}
await verify("model.onnx", sha[size]);
await verify(
  "tokenizer.json",
  "dd8374bb8bd74c2112989a24697e0ba494c6258ed758c0701a62957e67d38cea",
);
let modelFile = manifest.model_file;
if (checkpoint !== undefined) {
  assert(size === "17" && /^[0-9a-f]{64}$/.test(checkpoint));
  modelFile = checkpoint + ".onnx";
  await verify(modelFile, checkpoint);
}
const started = performance.now();
const model = await loadModel(directory, { modelFile });
const loaded = performance.now();
// Optional experiment. Only the decision model sees the dependency parse.
const syntax = process.env.S3GRAPH_UDPIPE_CONTEXT
  ? JSON.parse(await readFile(process.env.S3GRAPH_UDPIPE_CONTEXT, "utf8"))
  : null;
const annotated = new Set();
let annotatedCalls = 0, maxPrefixTokens = 0;
const observed = syntax ? {
  ...model,
  session: {
    run(feeds) {
      const length = feeds.prefix_ids.dims[1];
      maxPrefixTokens = Math.max(maxPrefixTokens, length);
      assert(length < manifest.query_length, "possible prefix truncation");
      return model.session.run(feeds);
    },
  },
} : model;
const binary = [
  { id: "true", description: "Yes" },
  { id: "false", description: "No" },
];
let calls = 0,
  decisions = 0,
  onnxMs = 0;
async function answer(body, warmup = false) {
  assert.equal(body.model, id);
  let state = body.state;
  if (syntax && !warmup) {
    const question = typeof state === "string" ? state : state.question;
    const dependencies = syntax.rows[question]?.syntax;
    assert(typeof dependencies === "string" && dependencies.length > 0, "no parse for this question");
    state = typeof state === "string" ? {question, dependencies} : {...state, dependencies};
    annotated.add(question);
    annotatedCalls++;
  }
  const entries = Object.entries(body.questions);
  assert(entries.length > 0 && entries.length <= 16);
  const answers = Object.create(null);
  for (const [key, question] of entries) {
    const task = question.type;
    let criteria;
    switch (task) {
      case "noul":
        criteria = binary;
        break;
      case "choice":
        criteria = Object.entries(question.criteria).map(
          ([id, description]) => ({ id, description }),
        );
        break;
      case "score":
        criteria = question.criteria.map((description, value) => ({
          id: String(value),
          value,
          description,
        }));
        break;
      default:
        throw Error("Unsupported decision type");
    }
    const request = renderDecision({
      task,
      instruction: question.instructions,
      state,
      criteria,
    });
    const out = await predict(request, observed, {
      onInferenceTime: (ms) => {
        onnxMs += ms;
      },
    });
    if (task === "choice")
      answers[key] = { type: task, probabilities: out.probabilities };
    else if (task === "score") answers[key] = { type: task, score: out.score };
    else answers[key] = { type: task, noul: out.probability_yes };
    decisions++;
  }
  calls++;
  return { model: id, answers };
}
// Exercise the two benchmark heads with no benchmark inputs before starting the timer.
const warm = await answer({
  model: id,
  state: { topic: "weather" },
  questions: {
    binary: { type: "noul", instructions: "Is the topic weather?" },
    pick: {
      type: "choice",
      instructions: "Choose a topic.",
      criteria: { a: "weather", b: "transport" },
    },
  },
}, true);
assert(Number.isFinite(warm.answers.binary.noul));
assert(
  Math.abs(
    Object.values(warm.answers.pick.probabilities).reduce((x, y) => x + y, 0) -
      1,
  ) < 1e-6,
);
calls = decisions = onnxMs = 0;
const server = createServer(async (req, res) => {
  if (req.method !== "POST" || req.url !== "/v1/systemone") {
    res.writeHead(404).end();
    return;
  }
  try {
    let data = "";
    req.setEncoding("utf8");
    for await (const chunk of req) {
      data += chunk;
      assert(data.length <= 65536);
    }
    const response = await answer(JSON.parse(data));
    res
      .writeHead(200, { "content-type": "application/json" })
      .end(JSON.stringify(response));
  } catch (err) {
    console.error(err.name);
    res.writeHead(400).end("Invalid request or model failure");
  }
});
server.listen(Number(port), "127.0.0.1", () => {
  console.log(
    JSON.stringify({
      model: id,
      port: server.address().port,
      checkpoint: checkpoint ?? sha[size],
      loadMs: loaded - started,
    }),
  );
});
for (const signal of ["SIGINT", "SIGTERM"]) {
  process.once(signal, () =>
    server.close(async () => {
      console.log(
        JSON.stringify({
          model: id,
          calls,
          decisions,
          onnxMs,
          ...(syntax ? {udpipe: {...syntax.summary, annotatedCalls, annotatedQuestions: annotated.size,
            maxPrefixTokens, limit: manifest.query_length}} : {}),
          usage: process.resourceUsage(),
        }),
      );
      await model.release();
    }),
  );
}
