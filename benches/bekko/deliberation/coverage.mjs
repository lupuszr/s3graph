// Offline only. Use the audit on the exact same ranked input as each walk.
import { strict as assert } from "node:assert";
import { readFileSync } from "node:fs";
import { gunzipSync } from "node:zlib";

const [audit, summary, oldSlice] = process.argv.slice(2);
assert(audit, "Usage: node coverage.mjs QUESTION_COVERAGE_JSON [SUMMARY_JSON [SLICE_EVIDENCE_DIR]]");
const read = path => JSON.parse(readFileSync(path, "utf8"));
const input = read(audit);
const result = summary && read(summary);
const keys = ["catalog", "frontier", "seeds"];
assert.equal(input.rows.length,150);
assert.equal(new Set(input.rows.map(r=>r.id)).size,150);
if (result) {
  for (const k of keys) assert.equal(result.common[k],input[k]);
  for (const k of ["rules","ablated"]) {
    assert.deepEqual(result.report[k].questions.map(q=>q.id),input.rows.map(q=>q.id));
  }
}
function classify(rows) {
  const iris = rows.filter(r => r.expected_iris != null);
  const oneHop = rows.filter(r => r.anchors.focus != null);
  const stage = key => ({
    complete:iris.filter(r=>r[key].answers === r.expected_iris).length,
    partial:iris.filter(r=>r[key].answers > 0 && r[key].answers < r.expected_iris).length,
    missing:iris.filter(r=>r[key].answers === 0).length,
    focus:oneHop.filter(r=>r[key].focus).length,
    directed:oneHop.filter(r=>r[key].directed).length
  });
  return { total: rows.length, iriQuestions:iris.length, oneHopQuestions:oneHop.length,
    candidates:stage("candidates"), anchors:stage("anchors") };
}
const out = { all:classify(input.rows) };
if (result) {
  const misses = input.rows.filter((r,i) => !result.report.rules.questions[i].exact &&
    !result.report.ablated.questions[i].exact);
  out.bothMissed = classify(misses);
  if (oldSlice) {
    const pins = read(oldSlice+"/summary.json").inputs;
    for (const k of keys) assert.equal(pins[k], input[k]);
    const previous = gunzipSync(readFileSync(oldSlice+"/questions.jsonl.gz")).toString().trim().split("\n").map(s=>JSON.parse(s));
    assert.deepEqual(previous.map(q=>q.id), input.rows.map(q=>q.id));
    const ids = new Set(misses.map(row=>row.id));
    const failed = previous.filter(q=>ids.has(q.id));
    const iris = failed.filter(q=>q.iri);
    out.slice = { iriQuestions:iris.length,
      missing:iris.filter(q=>q.mentions.slice===0).length,
      partial:iris.filter(q=>q.mentions.slice>0 && q.mentions.slice<q.expected).length,
      complete:iris.filter(q=>q.mentions.slice===q.expected).length,
      referenceExact:failed.filter(q=>q.reference.slice.exact).map(q=>q.id) };
  }
}
console.log(JSON.stringify(out,null,2));
