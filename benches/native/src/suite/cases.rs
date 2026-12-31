//! Each trial owns its store. Expected RDF bindings come from the generator.
use super::*;

pub const CASES: &[&str] = &[
    "insert/one",
    "insert/batch",
    "insert/bulk",
    "insert/graphs",
    "insert/duplicate",
    "insert/long",
    "update/subject",
    "update/where",
    "update/bulk",
    "update/graphs",
    "delete/one",
    "delete/where",
    "delete/clear",
    "delete/drop",
    "select/s",
    "select/p",
    "select/o",
    "select/sp",
    "select/po",
    "select/scan",
    "select/limit",
    "join/star",
    "join/chain",
    "join/cycle",
    "join/optional",
    "join/union",
    "join/cross",
    "aggregate/count",
    "aggregate/distinct",
    "aggregate/group",
    "aggregate/order",
    "named/fixed",
    "named/variable",
    "named/from",
    "named/explicit",
    "tx/batch",
    "tx/retry",
    "tx/conflict",
    "tx/read-own",
    "concurrent/read",
    "concurrent/graphs",
    "concurrent/hot",
    "concurrent/mixed90",
    "concurrent/mixed50",
    "maintenance/compact",
    "maintenance/gc",
    "maintenance/restore",
    "maintenance/history",
    "stream/upload",
    "stream/download",
    "workflow/serial12",
    "workflow/atomic12",
    "concurrent/counter",
    "concurrent/distributed",
    "multi/read",
    "multi/owners",
    "multi/contended",
    "multi/mixed90",
    "multi/mixed50",
    "layout/lookup",
];

pub fn distributed(name: &str) -> bool {
    name.starts_with("multi/") || name == "concurrent/distributed"
}

pub struct Check {
    pub job: Job,
    columns: Vec<String>,
    rows: answer::Rows,
    ordered: bool,
}
impl Check {
    fn new(query: impl Into<Bytes>, columns: &str, rows: answer::Rows) -> Self {
        Self {
            job: Job::select(query),
            columns: columns.split_whitespace().map(String::from).collect(),
            rows,
            ordered: false,
        }
    }
    fn ordered(mut self) -> Self {
        self.ordered = true;
        self
    }
    pub fn verify(&self, body: &[u8]) -> Result<()> {
        let (cols, mut actual) = answer::parse(body)?;
        ensure!(
            cols == self.columns,
            "expected {:?}, got {cols:?}",
            self.columns
        );
        ensure!(
            actual.len() == self.rows.len(),
            "expected {} rows, got {}",
            self.rows.len(),
            actual.len()
        );
        if self.ordered {
            ensure!(actual == self.rows, "ordered bindings differ");
        } else {
            actual.sort_unstable();
            let mut expected = self.rows.iter().collect::<Vec<_>>();
            expected.sort_unstable();
            ensure!(actual.iter().eq(expected), "binding multiset mismatch");
        }
        Ok(())
    }
}
fn var(v: impl Into<String>) -> Option<String> {
    Some(v.into())
}
fn iri(name: impl std::fmt::Display) -> String {
    format!("<urn:{name}>")
}
fn int(n: usize) -> Option<String> {
    var(format!(
        "\"{n}\"^^<http://www.w3.org/2001/XMLSchema#integer>"
    ))
}
fn subject(i: usize) -> String {
    iri(format!("s{i:08}"))
}
fn group(i: usize) -> String {
    iri(format!("g{}", i % 8))
}
fn item(i: usize) -> String {
    iri(format!("v{}", i % 4))
}
fn subjects(n: usize) -> answer::Rows {
    (0..n).map(|i| vec![var(subject(i))]).collect()
}
fn record(i: usize) -> String {
    let s = subject(i);
    let mut body = format!(
        "{s} <urn:p> {} .\n{s} <urn:next> {} .\n{s} <urn:key> {s} {} .\n",
        item(i),
        subject(i ^ 1),
        group(i)
    );
    if i.is_multiple_of(2) {
        body.push_str(&format!("{s} <urn:label> \"even\" .\n"))
    }
    body
}

