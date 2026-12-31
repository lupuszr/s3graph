"use strict";

const $ = (id) => document.getElementById(id);
const put = (id, value) => {
  $(id).textContent = value;
};
const num = (n) => n.toLocaleString("en-US", { maximumFractionDigits: 2 });
const signed = (n) => (n === 0 ? "0" : (n > 0 ? "+" : "") + num(n));
const clock = (ms) => new Date(ms).toTimeString().slice(0, 8);
const total = (items, fn) => items.reduce((n, item) => n + fn(item), 0);
const seriesColors = ["teal", "amber"];
let minutes = 10,
  unit = "quads",
  preset = "triples";
let report,
  samples = [],
  selected,
  request,
  edited = false;
let union = false;
let anchor = location.hash === "#last-commit" ? "commit" : "now";

function element(tag, text, css) {
  const node = document.createElement(tag);
  if (text != null) node.textContent = text;
  if (css) node.className = css;
  return node;
}
function bytes(n) {
  const i = n < 1000 ? 0 : Math.min(4, Math.floor(Math.log10(n) / 3));
  return num(n / 1000 ** i) + " " + ["B", "kB", "MB", "GB", "TB"][i];
}
function metric(id, label) {
  const [value, suffix] = label.split(" ");
  $(id).replaceChildren(value, element("span", suffix, "unit"));
}
function press(id, choice) {
  for (const b of $(id).querySelectorAll("button"))
    b.setAttribute("aria-pressed", String(b.dataset.value === choice));
}
function switches(id, fn) {
  $(id).onclick = (e) => {
    const value = e.target.dataset.value;
    if (value) {
      press(id, value);
      fn(value);
    }
  };
}

