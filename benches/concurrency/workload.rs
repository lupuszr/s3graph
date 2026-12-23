//! Quad-mode workload and a version-ordered oracle independent of the store.
use super::{Cancelled, Op, Ticket};
use anyhow::{Context, Result, bail, ensure};
use rand::{Rng, SeedableRng, rngs::StdRng};
use s3graph::{
    query::{Answer, QueryStream},
    tx::{Conflict, Database, Snapshot},
};
use sha2::{Digest, Sha256};
use std::{fmt::Write, sync::Mutex};

// Same graph boundaries and terms as the OpenRDF dataset-update fixture.
// Full terms make the expected rows independent of prefix handling.
const G1: &str = "<http://example.org/graph1>";
const G2: &str = "<http://example.org/graph2>";
const NAME: &str = "<http://xmlns.com/foaf/0.1/name>";
const LABEL: &str = "<http://www.w3.org/2000/01/rdf-schema#label>";
const FACTS: [(&str, &str); 15] = [
    (
        "",
        r#"<http://example.org/graph1> <http://purl.org/dc/elements/1.1/publisher> "Bob" ."#,
    ),
    (
        "",
        "<http://example.org/graph1> <http://example.org/containsPerson> <http://example.org/bob> .",
    ),
    (
        "",
        r#"<http://example.org/graph2> <http://purl.org/dc/elements/1.1/publisher> "Alice" ."#,
    ),
    (
        "",
        "<http://example.org/graph2> <http://example.org/containsPerson> <http://example.org/alice> .",
    ),
    (
        G1,
        r#"<http://example.org/bob> <http://xmlns.com/foaf/0.1/name> "Bob" ."#,
    ),
    (
        G2,
        r#"<http://example.org/alice> <http://xmlns.com/foaf/0.1/name> "Alice" ."#,
    ),
    (
        G1,
        r#"<http://example.org/bob> <http://xmlns.com/foaf/0.1/mbox> "bob@example.org" ."#,
    ),
    (
        G1,
        r#"<http://example.org/bob> <http://example.org/age> "42"^^<http://www.w3.org/2001/XMLSchema#integer> ."#,
    ),
    (
        G1,
        "<http://example.org/bob> <http://xmlns.com/foaf/0.1/knows> <http://example.org/alice> .",
    ),
    (
        G1,
        "<http://example.org/alice> <http://xmlns.com/foaf/0.1/knows> <http://example.org/bob> .",
    ),
    (
        G2,
        r#"<http://example.org/alice> <http://xmlns.com/foaf/0.1/mbox> "alice@example.org" ."#,
    ),
    (
        "",
        r#"<http://example.org/bob> <http://www.w3.org/2000/01/rdf-schema#label> "Bob" ."#,
    ),
    (
        "",
        r#"<http://example.org/alice> <http://www.w3.org/2000/01/rdf-schema#label> "Alice" ."#,
    ),
    (
        G1,
        r#"<http://example.org/bob> <http://www.w3.org/2000/01/rdf-schema#label> "Bob" ."#,
    ),
    (
        G2,
        r#"<http://example.org/alice> <http://www.w3.org/2000/01/rdf-schema#label> "Alice" ."#,
    ),
];
const LOAD: u16 = (1 << 11) - 1;
const NAMES: u16 = 3 << 4;
const NAMED: u16 = (LOAD & !15) | (3 << 13);
const QUADS: &str = "SELECT ?g ?s ?p ?o WHERE { GRAPH ?g { ?s ?p ?o } }";

fn data(verb: &str, bits: u16) -> String {
    let mut s = format!("{verb} DATA {{ ");
    for (i, (g, triple)) in FACTS.iter().enumerate() {
        if bits & (1 << i) == 0 {
            continue;
        }
        if g.is_empty() {
            write!(s, "{triple} ").unwrap();
        } else {
            write!(s, "GRAPH {g} {{ {triple} }} ").unwrap();
        }
    }
    s.push('}');
    s
}

