use crate::http::Job;
use crate::*;
use std::collections::BTreeSet;

pub fn jar(path: Option<&Path>) -> Result<PathBuf> {
    let path = path
        .map(PathBuf::from)
        .or_else(|| env::var_os("BLAZE_JAR").map(PathBuf::from))
        .context("provide --jar or BLAZE_JAR")?
        .canonicalize()?;
    ensure!(
        checksum(&path)? == "930c38b5bce7c0ae99701c1f6ef3057c52f3f385d938e1397a3e05561c7df5de",
        "unexpected Blazegraph jar"
    );
    Ok(path)
}
pub fn history(dir: &Path) -> Result<Vec<Vec<Job>>> {
    let mut paths = vec![];
    for f in fs::read_dir(dir)? {
        let path = f?.path();
        if path.extension().is_some_and(|e| e == "ru") {
            paths.push(path);
        }
    }
    paths.sort();
    let mut hash = Sha256::new();
    let mut waves = vec![vec![]];
    for (i, p) in paths.iter().enumerate() {
        let data = fs::read(p)?;
        hash.update(Sha256::digest(&data));
        let job = Job::update(data).key(format!("write-{}", i + 1));
        if p.to_string_lossy().ends_with("-DELETE.ru") {
            waves.push(vec![job]);
            waves.push(vec![]);
        } else {
            waves.last_mut().unwrap().push(job);
        }
    }
    ensure!(
        hex::encode(hash.finalize())
            == "53a2fd77dff219730fcb5556825cce2d39221c72c66e49dd13b34ef4a8244bbc"
            && waves.iter().map(Vec::len).eq([20, 1, 10, 1, 56, 1, 47]),
        "wrong overlap input or operation order"
    );
    Ok(waves)
}
pub fn scale_ref() -> Result<Value> {
    json_file(&repo().join("evidence/streaming-read.json"))
}
pub const GRAPH: &str = "<urn:s3graph:benchmark:insert>";
pub fn scale(dir: &Path, case: &str) -> Result<Bytes> {
    ensure!(
        ["base", "single", "split", "replicas", "large"].contains(&case),
        "unknown case {case}"
    );
    let mut seen = HashSet::<Bytes>::new();
    let mut groups = vec![];
    for j in 0..544 {
        let path = dir.join(format!("nt/{:04}.nt", (294 + j) % 544));
        let mut local = HashSet::new();
        let mut buf = vec![];
        let mut file = BufReader::new(File::open(path)?);
        loop {
            let mut line = vec![];
            if file.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            if !seen.contains(&line[..]) && local.insert(Bytes::copy_from_slice(&line)) {
                buf.extend(line);
            }
            if local.len() == 804 {
                break;
            }
        }
        if local.len() == 804 && (case == "large" || buf.len() <= 105916) {
            seen.extend(local);
            groups.push(buf);
            if groups.len() == 100 || matches!(case, "base" | "replicas") {
                break;
            }
        }
    }
    ensure!(!groups.is_empty(), "missing DKG snapshots");
    let mut body = b"INSERT DATA {".to_vec();
    if matches!(case, "split" | "replicas") {
        for i in 0..100 {
            writeln!(body, " GRAPH <urn:s3graph:benchmark:part{i:02}> {{")?;
            body.extend_from_slice(
                groups
                    .get(if case == "split" { i } else { 0 })
                    .context("incomplete DKG input")?,
            );
            body.push(b'}');
        }
    } else {
        writeln!(body, " GRAPH {GRAPH} {{")?;
        for block in groups {
            body.extend(block);
        }
        body.push(b'}');
    }
    body.extend(b" }");
    ensure!(
        sha(&body) == scale_ref()?["pins"][case]["request"],
        "request hash mismatch for {case}"
    );
    Ok(body.into())
}

