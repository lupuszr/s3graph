import { size } from "./model.mjs";
import assert from "node:assert/strict";
export function dot(a, b) {
  let v = 0;
  for (let i = 0; i < size; i++) v += a[i] * b[i];
  return v;
}
export function evaluate(rows, w, gradient) {
  let loss = 0,
    correct = 0;
  if (gradient) gradient.fill(0);
  for (const { vectors, y, weight = 1 } of rows) {
    const scores = vectors.map((v) => dot(v, w));
    const max = Math.max(...scores);
    correct += Number(scores.indexOf(max) === y);
    const exps = scores.map((x) => Math.exp(x - max));
    const sum = exps.reduce((a, b) => a + b);
    loss += weight * (Math.log(sum) + max - scores[y]);
    if (gradient)
      for (let j = 0; j < vectors.length; j++) {
        const error =
          (weight * (exps[j] / sum - Number(j === y))) / rows.length;
        const v = vectors[j];
        for (let i = 0; i < size; i++) gradient[i] += error * v[i];
      }
  }
  return { n: rows.length, correct, loss: loss / rows.length };
}
// Full-batch Adam. Keep the original bias, which cancels within a softmax.
// Select by held-out cross entropy, never by the final benchmark.
export function learn(initial, train, valid) {
  let best = null;
  const metric = (w) => ({
    train: evaluate(train, w),
    valid: evaluate(valid, w),
  });
  const original = metric(initial);
  for (const penalty of [0.1, 1, 10]) {
    const w = initial.slice(),
      m = new Float64Array(size),
      v = m.slice(),
      g = m.slice();
    for (let step = 1; step <= 120; step++) {
      evaluate(train, w, g);
      for (let i = 0; i < size; i++) {
        const d = g[i] + penalty * (w[i] - initial[i]);
        m[i] = 0.9 * m[i] + 0.1 * d;
        v[i] = 0.999 * v[i] + 0.001 * d * d;
        w[i] -=
          (0.002 * (m[i] / (1 - 0.9 ** step))) /
          (Math.sqrt(v[i] / (1 - 0.999 ** step)) + 1e-8);
      }
      const weights = w.map(Math.fround),
        validLoss = evaluate(valid, weights).loss;
      assert(Number.isFinite(validLoss));
      if (!best || validLoss < best.valid.loss)
        best = { weights, step, penalty, ...metric(weights) };
    }
  }
  const { weights, ...fitted } = best;
  return { weights, original, fitted };
}