// Positions are timestamps, so a server that just started does not invent
// ten minutes of zeros. A gap or a missing CPU reading breaks the line.
function plot(id, points, series, format, start, end) {
  const box = $(id),
    w = box.clientWidth,
    h = box.clientHeight;
  if (!w) return;
  const small = id !== "activity";
  const peak = Math.max(0, ...points.flatMap((p) => series.map((s) => s.get(p) ?? 0)));
  const scale = 10 ** Math.floor(Math.log10(peak || 1));
  const step = id === "memoryChart" ? 16 : scale / (peak / scale < 2 ? 10 : 2);
  const max = Math.max(1, Math.ceil(peak / step) * step);
  const left = Math.min(w / 3, Math.max(36, format(max).length * 6 + 12));
  const right = w - 6,
    bottom = h - 24;
  const x = (t) => left + ((right - left) * (t - start)) / Math.max(1, end - start);
  const y = (v) => bottom - ((bottom - 10) * v) / max;
  const ns = "http://www.w3.org/2000/svg";
  function svg(tag, attributes, label) {
    const node = document.createElementNS(ns, tag);
    for (const [key, value] of Object.entries(attributes)) node.setAttribute(key, value);
    if (label != null) node.textContent = label;
    return node;
  }
  const chart = svg("svg", {
    viewBox: [0, 0, w, h].join(" "),
    role: "img",
    "aria-label": series.map((s) => s.label).join(" and ") + ", peak " + format(peak),
  });
  for (const value of small || max === 1 ? [0, max] : [0, max / 2, max]) {
    chart.append(
      svg("line", { x1: left, x2: right, y1: y(value), y2: y(value), stroke: "var(--edge)" }),
      svg("text", { x: left - 8, y: y(value) + 4, "text-anchor": "end" }, format(value)),
    );
  }
  const ticks = w < 290 ? 1 : w < 600 ? 2 : small ? 4 : 5;
  for (let i = 0; i <= ticks; i++) {
    const t = start + (i * (end - start)) / ticks;
    chart.append(
      svg(
        "text",
        { x: x(t), y: h - 5, "text-anchor": i === 0 ? "start" : i === ticks ? "end" : "middle" },
        clock(t).slice(0, end - start <= 120000 ? 8 : 5),
      ),
    );
  }
  for (const s of series) {
    const color = "var(--" + s.color + ")";
    let d = "",
      previous;
    const markers = [];
    for (const p of points) {
      const value = s.get(p);
      if (value == null) {
        previous = undefined;
        continue;
      }
      const gap = !previous || (small && p.ms - previous > 6000);
      d += (gap ? "M" : "L") + x(p.ms).toFixed(2) + " " + y(value).toFixed(2);
      if (!small || p === points.at(-1) || gap)
        markers.push(
          svg("circle", {
            cx: x(p.ms),
            cy: y(value),
            r: 3.3,
            fill: color,
            stroke: "var(--paper)",
            "stroke-width": 1,
          }),
        );
      previous = p.ms;
    }
    if (d)
      chart.append(
        svg("path", {
          d,
          stroke: color,
          "stroke-width": small ? 2 : 2.5,
          "stroke-linejoin": "round",
          fill: "none",
        }),
        ...markers,
      );
  }
  if (!points.length)
    chart.append(
      svg("text", { x: (left + right) / 2, y: bottom / 2, "text-anchor": "middle" }, "Waiting for samples…"),
    );
  const cursor = svg("line", {
    y1: 8,
    y2: bottom,
    stroke: "var(--muted)",
    "stroke-dasharray": "3 3",
    visibility: "hidden",
  });
  chart.append(cursor);
  const tip = element("div", null, "tip");
  tip.hidden = true;
  box.replaceChildren(chart, tip);
  box.onpointermove = (e) => {
    if (!points.length) return;
    const at = e.clientX - box.getBoundingClientRect().left;
    const p = points.reduce((a, b) => (Math.abs(x(a.ms) - at) < Math.abs(x(b.ms) - at) ? a : b));
    const pos = x(p.ms);
    cursor.setAttribute("x1", pos);
    cursor.setAttribute("x2", pos);
    cursor.setAttribute("visibility", "visible");
    tip.textContent = [
      clock(p.ms),
      ...series.map((s) => s.label + "  " + (s.get(p) == null ? "—" : format(s.get(p)))),
    ].join("\n");
    tip.hidden = false;
    tip.style.left =
      Math.max(0, Math.min(w - tip.offsetWidth, pos < w / 2 ? pos + 9 : pos - tip.offsetWidth - 9)) + "px";
  };
  box.onpointerleave = () => {
    tip.hidden = true;
    cursor.setAttribute("visibility", "hidden");
  };
}

function activityPlot() {
  if (!report) return;
  const rdf = unit === "quads";
  const series = (
    rdf
      ? [
          ["Added", "added"],
          ["Removed", "removed"],
        ]
      : [
          ["RDF objects", "data"],
          ["Catalog", "catalog"],
        ]
  ).map(([label, field], i) => ({
    label,
    color: seriesColors[i],
    get: (p) => (rdf && p.partial ? null : p[field]),
  }));
  const seconds = (report.end_ms - report.start_ms) / 10000;
  put(
    "chartTitle",
    (rdf ? "RDF changes" : "New object bytes") + " per " + (seconds === 60 ? "minute" : seconds + " seconds"),
  );
  $("legend").replaceChildren(
    ...series.map((s) => {
      const key = element("span", s.label, "label");
      const dot = element("i", null, "dot");
      dot.style.color = "var(--" + s.color + ")";
      key.prepend(dot);
      return key;
    }),
  );
  plot(
    "activity",
    report.bins.map((b) => ({ ...b, ms: b.end_ms })),
    series,
    rdf ? num : bytes,
    report.start_ms,
    report.end_ms,
  );
}

