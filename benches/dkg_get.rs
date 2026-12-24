//! Transactional replay of the pinned public DKG testnet fixture.
//! All data stays in the caller's local workspace or a temporary loopback prefix.
use anyhow::{Context, Result, ensure};
use s3graph::tx::{Database, Options};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs, path::Path, time::Instant};

const N: usize = 544;
const TOTAL: u64 = 2_523_009;
const GRAPH: usize = 294;
const INPUT: &str = "2fc3b5f5e660a32df320d64383135b2e04e1ca08c123c8ee3c9955a85d76c72d";
fn inventory(input: &Path) -> Result<Vec<(String, u64)>> {
    let files: Vec<(String, u64)> =
        serde_json::from_slice(&fs::read(input.join("inventory.json"))?)?;
    ensure!(
        files.len() == N
            && files
                .iter()
                .all(|(k, _)| k.len() == 64 && k.bytes().all(|x| x.is_ascii_hexdigit()))
    );
    Ok(files)
}
fn pack_target(mode: &str) -> Option<u32> {
    match mode {
        "packed" | "packed-rdf" => Some(s3graph::tx::DEFAULT_OBJECT_BYTES),
        "packed-64k" => Some(64 << 10),
        "packed-256k" => Some(256 << 10),
        "packed-1m" => Some(1 << 20),
        _ => None,
    }
}
fn options(mode: &str) -> Options {
    if matches!(mode, "default" | "default-rdf") || pack_target(mode).is_some() {
        return Options::default();
    }
    Options {
        cache_bytes: if matches!(mode, "all" | "cache") {
            8 << 20
        } else {
            0
        },
        lazy: matches!(mode, "lazy" | "all"),
    }
}
fn build(input: &Path, dest: &Path, mode: &str) -> Result<()> {
    ensure!(matches!(mode, "base" | "lazy"));
    let files = inventory(input)?;
    fs::create_dir(dest)?;
    let db = Database::local_with_options(dest, options(mode))?;
    let start = Instant::now();
    let mut digest = Sha256::new();
    let mut count = 0u64;
    for (i, (key, size)) in files.iter().enumerate() {
        let text = fs::read_to_string(input.join(format!("nt/{i:04}.nt")))?;
        ensure!(text.len() as u64 == *size, "size at {i}");
        let graph = format!("<urn:sha256:{key}>");
        for line in text.lines() {
            let row = line
                .strip_suffix(" .")
                .context("expected canonical N-Triples")?;
            digest.update(row.as_bytes());
            digest.update(b" ");
            digest.update(graph.as_bytes());
            digest.update(b" .\n");
            count += 1;
        }
        let request = format!("INSERT DATA {{ GRAPH {graph} {{\n{text}}} }}");
        let c = db
            .update(&format!("source-{i}"), &request)
            .with_context(|| format!("loading snapshot {i}"))?;
        ensure!(c.version == i as u64 + 1);
        if i % 50 == 0 {
            eprintln!("{mode} loaded {} graphs", i + 1);
        }
    }
    ensure!(
        hex::encode(digest.finalize()) == INPUT && count == TOTAL,
        "different source corpus"
    );
    let snap = db.snapshot(None)?;
    let cat = &snap.reader.catalog;
    ensure!(cat.segment_count() == N && cat.graph_count() == N);
    let n: u64 = (0..N)
        .flat_map(|i| cat.sections(i))
        .map(|s| s.triples)
        .sum();
    ensure!(n == TOTAL);
    let mut data = 0;
    let mut packs = 0;
    for item in fs::read_dir(dest)? {
        let f = item?;
        let name = f.file_name();
        let name = name.to_str().unwrap();
        if name.starts_with("tx-data-") {
            data += f.metadata()?.len()
        }
        if name.starts_with("tx-version-") {
            packs += f.metadata()?.len()
        }
    }
    println!(
        "{}",
        json!({"mode":mode,"graphs":N,"quads":n,"seconds":start.elapsed().as_secs_f64(),"data_bytes":data,"pack_bytes":packs,"io":db.take_io(),"input":INPUT})
    );
    Ok(())
}