// Check every generated row without keeping millions of strings in RAM.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Fingerprint {
    count: u64,
    xor: [u8; 32],
}
impl Fingerprint {
    fn merge(&mut self, other: Self) {
        self.count += other.count;
        for (a, b) in self.xor.iter_mut().zip(other.xor) {
            *a ^= b;
        }
    }
    fn add(&mut self, triple: &str) {
        self.merge(Self {
            count: 1,
            xor: Sha256::digest(triple.as_bytes()).into(),
        });
    }
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Load,
    Drop,
    DefaultLabels,
    NamedLabels,
    Bulk(Fingerprint),
    Delete(u16),
}
#[derive(Debug)]
enum Event {
    Commit(Change),
    Count(u32),
    Ask(bool),
    Construct(u16),
    Selected(u16),
    Properties(usize),
}
#[derive(Clone, Copy, Default)]
struct State {
    version: u64,
    facts: u16,
    bulk: Fingerprint,
}
impl State {
    fn change(&mut self, change: Change) {
        let names = self.facts & NAMES;
        match change {
            Change::Drop => {
                self.facts = 0;
                self.bulk = Fingerprint::default();
            }
            Change::Load => self.facts |= LOAD,
            Change::DefaultLabels => self.facts |= names << 7,
            Change::NamedLabels => self.facts |= names << 9,
            Change::Bulk(d) => self.bulk.merge(d),
            Change::Delete(mask) => self.facts &= !mask,
        }
        self.version += 1;
    }

    fn verify(&self, snap: &Snapshot) -> Result<()> {
        ensure!(
            snap.version == self.version,
            "unexpected HEAD {} vs {}",
            snap.version,
            self.version
        );
        let mut expected = self.bulk;
        for (i, (g, line)) in FACTS.iter().enumerate() {
            if g.is_empty() && self.facts & (1 << i) != 0 {
                expected.add(line);
            }
        }
        let mut found = Fingerprint::default();
        triples(snap, "SELECT ?s ?p ?o WHERE { ?s ?p ?o }", |_, line| {
            found.add(line);
            Ok(())
        })?;
        ensure!(
            expected == found,
            "default graph mismatch at v{}",
            self.version
        );
        ensure!(
            named(snap, QUADS)? == self.facts & NAMED,
            "named graph mismatch at v{}",
            self.version
        );
        ensure!(
            snap.reader.catalog.graph_count() == self.graph_count(),
            "graph lifetime mismatch"
        );
        Ok(())
    }

    fn graph_count(self) -> usize {
        // Removing all statements preserves empty graphs until DROP ALL.
        if self.facts & 1 != 0 { 2 } else { 0 }
    }
}

fn triples(
    snap: &Snapshot,
    query: &str,
    mut visit: impl FnMut(&str, &str) -> Result<()>,
) -> Result<()> {
    let QueryStream::Select { rows, .. } = snap.query_stream(query)? else {
        bail!("expected SELECT")
    };
    for row in rows {
        let row = row?;
        let (graph, values) = match row.as_slice() {
            [Some(g), tail @ ..] if tail.len() == 3 => (g.as_str(), tail),
            values => ("", values),
        };
        let [Some(s), Some(p), Some(o)] = values else {
            bail!("unbound triple")
        };
        visit(graph, &format!("{s} {p} {o} ."))?;
    }
    Ok(())
}

fn named(snap: &Snapshot, query: &str) -> Result<u16> {
    let mut bits = 0;
    triples(snap, query, |g, line| {
        let i = FACTS
            .iter()
            .position(|v| *v == (g, line))
            .context("unexpected named triple")?;
        ensure!(
            !g.is_empty() && bits & (1 << i) == 0,
            "duplicate named quad"
        );
        bits |= 1 << i;
        Ok(())
    })?;
    Ok(bits)
}

#[derive(Default)]
pub(super) struct Journal {
    state: State,
    records: Vec<(u64, Event)>,
}
impl Journal {
    pub(super) fn due(&self) -> bool {
        self.records.len() >= 128
    }