function resourcesPlot() {
  const last = samples.at(-1);
  const end = last?.ms ?? Date.now();
  const start = Math.max(end - minutes * 60000, Math.min(end - 10000, samples[0]?.ms ?? end));
  const visible = samples.filter((s) => s.ms >= start);
  const memory = (n) => num(n) + " MiB";
  const percent = (n) => num(n) + "%";
  if (last) metric("rss", memory(last.rss / 1048576));
  put("cpu", last?.cpu == null ? "—" : percent(last.cpu));
  plot(
    "memoryChart",
    visible,
    [{ label: "RAM", color: "violet", get: (p) => p.rss / 1048576 }],
    memory,
    start,
    end,
  );
  plot("cpuChart", visible, [{ label: "CPU", color: "blue", get: (p) => p.cpu }], percent, start, end);
}

// A graph name is an opaque IRI. The empty key represents the default graph.
let graphRows = [],
  page = 0,
  draft;
const pageSize = 100;
function graphLabel(name) {
  if (name === undefined) return "All named graphs";
  return name || (union ? "Union default graph" : "Default graph");
}
function table() {
  const filter = $("filter").value.trim().toLowerCase();
  const matches = filter
    ? graphRows.filter(([name]) => graphLabel(name).toLowerCase().includes(filter))
    : graphRows;
  const pages = Math.ceil(matches.length / pageSize);
  page = Math.max(0, Math.min(page, pages - 1));
  const start = page * pageSize,
    end = Math.min(start + pageSize, matches.length);
  $("previous").hidden = $("next").hidden = pages <= 1;
  $("previous").disabled = !page;
  $("next").disabled = page + 1 >= pages;
  const range = pages > 1 ? num(start + 1) + "–" + num(end) + " of " : "";
  put("graphCount", range + num(matches.length) + (matches.length === 1 ? " graph" : " graphs"));
  const body = $("graphRows");
  const headings = $("graphs").tHead.rows[0].cells;
  const fragment = document.createDocumentFragment();
  for (const [name, g] of matches.slice(start, end)) {
    const tr = element("tr");
    const first = element("td"),
      button = element("button", graphLabel(name), "graphName");
    button.title = "Use this graph in SPARQL";
    button.setAttribute("aria-pressed", String(selected === name));
    first.append(button);
    tr.append(first);
    const fields = [
      g.partial ? "—" : signed(g.added),
      g.partial ? "—" : signed(-g.removed),
      g.quads == null ? "—" : num(g.quads),
      bytes(g.active_bytes),
    ];
    fields.forEach((field, index) => {
      const cell = element("td", field);
      cell.dataset.label = headings[index + 1].textContent;
      tr.append(cell);
    });
    tr.classList.toggle("active", selected === name);
    tr.onclick = () => chooseGraph(name);
    fragment.append(tr);
  }
  if (!matches.length) {
    const cell = element("td", filter ? "No matching graphs." : "No graphs in this window.", "muted");
    cell.colSpan = 5;
    fragment.appendChild(element("tr")).append(cell);
  }
  body.replaceChildren(fragment);
}

function browse(p) {
  page = p;
  table();
  $("graphScroll").scrollTop = 0;
}

function scope(name) {
  if (name === "") return "";
  return name === undefined ? "GRAPH ?g" : "GRAPH <" + name + ">";
}

function rememberQuery() {
  if (!edited) return;
  const editor = $("query");
  draft = { query: editor.value, start: editor.selectionStart, end: editor.selectionEnd, graph: selected };
  $("restore").hidden = false;
}

function chooseGraph(name) {
  const editor = $("query");
  // Only retarget the known scope of a template. Never rewrite arbitrary
  // SPARQL text, comments or quoted literals by searching for GRAPH.
  const replace =
    edited &&
    selected &&
    name &&
    templatePrefix &&
    editor.value.startsWith(templatePrefix + scope(selected) + " {");
  if (replace) {
    editor.setRangeText(
      scope(name),
      templatePrefix.length,
      templatePrefix.length + scope(selected).length,
      "end",
    );
    selected = name;
    put("chosen", "Custom query");
    resetResult();
  } else {
    rememberQuery();
    selected = name;
    setQuery();
  }
  table();
  if (snapshotMode === "revision") loadGraphRevisions(name ?? "");
  showEditor();
}

