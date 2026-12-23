//! Same paired domain/range partition and class edges as the named-graph PoC.
use anyhow::{Result, ensure};
use rayon::prelude::*;
use s3graph::{
    format::*,
    writer::{self, Options, Sizes, Writer},
};
use std::{
    fs::{self, File},
    io::BufWriter,
    path::Path,
};
pub const EX: &str = "https://example.org/manufacturing/";
pub const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
const TYPE: &str = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>";
const DEC: &str = "<http://www.w3.org/2001/XMLSchema#decimal>";
const PROPS: usize = 65536;
const CLASSES: usize = 7840000;
fn prop(i: usize) -> String {
    format!("<{EX}property/{i:08}>")
}
fn class(i: usize) -> String {
    format!("<{EX}class/{i:08}>")
}
fn object_term(i: usize, domain: bool) -> String {
    if !domain {
        return if i.is_multiple_of(2) {
            DEC.into()
        } else {
            format!("<{EX}Part>")
        };
    }
    let name = match i {
        0..2 => "BOMSmall",
        2..1002 => "BOMDense",
        1024..65024 if i.is_multiple_of(64) => "BOMSpread",
        _ => "Other",
    };
    format!("<{EX}{name}>")
}
pub fn generate(n: usize, dir: &Path, opts: Options) -> Result<Sizes> {
    ensure!((20..=10000).contains(&n) && n.is_multiple_of(20));
    fs::create_dir(dir)?;
    let mut c = Catalog::new(opts.codec, opts.aligned);
    c.graphs = (0..10).map(|g| format!("{EX}graph/{g:02}")).collect();
    let half = n / 2;
    let build = |k: usize| -> Result<(Segment, Sizes)> {
        let idx = k % half;
        let gid = idx * 10 / half;
        let g = &c.graphs[gid];
        let mut w = Writer::new(BufWriter::new(File::create_new(dir.join(object(k)))?), opts);
        let lo = idx * PROPS / half;
        let hi = (idx + 1) * PROPS / half;
        let domain = k < half;
        let pred = format!("<{RDFS}{}>", if domain { "domain" } else { "range" });
        let mut objects: Vec<_> = (lo..hi).map(|i| object_term(i, domain)).collect();
        objects.sort();
        objects.dedup();
        let mut terms = objects.clone();
        terms.push(pred.clone());
        terms.extend((lo..hi).map(prop));
        terms.sort();
        let id = |s: &String| terms.binary_search(s).unwrap() as u32;
        let mut rows: Vec<_> = (lo..hi)
            .map(|i| [id(&prop(i)), id(&pred), id(&object_term(i, domain))])
            .collect();
        let mut a = w.memory(g, &terms, &mut rows)?;
        a.subjects = Some([prop(lo), prop(hi - 1)]);
        a.predicates = vec![pred];
        a.objects = objects;

        let lo = k * CLASSES / n;
        let hi = (k + 1) * CLASSES / n;
        let mut keys: Vec<_> = (lo..hi).chain(lo / 1000..=(hi - 1) / 1000).collect();
        keys.sort_unstable();
        keys.dedup();
        let mut terms = vec![
            TYPE.into(),
            format!("<{RDFS}Class>"),
            format!("<{RDFS}subClassOf>"),
            format!("<{EX}Product>"),
        ];
        terms.sort();
        let id = |t: &str| terms.binary_search_by(|s| s.as_str().cmp(t)).unwrap() as u32;
        let (ty, cls, sub, prod) = (
            id(TYPE),
            id(&format!("<{RDFS}Class>")),
            id(&format!("<{RDFS}subClassOf>")),
            id(&format!("<{EX}Product>")),
        );
        terms.extend(keys.iter().copied().map(class));
        let id = |i| keys.binary_search(&i).unwrap() as u32 + 4;
        let mut rows = Vec::with_capacity(2 * (hi - lo));
        for i in lo..hi {
            rows.push([id(i), ty, cls]);
            rows.push([id(i), sub, if i == 0 { prod } else { id(i / 1000) }])
        }
        let mut b = w.memory(g, &terms, &mut rows)?;
        b.predicates = vec![TYPE.into(), format!("<{RDFS}subClassOf>")];
        b.subjects = Some([class(lo), class(hi - 1)]);
        let sizes = w.finish()?;
        Ok((
            Segment {
                placement: None,
                graph_id: Some(gid as u32),
                bytes: sizes.objects_bytes,
                sections: vec![a, b],
            },
            sizes,
        ))
    };
    let mut sizes = Sizes::default();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build()?;
    let segments = pool.install(|| {
        (0..n)
            .into_par_iter()
            .map(build)
            .collect::<Result<Vec<_>>>()
    })?;
    for (seg, s) in segments {
        sizes.add(&s);
        c.segments.push(seg)
    }
    ensure!(sizes.triples == 15811072);
    writer::save(dir, &c, sizes)
}
pub fn query(view: &str, case: &str) -> String {
    let pat = format!("?property rdfs:domain ex:{case} . ?property rdfs:range ?range .");
    let (vars, body) = match view {
        "fixed" => (
            "?property ?range",
            format!("GRAPH <{EX}graph/03> {{ {pat} }}"),
        ),
        "variable" => ("?g ?property ?range", format!("GRAPH ?g {{ {pat} }}")),
        _ => ("?property ?range", pat),
    };
    format!("PREFIX ex: <{EX}>\nPREFIX rdfs: <{RDFS}>\nSELECT {vars} WHERE {{ {body} }}")
}
pub fn expected(view: &str, case: &str) -> Vec<Vec<Option<String>>> {
    let mut v = vec![];
    let ids = match case {
        "BOMSmall" => (0..2).collect(),
        "BOMDense" => (2..1002).collect(),
        _ => (1024..65024).step_by(64).collect::<Vec<usize>>(),
    };
    for i in ids {
        let g = ((i + 1) * 10 - 1) / PROPS;
        if view == "default" || view == "fixed" && g != 3 {
            continue;
        }
        let mut row = vec![
            Some(format!("<{EX}property/{i:08}>")),
            Some(if i.is_multiple_of(2) {
                DEC.into()
            } else {
                format!("<{EX}Part>")
            }),
        ];
        if view == "variable" {
            row.insert(0, Some(format!("<{EX}graph/{g:02}>")))
        }
        v.push(row)
    }
    v.sort();
    v
}