#[derive(Args)]
pub struct Fixture {
    /// UBA workspace with generated/, queries/ and optionally common.nt.
    pub dir: PathBuf,
    #[arg(long, default_value = "1")]
    universities: u8,
    #[arg(long)]
    materialize: bool,
    #[arg(long)]
    oracle: bool,
    /// Optional new output directory for a multi-dictionary snapshot.
    #[arg(long)]
    split: Option<PathBuf>,
    #[arg(long, default_value = "2")]
    sections: usize,
    #[arg(long)]
    by_predicate: bool,
}
fn pins(scale: u8) -> Result<(Value, Value)> {
    ensure!(matches!(scale, 1 | 10));
    let base = repo().join(if scale == 1 {
        "evidence/lubm"
    } else {
        "evidence/lubm/ten"
    });
    Ok((
        json_file(&base.join("input.json"))?,
        json_file(&base.join("answers.json"))?,
    ))
}
pub fn verify_lubm(dir: &Path) -> Result<(Value, Value)> {
    let input = json_file(&dir.join("input.json"))?;
    let scale = u8::try_from(input["universities"].as_u64().unwrap_or(1))?;
    let (pin, expected) = pins(scale)?;
    ensure!(
        input == pin && checksum(&dir.join("common.nt"))? == pin["sha256"],
        "wrong LUBM fixture"
    );
    verify_queries(dir, &pin)?;
    ensure!(
        json_file(&dir.join("answers.json"))? == expected,
        "oracle changed"
    );
    Ok((pin, expected))
}
fn verify_queries(dir: &Path, pin: &Value) -> Result<()> {
    let names = pin["queries"].as_object().unwrap();
    ensure!(names.len() == 14);
    for (name, digest) in names {
        ensure!(
            &checksum(&dir.join(format!("queries/{name}.rq")))? == digest,
            "changed query {name}"
        );
    }
    Ok(())
}
pub fn prepare(args: Fixture) -> Result<()> {
    let dir = args.dir.canonicalize()?;
    let (pin, expected) = pins(args.universities)?;
    verify_queries(&dir, &pin)?;
    if args.materialize {
        materialize(&dir, &pin)?;
        serde_json::to_writer_pretty(create(&dir.join("input.json"))?, &pin)?;
    }
    if !args.materialize {
        ensure!(checksum(&dir.join("common.nt"))? == pin["sha256"]);
    }
    if args.oracle {
        let mut answers = oracle(&dir, &pin)?;
        for (key, item) in answers.as_object_mut().unwrap() {
            answer::verify(item, &expected[key])?;
            if args.universities == 1 {
                item["published"] = expected[key]["published"].clone();
            }
        }
        serde_json::to_writer_pretty(create(&dir.join("answers.json"))?, &answers)?;
    }
    if args.materialize && !args.oracle && args.split.is_none() {
        println!("Verified {} ground triples", pin["triples"]);
        return Ok(());
    }
    ensure!(json_file(&dir.join("input.json"))? == pin);
    ensure!(json_file(&dir.join("answers.json"))? == expected);
    if let Some(dest) = args.split {
        ensure!(args.sections >= 2);
        fs::create_dir(&dest)?;
        for name in ["queries", "input.json", "answers.json", "common.nt"] {
            std::os::unix::fs::symlink(dir.join(name), dest.join(name))?;
        }
        let tmp = TempDir::new_in(&dest)?;
        let paths: Vec<_> = (0..args.sections)
            .map(|i| tmp.path().join(format!("part{i}.nt")))
            .collect();
        let mut out = paths
            .iter()
            .map(|p| create(p).map(std::io::BufWriter::new))
            .collect::<Result<Vec<_>>>()?;
        for (i, row) in BufReader::new(File::open(dir.join("common.nt"))?)
            .lines()
            .enumerate()
        {
            let row = row?;
            let k = if args.by_predicate {
                let p = row.split_whitespace().nth(1).context("missing predicate")?;
                u64::from_le_bytes(Sha256::digest(p)[..8].try_into()?) as usize
            } else {
                i
            };
            writeln!(out[k % args.sections], "{row}")?;
        }
        for f in &mut out {
            f.flush()?;
        }
        let mut cmd = Command::new(bin("s3graph")?);
        cmd.arg("build");
        if args.by_predicate {
            cmd.args(["--predicate-index", "local"]);
        }
        ensure!(
            cmd.arg(dest.join("snapshot"))
                .args(paths)
                .status()?
                .success()
        );
        ensure!(json_file(&dest.join("snapshot/sizes.json"))?["triples"] == pin["triples"]);
        ensure!(
            fs::read_dir(dest.join("snapshot"))?
                .filter_map(Result::ok)
                .filter(|e| e.path().extension().is_some_and(|x| x == "bin"))
                .count()
                == args.sections
        );
    }
    println!(
        "Verified {} ground triples and 14 oracle answers",
        pin["triples"]
    );
    Ok(())
}