function showEditor() {
  $("query").focus({ preventScroll: true });
  $("editor").scrollIntoView({ block: "nearest" });
}

function showReport(data) {
  report = data;
  snapshotHint();
  const { bins, total_bytes, total_objects, version, from_version, start_ms, end_ms, oldest_ms } = data;
  const written = total(bins, (b) => b.data + b.catalog),
    count = total(bins, (b) => b.objects);
  const { added, removed, partial } = data.changes;
  const clipped = oldest_ms != null && oldest_ms > start_ms;
  graphRows = Object.entries(data.graphs).sort(
    ([a, x], [b, y]) =>
      y.added - x.added || y.removed - x.removed || y.active_bytes - x.active_bytes || a.localeCompare(b),
  );
  const when =
    anchor === "commit" ? "Last commit " + new Date(end_ms).toLocaleDateString("en-GB") + " " : "Updated ";
  put("source", "s3graph · " + data.storage + " · v" + version + " · " + when + clock(end_ms));
  metric("writes", bytes(written));
  put("rate", num(count) + " objects · " + bytes(written / minutes) + "/min");
  $("delta").replaceChildren(
    partial ? "—" : "+" + num(added),
    element("span", partial ? "" : "−" + num(removed), "removed"),
  );
  put(
    "net",
    partial
      ? "Partial history"
      : "Net " + signed(added - removed) + (clipped ? " since " + clock(oldest_ms) : " in " + minutes + " min"),
  );
  put("storage", data.storage === "S3" ? "Total on S3" : "Total on disk");
  metric("size", bytes(total_bytes));
  put("objects", num(total_objects) + " objects including history");
  put(
    "period",
    "v" +
      from_version +
      " → v" +
      version +
      " · " +
      clock(Math.max(start_ms, oldest_ms ?? 0)) +
      " – " +
      clock(end_ms),
  );
  const lead = element("strong", bytes(total(bins, (b) => b.data)) + " in RDF objects");
  const notes = [bytes(total(bins, (b) => b.catalog)) + " in catalog versions"];
  if (partial || bins.some((b) => b.partial))
    notes.push("Some history predates the activity index or has no timestamp. Missing counts are marked —");
  if (data.indexed === false) notes.push("Use the index-activity command to initialize graph counts");
  if (clipped) notes.push("RDF history starts at " + clock(oldest_ms));
  $("insight").replaceChildren(lead, " · " + notes.join(" · "));
  activityPlot();
  table();
}

let templatePrefix;
function setQuery() {
  edited = false;
  const byPredicate = preset === "predicates";
  const variables = byPredicate
    ? "?p (COUNT(*) AS ?count)"
    : preset === "count"
      ? "(COUNT(*) AS ?count)"
      : selected === undefined
        ? "?g ?s ?p ?o"
        : "?s ?p ?o";
  templatePrefix = "SELECT " + variables + "\nWHERE {\n  ";
  const pattern = selected === "" ? "?s ?p ?o" : scope(selected) + " { ?s ?p ?o }";
  const suffix = byPredicate ? "\nGROUP BY ?p\nORDER BY DESC(?count) ?p" : "";
  $("query").value = templatePrefix + pattern + "\n}" + suffix + (preset === "count" ? "" : "\nLIMIT 25");
  put("chosen", graphLabel(selected));
  press("presets", preset);
  resetResult();
}

// Keep the query snapshot independent of the activity window. A version is
// a decimal string, and a commit timestamp can be more precise than JS Date.
let snapshotMode = "latest", lastSnapshot, resolved, restoring = false;
let revisionRequest = 0;

function clearRevisions(label) {
  revisionRequest++;
  $("revision").disabled = true;
  $("revision").replaceChildren(new Option(label, ""));
  resetResult();
}

