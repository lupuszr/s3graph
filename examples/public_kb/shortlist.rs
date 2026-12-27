//! Lexical candidate generation from raw dump lines and English text only.
//! This stage has no parser for reference queries, answer keys or benchmark types.
use super::*;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

#[path = "index.rs"]
pub(super) mod index;
pub const WIDTH: usize = 64;
#[derive(Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub text: String,
}
#[derive(Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Candidate {
    pub points: i32,
    pub triple: [String; 3],
}
type List = BTreeSet<Candidate>;
pub fn tasks() -> Result<Vec<Question>> {
    let q: Vec<Question> = serde_json::from_slice(&fs::read("english.json")?)?;
    ensure!(q.len() == 150 && q.iter().map(|x| &x.id).collect::<BTreeSet<_>>().len() == 150);
    Ok(q)
}

fn stop(s: &str) -> bool {
    matches!(
        s,
        "the"
            | "a"
            | "an"
            | "of"
            | "in"
            | "on"
            | "what"
            | "which"
            | "who"
            | "how"
            | "many"
            | "for"
            | "from"
            | "to"
            | "by"
            | "when"
            | "was"
            | "were"
            | "is"
            | "are"
            | "did"
            | "does"
            | "do"
            | "give"
            | "me"
            | "name"
            | "and"
            | "with"
            | "where"
            | "has"
            | "have"
            | "all"
            | "s"
            | "that"
            | "this"
            | "as"
            | "at"
            | "it"
            | "i"
            | "can"
            | "you"
            | "be"
            | "he"
            | "she"
            | "there"
            | "his"
            | "her"
            | "its"
            | "been"
            | "had"
            | "about"
            | "than"
            | "their"
    )
}
fn words(input: &str, mut f: impl FnMut(&str)) {
    let s = if let Some(iri) = input.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
        iri.rsplit(['#', '/']).next().unwrap_or(iri)
    } else if input.starts_with('"') {
        input.rsplit_once('"').map_or(input, |x| x.0)
    } else {
        input
    };
    let mut token = String::with_capacity(24);
    let mut lower = false;
    for c in s.chars().chain([' ']) {
        if !c.is_alphanumeric() || (lower && c.is_uppercase()) {
            if !token.is_empty() && !stop(&token) {
                f(&token)
            }
            token.clear();
        }
        lower = c.is_lowercase();
        if c.is_alphanumeric() {
            token.extend(c.to_lowercase());
        }
    }
}
pub fn overlap(text: &str, term: &str) -> usize {
    let mut q = BTreeSet::new();
    words(text, |word| {
        q.insert(word.to_string());
    });
    let mut count = 0;
    words(term, |word| {
        if q.remove(word) {
            count += 1
        }
    });
    count
}
struct Vocabulary {
    postings: FxHashMap<String, Vec<(usize, u32)>>,
}
impl Vocabulary {
    fn new(q: &[Question]) -> Self {
        let mut postings = FxHashMap::<String, Vec<(usize, u32)>>::default();
        for (i, item) in q.iter().enumerate() {
            let mut terms = BTreeSet::new();
            words(&item.text, |word| {
                terms.insert(word.to_string());
            });
            assert!(terms.len() <= 32);
            for (j, w) in terms.into_iter().enumerate() {
                postings.entry(w).or_default().push((i, 1 << j));
            }
        }
        Self { postings }
    }
    fn lookup(&self, field: &str) -> Matches {
        let mut out = Matches::default();
        words(field, |word| {
            out.len += 1;
            if let Some(rows) = self.postings.get(word) {
                out.hits.extend_from_slice(rows)
            }
        });
        out
    }
}
#[derive(Default)]
struct Matches {
    len: u32,
    hits: Vec<(usize, u32)>,
}

fn weight(masks: [u32; 3], lengths: [u32; 3]) -> i32 {
    let n = (masks[0] | masks[1] | masks[2]).count_ones();
    let tight = |i: usize| {
        let m = masks[i].count_ones();
        if m == 0 {
            0
        } else {
            12 * m / lengths[i].max(1) + if m == lengths[i] { 12 } else { 0 }
        }
    };
    (16 * n + tight(0) + tight(2) + 8 * masks[1].count_ones()) as i32
}
// The union retains every lexical winner, so rescoring this subset recovers
// the original top WIDTH, including the scan's descending RDF tie break.
pub(super) fn lexical_winners(task: &Question, facts: &[Fact]) -> Vec<(usize, i32)> {
    let vocab = Vocabulary::new(std::slice::from_ref(task));
    let mut ranked = Vec::new();
    for (i, fact) in facts.iter().enumerate() {
        let fields = fact.each_ref().map(|v| vocab.lookup(v));
        let bits = fields
            .each_ref()
            .map(|f| f.hits.iter().fold(0, |m, (_, b)| m | b));
        if bits != [0; 3] {
            ranked.push((weight(bits, fields.map(|f| f.len)), fact, i));
        }
    }
    ranked.sort_unstable_by(|a, b| b.cmp(a));
    ranked
        .into_iter()
        .take(WIDTH)
        .map(|(score, _, i)| (i, score))
        .collect()
}