    // Called while this namespace is quiescent. Readers can observe a HEAD
    // before the committing worker returns, so replay by version, never by
    // completion order. Publication must be contiguous and unique.
    pub(super) fn check(&mut self, db: &Database, maintain: bool) -> Result<u64> {
        self.records
            .sort_unstable_by_key(|(v, e)| (*v, !matches!(e, Event::Commit(_))));
        let before = self.state.version;
        let mut removed = 0;
        for (v, event) in self.records.drain(..) {
            let names = self.state.facts & NAMES;
            let valid = match event {
                Event::Commit(change) => {
                    // Another writer may have removed a selected quad first.
                    if let Change::Delete(mask) = change {
                        removed += (self.state.facts & mask).count_ones() as u64;
                    }
                    self.state.change(change);
                    true
                }
                Event::Count(n) => n == names.count_ones(),
                Event::Ask(b) => b == (names != 0),
                Event::Construct(mask) => mask == names,
                Event::Selected(mask) => mask == self.state.facts & NAMED,
                Event::Properties(n) => n == self.state.graph_count(),
            };
            ensure!(
                valid && v == self.state.version,
                "v{v} {event:?} disagrees with model at v{}",
                self.state.version
            );
        }
        self.state.verify(&db.snapshot(None)?)?;
        if maintain && self.state.version > before {
            let previous = self.state;
            let c = db.compact(&format!("compact-{}", previous.version))?;
            self.state.version += 1;
            ensure!(c.version == self.state.version && !c.replayed);
            db.gc(2)?;
            previous.verify(&db.snapshot(Some(previous.version))?)?;
            self.state.verify(&db.snapshot(None)?)?;
        }
        Ok(removed)
    }
}

impl Op {
    fn query(self, snap: &mut Snapshot, ticket: &Ticket<'_>) -> Result<Event> {
        snap.reader.policy.union = true;
        let pattern = format!("WHERE {{ ?x {NAME} ?y }}");
        Ok(match self {
            Self::Select => {
                let Answer::Select { rows, .. } =
                    snap.query(&format!("SELECT (COUNT(*) AS ?n) {pattern}"))?
                else {
                    bail!("expected count")
                };
                ensure!(rows.len() == 1 && rows[0].len() == 1);
                let value = rows[0][0].as_deref().context("missing count")?;
                let n = value.parse::<oxrdf::Literal>()?.value().parse()?;
                Event::Count(n)
            }
            Self::Ask => {
                let Answer::Ask(value) = snap.query(&format!("ASK {pattern}"))? else {
                    bail!("expected ASK")
                };
                Event::Ask(value)
            }
            Self::Construct => {
                let QueryStream::Graph(lines) =
                    snap.query_stream(&format!("CONSTRUCT {pattern}"))?
                else {
                    bail!("expected CONSTRUCT")
                };
                let mut bits = 0;
                for line in lines {
                    let line = line?;
                    ticket.check()?;
                    let i = FACTS
                        .iter()
                        .position(|(_, s)| *s == line)
                        .context("unexpected CONSTRUCT triple")?;
                    ensure!(bits & (1 << i) == 0, "duplicate CONSTRUCT triple");
                    bits |= 1 << i;
                }
                Event::Construct(bits)
            }
            Self::Properties => Event::Properties(snap.reader.catalog.graph_count()),
            _ => unreachable!(),
        })
    }
}

fn bulk(ticket: &Ticket<'_>, n: usize) -> Result<(String, Change)> {
    let mut text = String::with_capacity(n * 180);
    text.push_str("INSERT DATA { ");
    let mut rng = StdRng::seed_from_u64(ticket.seed);
    let mut fingerprint = Fingerprint::default();
    for i in 0..n {
        if i % 128 == 0 {
            ticket.check()?;
        }
        let start = text.len();
        for _ in 0..3 {
            let mut bytes = rng.random::<[u8; 16]>();
            bytes[6] = (bytes[6] & 0x0f) | 0x40;
            bytes[8] = (bytes[8] & 0x3f) | 0x80;
            let id = hex::encode(bytes);
            write!(
                text,
                "<http://example.org/{}-{}-{}-{}-{}> ",
                &id[..8],
                &id[8..12],
                &id[12..16],
                &id[16..20],
                &id[20..]
            )?;
        }
        text.push('.');
        fingerprint.add(&text[start..]);
        text.push(' ');
    }
    text.push('}');
    Ok((text, Change::Bulk(fingerprint)))
}