async function loadGraphRevisions(name) {
  $("revisionGraph").value = name;
  clearRevisions("Loading…");
  const requestId = revisionRequest;
  try {
    const rows = await get("/api/revisions?graph=" + encodeURIComponent(name));
    if (requestId !== revisionRequest) return;
    if (!rows.length) return clearRevisions("No retained revisions");
    const options = document.createDocumentFragment();
    for (const { id, timestamp_micros } of rows) {
      const stamp = new Date(timestamp_micros / 1000).toISOString();
      options.append(new Option(stamp + " · " + id.slice(-8), id));
    }
    $("revision").replaceChildren(options);
    $("revision").disabled = false;
  } catch (e) {
    if (requestId === revisionRequest) clearRevisions("Could not load revisions");
  }
}

function snapshotHint() {
  if (snapshotMode === "revision") return put("snapshotHint", "Only the selected graph is visible. Leave the IRI blank for the default graph.");
  const bounds = report ? "Retained v" + report.oldest_version + "–v" + report.version : "";
  put("snapshotHint", snapshotMode === "at" ? "At or before · RFC 3339 with time zone" : bounds);
}

function queryPath() {
  if (snapshotMode === "latest") return "/query";
  if (snapshotMode === "revision") {
    if (!$("revision").value) {
      put("status", "Choose a retained graph revision first.");
      return null;
    }
    return "/query?graph=" + encodeURIComponent($("revisionGraph").value.trim()) + "&revision=" + $("revision").value;
  }
  const input = $(snapshotMode === "version" ? "version" : "asOf");
  const value = input.value.trim();
  const invalid = snapshotMode === "version" ? !/^\d+$/.test(value) : !value;
  if (invalid) {
    input.focus();
    $("status").classList.add("error");
    put("status", snapshotMode === "version" ? "Enter a version number." : "Enter a timestamp with a time zone.");
    return null;
  }
  return "/query?" + snapshotMode + "=" + encodeURIComponent(value);
}

function selectSnapshot(mode) {
  if (snapshotMode === mode) return;
  snapshotMode = mode;
  revisionRequest++;
  $("revisionControls").hidden = mode !== "revision";
  if (mode === "revision") loadGraphRevisions(selected ?? "");
  $("versionControls").hidden = mode !== "version";
  $("asOf").hidden = mode !== "at";
  if (mode === "version" && !$("version").value)
    $("version").value = lastSnapshot?.version ?? report?.version ?? "";
  if (mode === "at" && !$("asOf").value)
    $("asOf").value = lastSnapshot?.time || new Date().toISOString();
  resetResult();
  snapshotHint();
}

function stepVersion(step) {
  const value = $("version").value.trim();
  if (!/^\d+$/.test(value)) return $("version").focus();
  const next = BigInt(value) + step;
  if (next < 0n || next > 18446744073709551615n) return;
  $("version").value = String(next);
  resetResult();
}

function showSnapshot(response) {
  const version = response.headers.get("x-s3graph-version");
  const time = response.headers.get("x-s3graph-timestamp");
  const revision = response.headers.get("x-s3graph-revision");
  $("compare").hidden = Boolean(revision);
  if (revision) {
    put("resolvedVersion", "Graph revision · " + revision.slice(-8));
    put("resolvedTime", time || "");
    $("snapshotInfo").hidden = false;
    return;
  }
  if (!version) return;
  resolved = lastSnapshot = { version, time };
  put("resolvedVersion", "v" + version);
  put("resolvedTime", time || (version === "0" ? "Empty database" : "Undated commit"));
  $("snapshotInfo").hidden = false;
}

function showChanges(diff) {
  const { from, to, added, removed, created_graphs: created, dropped_graphs: dropped } = diff;
  put("comparisonTitle", "Entire database · v" + from + " → v" + to);
  put("changeCount", "Quads  +" + num(added.length) + "  −" + num(removed.length) +
    "  ·  Graphs  +" + num(created.length) + "  −" + num(dropped.length));
  const preview = [];
  for (const [sign, lines] of [["CREATE GRAPH ", created], ["DROP GRAPH ", dropped], ["+ ", added], ["− ", removed]]) {
    for (const line of lines) {
      if (preview.length === 100) break;
      preview.push(sign + (line.length > 512 ? line.slice(0, 512) + "…" : line));
    }
  }
  const count = added.length + removed.length + created.length + dropped.length;
  if (count > preview.length) preview.push("… " + num(count - preview.length) + " more changes");
  put("changes", preview.join("\n"));
  $("changes").hidden = !count;
  $("restoreVersion").hidden = !count;
  put("restoreVersion", "Restore database to v" + from + "…");
}

