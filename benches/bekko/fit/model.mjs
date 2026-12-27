import pkg from "onnx-proto";
import assert from "node:assert/strict";
import { sha } from "./examples.mjs";
export const base =
  "1a27d9ce0f44ddb8e3247aec245e3c05e2425996d5ff0def114a093c58c464de";
export const tasks = ["choice", "noul"];
export const size = 256;
export function parse(bytes) {
  assert.equal(sha(bytes), base);
  const model = pkg.onnx.ModelProto.decode(bytes);
  const heads = {};
  for (const task of tasks) {
    const find = (part) =>
      model.graph.initializer.find(
        (t) => t.name === "heads.heads." + task + "." + part,
      );
    const weight = find("weight"),
      bias = find("bias");
    assert.equal(weight.dataType, 1);
    assert.equal(weight.rawData.length, size * 4);
    assert.equal(bias.rawData.length, 4);
    const offset = weight.rawData.byteOffset - bytes.byteOffset;
    assert(bytes.subarray(offset, offset + size * 4).equals(weight.rawData));
    heads[task] = {
      offset,
      bias: Buffer.from(bias.rawData).readFloatLE(),
      weight: Array.from({ length: size }, (_, i) =>
        bytes.readFloatLE(offset + 4 * i),
      ),
    };
  }
  return { model, heads };
}
// Expose the shared input to both Gemm layers for offline feature extraction.
export function expose(model) {
  const inputs = tasks.map(
    (t) =>
      model.graph.node.find(
        (n) =>
          n.opType === "Gemm" && n.input[1] === "heads.heads." + t + ".weight",
      ).input[0],
  );
  assert.equal(inputs[0], inputs[1]);
  const output = structuredClone(model.graph.output[0]);
  output.name = inputs[0];
  output.type.tensorType.shape.dim[1].dimValue = size;
  model.graph.output.push(output);
  return {
    bytes: pkg.onnx.ModelProto.encode(model).finish(),
    name: output.name,
  };
}
export function patch(bytes, heads, trained, mode) {
  assert.equal(sha(bytes), base);
  assert([...tasks, "both"].includes(mode));
  const result = Buffer.from(bytes);
  for (const task of tasks)
    if (mode === "both" || mode === task) {
      const weights = trained[task];
      assert(
        weights.length === size &&
          weights.every((x) => Number.isFinite(x) && Math.fround(x) === x),
      );
      weights.forEach((x, i) =>
        result.writeFloatLE(x, heads[task].offset + i * 4),
      );
    }
  return result;
}