pub struct Trial {
    pub layout: Option<Layout>,
    pub seed: Vec<Job>,
    pub jobs: Vec<Job>,
    pub checks: Vec<Check>,
    pub result: Option<Check>,
    pub clients: usize,
    pub route: Option<&'static str>,
    pub reject: bool,
    pub maintenance: Option<Vec<&'static str>>,
}
impl Trial {
    fn new() -> Self {
        Self {
            layout: None,
            seed: vec![],
            jobs: vec![],
            checks: vec![],
            result: None,
            clients: 1,
            route: None,
            reject: false,
            maintenance: None,
        }
    }
    fn read(&mut self, check: Check) {
        self.jobs.push(check.job.clone());
        self.result = Some(check);
    }
    fn write(&mut self, body: impl Into<Bytes>) {
        self.jobs.push(Job::update(body));
    }
    fn reads(&mut self, name: &str, n: usize) -> Result<()> {
        self.seed
            .push(Job::nq((0..n).map(record).collect::<String>()));
        let all = subjects(n);
        let first = subject(0);
        let filtered = |r: usize| {
            (r..n)
                .step_by(4)
                .map(|i| vec![var(subject(i))])
                .collect::<answer::Rows>()
        };
        let check = match name {
            "select/s" => Check::new(
                format!("SELECT ?p ?o WHERE {{ {first} ?p ?o }}"),
                "p o",
                vec![
                    vec![var(iri("p")), var(item(0))],
                    vec![var(iri("next")), var(subject(1))],
                    vec![var(iri("label")), var("\"even\"")],
                ],
            ),
            "select/p" => Check::new("SELECT ?s WHERE {?s <urn:p> ?o}", "s", all),
            "select/o" => Check::new("SELECT ?s WHERE {?s ?p <urn:v0>}", "s", filtered(0)),
            "select/sp" => Check::new(
                format!("SELECT ?v WHERE {{ {first} <urn:p> ?v }}"),
                "v",
                vec![vec![var(item(0))]],
            ),
            "select/po" => Check::new("SELECT ?s WHERE {?s <urn:p> <urn:v1>}", "s", filtered(1)),
            "select/scan" => Check::new(
                "SELECT ?s ?p ?o WHERE {?s ?p ?o}",
                "s p o",
                (0..n)
                    .flat_map(|i| {
                        let mut rows = vec![
                            vec![var(subject(i)), var(iri("p")), var(item(i))],
                            vec![var(subject(i)), var(iri("next")), var(subject(i ^ 1))],
                        ];
                        if i.is_multiple_of(2) {
                            rows.push(vec![var(subject(i)), var(iri("label")), var("\"even\"")])
                        }
                        rows
                    })
                    .collect(),
            ),
            "select/limit" => Check::new(
                "SELECT ?s WHERE {?s <urn:p> ?o} ORDER BY ?s LIMIT 10",
                "s",
                subjects(10),
            )
            .ordered(),
            "join/star" => Check::new(
                "SELECT ?s ?v ?next WHERE {?s <urn:p> ?v ; <urn:next> ?next ; <urn:label> \"even\"}",
                "s v next",
                (0..n)
                    .step_by(2)
                    .map(|i| vec![var(subject(i)), var(item(i)), var(subject(i ^ 1))])
                    .collect(),
            ),
            "join/chain" => Check::new(
                "SELECT ?s ?v WHERE {?s <urn:next> ?x . ?x <urn:p> ?v}",
                "s v",
                (0..n)
                    .map(|i| vec![var(subject(i)), var(item(i ^ 1))])
                    .collect(),
            ),
            "join/cycle" => Check::new(
                "SELECT ?s WHERE {?s <urn:next> ?x . ?x <urn:next> ?s}",
                "s",
                all,
            ),
            "join/optional" => Check::new(
                "SELECT ?s ?l WHERE {?s <urn:p> ?v OPTIONAL {?s <urn:label> ?l}}",
                "s l",
                (0..n)
                    .map(|i| vec![var(subject(i)), (i % 2 == 0).then(|| "\"even\"".into())])
                    .collect(),
            ),
            "join/union" => Check::new(
                "SELECT ?s WHERE {{?s <urn:p> ?v} UNION {?s <urn:label> ?l}}",
                "s",
                all.into_iter()
                    .chain((0..n).step_by(2).map(|i| vec![var(subject(i))]))
                    .collect(),
            ),
            "join/cross" => Check::new(
                "SELECT ?s WHERE {GRAPH <urn:g0> {?s <urn:key> ?s} GRAPH <urn:g1> {?x <urn:key> ?x} ?s <urn:next> ?x}",
                "s",
                (0..n).step_by(8).map(|i| vec![var(subject(i))]).collect(),
            ),
            "aggregate/count" => Check::new(
                "SELECT (COUNT(*) AS ?n) WHERE {?s ?p ?o}",
                "n",
                vec![vec![int(n * 5 / 2)]],
            ),
            "aggregate/distinct" => Check::new(
                "SELECT DISTINCT ?o WHERE {?s <urn:p> ?o}",
                "o",
                (0..4).map(|i| vec![var(item(i))]).collect(),
            ),
            "aggregate/group" => Check::new(
                "SELECT ?v (COUNT(*) AS ?n) WHERE {?s <urn:p> ?v} GROUP BY ?v",
                "v n",
                (0..4).map(|i| vec![var(item(i)), int(n / 4)]).collect(),
            ),
            "aggregate/order" => Check::new(
                "SELECT ?s WHERE {?s <urn:p> ?v} ORDER BY DESC(?s)",
                "s",
                all.into_iter().rev().collect(),
            )
            .ordered(),
            "named/fixed" => Check::new(
                "SELECT ?s WHERE {GRAPH <urn:g3> {?s <urn:key> ?s}}",
                "s",
                (3..n).step_by(8).map(|i| vec![var(subject(i))]).collect(),
            ),
            "named/variable" => Check::new(
                "SELECT ?g ?s WHERE {GRAPH ?g {?s <urn:key> ?s}}",
                "g s",
                (0..n)
                    .map(|i| vec![var(group(i)), var(subject(i))])
                    .collect(),
            ),
            "named/from" => Check::new(
                "SELECT ?s FROM <urn:g0> FROM <urn:g1> WHERE {?s <urn:key> ?s}",
                "s",
                (0..n)
                    .filter(|i| i % 8 < 2)
                    .map(|i| vec![var(subject(i))])
                    .collect(),
            ),
            "named/explicit" => Check::new(
                "SELECT ?g ?s FROM NAMED <urn:g0> FROM NAMED <urn:g1> WHERE {GRAPH ?g {?s <urn:key> ?s}}",
                "g s",
                (0..n)
                    .filter(|i| i % 8 < 2)
                    .map(|i| vec![var(group(i)), var(subject(i))])
                    .collect(),
            ),
            _ => bail!("unknown query {name}"),
        };
        self.read(check);
        Ok(())
    }
}
fn triples(n: usize, graph: bool) -> String {
    (0..n)
        .map(|i| {
            let t = format!("{} <urn:p> {} .", subject(i), item(i));
            if graph {
                format!("GRAPH <urn:part{}> {{ {t} }}\n", i % 100)
            } else {
                t + "\n"
            }
        })
        .collect()
}
fn state(n: usize) -> Check {
    Check::new(
        "SELECT ?s ?p ?o WHERE {?s ?p ?o}",
        "s p o",
        (0..n)
            .map(|i| vec![var(subject(i)), var(iri("p")), var(item(i))])
            .collect(),
    )
}
fn serial(i: usize) -> String {
    format!("INSERT DATA {{ {} <urn:p> {} }}", subject(i), item(i))
}
fn batch(ops: &[String]) -> Result<Job> {
    let mut j = Job::update(serde_json::to_vec(ops)?);
    j.kind = "vnd.s3graph.sparql-batch+json";
    Ok(j)
}

