import { readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import assert from "node:assert/strict";
import { sha } from "./examples.mjs";
import { parse, patch, base } from "./model.mjs";
const [directory, file, mode] = process.argv.slice(2);
assert(
  mode,
  "Usage: node export.mjs MODEL_DIRECTORY HEADS_JSON choice|noul|both",
);
const bytes = await readFile(resolve(directory, "model.onnx"));
const { heads } = parse(bytes);
const record = JSON.parse(await readFile(file, "utf8"));
assert.equal(record.base, base);
const result = patch(bytes, heads, record.trained, mode);
const digest = sha(result);
assert.equal(digest, record.hashes[mode]);
const dest = resolve(directory, digest + ".onnx");
try {
  await writeFile(dest, result, { flag: "wx" });
} catch (e) {
  if (e.code !== "EEXIST") throw e;
  assert.equal(sha(await readFile(dest)), digest);
}
console.log(digest);
