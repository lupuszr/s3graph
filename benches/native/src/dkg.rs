use super::*;
const QUERIES: [(&str, &str, &str, usize); 2] = [
    (
        "fixed",
        "ec5e2e97dfd57f3a95dbae291ec97b2f07517a324dceaee9df33175edd61269f",
        "15247a2c20e8621ee3ddaa73f87a041671a5165b25a5f6d5ded262dafe5c893d",
        101,
    ),
    (
        "variable",
        "239ede4d3363b5bd8ad6d76070a3e3c2902fd24fdab072b85007933c7bc83b73",
        "81df32fed42a21f86057bd9cb0e447ffc5f027aea5634a2316d1ec794c1d4600",
        1645,
    ),
];
fn peer(name: &str) -> bool {
    matches!(name, "oxigraph" | "blazegraph")
}
fn projection(graph: &str) -> String {
    format!("SELECT ?s ?p ?o WHERE {{ GRAPH {graph} {{ ?s ?p ?o }} }}")
}
impl Matrix {
    pub(super) fn dkg(&self, out: &mut File) -> Result<()> {
        let source = self
            .dkg
            .as_ref()
            .context("--dkg must point to the directory with nt/")?
            .canonicalize()?;
        let mut arms = self.arms.clone();
        let writer = self.writer.as_deref().map(checksum).transpose()?;
        let mut variants = vec![("current", self.worker.clone())];
        for item in &self.variant {
            let (label, path) = item.split_once('=').context("expected label=executable")?;
            ensure!(
                !label.is_empty() && !variants.iter().any(|(k, _)| *k == label),
                "duplicate worker label"
            );
            variants.push((label, Some(Path::new(path).canonicalize()?)));
        }
        let mut hashes = BTreeMap::new();
        if arms.iter().any(|a| !peer(a)) {
            for (label, path) in &variants {
                let path = path.clone().unwrap_or(bin("dkg_get")?);
                hashes.insert(*label, checksum(&path)?);
            }
        }
        if let Some(pid) = self.server_pid {
            let name = Command::new("ps")
                .args(["-p", &pid.to_string(), "-o", "comm="])
                .output()?;
            ensure!(
                name.status.success()
                    && Path::new(std::str::from_utf8(&name.stdout)?.trim())
                        .file_name()
                        .is_some_and(|name| name == "minio"),
                "expected local MinIO pid"
            );
        }
        let mut cases = match self.mode {
            Mode::Insert => vec!["one".into(), "batch".into(), "many".into()],
            Mode::Dkg => vec!["queries".into()],
            Mode::Chunks => vec!["large".into()],
            _ => self.cases.clone(),
        };
        for trial in 1..=self.trials {
            for case in &cases {
                for engine in &arms {
                    ensure!(
                        peer(engine)
                            || self.mode == Mode::Dkg
                            || matches!(engine.as_str(), "minio" | "disk" | "rustfs"),
                        "unsupported backend"
                    );
                    if self.mode == Mode::Dkg {
                        ensure!(
                            peer(engine)
                                || engine.starts_with("loose-")
                                || engine.starts_with("packed-")
                        );
                    }
                    let db = if engine == "rustfs" {
                        Some(Store::new(Engine::Rustfs, self.rustfs.as_deref())?)
                    } else {
                        None
                    };
                    let count = if peer(engine) { 1 } else { variants.len() };
                    let mut evidence = Vec::with_capacity(count);
                    for i in 0..count {
                        let (label, binary) = &variants[(trial as usize - 1 + i) % count];
                        let mut current = self.clone();
                        let shift = (trial as usize - 1) % current.reuse.len();
                        current.reuse.rotate_left(shift);
                        current.worker = binary.clone();
                        let records = current.run_case(&source, case, engine, db.as_ref())?;
                        evidence.push(json!({"mode":self.mode,"engine":engine,"worker":label,
                        "binary_sha256":if peer(engine){None}else{hashes.get(label)},
                        "writer":writer,"trial":trial,"case":case,"records":records}));
                    }
                    let cleanup = db.map(Store::finish).transpose()?;
                    for mut row in evidence {
                        row["cleanup"] = json!(cleanup);
                        emit(out, &row)?;
                    }
                }
                arms.rotate_left(1);
            }
            cases.rotate_left(1);
        }
        Ok(())
    }
    fn run_case(
        &self,
        source: &Path,
        case: &str,
        engine: &str,
        db: Option<&Store>,
    ) -> Result<Vec<Value>> {
        let tmp = TempDir::new()?;
        let dest = tmp.path();
        let mut cmd = self.engine(engine, dest, false)?;
        if let Some(db) = db {
            db.env(&mut cmd);
        }
        let mut records = vec![];
        match self.mode {
            Mode::Dkg => {
                for (key, pin, expected, n) in QUERIES {
                    let path = source.join(format!("{key}.rq"));
                    ensure!(checksum(&path)? == pin);
                    let mut cmd = self.engine(engine, &self.dir, false)?;
                    if peer(engine) {
                        cmd.arg(&path).arg(&path);
                    } else {
                        let (layout, kind) =
                            engine.split_once('-').context("expected layout-mode")?;
                        ensure!(matches!(layout, "loose" | "packed"));
                        cmd.arg(format!("pair-{key}"))
                            .arg(kind)
                            .arg(source)
                            .arg(layout);
                    }
                    let result = self.collect(&mut cmd)?;
                    ensure!(result.samples.len() == 3);
                    for (pass, raw) in result.samples[1..].iter().enumerate() {
                        let (ns, cols, mut rows, io) = decode(raw, engine)?;
                        rows.sort_unstable();
                        ensure!(
                            cols == if key == "fixed" {
                                vec!["s", "name"]
                            } else {
                                vec!["g", "s", "name"]
                            }
                        );
                        ensure!(rows.len() == n && answer::json_hash(&rows, true)? == expected);
                        records.push(json!({"name":key,"pass":pass,"ns":ns,"peak_bytes":result.peak,"cpu_us":result.cpu_us,"open_ns":result.samples[0],"io":io,"sha256":expected}));
                    }
                }
            }
            Mode::Chunks => {
                ensure!(matches!(engine, "minio" | "rustfs"));
                let data = fixtures::scale(source, "large")?;
                let path = dest.join("large.nt");
                let start = data.iter().position(|b| *b == b'\n').context("newline")? + 1;
                fs::write(&path, &data[start..data.len() - 3])?;
                for kind in ["0", "2", "8", "24", "preloaded"] {
                    let mut cmd = self.engine(engine, dest, false)?;
                    if let Some(db) = db {
                        db.env(&mut cmd);
                    }
                    cmd.arg(if kind == "preloaded" { kind } else { "chunks" })
                        .arg(engine)
                        .arg(&path)
                        .arg(self.dir.join("gc-proof"));
                    if kind != "preloaded" {
                        cmd.arg(kind);
                    }
                    let server = if kind == "preloaded" {
                        db.and_then(|b| b.server.as_ref())
                            .map(|p| p.0.id())
                            .or(self.server_pid)
                    } else {
                        None
                    };
                    records.push(self.collect_paired(&mut cmd, server)?.row());
                }
            }
            Mode::Read => {
                let body = fixtures::scale(source, case)?;
                let update = dest.join("update.ru");
                fs::write(&update, &body)?;
                if peer(engine) {
                    File::create(dest.join(if engine == "oxigraph" {
                        "common.nt"
                    } else {
                        "graphs.nq"
                    }))?;
                    ensure!(self.collect(cmd.arg("load"))?.samples == [json!(0)]);
                    self.collect(self.engine(engine, dest, true)?.arg(&update))?;
                } else {
                    ensure!(
                        Command::new(match &self.writer {
                            Some(path) => path.canonicalize()?,
                            None => bin("s3graph")?,
                        })
                        .current_dir(dest)
                        .args(["tx", "new", "update", "--id", "seed", "update.ru"])
                        .stdout(Stdio::null())
                        .status()?
                        .success()
                    );
                }
                let pins = fixtures::scale_ref()?;
                for q in ["group", "full", "name"] {
                    let path = dest.join("select.rq");
                    fs::write(&path, pins["queries"][q].as_str().unwrap())?;
                    let modes = if peer(engine) {
                        vec!["embedded".to_string()]
                    } else {
                        self.reuse.clone()
                    };
                    for variant in &modes {
                        let mut cmd = self.engine(engine, dest, false)?;
                        if let Some(db) = db {
                            db.env(&mut cmd);
                        }
                        if peer(engine) {
                            cmd.arg(&path).arg(&path);
                        } else {
                            cmd.env("DKG_READ_VARIANT", variant)
                                .arg(if engine == "disk" {
                                    "read-worker"
                                } else {
                                    "read-stage"
                                })
                                .arg(engine)
                                .arg(dest.join("new"))
                                .arg(&path);
                        }
                        let result = self.collect(&mut cmd)?;
                        ensure!(result.samples.len() == 3);
                        for (pass, item) in result.samples[1..].iter().enumerate() {
                            let (ns, cols, rows, io) = if peer(engine) {
                                decode(item, engine)?
                            } else {
                                let (cols, rows, ns, io): (_, _, u64, Value) =
                                    serde_json::from_value(item.clone())?;
                                ensure!(io["first_ns"].as_u64().is_some_and(|n| n > 0 && n <= ns));
                                (ns, cols, rows, io)
                            };
                            let view = answer::scale(q, &cols, rows, &pins["pins"][case])?;
                            records.push(json!({"name":q,"pass":pass,"variant":variant,"ns":ns,"io":io,"open_ns":result.samples[0],"peak_bytes":result.peak,"cpu_us":result.cpu_us,"answer":view}));
                        }
                    }
                }
            }
            _ => {
                let scale = self.mode == Mode::Scale;
                let (updates, graphs) = if scale {
                    let request = fixtures::scale(source, case)?;
                    let graphs = if matches!(case, "replicas" | "split") {
                        (0..100)
                            .map(|i| format!("<urn:s3graph:benchmark:part{i:02}>"))
                            .collect::<Vec<_>>()
                    } else {
                        vec![fixtures::GRAPH.to_string()]
                    };
                    (vec![request], graphs)
                } else {
                    let data = fs::read_to_string(source.join("nt/0294.nt"))?;
                    ensure!(
                        sha(&data)
                            == "cb6107181ddfc8e0dc50e898c7e0e6ca70340081b9c95393ae71ac51f5b0bfc6"
                    );
                    let lines: Vec<_> = data
                        .split_inclusive('\n')
                        .take(if case == "one" { 1 } else { 804 })
                        .collect();
                    let n = if case == "many" { 16 } else { 1 };
                    (
                        (0..n)
                            .map(|i| {
                                Bytes::from(format!(
                                    "INSERT DATA {{ GRAPH {} {{\n{}}} }}",
                                    fixtures::GRAPH,
                                    lines[lines.len() * i / n..lines.len() * (i + 1) / n].concat()
                                ))
                            })
                            .collect(),
                        vec![fixtures::GRAPH.into()],
                    )
                };
                let queries = graphs.iter().map(|g| projection(g)).collect::<Vec<_>>();
                let mut update = self.engine(engine, dest, true)?;
                if let Some(db) = db {
                    db.env(&mut update);
                }
                if peer(engine) {
                    let file = if engine == "oxigraph" {
                        "rocks"
                    } else {
                        "blaze.jnl"
                    };
                    copy_tree(&self.dir.join(file), &dest.join(file))?;
                } else {
                    fs::write(dest.join("verify.rq"), queries.join("\n"))?;
                    update
                        .arg(format!(
                            "{}-{engine}",
                            if scale { "scale" } else { "insert" }
                        ))
                        .arg(self.dir.join(if scale { "gc-proof" } else { "packed" }))
                        .arg("verify.rq");
                }
                for (i, body) in updates.iter().enumerate() {
                    let path = dest.join(format!("op{i}.ru"));
                    fs::write(&path, body)?;
                    update.arg(path);
                }
                let result = self.collect(&mut update)?;
                let offset = 1 + updates.len();
                ensure!(
                    result.samples.len() >= offset,
                    "worker did not return all commits"
                );
                if scale && !peer(engine) {
                    let io = &result.samples[1][1];
                    let objects = io["data_reads"].as_u64().context("data reads")?;
                    ensure!(
                        io["conflicts"] == 0
                            && (objects == 1 || objects == graphs.len() as u64)
                            && io["data_read_bytes"] == io["data_written_bytes"]
                            && (engine == "disk"
                                || (io["puts"] == objects + 3 && io["deletes"] == 1)),
                        "unexpected commit I/O"
                    );
                }
                let mut responses = if peer(engine) {
                    for (i, q) in queries.iter().enumerate() {
                        let path = dest.join(format!("q{i}.rq"));
                        fs::write(&path, q)?;
                        cmd.arg(path);
                    }
                    self.collect(&mut cmd)?
                        .samples
                        .into_iter()
                        .skip(1)
                        .collect::<Vec<_>>()
                } else {
                    result.samples[offset..].to_vec()
                };
                ensure!(responses.len() == graphs.len());
                let mut combined = vec![];
                for (g, raw) in graphs.iter().zip(responses.drain(..)) {
                    let (_, cols, rows, _) = decode(&raw, engine)?;
                    ensure!(cols == ["s", "p", "o"]);
                    for mut r in rows {
                        r.insert(0, Some(g.clone()));
                        combined.push(r);
                    }
                }
                let names = ["g", "s", "p", "o"].map(String::from);
                let verified = if case == "one" {
                    let line = fs::read_to_string(source.join("nt/0294.nt"))?;
                    let first = oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NTriples)
                        .for_reader(line.as_bytes())
                        .next()
                        .context("first")??;
                    ensure!(
                        combined
                            == [vec![
                                Some(graphs[0].clone()),
                                Some(first.subject.to_string()),
                                Some(first.predicate.to_string()),
                                Some(first.object.to_string())
                            ]]
                    );
                    answer::bindings(&names, combined)?
                } else {
                    answer::scale(
                        "full",
                        &names,
                        combined,
                        &fixtures::scale_ref()?["pins"][if scale { case } else { "base" }],
                    )?
                };
                records.push(json!({"open_ns":result.samples[0],"commits":result.samples[1..offset],"peak_bytes":result.peak,"cpu_us":result.cpu_us,"requests":updates.iter().map(sha).collect::<Vec<_>>(),"answer":verified}));
            }
        }
        Ok(records)
    }
}