fn verify(input: &Path, dest: &Path, mode: &str) -> Result<()> {
    use oxrdf::{NamedNode, Term};
    use s3graph::spareval::QueryableDataset;
    let db = Database::local_with_options(dest, options(mode))?;
    let mut snap = db.snapshot(None)?;
    ensure!(snap.reader.catalog.graph_count() == N && snap.reader.catalog.segment_count() == N);
    if pack_target(mode).is_some() {
        ensure!(snap.reader.catalog.object_count() < N);
    }
    let rd = &mut snap.reader;
    rd.set_cache_mib(8)?;
    let mut count = 0u64;
    let mut digest = Sha256::new();
    for (i, (key, _)) in inventory(input)?.iter().enumerate() {
        let g = Term::NamedNode(NamedNode::new(format!("urn:sha256:{key}"))?);
        let text = fs::read_to_string(input.join(format!("nt/{i:04}.nt")))?;
        let mut expected = Vec::new();
        for line in text.lines() {
            expected.push(Sha256::digest(line.as_bytes()));
            digest.update(line.strip_suffix(" .").context("invalid row")?.as_bytes());
            digest.update(format!(" {g} .\n").as_bytes());
        }
        let mut actual = vec![];
        rd.replay();
        for row in (&*rd).internal_quads_for_pattern(None, None, None, Some(Some(&g))) {
            let row = row?;
            ensure!(row.graph_name.as_ref() == Some(&g));
            actual.push(Sha256::digest(
                format!("{} {} {} .", row.subject, row.predicate, row.object).as_bytes(),
            ));
        }
        expected.sort_unstable();
        actual.sort_unstable();
        ensure!(actual == expected, "graph {i} failed full comparison");
        count += actual.len() as u64;
    }
    ensure!(count == TOTAL && hex::encode(digest.finalize()) == INPUT);
    println!(
        "{}",
        json!({"mode":mode,"verified":count,"input":INPUT,"graphs":N})
    );
    Ok(())
}
// Shared three-line protocol with the embedded Oxigraph and Blazegraph
// runners. A fresh process does exactly one open and two materializations.
fn pair(case: &Case, dest: &Path, mode: &str) -> Result<()> {
    ensure!(matches!(mode, "prepared" | "text" | "split"));
    ensure!(dest.join("HEAD").is_file());
    let start = Instant::now();
    let db = Database::local(dest)?;
    let mut prepared = None;
    let mut full = None;
    if mode == "prepared" {
        prepared = Some(db.prepare_query(None, &case.text, false)?);
    } else {
        let mut snapshot = db.snapshot(None)?;
        if mode == "split" {
            snapshot.reader.policy.max_range_bytes = 0;
        }
        full = Some(snapshot);
    }
    println!("{}", start.elapsed().as_nanos());
    let open = db.take_io();
    for _ in 0..2 {
        let start = Instant::now();
        let answer = match &prepared {
            Some(q) => q.execute()?,
            None => full.as_ref().unwrap().query(&case.text)?,
        };
        let elapsed = start.elapsed().as_nanos();
        let io = db.take_io();
        let m = if let Some(q) = &mut prepared {
            let m = q.metrics();
            q.replay();
            m
        } else {
            let r = &mut full.as_mut().unwrap().reader;
            let m = r.metrics();
            r.replay();
            m
        };
        let Answer::Select { vars, rows } = answer else {
            anyhow::bail!("expected SELECT")
        };
        println!(
            "{}",
            json!([elapsed,vars,rows,{"open":open,"io":io,"metrics":m}])
        );
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    if args.get(1).is_none_or(|s| s.starts_with('-')) {
        return Ok(());
    }
    if args[1] == "insert-audit" {
        return chunks::audit(Path::new(args.get(2).context("expected large.nt")?));
    }
    ensure!(args.len() >= 5, "expected action mode input fixture");
    let input = Path::new(&args[3]);
    let dest = Path::new(&args[4]);
    match args[1].as_str() {
        "read-stage" => read_pair::stage(&args[2], input, dest),
        "read-worker" => read_pair::worker(&args[2], &args[3], dest),
        "insert-disk" | "insert-minio" | "insert-rustfs" => insert(&args, false),
        "scale-disk" | "scale-minio" | "scale-rustfs" => insert(&args, true),
        "preloaded" => chunks::run(&args[2], input, dest, None),
        "chunks" => chunks::run(
            &args[2],
            input,
            dest,
            Some(args.get(5).context("missing chunk size in MiB")?.parse()?),
        ),
        "mutate" => mutations(&args[2], input, dest),
        "pair-fixed" => pair(&cases(input)?[0], dest, &args[2]),
        "pair-variable" => pair(&cases(input)?[1], dest, &args[2]),
        "build" => build(input, dest, &args[2]),
        "verify" => verify(input, dest, &args[2]),
        backend => run(backend, &args[2], input, dest),
    }
}

#[path = "support/bindings.rs"]
mod bindings;
#[path = "support/dkg_chunks.rs"]
mod chunks;
#[path = "support/rss.rs"]
mod memory;
#[allow(dead_code)]
#[path = "support/minio.rs"]
mod minio;
#[path = "support/read_pair.rs"]
mod read_pair;
use minio::LocalS3;
use rayon::prelude::*;
use reqwest::{Method, header};
use s3graph::{query::Answer, tx::Maintenance};
use std::collections::BTreeMap;

struct Case {
    label: &'static str,
    text: String,
    rows: usize,
    answer: &'static str,
}
fn cases(input: &Path) -> Result<[Case; 2]> {
    let load = |name: &str, pin: &str| -> Result<String> {
        let raw = fs::read_to_string(input.join(format!("{name}.rq")))?;
        ensure!(
            hex::encode(Sha256::digest(raw.as_bytes())) == pin,
            "query mismatch"
        );
        Ok(raw)
    };
    Ok([
        Case {
            label: "fixed",
            rows: 101,
            text: load(
                "fixed",
                "ec5e2e97dfd57f3a95dbae291ec97b2f07517a324dceaee9df33175edd61269f",
            )?,
            answer: "15247a2c20e8621ee3ddaa73f87a041671a5165b25a5f6d5ded262dafe5c893d",
        },
        Case {
            label: "variable",
            rows: 1645,
            text: load(
                "variable",
                "239ede4d3363b5bd8ad6d76070a3e3c2902fd24fdab072b85007933c7bc83b73",
            )?,
            answer: "81df32fed42a21f86057bd9cb0e447ffc5f027aea5634a2316d1ec794c1d4600",
        },
    ])
}
fn check(case: &Case, out: Answer) -> Result<Vec<Vec<Option<String>>>> {
    let Answer::Select { mut rows, vars } = out else {
        anyhow::bail!("expected SELECT")
    };
    ensure!(if case.label == "fixed" {
        vars == ["s", "name"]
    } else {
        vars == ["g", "s", "name"]
    });
    rows.sort();
    ensure!(
        rows.len() == case.rows && bindings::digest(&rows)? == case.answer,
        "{} bindings differ",
        case.label
    );
    Ok(rows)
}

struct Trial<'a> {
    db: Database,
    backend: &'a str,
    mode: &'a str,
    trial: usize,
}
impl Trial<'_> {
    fn log(&self, op: &str, values: serde_json::Value) {
        println!(
            "{}",
            json!({"backend":self.backend,"mode":self.mode,"trial":self.trial,
                             "op":op,"values":values})
        );
    }
    fn read(&self, op: &str, v: Option<u64>, case: &Case, cold: bool) -> Result<()> {
        let db = &self.db;
        if cold {
            db.clear_metadata_cache();
        }
        db.take_io();
        let start = Instant::now();
        let mut q = db.prepare_query(v, &case.text, false)?;
        let open_us = start.elapsed().as_micros();
        let open = db.take_io();
        let version = q.version;
        let candidates = q.candidate_segments();
        let mut runs = vec![];
        for phase in ["first", "warm"] {
            let start = Instant::now();
            let answer = q.execute()?;
            let us = start.elapsed().as_micros();
            let io = db.take_io();
            let m = q.metrics();
            check(case, answer)?;
            runs.push(json!({"phase":phase,"us":us,"io":io,"decoded":m.decoded,
                             "dictionary_decoded":m.dictionary_decoded,"touched":m.segments_touched,"objects":m.touched,"gap_bytes":m.gap_bytes,"copied":m.copied}));
            q.replay();
        }
        let start = Instant::now();
        drop(q);
        let close_us = start.elapsed().as_micros();
        self.log(
            op,
            json!({"query":case.label,"version":version,"candidates":candidates,
            "rows":case.rows,"answer":case.answer,"open_us":open_us,"open":open,
            "runs":runs,"close_us":close_us,"close":db.take_io()}),
        );
        Ok(())
    }
    fn maintenance(&self, op: &str) -> Result<bool> {
        let mode = self.mode;
        if let Some(target) = pack_target(mode)
            && op == "original_maintenance"
        {
            self.db.take_io();
            let start = Instant::now();
            let commit = self.db.pack(op, target)?;
            self.log(
                op,
                json!({"us":start.elapsed().as_micros(),"io":self.db.take_io(),"commit":commit}),
            );
            return Ok(commit.is_some());
        }
        let policy = Maintenance {
            small_segments: if matches!(mode, "rdf" | "all" | "default-rdf" | "packed-rdf") {
                8
            } else {
                0
            },
            catalog_packs: if matches!(mode, "metadata" | "all") {
                4
            } else {
                0
            },
        };
        if policy.small_segments == 0 && policy.catalog_packs == 0 {
            return Ok(false);
        }
        self.db.take_io();
        let start = Instant::now();
        let c = self.db.maintain(op, policy)?;
        let us = start.elapsed().as_micros();
        self.log(op, json!({"us":us,"io":self.db.take_io(),"commit":c}));
        Ok(c.is_some())
    }
    fn layout(&self, label: &str, expected: usize) -> Result<()> {
        let snap = self.db.snapshot(None)?;
        let c = &snap.reader.catalog;
        ensure!(c.graph_count() == N && c.segment_count() == expected);
        let n: u64 = (0..expected)
            .flat_map(|i| c.sections(i))
            .map(|s| s.triples)
            .sum();
        ensure!(n == TOTAL);
        self.log(
            label,
            json!({"version":snap.version,"segments":expected,"objects":c.object_count(),"graphs":N,"quads":n,
            "active_data_bytes":(0..expected).map(|i|c.segment_bytes(i)).sum::<u64>()}),
        );
        Ok(())
    }
    fn run(&self, input: &Path) -> Result<()> {
        let db = &self.db;
        let queries = cases(input)?;
        let fixed = &queries[0];
        let graph = format!("<urn:sha256:{}>", inventory(input)?[GRAPH].0);
        ensure!(fixed.text.contains(&graph));
        let file = fs::read_to_string(input.join(format!("nt/{GRAPH:04}.nt")))?;
        let lines = file.lines().collect::<Vec<_>>();
        ensure!(lines.len() == 804);
        let metadata = matches!(self.mode, "metadata" | "all");
        let rdf = matches!(self.mode, "rdf" | "all" | "default-rdf" | "packed-rdf");
        // Uniform, untimed full open establishes the client's connections.
        self.layout("seed", N)?;
        let packed = pack_target(self.mode).is_some();
        ensure!(self.maintenance("original_maintenance")? == (metadata || packed));
        if packed {
            let snap = db.snapshot(None)?;
            let c = &snap.reader.catalog;
            ensure!(c.object_count() < N);
            let physical: u64 = c.object_sizes().sum();
            ensure!(physical == (0..N).map(|i| c.segment_bytes(i)).sum::<u64>());
            let diff = db.diff(N as u64, snap.version)?;
            ensure!(
                diff.added.is_empty()
                    && diff.removed.is_empty()
                    && diff.created_graphs.is_empty()
                    && diff.dropped_graphs.is_empty()
            );
        }
        self.layout("original_layout", N)?;
        for case in &queries {
            self.read("original", None, case, true)?;
            self.read("reopen", None, case, false)?;
        }
        self.read("historical", Some((GRAPH + 1) as u64), fixed, true)?;
        // Reset the active roots in every mode. Keep the receipt and history
        // trees so that the original data remains independently accessible.
        // In the packed treatments, keep the packed neighbours during updates.
        db.restore("reset", N as u64 + u64::from(packed))?;
        let mut costs = Vec::new();
        for i in 0..16 {
            let batch = lines[lines.len() * i / 16..lines.len() * (i + 1) / 16].join("\n");
            let clear = if i == 0 {
                format!("CLEAR GRAPH {graph}; ")
            } else {
                String::new()
            };
            let update = format!("{clear}INSERT DATA {{ GRAPH {graph} {{\n{batch}\n}} }}");
            if i == 15 {
                db.clear_metadata_cache();
                drop(db.prepare_query(None, &fixed.text, false)?);
            }
            db.take_io();
            let t = Instant::now();
            db.update(&format!("replay-{i}"), &update)?;
            costs.push(json!({"us":t.elapsed().as_micros(),"io":db.take_io()}));
        }
        self.log("replay", json!(costs));
        self.read("newer", None, fixed, false)?;
        self.layout("fragmented_layout", N + 15)?;
        let fragmented = db.snapshot(None)?.version;
        ensure!(self.maintenance("replay_maintenance")? == (metadata || rdf));
        self.layout("final_layout", if rdf { N } else { N + 15 })?;
        for case in &queries {
            self.read("final", None, case, true)?;
            self.read("final_reopen", None, case, false)?;
        }
        let latest = db.snapshot(None)?.version;
        self.read("before_maintenance", Some(fragmented), fixed, true)?;
        self.read("original_version", Some(N as u64), &queries[1], true)?;
        for version in [fragmented, latest] {
            let diff = db.diff(N as u64, version)?;
            ensure!(
                diff.added.is_empty()
                    && diff.removed.is_empty()
                    && diff.created_graphs.is_empty()
                    && diff.dropped_graphs.is_empty()
            );
        }
        self.log(
            "verified",
            json!({"latest":latest,"fragmented":fragmented,"rdf_diff":0}),
        );
        Ok(())
    }
}