async function compare() {
  const view = resolved;
  if (!view || restoring) return;
  $("comparison").hidden = false;
  $("compare").disabled = true;
  $("restoreVersion").hidden = $("changes").hidden = true;
  put("comparisonTitle", "Comparing database versions…");
  put("changeCount", "");
  try {
    const response = await fetch("/api/diff?from=" + encodeURIComponent(view.version));
    const text = await previewBody(response);
    if (resolved !== view) return;
    if (!response.ok) throw new Error(text || "HTTP " + response.status);
    const diff = JSON.parse(text);
    if (String(diff.from) !== view.version || !Number.isSafeInteger(diff.to))
      throw new Error("Use the CLI to compare these version numbers.");
    view.expected = diff.to;
    view.key = "restore-" + crypto.getRandomValues(new Uint32Array(4)).join("-");
    showChanges(diff);
  } catch (error) {
    if (resolved === view) put("comparisonTitle", error.message);
  } finally {
    if (resolved === view) $("compare").disabled = false;
  }
}

async function restoreVersion() {
  const view = resolved;
  if (!view?.key || restoring) return;
  if (!window.confirm("Restore the entire database to v" + view.version + "?\n\n" +
    "This affects all graphs. It creates a new commit only if v" + view.expected +
    " is still current. Existing history is preserved.")) return;
  restoring = true;
  $("restoreVersion").disabled = true;
  $("restoreNotice").hidden = false;
  put("restoreNotice", "Restoring database…");
  try {
    const response = await fetch("/api/restore?version=" + view.version + "&expected=" + view.expected, {
      method: "POST",
      headers: { "Idempotency-Key": view.key },
    });
    if (response.status === 409) throw new Error("Restore conflict. Compare with latest again.");
    if (!response.ok) throw new Error((await response.text()) || "HTTP " + response.status);
    put("restoreNotice", "Restored v" + view.version + " as v" +
        response.headers.get("x-s3graph-version") + ". Select Latest and run the query to read current data.");
    if (resolved === view) $("comparison").hidden = true;
    refresh();
  } catch (error) {
    // Keep the reviewed pair and idempotency key for a lost acknowledgement.
    put("restoreNotice", "Restore not confirmed. " + error.message);
  } finally {
    restoring = false;
    $("restoreVersion").disabled = false;
  }
}

function resetResult() {
  resolved = undefined;
  $("snapshotInfo").hidden = $("comparison").hidden = true;
  $("compare").disabled = false;
  put("changes", "");
  $("fallback").hidden = true;
  $("result").replaceChildren();
  $("resultNav").replaceChildren();
  if (request) cancel();
  $("status").classList.remove("error");
  put("status", "⌘ / Ctrl + Enter");
}
// The server escapes embedded tabs and newlines in TSV terms. Both TSV
// and N-Triples have one record per line, so only split the visible page.
const previewMiB = 64;
function resultPages(text, offset) {
  const pages = [];
  let rows = 0;
  while (offset < text.length) {
    const start = offset, first = rows;
    do {
      const newline = text.indexOf("\n", offset);
      offset = newline < 0 ? text.length : newline + 1;
      rows++;
    } while (offset < text.length && rows - first < 200 && offset - start < 128 * 1024);
    pages.push({ start, end: offset, first, last: rows });
  }
  return pages;
}

