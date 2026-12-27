// Post-processing only. Never make a reference query, type or label available to the walker.
import { strict as assert } from "node:assert";
import { readFileSync } from "node:fs";

const [file, gold, repeat] = process.argv.slice(2);
assert(file && gold, "Usage: node heuristics.mjs SUMMARY_JSON QALD_TEST_JSON [REPEAT_JSON]");
const read = path => JSON.parse(readFileSync(path, "utf8"));
const { common, report } = read(file);
const {rules, ablated} = report;
assert.equal(rules.questionHeuristics, true);
assert.equal(ablated.questionHeuristics, false);
const targets = new Map(read(gold).questions.map(q => [String(q.id), q]));
const ids = rules.questions.map(q => q.id);
assert.deepEqual(ids, ablated.questions.map(q => q.id));
for (const arm of Object.values(report)) assert.deepEqual(ids, arm.questions.map(q => q.id));
assert.equal(new Set(ids).size, 150);
assert.equal(targets.size, 150);
const groups = { all: [], values: [], countInQuery: [], boolean: [] };
for (const [i,id] of ids.entries()) {
  const ref = targets.get(id);
  assert(ref && ref.query.sparql);
  // Includes nested aggregates and HAVING, even if the final output is an IRI.
  const group = ref.answertype === "boolean" ? "boolean" :
    /\bcount\s*\(/i.test(ref.query.sparql) ? "countInQuery" : "values";
  groups.all.push(i);
  groups[group].push(i);
}
function compare(indexes, treatment, control) {
  const gains = [], losses = [], better = [], worse = [], answers = [], queries = [];
  for (const i of indexes) {
    const left = treatment.questions[i], right = control.questions[i];
    if (left.exact !== right.exact) (left.exact ? gains : losses).push(left.id);
    if (left.f1 !== right.f1) (left.f1 > right.f1 ? better : worse).push(left.id);
    if (left.querySha256 !== right.querySha256) queries.push(left.id);
    if (left.answerSha256 !== right.answerSha256) answers.push(left.id);
  }
  return {gains, losses, better, worse, answers, queries};
}
function summary(indexes) {
  const score = arm => {
    const rows = indexes.map(i => arm.questions[i]);
    return { exact: rows.filter(q => q.exact).length,
      macroF1: 100 * rows.reduce((s,q) => s + q.f1, 0) / rows.length };
  };
  const {gains:wins, losses, better:improved, worse:worsened} = compare(indexes,rules,ablated);
  // Two-sided paired sign test over discordant exact outcomes, conditional on a tie under H0.
  const n = wins.length + losses.length, m = Math.min(wins.length, losses.length);
  let term = 2 ** -n, tail = term;
  for (let i = 1; i <= m; i++) {
    term *= (n - i + 1) / i;
    tail += term;
  }
  return { n: indexes.length, rules: score(rules), ablated: score(ablated),
    ...(report.names ? { names: score(report.names) } : {}),
    ...(report.udpipe ? {udpipe: score(report.udpipe),
      udpipeVsAblated: compare(indexes,report.udpipe,ablated)} : {}),
    ...(report.rulesUdpipe ? {rulesUdpipe: score(report.rulesUdpipe),
      rulesUdpipeVsRules: compare(indexes,report.rulesUdpipe,rules)} : {}),
    wins, losses, improved, worsened, exactPairedP: Math.min(1, 2 * tail) };
}
if (repeat) {
  const other = read(repeat);
  assert.deepEqual(common, other.common);
  for (const arm of Object.keys(report).filter(k => other.report[k])) {
    const outcomes = trial => trial.questions.map(q =>
      [q.id, q.querySha256, q.answerSha256, q.exact, q.f1, q.totalReads, q.stop]);
    assert.deepEqual(outcomes(report[arm]), outcomes(other.report[arm]));
  }
}
console.log(JSON.stringify({ catalog: common.catalog, repeated: !!repeat,
  groups: Object.fromEntries(Object.entries(groups).map(([k,idx]) => [k,summary(idx)])) }, null, 2));