fn keys(dir: &Path) -> Result<BTreeMap<String, u64>> {
    let mut result = BTreeMap::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let name = e
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("bad key"))?;
        if name.starts_with('.') {
            continue;
        }
        let allowed = ["tx-data-", "tx-version-"].iter().any(|prefix| {
            name.strip_prefix(prefix)
                .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        });
        ensure!(
            (name == "HEAD" || allowed) && e.file_type()?.is_file(),
            "unexpected fixture key"
        );
        result.insert(name, e.metadata()?.len());
    }
    ensure!(result.get("HEAD") == Some(&96));
    Ok(result)
}
fn remote(
    backend: &str,
    dir: &Path,
    files: &BTreeMap<String, u64>,
    opts: Options,
    trial: usize,
    run: impl FnOnce(&dyn Fn() -> Result<Database>) -> Result<()>,
) -> Result<()> {
    staged(backend, dir, files, trial, |nonce| {
        run(&|| Database::s3_with_options(LocalS3::config(nonce)?.s3, opts))
    })
}

fn staged(
    backend: &str,
    dir: &Path,
    files: &BTreeMap<String, u64>,
    trial: usize,
    run: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    minio::require_backend(backend)?;
    let nonce = hex::encode(rand::random::<[u8; 16]>());
    let admin = LocalS3::config(&nonce)?;
    admin.unversioned()?;
    ensure!(admin.inventory()?.is_empty());
    let pool = rayon::ThreadPoolBuilder::new().num_threads(6).build()?;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
        let put = |name: &str| -> Result<()> {
            let bytes = fs::read(dir.join(name))?;
            ensure!(files[name] == bytes.len() as u64);
            let reply = admin
                .s3
                .request(Method::PUT, name, "")?
                .header(header::IF_NONE_MATCH, "*")
                .body(bytes)
                .send()
                .map_err(|_| anyhow::anyhow!("fixture upload failed"))?;
            ensure!(reply.status().is_success(), "failed staging fixture");
            Ok(())
        };
        pool.install(|| {
            files
                .par_iter()
                .filter(|(k, _)| k.as_str() != "HEAD")
                .try_for_each(|(k, _)| put(k))
        })?;
        put("HEAD")?;
        ensure!(&admin.inventory()? == files, "staging mismatch");
        run(&nonce)
    }));
    for _ in 0..3 {
        let items = admin.inventory()?;
        if items.is_empty() {
            break;
        }
        ensure!(items.keys().all(|k| k == "HEAD" || k.starts_with("tx-")));
        pool.install(|| {
            items.par_iter().try_for_each(|(k, _)| -> Result<()> {
                // Re-list after a transport error before retrying this namespace.
                let _ = admin.s3.request(Method::DELETE, k, "")?.send();
                Ok(())
            })
        })?;
    }
    ensure!(
        admin.inventory()?.is_empty(),
        "cleanup incomplete for temporary prefix {nonce}"
    );
    eprintln!("trial {trial}: verified empty");
    result.unwrap_or_else(|e| std::panic::resume_unwind(e))
}
fn run(backend: &str, mode: &str, input: &Path, root: &Path) -> Result<()> {
    ensure!(
        matches!(
            mode,
            "base" | "lazy" | "cache" | "rdf" | "metadata" | "all" | "default" | "default-rdf"
        ) || pack_target(mode).is_some()
    );
    ensure!(matches!(backend, "disk" | "minio" | "rustfs"));
    let opts = options(mode);
    let dir = root.join(if opts.lazy { "lazy" } else { "base" });
    let files = keys(&dir)?;
    ensure!(files.len() == N * 2 + 1);
    for trial in 1..=3 {
        let run = |db| {
            Trial {
                backend,
                mode,
                trial,
                db,
            }
            .run(input)
        };
        if backend == "disk" {
            let tmp = tempfile::tempdir()?;
            for name in files.keys() {
                fs::copy(dir.join(name), tmp.path().join(name))?;
            }
            run(Database::local_with_options(tmp.path(), opts)?)?;
        } else {
            remote(backend, &dir, &files, opts, trial, |open| run(open()?))?;
        }
    }
    Ok(())
}

