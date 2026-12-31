//! Common Cypher workloads for Bolt and embedded Kuzu on disposable Linux stores.
#[path = "../../examples/graph_http/common.rs"]
mod common;
use anyhow::{Context, Result, bail, ensure};
use common::{Edge, layered, observe, stage, vertex};
use kuzu::{Connection, Database, LogicalType, SystemConfig, Value};
use neo4j::{
    ValueReceive, ValueSend,
    address::Address,
    driver::{ConnectionConfig, Driver, DriverConfig},
    session::SessionConfig,
};
use serde_json::json;
use std::{
    collections::HashMap,
    env,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::Instant,
};

const INSERT: &str =
    "UNWIND $rows AS r MERGE (a:V {id:r.src}) CREATE (a)-[:FOLLOWS]->(b:V {id:r.dst})";
const DELETE: &str =
    "UNWIND $rows AS r MATCH (a:V {id:r.src})-[e:FOLLOWS]->(b:V {id:r.dst}) DELETE e";
const CHECK: &str = "MATCH (a:V)-[:FOLLOWS]->(b:V) RETURN a.id AS src, b.id AS dst";

fn path(n: usize) -> String {
    let steps = if n == 1 {
        String::new()
    } else {
        format!("*{n}..{n}")
    };
    format!("MATCH (a:V {{id:1}})-[:FOLLOWS{steps}]->(b:V) RETURN b.id AS id")
}
type Rows = Vec<Vec<u64>>;
type Params = HashMap<String, ValueSend>;
struct Bolt {
    driver: Driver,
    db: String,
}
impl Bolt {
    fn query(&self, q: &str, params: &Params) -> Result<Rows> {
        let config = SessionConfig::new()
            .with_fetch_all()
            .with_database(self.db.clone().into());
        let result = self
            .driver
            .session(config)
            .auto_commit(q)
            .with_parameters(params)
            .run()?;
        result
            .records
            .into_iter()
            .map(|r| {
                r.into_values()
                    .map(|v| match v {
                        ValueReceive::Integer(i) => Ok(u64::try_from(i)?),
                        _ => bail!("expected integer in Bolt result"),
                    })
                    .collect()
            })
            .collect()
    }
}
enum Engine {
    Bolt(Box<Bolt>),
    Kuzu(Database),
}
enum Input {
    Bolt(Params),
    Kuzu(Vec<Edge>),
}
fn k_rows(edges: &[Edge]) -> Value {
    let rows = edges
        .iter()
        .map(|&(s, o)| {
            Value::Struct(vec![
                ("src".into(), Value::Int64(s as i64)),
                ("dst".into(), Value::Int64(o as i64)),
            ])
        })
        .collect();
    Value::List(
        LogicalType::Struct {
            fields: vec![
                ("src".into(), LogicalType::Int64),
                ("dst".into(), LogicalType::Int64),
            ],
        },
        rows,
    )
}
const CREATE_NODES: &str = "UNWIND $ids AS k CREATE (:V {id:k})";
const CREATE_EDGES: &str = "UNWIND $rows AS r WITH r.src AS x, r.dst AS y MATCH (a:V) WHERE a.id=x WITH a,y MATCH (b:V) WHERE b.id=y CREATE (a)-[:FOLLOWS]->(b)";
fn k_exec(
    conn: &Connection<'_>,
    plans: &mut HashMap<&'static str, kuzu::PreparedStatement>,
    q: &'static str,
    key: &str,
    value: Value,
) -> Result<()> {
    if let std::collections::hash_map::Entry::Vacant(e) = plans.entry(q) {
        e.insert(conn.prepare(q)?);
    }
    conn.execute(plans.get_mut(q).unwrap(), vec![(key, value)])?;
    Ok(())
}
fn k_batch(
    conn: &Connection<'_>,
    statements: &mut HashMap<&'static str, kuzu::PreparedStatement>,
    i: usize,
    rows: &[Edge],
) -> Result<()> {
    // Each synthetic destination is new. Create the common root once.
    let ids = (i == 0)
        .then_some(Value::Int64(1))
        .into_iter()
        .chain(rows.iter().map(|&(_, o)| Value::Int64(o as i64)))
        .collect();
    conn.query("BEGIN TRANSACTION")?;
    k_exec(
        conn,
        statements,
        CREATE_NODES,
        "ids",
        Value::List(LogicalType::Int64, ids),
    )?;
    k_exec(conn, statements, CREATE_EDGES, "rows", k_rows(rows))?;
    conn.query("COMMIT")?;
    Ok(())
}
impl Engine {
    fn open(engine: &str, init: bool) -> Result<Self> {
        let db = match engine {
            "neo4j" | "memgraph" => {
                let driver = Driver::new(
                    ConnectionConfig::new(Address::from(("127.0.0.1", 17687))).with_routing(false),
                    DriverConfig::new().with_telemetry(false),
                );
                let b = Bolt {
                    driver,
                    db: engine.into(),
                };
                if init {
                    if engine == "neo4j" {
                        b.query(
                            "CREATE CONSTRAINT v_unique FOR (v:V) REQUIRE v.id IS UNIQUE",
                            &Params::new(),
                        )?;
                        b.query("CALL db.awaitIndexes(60)", &Params::new())?;
                    } else {
                        b.query("CREATE INDEX ON :V(id)", &Params::new())?;
                    }
                }
                Self::Bolt(Box::new(b))
            }
            "kuzu" => {
                let db = Database::new("data/kuzu", SystemConfig::default().max_num_threads(4))?;
                if init {
                    let conn = Connection::new(&db)?;
                    conn.query("CREATE NODE TABLE V(id INT64, PRIMARY KEY(id))")?;
                    conn.query("CREATE REL TABLE FOLLOWS(FROM V TO V)")?;
                }
                Self::Kuzu(db)
            }
            _ => bail!("unexpected engine"),
        };
        Ok(db)
    }
    fn input(&self, edges: &[Edge]) -> Input {
        match self {
            Self::Bolt(_) => {
                let rows = edges
                    .iter()
                    .map(|&(s, o)| {
                        ValueSend::Map(HashMap::from([
                            ("src".into(), ValueSend::Integer(s as i64)),
                            ("dst".into(), ValueSend::Integer(o as i64)),
                        ]))
                    })
                    .collect();
                Input::Bolt(HashMap::from([("rows".into(), ValueSend::List(rows))]))
            }
            Self::Kuzu(_) => Input::Kuzu(edges.to_vec()),
        }
    }
    fn query(&self, q: &str) -> Result<Rows> {
        match self {
            Self::Bolt(b) => b.query(q, &Params::new()),
            Self::Kuzu(db) => {
                let conn = Connection::new(db)?;
                conn.query(q)?
                    .map(|row| {
                        row.into_iter()
                            .map(|v| match v {
                                Value::Int64(i) => Ok(u64::try_from(i)?),
                                _ => bail!("expected integer in Kuzu result"),
                            })
                            .collect()
                    })
                    .collect()
            }
        }
    }
    fn verify(&self, mut expected: Vec<Edge>) -> Result<()> {
        let mut actual = self.query(CHECK)?;
        actual.sort_unstable();
        expected.sort_unstable();
        ensure!(
            actual
                .iter()
                .map(Vec::as_slice)
                .eq(expected.iter().map(|&(s, o)| [s, o])),
            "wrong edge multiset ({} vs {})",
            actual.len(),
            expected.len()
        );
        println!("{}", json!({"verified_edges":expected.len()}));
        Ok(())
    }
    fn write(&self, name: &str, jobs: &[(&'static str, Input)], clients: usize) -> Result<()> {
        let next = AtomicUsize::new(0);
        // Kuzu permits only one active writer. Include the queueing time for eight submitters.
        let admission = std::sync::Mutex::new(());
        let samples = observe(name, || {
            thread::scope(|scope| -> Result<Vec<u64>> {
                let workers = (0..clients)
                    .map(|_| {
                        scope.spawn(|| -> Result<Vec<u64>> {
                            let mut times = Vec::new();
                            let conn = match self {
                                Self::Kuzu(db) => Some(Connection::new(db)?),
                                _ => None,
                            };
                            let mut statements = HashMap::new();
                            loop {
                                let i = next.fetch_add(1, Ordering::Relaxed);
                                let Some(&(q, ref params)) = jobs.get(i) else {
                                    break;
                                };
                                let start = Instant::now();
                                match (self, params) {
                                    (Self::Bolt(b), Input::Bolt(p)) => {
                                        b.query(q, p)?;
                                    }
                                    (_, Input::Kuzu(rows)) => {
                                        let _permit =
                                            (clients > 1).then(|| admission.lock().unwrap());
                                        let conn = conn.as_ref().unwrap();
                                        if name == "layered" || name == "smoke" {
                                            k_batch(conn, &mut statements, i, rows)?;
                                        } else {
                                            k_exec(conn, &mut statements, q, "rows", k_rows(rows))?;
                                        }
                                    }
                                    _ => unreachable!(),
                                }
                                times.push(start.elapsed().as_micros() as u64);
                            }
                            Ok(times)
                        })
                    })
                    .collect::<Vec<_>>();
                let mut all = vec![];
                for w in workers {
                    all.extend(w.join().expect("worker panicked")?);
                }
                Ok(all)
            })
        })?;
        ensure!(samples.len() == jobs.len(), "incomplete trace");
        println!("{}", json!({"write":name,"us":samples,"clients":clients}));
        Ok(())
    }
    fn read(&self, width: u64, n: usize) -> Result<()> {
        let q = path(n);
        let name = format!("hop{n}");
        let expected: Rows = (0..width).map(|i| vec![vertex(n, i)]).collect();
        let times = observe(&name, || -> Result<Vec<u64>> {
            let mut times = vec![];
            for _ in 0..6 {
                let start = Instant::now();
                let mut rows = self.query(&q)?;
                times.push(start.elapsed().as_micros() as u64);
                rows.sort_unstable();
                ensure!(
                    rows == expected,
                    "wrong endpoints at depth {n}, got {}",
                    rows.len()
                );
            }
            Ok(times)
        })?;
        println!("{}", json!({"read":name,"rows":width,"us":times}));
        Ok(())
    }
}
fn mutations(db: &Engine, check: bool) -> Result<()> {
    for (name, start, n, threads) in [
        ("first12", 0, 12, 1),
        ("seq256", 12, 256, 1),
        ("parallel256", 268, 256, 8),
    ] {
        if !check {
            let jobs: Vec<_> = stage(start, n)
                .into_iter()
                .map(|e| (INSERT, db.input(&[e])))
                .collect();
            db.write(name, &jobs, threads)?;
        }
    }
    if !check {
        let jobs: Vec<_> = stage(0, 128)
            .into_iter()
            .zip(stage(524, 128))
            .flat_map(|(d, i)| [(DELETE, db.input(&[d])), (INSERT, db.input(&[i]))])
            .collect();
        db.write("mixed256", &jobs, 1)?;
    }
    db.verify(stage(128, 524))
}
fn main() -> Result<()> {
    let args: Vec<_> = env::args().collect();
    let [_, engine, action, width, batch] = args.as_slice() else {
        bail!("graph-property ENGINE ACTION WIDTH BATCH")
    };
    let width = width.parse::<u64>()?;
    let batch = batch.parse::<usize>()?;
    ensure!((1..=1_000_000).contains(&width) && batch > 0);
    let db = Engine::open(
        engine,
        matches!(action.as_str(), "write" | "load" | "probe"),
    )?;
    match action.as_str() {
        "write" | "check" => mutations(&db, action == "check")?,
        "load" => {
            let jobs: Vec<_> = layered(width, 20)
                .chunks(batch)
                .map(|edges| (INSERT, db.input(edges)))
                .collect();
            db.write("layered", &jobs, 1)?;
        }
        "read" => {
            for n in [1, 5, 10, 20] {
                db.read(width, n)?;
            }
        }
        "probe" => {
            let data = layered(3, 3);
            db.write("smoke", &[(INSERT, db.input(&data))], 1)?;
            db.verify(data)?;
            db.read(3, 2)?;
        }
        "ready" => {
            ensure!(db.query("RETURN 1 AS id").context("database not ready")? == vec![vec![1]])
        }
        _ => bail!("invalid action"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_path_syntax() {
        assert!(path(1).contains("[:FOLLOWS]"));
        assert!(path(20).contains("[:FOLLOWS*20..20]"));
    }

    #[test]
    fn trace_leaves_the_right_multiset() {
        let mut edges = stage(0, 12);
        edges.extend(stage(12, 256));
        edges.extend(stage(268, 256));
        edges.retain(|(_, o)| *o >= 130);
        edges.extend(stage(524, 128));
        assert_eq!(edges, stage(128, 524));
    }

    #[test]
    fn kuzu_shared_source_and_split_chain() -> Result<()> {
        let db = Database::in_memory(
            SystemConfig::default()
                .max_num_threads(2)
                .buffer_pool_size(128 << 20),
        )?;
        let c = Connection::new(&db)?;
        c.query("CREATE NODE TABLE V(id INT64, PRIMARY KEY(id))")?;
        c.query("CREATE REL TABLE FOLLOWS(FROM V TO V)")?;
        let mut plans = HashMap::new();
        let data = layered(3, 3);
        for (i, edges) in data.chunks(5).enumerate() {
            k_batch(&c, &mut plans, i, edges)?;
        }
        drop(plans);
        drop(c);
        let engine = Engine::Kuzu(db);
        engine.verify(data.clone())?;
        let mut wrong = data;
        wrong[3].0 = 2000001;
        assert!(engine.verify(wrong).is_err());
        let mut rows = engine.query(&path(3))?;
        rows.sort_unstable();
        assert_eq!(rows, vec![vec![3000001], vec![3000002], vec![3000003]]);
        Ok(())
    }
}