pub(super) fn execute(
    db: &Database,
    journal: &Mutex<Journal>,
    ticket: &Ticket<'_>,
    op: Op,
) -> Result<()> {
    let record = |v, event| journal.lock().unwrap().records.push((v, event));
    let (text, effect) = match op {
        Op::Select | Op::Ask | Op::Construct | Op::Properties => {
            let mut snap = db.snapshot(None)?;
            ticket.check()?;
            let event = op.query(&mut snap, ticket)?;
            record(snap.version, event);
            return ticket.check();
        }
        Op::Load => (data("INSERT", LOAD), Change::Load),
        Op::DropAll => ("DROP ALL".into(), Change::Drop),
        Op::CopyDefault => (
            format!("INSERT {{ ?x {LABEL} ?y }} WHERE {{ GRAPH ?g {{ ?x {NAME} ?y }} }}"),
            Change::DefaultLabels,
        ),
        Op::CopyNamed => (
            format!(
                "INSERT {{ GRAPH ?g {{ ?x {LABEL} ?y }} }} WHERE {{ GRAPH ?g {{ ?x {NAME} ?y }} }}"
            ),
            Change::NamedLabels,
        ),
        Op::Insert1k | Op::Insert10k => bulk(ticket, op.batch())?,
        Op::Delete1k | Op::Delete10k => {
            let snap = db.snapshot(None)?;
            let bits = named(&snap, &format!("{QUADS} LIMIT {}", op.batch()))?;
            record(snap.version, Event::Selected(bits));
            (data("DELETE", bits), Change::Delete(bits))
        }
        _ => unreachable!(),
    };
    let id = format!("trial-{}", ticket.id);
    loop {
        ticket.check()?;
        let mut tx = db.begin(&id)?;
        tx.apply(&text)?;
        ticket.check()?;
        // Cancellation never fabricates a rollback once publication starts.
        match tx.commit() {
            Ok(c) => {
                ensure!(!c.replayed, "unexpected replay");
                record(c.version, Event::Commit(effect));
                if let Change::Delete(mask) = effect {
                    ticket
                        .counters
                        .selected
                        .fetch_add(mask.count_ones() as u64, super::ORDER);
                }
                return Ok(());
            }
            Err(e) if e.is::<Conflict>() => {
                ticket.counters.retries.fetch_add(1, super::ORDER);
                if ticket.expired() {
                    return Err(Cancelled.into());
                }
            }
            Err(e) => return Err(e),
        }
    }
}

#[test]
fn replay_checks_bulk_graphs_cancellation_and_incorrect_answers() -> Result<()> {
    use super::{Counters, ORDER};
    use std::{
        sync::atomic::{AtomicBool, AtomicU64},
        time::{Duration, Instant},
    };

    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let journal = Mutex::new(Journal::default());
    let slot = AtomicU64::new(0);
    let mut ticket = Ticket {
        id: 1,
        seed: 226,
        slot: &slot,
        counters: &Counters::default(),
        end: Instant::now() + Duration::from_secs(120),
        stop: &AtomicBool::new(false),
    };
    let cancelled = execute(&db, &journal, &ticket, Op::Load).unwrap_err();
    assert!(cancelled.is::<Cancelled>());
    assert_eq!(db.snapshot(None)?.version, 0);
    for op in [
        Op::Load,
        Op::Select,
        Op::Ask,
        Op::Construct,
        Op::CopyDefault,
        Op::CopyNamed,
        Op::Properties,
        Op::Insert1k,
        Op::Insert10k,
        Op::Delete1k,
        Op::Load,
        Op::Delete10k,
    ] {
        ticket.id += 1;
        ticket.seed += 1;
        slot.store(ticket.id, ORDER);
        execute(&db, &journal, &ticket, op)?;
    }
    // Model a client that finishes an older read after a newer commit.
    {
        let mut log = journal.lock().unwrap();
        log.records.reverse();
        assert_eq!(log.check(&db, true)?, 9 + 7);
        assert_eq!(log.state.bulk.count, 11_000);
    }
    ticket.id += 1;
    slot.store(ticket.id, ORDER);
    execute(&db, &journal, &ticket, Op::DropAll)?;
    let mut log = journal.into_inner().unwrap();
    assert_eq!(log.check(&db, false)?, 0);
    assert_eq!(log.state.graph_count(), 0);
    log.records.push((log.state.version, Event::Count(1)));
    assert!(
        log.check(&db, false)
            .unwrap_err()
            .to_string()
            .contains("disagrees with model")
    );
    Ok(())
}