fn select(path: &str, vocab: &Vocabulary, n: usize) -> Result<Vec<List>> {
    let mut lists = Vec::from_iter((0..n).map(|_| List::new()));
    let mut current = vec![[0u32; 3]; n];
    let mut touched = Vec::new();
    let mut predicates = HashMap::new();
    let mut last = String::new();
    let mut subject = Matches::default();
    let parser = oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NTriples);
    scan(path, |s, p, o| {
        if last != s {
            last.clear();
            last.push_str(s);
            subject = vocab.lookup(s);
        }
        let pred = if let Some(entry) = predicates.get(p) {
            entry
        } else {
            predicates
                .entry(p.to_owned())
                .or_insert_with(|| vocab.lookup(p))
        };
        let object = vocab.lookup(o);
        if subject.hits.is_empty() && object.hits.is_empty() && pred.hits.is_empty() {
            return Ok(());
        }
        let fields = [&subject, pred, &object];
        for (j, field) in fields.iter().enumerate() {
            for &(i, b) in &field.hits {
                if current[i] == [0; 3] {
                    touched.push(i)
                }
                current[i][j] |= b;
            }
        }
        let mut checked = None;
        for i in touched.drain(..) {
            let mask = std::mem::take(&mut current[i]);
            let points = weight(mask, fields.map(|f| f.len));
            let list = &mut lists[i];
            if list.len() >= WIDTH {
                let first = list.first().unwrap();
                if points < first.points
                    || (points == first.points
                        && [s, p, o] <= first.triple.each_ref().map(String::as_str))
                {
                    continue;
                }
            }
            if !*checked.get_or_insert_with(|| {
                let row = format!("{s} {p} {o} .");
                parser
                    .clone()
                    .for_slice(row.as_bytes())
                    .next()
                    .is_some_and(|r| r.is_ok())
            }) {
                continue;
            }
            list.insert(Candidate {
                points,
                triple: [s.to_owned(), p.to_owned(), o.to_owned()],
            });
            if list.len() > WIDTH {
                list.pop_first();
            }
        }
        Ok(())
    })?;
    Ok(lists)
}
pub fn shortlist(files: &[String]) -> Result<()> {
    let tasks = tasks()?;
    let vocab = Vocabulary::new(&tasks);
    let lists = files
        .par_iter()
        .map(|file| select(file, &vocab, tasks.len()))
        .collect::<Result<Vec<_>>>()?;
    let mut pooled: Vec<_> = (0..tasks.len()).map(|_| List::new()).collect();
    for rows in lists {
        for (a, b) in pooled.iter_mut().zip(rows) {
            a.extend(b);
        }
    }
    let mut union = BTreeSet::new();
    let mut ranked = std::collections::BTreeMap::new();
    for (task, list) in tasks.iter().zip(pooled) {
        let candidates: Vec<_> = list.into_iter().rev().take(WIDTH).collect();
        for c in &candidates {
            union.insert(format!("{} .\n", c.triple.join(" ")));
        }
        ranked.insert(&task.id, candidates);
    }
    eprintln!("{} questions, {} unique facts", tasks.len(), union.len());
    fs::write("pool.nt", union.into_iter().collect::<String>())?;
    fs::write("lexical.json", serde_json::to_vec(&ranked)?)?;
    Ok(())
}