pub fn build(name: &str, opts: &Options) -> Result<Trial> {
    let mut t = Trial::new();
    let n = opts.size();
    let count = opts.operations as usize;
    let mut end = None;
    let one = serial(0);
    match name {
        "insert/one" | "insert/batch" | "insert/bulk" | "insert/duplicate" | "insert/graphs" => {
            let size = match name {
                "insert/one" => 1,
                "insert/batch" => 32,
                "insert/graphs" => 100,
                _ => n,
            };
            let graphs = name == "insert/graphs";
            let body = format!("INSERT DATA {{ {} }}", triples(size, graphs));
            if name == "insert/duplicate" {
                t.seed.push(Job::update(body.clone()))
            }
            t.write(body);
            if graphs {
                t.checks.push(Check::new(
                    "SELECT ?g ?s ?p ?o WHERE {GRAPH ?g {?s ?p ?o}}",
                    "g s p o",
                    (0..size)
                        .map(|i| {
                            vec![
                                var(iri(format!("part{i}"))),
                                var(subject(i)),
                                var(iri("p")),
                                var(item(i)),
                            ]
                        })
                        .collect(),
                ));
            } else {
                end = Some(size)
            }
        }
        "insert/long" => {
            let value = "x".repeat(60 * 1024);
            t.write(format!("INSERT DATA {{<urn:s> <urn:p> \"{value}\"}}"));
            t.checks.push(Check::new(
                "SELECT ?s ?p ?o WHERE {?s ?p ?o}",
                "s p o",
                vec![vec![
                    var(iri("s")),
                    var(iri("p")),
                    var(format!("\"{value}\"")),
                ]],
            ))
        }
        "update/subject" | "update/where" | "update/bulk" => {
            t.seed.push(Job::nq(triples(n, false)));
            let pattern = match name {
                "update/subject" => "FILTER(?s = <urn:s00000000>)",
                "update/where" => "FILTER(?v = <urn:v0>)",
                _ => "",
            };
            t.write(format!("DELETE {{?s <urn:p> ?v}} INSERT {{?s <urn:p> <urn:new>}} WHERE {{?s <urn:p> ?v {pattern}}}"));
            let mut q = state(n);
            for (i, r) in q.rows.iter_mut().enumerate() {
                if match name {
                    "update/subject" => i == 0,
                    "update/where" => i % 4 == 0,
                    _ => true,
                } {
                    r[2] = var(iri("new"));
                }
            }
            t.checks.push(q)
        }
        "update/graphs" | "delete/clear" | "delete/drop" => {
            t.seed.push(Job::update("INSERT DATA {GRAPH <urn:a> {<urn:k> <urn:p> <urn:v>} GRAPH <urn:b> {<urn:z> <urn:p> <urn:v>}}"));
            t.write(match name {
                "delete/drop"=>"DROP GRAPH <urn:a>",
                "delete/clear"=>"CLEAR GRAPH <urn:a>",
                _=>"DELETE {GRAPH <urn:a> {?s ?p ?o}} INSERT {GRAPH <urn:b> {?s ?p ?o}} WHERE {GRAPH <urn:a> {?s ?p ?o}}",
            });
            let mut rows = vec![vec![
                var(iri("b")),
                var(iri("z")),
                var(iri("p")),
                var(iri("v")),
            ]];
            if name == "update/graphs" {
                rows.push(vec![
                    var(iri("b")),
                    var(iri("k")),
                    var(iri("p")),
                    var(iri("v")),
                ]);
            }
            t.checks.push(Check::new(
                "SELECT ?g ?s ?p ?o WHERE {GRAPH ?g {?s ?p ?o}}",
                "g s p o",
                rows,
            ));
            if name != "update/graphs" {
                let mut names = vec![vec![var(iri("b"))]];
                if name == "delete/clear" {
                    names.push(vec![var(iri("a"))])
                }
                t.checks
                    .push(Check::new("SELECT ?g WHERE {GRAPH ?g {}}", "g", names));
            }
        }
        "delete/one" | "delete/where" => {
            t.seed.push(Job::nq(triples(n, false)));
            let mut q = state(n);
            if name == "delete/one" {
                t.write(one.replace("INSERT", "DELETE"));
                q.rows.remove(0);
            } else {
                t.write("DELETE WHERE {?s <urn:p> <urn:v0>}");
                q.rows.retain(|r| r[2] != var(iri("v0")));
            }
            t.checks.push(q)
        }
        "tx/retry" | "tx/conflict" => {
            let j = Job::update(one).key("receipt".into());
            t.seed.push(j.clone());
            if name == "tx/retry" {
                t.jobs.push(Job { replay: true, ..j });
            } else {
                t.reject = true;
                t.jobs.push(Job::update(serial(1)).key("receipt".into()));
            }
            end = Some(1)
        }
        "tx/batch" | "workflow/atomic12" | "workflow/serial12" => {
            let size = if name == "tx/batch" { 2 } else { 12 };
            let group = (0..size).map(serial).collect::<Vec<_>>();
            if name == "workflow/serial12" {
                t.jobs.extend(group.into_iter().map(Job::update))
            } else {
                t.jobs.push(batch(&group)?);
            }
            end = Some(size)
        }
        "tx/read-own" => {
            t.jobs.push(batch(&[one,"INSERT { <urn:s00000001> <urn:p> <urn:v1> } WHERE { <urn:s00000000> <urn:p> <urn:v0> }".into()])?);
            end = Some(2)
        }
        "maintenance/history"
        | "maintenance/restore"
        | "maintenance/gc"
        | "maintenance/compact" => {
            for i in 0..8 {
                t.seed.push(Job::update(serial(i)))
            }
            match name {
                "maintenance/history" => {
                    t.route = Some("query?version=1");
                    t.read(state(1));
                    end = Some(8);
                }
                "maintenance/restore" => {
                    t.route = Some("api/restore?version=1&expected=8");
                    t.write("");
                    end = Some(1);
                }
                "maintenance/gc" => {
                    t.maintenance = Some(vec!["gc", "--keep", "1"]);
                    end = Some(8)
                }
                _ => {
                    t.maintenance = Some(vec!["compact", "--id", "compact"]);
                    end = Some(8)
                }
            }
        }
        "stream/upload" | "stream/download" => {
            let size = opts.stream_mib as usize * 1024;
            let literal = "y".repeat(1024);
            let j = Job::nq(
                (0..size)
                    .map(|i| format!("{} <urn:p> \"{literal}\" .\n", subject(i)))
                    .collect::<String>(),
            );
            let q = Check::new(
                "SELECT ?s ?o WHERE {?s <urn:p> ?o}",
                "s o",
                (0..size)
                    .map(|i| vec![var(subject(i)), var(format!("\"{literal}\""))])
                    .collect(),
            );
            if name == "stream/upload" {
                t.jobs.push(j);
                t.checks.push(q)
            } else {
                t.seed.push(j);
                t.read(q)
            }
        }
        "concurrent/read" | "multi/read" => {
            t.clients = opts.clients as usize;
            t.seed.push(Job::nq(triples(n, false)));
            let q = Check::new(
                "SELECT ?v WHERE { <urn:s00000000> <urn:p> ?v }",
                "v",
                vec![vec![var(item(0))]],
            );
            t.jobs = vec![q.job.clone(); count];
            t.result = Some(q);
        }
        "concurrent/counter" => {
            t.clients = opts.clients as usize;
            t.seed
                .push(Job::update("INSERT DATA { <urn:count> <urn:p> 0 }"));
            t.jobs = vec![
                Job::update(
                    "DELETE {<urn:count> <urn:p> ?n} INSERT {<urn:count> <urn:p> ?v} WHERE {<urn:count> <urn:p> ?n BIND(?n + 1 AS ?v)}"
                );
                count
            ];
            t.checks.push(Check::new(
                "SELECT ?v WHERE {<urn:count> <urn:p> ?v}",
                "v",
                vec![vec![int(count)]],
            ));
        }
        "concurrent/graphs"
        | "concurrent/hot"
        | "concurrent/mixed90"
        | "concurrent/mixed50"
        | "concurrent/distributed"
        | "multi/owners"
        | "multi/contended"
        | "multi/mixed90"
        | "multi/mixed50" => {
            t.clients = opts.clients as usize;
            let ratio = match name {
                "concurrent/mixed90" | "multi/mixed90" => 10,
                "concurrent/mixed50" | "multi/mixed50" => 2,
                _ => 1,
            };
            t.seed.push(Job::update(one));
            let mut rows = vec![];
            for i in 0..count {
                if i % ratio == 0 {
                    let graph = match name {
                        "concurrent/hot" | "multi/contended" => 0,
                        // Connection i % clients is routed to server i % instances within each wave.
                        "multi/owners" => i % t.clients % usize::from(opts.instances),
                        _ => i,
                    };
                    let g = iri(format!("g{graph}"));
                    let s = subject(i);
                    t.write(format!(
                        "INSERT DATA {{ GRAPH {g} {{ {s} <urn:p> <urn:value> }} }}"
                    ));
                    rows.push(vec![var(g), var(s), var(iri("p")), var(iri("value"))]);
                } else {
                    t.jobs
                        .push(Job::select("SELECT ?s WHERE { ?s <urn:p> <urn:v0> }"));
                }
            }
            t.checks.push(Check::new(
                "SELECT ?g ?s ?p ?o WHERE {GRAPH ?g {?s ?p ?o}}",
                "g s p o",
                rows,
            ));
            if ratio > 1 {
                t.result = Some(Check::new("", "s", subjects(1)))
            }
        }
        "layout/lookup" => {
            let layout = Layout::new(&opts.layout);
            let last = layout.rows - 1;
            t.layout = Some(layout);
            t.read(Check::new(
                format!(
                    "SELECT ?g ?o WHERE {{ GRAPH ?g {{ {} <urn:p> ?o }} }}",
                    subject(last)
                ),
                "g o",
                vec![vec![var(layout.graph(last)), var(item(last))]],
            ));
        }
        _ => t.reads(name, n)?,
    }
    if let Some(n) = end {
        t.checks.push(state(n));
    }
    for (i, j) in t.seed.iter_mut().chain(&mut t.jobs).enumerate() {
        if !j.query() && j.id.is_none() {
            j.id = Some(format!("op-{i}"))
        }
    }
    Ok(t)
}