/// Use a copy of the packed version-545 fixture for each write series.
/// Time through the API commit, then reopen through a new handle and read back.
fn insert(args: &[String], scale: bool) -> Result<()> {
    let dir = Path::new(&args[2]);
    let verify = fs::read_to_string(&args[3])?;
    let updates = args[4..]
        .iter()
        .map(fs::read_to_string)
        .collect::<std::io::Result<Vec<_>>>()?;
    ensure!(updates.iter().all(|u| u.starts_with("INSERT DATA {")));
    let files = keys(dir)?;
    if scale {
        ensure!(
            files.keys().filter(|k| k.starts_with("tx-data-")).count() == 4,
            "expected only the four active RDF packs"
        );
    } else {
        ensure!(files.len() == 2 * N + 6, "expected all 545 versions");
    }
    let run = |open: &dyn Fn() -> Result<Database>| -> Result<()> {
        let t = Instant::now();
        let db = open()?;
        println!("{}", t.elapsed().as_nanos());
        for (i, text) in updates.iter().enumerate() {
            let id = format!("insert-trial-{i}");
            let t = Instant::now();
            let c = db.update(&id, text)?;
            let ns = t.elapsed().as_nanos();
            ensure!(!c.replayed && c.version == N as u64 + 2 + i as u64);
            println!("{}", json!([ns, db.take_io()]));
        }
        drop(db);
        let reopened = open()?;
        let emit = |answer: Answer| -> Result<()> {
            let Answer::Select { vars, rows } = answer else {
                anyhow::bail!("expected SELECT")
            };
            serde_json::to_writer(std::io::stdout().lock(), &(0, vars, rows, ()))?;
            println!();
            Ok(())
        };
        if scale {
            let mut snap = reopened.snapshot(None)?;
            ensure!(snap.version == N as u64 + 2 && updates.len() == 1);
            snap.reader.set_cache_mib(8)?;
            for query in verify.lines() {
                emit(snap.query(query)?)?;
            }
        } else {
            emit(reopened.prepare_query(None, &verify, false)?.execute()?)?;
        }
        Ok(())
    };
    let backend = args[1]
        .strip_prefix(if scale { "scale-" } else { "insert-" })
        .context("unknown insert mode")?;
    if backend != "disk" {
        remote(backend, dir, &files, Options::default(), 1, run)
    } else {
        let tmp = tempfile::tempdir()?;
        for name in files.keys() {
            fs::copy(dir.join(name), tmp.path().join(name))?;
        }
        run(&|| Database::local(tmp.path()))
    }
}