function results(response, text) {
  const tsv = response.headers.get("content-type")?.includes("text/tab-separated-values");
  const result = $("result");
  if (tsv && /^(true|false)\s*$/.test(text)) {
    result.append(element("pre", text.trim()));
    return "ASK";
  }
  const headerEnd = tsv ? text.indexOf("\n") : -1;
  if (tsv && headerEnd < 0) throw new Error("Missing TSV header");
  const keys = tsv ? text.slice(0, headerEnd).split("\t") : null;
  const pages = resultPages(text, headerEnd + 1);
  const count = pages.at(-1)?.last ?? 0;
  const previous = element("button", "Previous", "button"),
    next = element("button", "Next", "button"),
    range = element("small");
  let index = 0;
  function show(i) {
    index = i;
    const page = pages[i];
    const content = page ? text.slice(page.start, page.end) : "";
    if (keys) {
      const grid = element("table"),
        head = grid.createTHead().insertRow(),
        body = grid.createTBody();
      for (const key of keys) head.append(element("th", key));
      if (page) {
        for (const line of content.replace(/\n$/, "").split("\n")) {
          const tr = body.insertRow();
          for (const value of line.split("\t")) tr.append(element("td", value || "—"));
        }
      }
      result.replaceChildren(grid);
    } else {
      result.replaceChildren(element("pre", content));
    }
    result.scrollTop = 0;
    if (page) range.textContent = num(page.first + 1) + "–" + num(page.last) + " of " + num(count);
    previous.disabled = i === 0;
    next.disabled = i + 1 >= pages.length;
  }
  if (pages.length > 1) {
    previous.onclick = () => show(index - 1);
    next.onclick = () => show(index + 1);
    $("resultNav").append(previous, range, next);
  }
  show(0);
  return num(count) + (keys ? (count === 1 ? " row" : " rows") : (count === 1 ? " triple" : " triples"));
}

// Count response bytes before UTF-8 decoding, independently of API streaming.
async function previewBody(response) {
  const reader = response.body.getReader(),
    decoder = new TextDecoder();
  let total = 0,
    text = "";
  while (true) {
    const { done, value } = await reader.read();
    if (done) return text + decoder.decode();
    total += value.byteLength;
    if (total > previewMiB * 1024 * 1024) {
      await reader.cancel();
      throw new Error(`Preview exceeds ${previewMiB} MiB. Add LIMIT or use Copy curl to stream the response.`);
    }
    text += decoder.decode(value, { stream: true });
  }
}
function cancel() {
  if (!request) return;
  const { controller, id } = request;
  request = null;
  controller.abort();
  fetch("/queries/" + id, { method: "DELETE" }).catch(() => {});
  put("run", "Run query");
  put("status", "Cancelled");
}
async function run() {
  if (request) return cancel();
  resetResult();
  const path = queryPath();
  if (!path) return;
  const controller = new AbortController();
  const id = "ui-" + crypto.getRandomValues(new Uint32Array(4)).join("-");
  const start = performance.now();
  request = { controller, id };
  put("run", "Cancel");
  put("status", "Running…");
  try {
    const response = await fetch(path, {
      method: "POST",
      signal: controller.signal,
      headers: {
        "Content-Type": "application/sparql-query",
        "X-Query-ID": id,
        Accept: "text/tab-separated-values, application/n-triples",
      },
      body: $("query").value,
    });
    const text = await previewBody(response);
    if (request?.id !== id) return;
    if (!response.ok) throw new Error(text || "HTTP " + response.status);
    const elapsed = Math.round(performance.now() - start);
    put("status", results(response, text) + " · " + num(elapsed) + " ms");
    showSnapshot(response);
  } catch (error) {
    if (request?.id !== id) return;
    $("status").classList.add("error");
    put("status", error.message);
  } finally {
    if (request?.id === id) {
      request = null;
      put("run", "Run query");
    }
  }
}
async function copy(curl) {
  const quote = (text) => "'" + text.replaceAll("'", "'\\''") + "'";
  const query = $("query").value;
  const path = curl ? queryPath() : null;
  if (curl && !path) return;
  const value = curl
    ? "curl -sS -H 'Content-Type: application/sparql-query' --data-binary " +
      quote(query) +
      " " +
      quote(location.origin + path)
    : query;
  try {
    await navigator.clipboard.writeText(value);
    put("status", "Copied");
  } catch {
    $("fallback").value = value;
    $("fallback").hidden = false;
    $("fallback").select();
  }
}

