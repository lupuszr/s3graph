//! One batched scan of every SPO leaf of a published snapshot. The lexical
//! scores are independent per question. Only the I/O and tokenization are shared.
use super::*;
use crate::full::GRAPH;
use s3graph::{
    pack,
    reader::{DictionaryFilter, Kind, ReadLimits, Reader},
    store::Local,
    writer::Anchor,
};
use std::{collections::BTreeMap, sync::Arc};

type Entry = Arc<Fact>;
type ByPredicate = BTreeMap<String, BTreeSet<Entry>>;

struct Selection {
    ranked: Vec<BTreeSet<(i32, Entry)>>,
    outgoing: HashMap<String, ByPredicate>,
    rows: u64,
    bytes: u64,
}
fn keep(set: &mut BTreeSet<Entry>, fact: Entry) {
    set.insert(fact);
    if set.len() > 128 {
        set.pop_last();
    }
}
impl Selection {
    fn new(n: usize) -> Self {
        Self {
            ranked: vec![BTreeSet::new(); n],
            outgoing: Default::default(),
            rows: 0,
            bytes: 0,
        }
    }
    fn merge(&mut self, other: Self) {
        self.rows += other.rows;
        self.bytes += other.bytes;
        for (to, from) in self.ranked.iter_mut().zip(other.ranked) {
            to.extend(from);
            while to.len() > WIDTH {
                to.pop_first();
            }
        }
        for (title, group) in other.outgoing {
            let dst = self.outgoing.entry(title).or_default();
            for (pred, values) in group {
                let entries = dst.entry(pred).or_default();
                for fact in values {
                    keep(entries, fact);
                }
            }
        }
    }
    fn finish(&self, i: usize, task: &Question) -> BTreeSet<Entry> {
        let mut terms = BTreeSet::new();
        let mut props = BTreeMap::<&str, Vec<Entry>>::new();
        for (a, b, name) in spans(&task.text) {
            if (a..b).any(|pos| terms.contains(&pos)) {
                continue;
            }
            let Some(rows) = self.outgoing.get(&name) else {
                continue;
            };
            if !rows.keys().any(|p| {
                p.starts_with("<http://dbpedia.org/ontology/")
                    || p.starts_with("<http://dbpedia.org/property/")
            }) {
                continue;
            }
            terms.extend(a..b);
            for (p, values) in rows {
                props.entry(p).or_default().extend(values.iter().cloned());
            }
        }
        let mut list = BTreeSet::new();
        for depth in 0..128 {
            let mut any = false;
            for values in props.values() {
                if let Some(v) = values.get(depth) {
                    list.insert(v.clone());
                    any = true;
                }
                if list.len() >= 128 {
                    break;
                }
            }
            if !any || list.len() >= 128 {
                break;
            }
        }
        list.extend(self.ranked[i].iter().map(|e| e.1.clone()));
        list
    }
    fn scan(
        &mut self,
        rd: &Reader,
        idx: usize,
        vocab: &Vocabulary,
        mentions: &BTreeSet<String>,
    ) -> Result<DictionaryFilter> {
        let mut sections = rd.catalog.sections(idx);
        ensure!(sections.len() == 1);
        let section = sections.next().unwrap();
        let view = rd.section(idx, section);
        ensure!(view.graph() == GRAPH);
        let mut dict = Vec::new();
        let mut matches = Vec::new();
        let filter = view.scan_terms(|word| {
            let s = std::str::from_utf8(word)?;
            matches.push(vocab.lookup(s));
            dict.push(s.to_owned());
            Ok(())
        })?;
        let mut masks = vec![[0; 3]; self.ranked.len()];
        let mut touched = vec![];
        let mut previous = None;
        let mut mention = None;
        let mut count = 0;
        let leaves = view.leaves(0, [0; 3], [u32::MAX; 3])?;
        for group in leaves.chunks(64) {
            view.gather(
                &group.iter().map(|e| &e.pin).collect::<Vec<_>>(),
                Kind::Index,
            )?;
            for leaf in group {
                let bytes = view.page(&leaf.pin, Kind::Index)?;
                for row in bytes.chunks_exact(12) {
                    let ids = pack::row(row).map(|v| v as usize);
                    ensure!(
                        ids.iter().all(|&id| id < dict.len())
                            && previous.is_none_or(|prev| prev < ids)
                    );
                    let words = ids.map(|id| dict[id].as_str());
                    if previous.is_none_or(|prev: [usize; 3]| prev[0] != ids[0]) {
                        mention = words[0]
                            .strip_prefix("<http://dbpedia.org/resource/")
                            .and_then(|s| s.strip_suffix('>'))
                            .filter(|s| !s.contains(':') && !s.contains('?'))
                            .and_then(|s| mentions.get(&phrase(s)));
                    }
                    previous = Some(ids);
                    count += 1;
                    let mut owned = None;
                    let mut fact = || {
                        Arc::clone(owned.get_or_insert_with(|| Arc::new(words.map(str::to_owned))))
                    };
                    if let Some(name) = mention {
                        let by_p = self.outgoing.entry(name.clone()).or_default();
                        keep(by_p.entry(words[1].to_owned()).or_default(), fact());
                    }
                    let fields = ids.map(|id| &matches[id]);
                    for (j, f) in fields.iter().enumerate() {
                        for &(i, bit) in &f.hits {
                            if masks[i] == [0; 3] {
                                touched.push(i);
                            }
                            masks[i][j] |= bit;
                        }
                    }
                    for i in touched.drain(..) {
                        let points = weight(std::mem::take(&mut masks[i]), fields.map(|f| f.len));
                        let list = &mut self.ranked[i];
                        if list.len() == WIDTH {
                            let (min, term) = list.first().unwrap();
                            if points < *min
                                || (points == *min && words <= term.each_ref().map(String::as_str))
                            {
                                continue;
                            }
                        }
                        list.insert((points, fact()));
                        if list.len() > WIDTH {
                            list.pop_first();
                        }
                    }
                }
            }
        }
        ensure!(count == section.triples, "incomplete SPO traversal");
        self.rows += count;
        self.bytes += rd.stats.borrow().bytes;
        Ok(filter)
    }
}