/// Exercise mutations on an isolated copy of an existing named graph.
/// Keep the old reader alive across HEAD changes and reopen after each
/// write. Only counts and digests enter the evidence stream.
fn mutations(backend: &str, input: &Path, dir: &Path) -> Result<()> {
    minio::require_backend(backend)?;
    let files = keys(dir)?;
    let [fixed, variable] = cases(input)?;
    let graph = format!("<urn:sha256:{}>", inventory(input)?[GRAPH].0);
    let predicate = "<https://schema.org/name>";
    let marker = "<urn:s3graph:verification:name>";
    ensure!(fixed.text.contains(&graph) && fixed.text.contains(predicate));
    let moved = fixed.text.replace(predicate, marker);
    for trial in 1..=5 {
        remote(backend, dir, &files, Options::default(), trial, |open| {
            let db = open()?;
            // Establish the connection once. Keep these read probes separate
            // from the per-update counters and read-back verification.
            let probe = Trial {
                db: db.clone(),
                backend,
                mode: "latest-packed",
                trial,
            };
            drop(db.snapshot(None)?);
            for case in [&fixed, &variable] {
                probe.read("packed_read", None, case, true)?;
            }
            let before = db.prepare_query(None, &fixed.text, false)?;
            let base = before.version;
            ensure!(base == N as u64 + 1);
            let rows = check(&fixed, before.execute()?)?;
            let row = rows.first().context("missing name")?;
            let triple = format!(
                "{} {predicate} {} .",
                row[0].as_deref().context("empty subject")?,
                row[1].as_deref().context("empty name")?
            );
            let data = format!("DATA {{GRAPH {graph} {{ {triple} }} }}");
            let old = format!("GRAPH {graph} {{ ?s {predicate} ?name }}");
            let new = format!("GRAPH {graph} {{ ?s {marker} ?name }}");
            let steps = [
                (
                    "delete_data",
                    format!("DELETE {data}"),
                    &rows[1..],
                    &rows[..0],
                ),
                (
                    "insert_data",
                    format!("INSERT {data}"),
                    &rows[..],
                    &rows[..0],
                ),
                (
                    "replace_where",
                    format!("DELETE {{ {old} }} INSERT {{ {new} }} WHERE {{ {old} }}"),
                    &rows[..0],
                    &rows[..],
                ),
                (
                    "delete_where",
                    format!("DELETE WHERE {{ {new} }}"),
                    &rows[..0],
                    &rows[..0],
                ),
            ];
            let verify = |client: &Database,
                          version: Option<u64>,
                          q: &str,
                          expected: &[Vec<Option<String>>]|
             -> Result<u64> {
                let reader = client.prepare_query(version, q, false)?;
                let Answer::Select { vars, mut rows } = reader.execute()? else {
                    anyhow::bail!("expected SELECT")
                };
                rows.sort();
                ensure!(
                    vars == ["s", "name"] && rows == expected,
                    "unexpected bindings"
                );
                Ok(reader.version)
            };
            verify(&db, None, &moved, &[])?;
            for (i, (label, update, names, aliases)) in steps.iter().enumerate() {
                db.take_io();
                let start = Instant::now();
                let commit = db.update(label, update)?;
                let us = start.elapsed().as_micros();
                let io = db.take_io();
                ensure!(commit.version == base + i as u64 + 1 && !commit.replayed);
                let client = open()?;
                ensure!(verify(&client, None, &fixed.text, names)? == commit.version);
                ensure!(verify(&client, None, &moved, aliases)? == commit.version);
                check(&fixed, before.execute()?)?;
                let retry = client.update(label, update)?;
                ensure!(retry.replayed && retry.version == commit.version);
                println!(
                    "{}",
                    json!({"backend":backend,"trial":trial,"op":label,"version":commit.version,
                    "us":us,"io":io,"names":names.len(),"aliases":aliases.len(),
                    "names_hash":bindings::digest(names)?,"aliases_hash":bindings::digest(aliases)?,
                    "pinned":fixed.rows,"replayed":retry.replayed})
                );
            }
            let client = open()?;
            verify(&client, Some(base + 3), &moved, &rows)?;
            verify(&client, Some(base + 1), &fixed.text, &rows[1..])?;
            let c = client.restore("restore", base)?;
            ensure!(c.version == base + 5);
            let restored = open()?;
            check(
                &fixed,
                restored
                    .prepare_query(None, &fixed.text, false)?
                    .execute()?,
            )?;
            check(
                &variable,
                restored
                    .prepare_query(None, &variable.text, false)?
                    .execute()?,
            )?;
            verify(&restored, None, &moved, &[])?;
            println!(
                "{}",
                json!({"backend":backend,"trial":trial,"op":"restored",
                "version":c.version,"fixed":fixed.rows,"variable":variable.rows,"history_checked":true})
            );
            Ok(())
        })?;
    }
    Ok(())
}