// Diagnostic second pass. Retrieve outbound statements for explicitly named
// resources even if none of the predicate words appear in the question.
fn phrase(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}
pub(super) fn spans(text: &str) -> Vec<(usize, usize, String)> {
    let tokens: Vec<_> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let mut result = vec![];
    for i in 0..tokens.len() {
        if !tokens[i].starts_with(char::is_uppercase) || stop(&tokens[i].to_lowercase()) {
            continue;
        }
        for end in i + 1..=(i + 12).min(tokens.len()) {
            if stop(&tokens[end - 1].to_lowercase()) {
                continue;
            }
            let name = tokens[i..end].join(" ").to_lowercase();
            if name.chars().count() >= 3 {
                result.push((i, end, name))
            }
        }
    }
    result.sort_by_key(|(a, b, _)| std::cmp::Reverse(b - a));
    result
}
type Outgoing = BTreeSet<Fact>;
type Fact = [String; 3];
pub fn expand(paths: &[String]) -> Result<()> {
    let q = tasks()?;
    let mut mentions = BTreeSet::new();
    for question in &q {
        mentions.extend(spans(&question.text).into_iter().map(|v| v.2));
    }
    let find = |path: &String| -> Result<HashMap<String, Outgoing>> {
        let parser = oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NTriples);
        let mut facts = HashMap::<String, Outgoing>::new();
        let mut prev = String::new();
        let mut name = None;
        scan(path, |s, p, o| {
            if prev != s {
                prev.clear();
                prev.push_str(s);
                name = s
                    .strip_prefix("<http://dbpedia.org/resource/")
                    .and_then(|iri| {
                        let plain = iri.strip_suffix('>')?;
                        if plain.contains(':') {
                            return None;
                        }
                        let norm = phrase(plain);
                        mentions.get(&norm)
                    });
            }
            if let Some(title) = name {
                let row = format!("{s} {p} {o} .");
                if parser
                    .clone()
                    .for_slice(row.as_bytes())
                    .next()
                    .is_some_and(|v| v.is_ok())
                {
                    facts
                        .entry(title.clone())
                        .or_default()
                        .insert([s.into(), p.into(), o.into()]);
                }
            }
            Ok(())
        })?;
        Ok(facts)
    };
    let groups = paths.par_iter().map(find).collect::<Result<Vec<_>>>()?;
    let mut facts = HashMap::<String, Outgoing>::new();
    for g in groups {
        for (k, v) in g {
            facts.entry(k).or_default().extend(v);
        }
    }
    let lexical: HashMap<String, Vec<Candidate>> =
        serde_json::from_slice(&fs::read("lexical.json")?)?;
    let mut union = BTreeSet::new();
    let mut details = std::collections::BTreeMap::new();
    for item in q {
        let mut covered = BTreeSet::new();
        let mut entities = Vec::new();
        let mut by_p = std::collections::BTreeMap::<String, Vec<Fact>>::new();
        for (start, end, name) in spans(&item.text) {
            if (start..end).any(|i| covered.contains(&i)) {
                continue;
            }
            let Some(rows) = facts.get(&name) else {
                continue;
            };
            if !rows.iter().any(|r| {
                r[1].starts_with("<http://dbpedia.org/ontology/")
                    || r[1].starts_with("<http://dbpedia.org/property/")
            }) {
                continue;
            }
            covered.extend(start..end);
            for t in rows {
                by_p.entry(t[1].clone()).or_default().push(t.clone());
            }
            entities.push(name);
        }
        let mut chosen = BTreeSet::new();
        for depth in 0..128 {
            let mut any = false;
            for rows in by_p.values() {
                if let Some(t) = rows.get(depth) {
                    any = true;
                    chosen.insert(t.clone());
                }
                if chosen.len() == 128 {
                    break;
                }
            }
            if !any || chosen.len() == 128 {
                break;
            }
        }
        chosen.extend(lexical[&item.id].iter().map(|c| c.triple.clone()));
        for t in &chosen {
            union.insert(format!("{} .\n", t.join(" ")));
        }
        details.insert(
            item.id,
            serde_json::json!({"mentions":entities,"candidates":chosen}),
        );
    }
    std::fs::create_dir("expanded")?;
    eprintln!("{} unique facts after expansion", union.len());
    fs::write("expanded/pool.nt", union.into_iter().collect::<String>())?;
    fs::write("expanded/selection.json", serde_json::to_vec(&details)?)?;
    for file in ["english.json", "lexical.json", "ontology.nt"] {
        fs::copy(file, Path::new("expanded").join(file))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_whole_words() {
        let spans = spans("Where was Ada Lovelace born?");
        assert!(spans.contains(&(2, 4, phrase("Ada_Lovelace"))));
        assert!(!spans.iter().any(|(_, _, label)| label == "where"));
        assert_eq!(overlap("Ada", "<urn:test/Canada>"), 0);
    }

    #[test]
    fn one_pass_matches_standalone_questions() -> Result<()> {
        let q = |s: &str| Question {
            id: s.to_string(),
            text: s.to_string(),
        };
        let mut file = tempfile::NamedTempFile::new()?;
        use std::io::Write;
        for i in 0..100 {
            writeln!(
                file,
                "<urn:book/Novel> <urn:test/author> <urn:writer/Jane_{i}> ."
            )?;
        }
        writeln!(
            file,
            "<urn:person/John> <urn:city/home> <urn:place/Delhi> ."
        )?;
        let path = file.path().to_str().unwrap();
        let a = select(path, &Vocabulary::new(&[q("Author of Novel")]), 1)?;
        let b = select(
            path,
            &Vocabulary::new(&[q("Delhi"), q("Author of Novel")]),
            2,
        )?;
        assert_eq!(b[0].len(), 1);
        assert_eq!(a[0].len(), WIDTH);
        assert!(a[0] == b[1]);
        Ok(())
    }
}