async function get(path) {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) throw new Error(String(response.status));
  return response.json();
}
let loading = false,
  sampling = false;
async function refresh() {
  if (loading || document.hidden) return;
  loading = true;
  const windowSize = minutes,
    end = anchor;
  try {
    const data = await get("/api/activity/" + windowSize + (end === "commit" ? "?end=commit" : ""));
    if (windowSize !== minutes || end !== anchor) return;
    showReport(data);
    $("warning").hidden = true;
  } catch (error) {
    $("warning").hidden = false;
    put("warning", "Activity unavailable (" + error.message + "). Retrying automatically.");
  } finally {
    loading = false;
    if (windowSize !== minutes || end !== anchor) refresh();
  }
}
async function resources() {
  if (sampling || document.hidden) return;
  sampling = true;
  try {
    const data = await get("/api/resources");
    samples = data.samples;
    if (union !== data.union) {
      union = data.union;
      table();
      if (!edited && selected === "") put("chosen", graphLabel(selected));
    }
    put("avoided", num(data.deduplicated_triples) + " duplicate triples filtered · " +
      bytes(data.deduplicated_bytes) + " of identical segments skipped since startup");
    put("sampling", "s3graph process · Live · 2 s samples");
    resourcesPlot();
  } catch {
    put("sampling", "Resource samples unavailable · Retrying");
  } finally {
    sampling = false;
  }
}

press("anchor", anchor);
switches("anchor", (value) => {
  anchor = value;
  history.replaceState(null, "", anchor === "commit" ? "#last-commit" : location.pathname);
  refresh();
});
switches("time", (value) => {
  minutes = Number(value);
  resourcesPlot();
  if (!report || report.end_ms - report.start_ms !== minutes * 60000)
    put("source", "s3graph · Loading " + minutes + " min…");
  refresh();
});
switches("units", (value) => {
  unit = value;
  activityPlot();
});
switches("presets", (value) => {
  rememberQuery();
  preset = value;
  setQuery();
});
$("filter").oninput = () => browse(0);
$("previous").onclick = () => browse(page - 1);
$("next").onclick = () => browse(page + 1);
$("allGraphs").onclick = () => chooseGraph(undefined);
$("restore").onclick = () => {
  if (!draft) return;
  selected = draft.graph;
  $("query").value = draft.query;
  $("query").setSelectionRange(draft.start, draft.end);
  templatePrefix = undefined;
  draft = undefined;
  $("restore").hidden = true;
  $("query").oninput();
  table();
  if (snapshotMode === "revision") loadGraphRevisions(selected ?? "");
  showEditor();
};
switches("snapshotMode", selectSnapshot);
$("loadRevisions").onclick = () => loadGraphRevisions($("revisionGraph").value.trim());
$("revisionGraph").oninput = () => clearRevisions("Load revisions to select one");
$("revision").onchange = resetResult;
$("version").oninput = $("asOf").oninput = resetResult;
$("older").onclick = () => stepVersion(-1n);
$("newer").onclick = () => stepVersion(1n);
$("compare").onclick = compare;
$("restoreVersion").onclick = restoreVersion;
$("run").onclick = run;
$("copy").onclick = () => copy(false);
$("curl").onclick = () => copy(true);
$("query").oninput = () => {
  edited = true;
  press("presets", "");
  put("chosen", "Custom query");
  resetResult();
};
$("query").onkeydown = (e) => {
  if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
    e.preventDefault();
    run();
  }
};
window.addEventListener("resize", () => {
  activityPlot();
  resourcesPlot();
});
document.addEventListener("visibilitychange", () => {
  refresh();
  resources();
});
setQuery();
refresh();
resources();
setInterval(refresh, 16000);
setInterval(resources, 2000);