// This is a specialization for the two pinned UBA workloads, not a general OWL reasoner.
// The ontology-only closure is invariant across scales. Apply its property/class
// consequences plus UBA's named class restrictions to generated instances.
fn materialize(dir: &Path, pin: &Value) -> Result<()> {
    use oxrdfio::{RdfFormat, RdfParser};
    const TYPE: &str = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>";
    const UB: &str = "http://swat.cse.lehigh.edu/onto/univ-bench.owl#";
    let mut out = BTreeSet::new();
    let mut rules: BTreeMap<(&str, &str), Vec<&str>> = BTreeMap::new();
    for row in include_str!("../../lubm/schema.nt").lines() {
        out.insert(row.to_owned());
        let mut parts = row.split_whitespace();
        let (s, p, o) = (
            parts.next().unwrap(),
            parts.next().unwrap(),
            parts.next().unwrap(),
        );
        if let Some((_, rule)) = p.rsplit_once('#') {
            rules.entry((s, rule)).or_default().push(o);
        }
    }
    let mut parents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut n = 0;
    for f in fs::read_dir(dir.join("generated"))? {
        let p = f?.path();
        if p.extension().is_none_or(|e| e != "owl") {
            continue;
        }
        n += 1;
        for item in RdfParser::from_format(RdfFormat::RdfXml)
            .with_base_iri("http://www.lehigh.edu/")?
            .for_reader(File::open(p)?)
        {
            let q = item?;
            let (s, p, o) = (
                q.subject.to_string(),
                q.predicate.to_string(),
                q.object.to_string(),
            );
            if !s.starts_with("<http://www.") {
                continue;
            }
            out.insert(format!("{s} {p} {o} ."));
            for term in [&s, &o] {
                if term.starts_with("<http://www.") && term.contains("University") {
                    out.insert(format!(
                        "{term} <http://www.w3.org/2002/07/owl#sameAs> {term} ."
                    ));
                }
            }
            if p == TYPE {
                if o.ends_with("#ResearchAssistant>") {
                    out.insert(format!("{s} {TYPE} <{UB}Employee> ."));
                }
                for t in rules.get(&(&o, "subClassOf>")).into_iter().flatten() {
                    out.insert(format!("{s} {TYPE} {t} ."));
                }
            }
            if p.ends_with("#subOrganizationOf>") {
                parents.entry(s.clone()).or_default().push(o.clone());
            }
            if p.ends_with("#headOf>") {
                out.insert(format!("{s} {TYPE} <{UB}Chair> ."));
            }
            if p.ends_with("#takesCourse>") {
                out.insert(format!("{s} {TYPE} <{UB}Student> ."));
            }
            for prop in std::iter::once(p.as_str()).chain(
                rules
                    .get(&(&p, "subPropertyOf>"))
                    .into_iter()
                    .flatten()
                    .copied(),
            ) {
                out.insert(format!("{s} {prop} {o} ."));
                for t in rules.get(&(prop, "domain>")).into_iter().flatten() {
                    out.insert(format!("{s} {TYPE} {t} ."));
                }
                if o.starts_with('<') {
                    for t in rules.get(&(prop, "range>")).into_iter().flatten() {
                        out.insert(format!("{o} {TYPE} {t} ."));
                    }
                    for inv in rules.get(&(prop, "inverseOf>")).into_iter().flatten() {
                        out.insert(format!("{o} {inv} {s} ."));
                    }
                }
            }
        }
    }
    ensure!(pin["departments"] == n);
    for (s, ps) in &parents {
        for p in ps {
            for o in parents.get(p).into_iter().flatten() {
                out.insert(format!("{s} <{UB}subOrganizationOf> {o} ."));
            }
        }
    }
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    {
        let mut writer = std::io::BufWriter::new(&mut file);
        for row in &out {
            writeln!(writer, "{row}")?;
        }
        writer.flush()?;
    }
    let hash = checksum(file.path())?;
    ensure!(
        hash == pin["sha256"] && pin["triples"] == out.len(),
        "ground graph mismatch, {} rows, {hash}",
        out.len()
    );
    file.persist_noclobber(dir.join("common.nt"))?;
    Ok(())
}