/// Rows, graph count and commits vary independently from query selectivity.
/// Build one upload at a time so the 10M-row fixture never lives in the driver.
#[derive(Clone, Copy)]
pub struct Layout {
    rows: usize,
    graphs: usize,
    batch: usize,
    zipf: bool,
}
impl Layout {
    fn new(name: &str) -> Self {
        let (rows, graphs, batch) = match name {
            "small" => (100_000, 1, 100_000),
            "fragmented" => (100_000, 10_000, 100_000),
            "medium" | "zipf" => (1_000_000, 100, 100_000),
            "large" => (10_000_000, 1000, 100_000),
            "history" => (1_000_000, 1, 1000),
            _ => (1000, 1, 1000),
        };
        Self {
            rows,
            graphs,
            batch,
            zipf: name == "zipf",
        }
    }
    fn graph_id(self, i: usize) -> usize {
        if !self.zipf {
            return i % self.graphs;
        }
        // Stratified quantiles of the discrete Zipf CDF (weights 1/rank).
        static CDF: std::sync::OnceLock<Vec<u64>> = std::sync::OnceLock::new();
        let cdf = CDF.get_or_init(|| {
            let mut total = 0;
            (1..=100)
                .map(|rank| {
                    total += 1_000_000 / rank;
                    total
                })
                .collect()
        });
        let q = ((i as u64 * 7919) % self.rows as u64) * cdf[99] / self.rows as u64;
        cdf.partition_point(|&v| v <= q)
    }
    fn graph(self, i: usize) -> String {
        iri(format!("layout-{}", self.graph_id(i)))
    }
    pub fn load(self, server: &Server, remote: bool) -> Result<()> {
        let mut expected = vec![0usize; self.graphs];
        for (index, start) in (0..self.rows).step_by(self.batch).enumerate() {
            use std::fmt::Write as _;
            let mut nq = String::new();
            for i in start..self.rows.min(start + self.batch) {
                expected[self.graph_id(i)] += 1;
                writeln!(nq, "{} <urn:p> {} {} .", subject(i), item(i), self.graph(i))?;
            }
            let reply = server.conns[0].send(&Job::nq(nq).key(format!("batch-{index}")))?;
            if let Receipt::Numbered(v) = receipt(&reply, remote)? {
                ensure!(v == index as u64 + 1);
            }
        }
        let check = Check::new(
            "SELECT ?g (COUNT(*) AS ?n) WHERE {GRAPH ?g {?s ?p ?o}} GROUP BY ?g",
            "g n",
            expected
                .into_iter()
                .enumerate()
                .map(|(g, n)| vec![var(iri(format!("layout-{g}"))), int(n)])
                .collect(),
        );
        check.verify(&server.one(&check.job)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalogue_is_unique_and_builds() {
        let Action::Suite(opts) = Cli::parse_from([
            "bench-run",
            "suite",
            "--base",
            "a",
            "--candidate",
            "b",
            "--samples",
            "sample",
        ])
        .command
        else {
            unreachable!()
        };
        assert_eq!(CASES.len(), 60);
        assert_eq!(CASES.iter().collect::<HashSet<_>>().len(), CASES.len());
        for case in opts.selected().unwrap() {
            let trial = build(case, &opts).unwrap();
            assert!(!trial.jobs.is_empty() || trial.maintenance.is_some());
            assert!(trial.result.is_some() || !trial.checks.is_empty());
            assert!(trial.jobs.iter().all(|j| j.query() || j.id.is_some()));
        }
    }
    #[test]
    fn duplicate_loss_and_wrong_order_fail() -> Result<()> {
        let response=br#"{"head":{"vars":["s"]},"results":{"bindings":[{"s":{"type":"uri","value":"urn:s00000001"}},{"s":{"type":"uri","value":"urn:s00000000"}}]}}"#;
        let mut q = Check::new("", "s", subjects(2));
        q.verify(response)?;
        q.ordered = true;
        assert!(q.verify(response).is_err());
        q.ordered = false;
        q.rows[1] = q.rows[0].clone();
        assert!(q.verify(response).is_err());
        Ok(())
    }
}