pub(crate) fn open(anchor: &Anchor) -> Result<Reader> {
    let mut rd = Reader::open(Box::new(Local("data".into())), anchor, Default::default())?;
    // Cumulative work per question on a local 2.66B-record archive, not RAM.
    rd.set_read_limits(ReadLimits {
        reads: 1_000_000,
        bytes: 8 << 30,
        decoded: 32 << 30,
        seconds: 600,
    });
    Ok(rd)
}

pub(crate) fn scan(
    rd: &mut Reader,
    anchor: &Anchor,
    tasks: &[Question],
) -> Result<Vec<BTreeSet<Entry>>> {
    let vocab = Vocabulary::new(tasks);
    let mentions = tasks
        .iter()
        .flat_map(|q| spans(&q.text).into_iter().map(|v| v.2))
        .collect();
    let n = rd.catalog.segment_count();
    let budget = 2usize << 30;
    let mut retained = 0;
    let mut combined = Selection::new(tasks.len());
    let now = std::time::Instant::now();
    let workers = rayon::current_num_threads().min(3);
    for first in (0..n).step_by(workers * 32) {
        let end = (first + workers * 32).min(n);
        let results = (0..workers)
            .into_par_iter()
            .map(|w| -> Result<_> {
                let mut reader = open(anchor)?;
                let mut result = Selection::new(tasks.len());
                let mut filters = vec![];
                for i in (first + w..end).step_by(workers) {
                    reader.replay();
                    filters.push(
                        result
                            .scan(&reader, i, &vocab, &mentions)
                            .with_context(|| format!("scan segment {i}"))?,
                    );
                }
                Ok((result, filters))
            })
            .collect::<Result<Vec<_>>>()?;
        for (part, filters) in results {
            combined.merge(part);
            for f in filters {
                if retained + f.bytes() <= budget {
                    retained += f.bytes();
                    rd.retain_dictionary_filter(f);
                }
            }
        }
        eprintln!(
            "candidates {end}/{n} {} rows {} bytes",
            combined.rows, combined.bytes
        );
    }
    let count: u64 = (0..n)
        .flat_map(|i| rd.catalog.sections(i))
        .map(|s| s.triples)
        .sum();
    ensure!(combined.rows == count);
    fs::write(
        "scan.json",
        serde_json::to_vec_pretty(&serde_json::json!({
            "catalog":anchor.sha256,"sections":n,"rows":combined.rows,"bytes":combined.bytes,
            "filter_bytes":retained,"elapsed_s":now.elapsed().as_secs_f64(),"questions":tasks.len()
        }))?,
    )?;
    Ok(tasks
        .iter()
        .enumerate()
        .map(|(i, t)| combined.finish(i, t))
        .collect())
}