// Independent SQLite joins over ground RDF. Only pinned SELECT BGP files are accepted.
fn oracle(dir: &Path, pin: &Value) -> Result<Value> {
    let tmp = TempDir::new()?;
    let mut db = Command::new("sqlite3")
        .args(["-bail", "reference.db"])
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .spawn()?;
    let mut w = std::io::BufWriter::new(db.stdin.take().unwrap());
    writeln!(
        w,
        "BEGIN; CREATE TABLE triples(s TEXT,p TEXT,o TEXT,PRIMARY KEY(s,p,o)) WITHOUT ROWID;"
    )?;
    for line in BufReader::new(File::open(dir.join("common.nt"))?).lines() {
        let line = line?;
        let v = line
            .strip_suffix(" .")
            .context("invalid ground triple")?
            .splitn(3, ' ')
            .map(|x| x.replace('\'', "''"))
            .collect::<Vec<_>>();
        writeln!(
            w,
            "INSERT INTO triples VALUES('{}','{}','{}');",
            v[0], v[1], v[2]
        )?;
    }
    writeln!(
        w,
        "CREATE INDEX pos ON triples(p,o,s); CREATE INDEX osp ON triples(o,s,p); ANALYZE; COMMIT;"
    )?;
    w.flush()?;
    drop(w);
    ensure!(db.wait()?.success(), "SQLite import failed");
    let mut results = json!({});
    for id in pin["queries"].as_object().unwrap().keys() {
        let text = fs::read_to_string(dir.join(format!("queries/{id}.rq")))?;
        let mut prefixes = BTreeMap::new();
        let mut vars = BTreeMap::new();
        let mut cols = vec![];
        let mut tables = vec![];
        let mut checks = vec![];
        for line in text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#') && *s != "}")
        {
            let words: Vec<_> = line.split_whitespace().collect();
            match words[0] {
                "PREFIX" => {
                    prefixes.insert(
                        words[1].trim_end_matches(':'),
                        words[2].trim_end_matches('>'),
                    );
                }
                "SELECT" => {
                    cols = words[1..words.len() - 2]
                        .iter()
                        .map(|x| x[1..].to_string())
                        .collect()
                }
                _ => {
                    ensure!(words.len() == 4 && words[3] == ".");
                    let table = format!("t{}", tables.len());
                    tables.push(format!("triples AS {table}"));
                    for (k, x) in ["s", "p", "o"].iter().zip(words) {
                        let slot = format!("{table}.{k}");
                        if let Some(v) = x.strip_prefix('?') {
                            if let Some(old) = vars.insert(v, slot.clone()) {
                                checks.push(format!("{slot}={old}"));
                            }
                        } else {
                            let term = if x.starts_with('<') {
                                x.to_string()
                            } else {
                                let (pre, local) = x.split_once(':').context("prefix")?;
                                format!("{}{local}>", prefixes[pre])
                            };
                            checks.push(format!("{slot}='{}'", term.replace('\'', "''")));
                        }
                    }
                }
            }
        }
        let select = cols
            .iter()
            .map(|c| vars[c.as_str()].as_str())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT {select} FROM {} WHERE {}",
            tables.join(","),
            checks.join(" AND ")
        );
        let result = Command::new("sqlite3")
            .current_dir(tmp.path())
            .args(["-batch", "-noheader", "-tabs", "reference.db", &sql])
            .output()?;
        ensure!(result.status.success(), "SQLite query failed");
        let rows = std::str::from_utf8(&result.stdout)?
            .lines()
            .map(|line| line.split('\t').map(|v| Some(v.to_string())).collect())
            .collect();
        results[id] = answer::bindings(&cols, rows)?;
    }
    Ok(results)
}
