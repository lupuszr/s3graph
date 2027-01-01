use crate::{
    dict,
    format::*,
    pack,
    predicates::{PredicateBuilder, PredicateMode},
    prepare,
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::Path,
};

pub const DEFAULT_FRAME_TERMS: usize = 64;

#[derive(clap::Args)]
pub struct BuildOptions {
    #[command(flatten)]
    options: Options,
    /// Terms per Zstd frame (16, 32, 64 or 128). Defaults to 64 with Zstd.
    /// Use 512 for original pages. Uncompressed dictionaries always use 512.
    #[arg(long)]
    frame_terms: Option<usize>,
}

impl BuildOptions {
    pub fn resolve(self) -> Result<Options> {
        let width = self
            .frame_terms
            .unwrap_or(if self.options.flags & ZSTD == 0 {
                TERMS
            } else {
                DEFAULT_FRAME_TERMS
            });
        self.options.with_frame_terms(width)
    }
}

#[derive(Clone, Copy, Debug, clap::Args)]
pub struct Options {
    #[arg(long, value_enum, default_value = "adaptive-v1")]
    pub codec: Codec,
    #[arg(long, default_value_t = 7, value_parser = clap::value_parser!(u8).range(..=7))]
    pub flags: u8,
    #[arg(long)]
    pub aligned: bool,
}
impl Options {
    /// Override frame width while retaining the three dictionary feature bits.
    pub fn with_frame_terms(mut self, terms: usize) -> Result<Self> {
        crate::frames::frame_terms(self.flags)?;
        self.flags = crate::frames::flags_for(self.flags & 7, terms)?;
        Ok(self)
    }
}
impl Default for Options {
    fn default() -> Self {
        Self {
            codec: Codec::AdaptiveV1,
            flags: crate::frames::flags_for(7, DEFAULT_FRAME_TERMS).expect("valid frame default"),
            aligned: false,
        }
    }
}
#[derive(Serialize, Deserialize, Default, Debug)]
pub struct Sizes {
    pub triples: u64,
    pub terms: u64,
    pub index_payload: u64,
    pub index_metadata: u64,
    pub dictionary_payload: u64,
    pub dictionary_root: u64,
    pub raw_pages: u64,
    pub packed_pages: u64,
    pub column_modes: [u64; 4],
    pub tail_bits: u64,
    pub alignment_bytes: u64,
    pub virtual_4k_page_fill: u64,
    pub unused_final_row_slots: u64,
    pub unused_final_term_slots: u64,
    pub virtual_slot64_padding: u64,
    pub over64: u64,
    pub catalog_bytes: u64,
    pub ibf_bytes: u64,
    pub objects_bytes: u64,
}
impl Sizes {
    pub fn add(&mut self, b: &Self) {
        macro_rules! sum{($($f:ident),*)=>{$(self.$f+=b.$f;)*}}
        sum!(
            triples,
            terms,
            index_payload,
            index_metadata,
            dictionary_payload,
            dictionary_root,
            raw_pages,
            packed_pages,
            tail_bits,
            alignment_bytes,
            virtual_4k_page_fill,
            unused_final_row_slots,
            unused_final_term_slots,
            virtual_slot64_padding,
            over64,
            objects_bytes
        );
        for i in 0..4 {
            self.column_modes[i] += b.column_modes[i]
        }
    }
}
pub struct Writer<'a, W> {
    out: W,
    opts: Options,
    pub sizes: Sizes,
    predicates: Option<&'a mut PredicateBuilder>,
    ibf: Option<&'a mut crate::reader::persistent::Builder>,
    local_ibf: bool,
}
impl<'a, W: Write> Writer<'a, W> {
    pub fn new(out: W, opts: Options) -> Self {
        Self {
            out,
            opts,
            sizes: Sizes::default(),
            predicates: None,
            ibf: None,
            local_ibf: false,
        }
    }
    pub(crate) fn with_local_ibf(mut self) -> Self {
        self.local_ibf = true;
        self
    }
    pub fn with_predicates(mut self, builder: &'a mut PredicateBuilder) -> Self {
        self.predicates = Some(builder);
        self
    }
    fn page(&mut self, b: &[u8], decoded: usize) -> Result<Pin> {
        let s = &mut self.sizes;
        if self.opts.aligned {
            let pad = (8 - s.objects_bytes % 8) % 8;
            self.out.write_all(&[0u8; 8][..pad as usize])?;
            s.alignment_bytes += pad;
            s.objects_bytes += pad;
        }
        let p = Pin::new(s.objects_bytes, b, decoded)?;
        self.out.write_all(b)?;
        s.objects_bytes += b.len() as u64;
        s.virtual_4k_page_fill += ((4096 - b.len() % 4096) % 4096) as u64;
        Ok(p)
    }
    fn directory(&mut self, b: &[u8]) -> Result<Pin> {
        ensure!(b.len() <= MAX_METADATA_BYTES, "oversize directory");
        self.page(b, b.len())
    }
    fn index(
        &mut self,
        mut stream: impl Iterator<Item = Result<Row>>,
        expected: u64,
        order: usize,
    ) -> Result<Pin> {
        let mut leaves = Vec::new();
        let mut prev = None;
        let mut n = 0;
        loop {
            let a = stream.by_ref().take(ROWS).collect::<Result<Vec<_>>>()?;
            if a.is_empty() {
                break;
            }
            ensure!(
                prev.is_none_or(|k| k < a[0]) && a.windows(2).all(|x| x[0] < x[1]),
                "unsorted index"
            );
            prev = a.last().copied();
            if order == 0
                && let Some(builder) = &mut self.ibf
            {
                builder.rows(&a)?;
            }
            if order == 1
                && let Some(builder) = &mut self.predicates
            {
                builder.observe(&a);
            }
            n += a.len() as u64;
            let page = pack::encode(&a, self.opts.codec);
            if order < 2
                && (expected > ROWS as u64
                    || crate::planner::paths::Strategy::CompactStatistics.enabled())
                && let Some(builder) = &mut self.predicates
            {
                builder.collector.observe(order, &a, page.data.len());
            }
            if page.data.len() == a.len() * 12 {
                self.sizes.raw_pages += 1
            } else {
                self.sizes.packed_pages += 1;
                self.sizes.tail_bits += page.waste as u64;
                for &m in &page.data[2..5] {
                    self.sizes.column_modes[m as usize] += 1
                }
                ensure!(
                    pack::decode(&page.data, a.len() * 12, self.opts.codec)? == pack::raw(&a),
                    "bitpack mismatch"
                );
            }
            self.sizes.index_payload += page.data.len() as u64;
            self.sizes.unused_final_row_slots += (ROWS - a.len()) as u64;
            leaves.push((a[0], self.page(&page.data, a.len() * 12)?));
        }
        ensure!(n == expected && n > 0);
        let mut root = vec![];
        for group in leaves.chunks(FANOUT) {
            let mut b = Vec::with_capacity(group.len() * 60);
            for (key, p) in group {
                prepare::write_row(&mut b, *key)?;
                p.write(&mut b)?
            }
            prepare::write_row(&mut root, group[0].0)?;
            self.directory(&b)?.write(&mut root)?;
            self.sizes.index_metadata += b.len() as u64;
        }
        self.sizes.index_metadata += root.len() as u64;
        self.directory(&root)
    }
    fn dictionary<S: AsRef<str>>(
        &mut self,
        words: impl Iterator<Item = io::Result<S>>,
        n: u32,
        graph: &str,
        table: &[Vec<u8>],
        wide: bool,
    ) -> Result<Pin> {
        let flags = self.opts.flags | if wide { WIDE } else { 0 };
        ensure!(
            flags & FRAME_PINS == 0,
            "frame pins are selected by the encoder"
        );
        let mut root = dict::header(flags, n, graph, table)?;
        let mut pins = Vec::new();
        let mut words = words;
        let mut total = 0;
        let mut compressor = zstd::bulk::Compressor::new(3)?;
        let mut last: Option<S> = None;
        loop {
            let mut block = words.by_ref().take(TERMS).collect::<io::Result<Vec<_>>>()?;
            if block.is_empty() {
                break;
            }
            ensure!(
                last.as_ref().is_none_or(|t| t.as_ref() < block[0].as_ref())
                    && block.windows(2).all(|w| w[0].as_ref() < w[1].as_ref())
            );
            if let Some(builder) = &mut self.predicates {
                builder.words(total, &block);
            }
            if let Some(builder) = &mut self.ibf {
                for (i, w) in block.iter().enumerate() {
                    builder.word(total + i, w.as_ref().as_bytes())?;
                }
            }
            total += block.len();
            self.sizes.unused_final_term_slots += (TERMS - block.len()) as u64;
            for w in &block {
                let w = w.as_ref();
                self.sizes.virtual_slot64_padding += 64usize.saturating_sub(w.len()) as u64;
                self.sizes.over64 += u64::from(w.len() > 64)
            }
            let (stored, len) = crate::frames::encode(&block, flags, table, &mut compressor)?;
            crate::frames::pins::append(
                &mut pins,
                (total - block.len()) / TERMS,
                &block,
                flags,
                &stored,
            )?;
            self.sizes.dictionary_payload += stored.len() as u64;
            dict::separator(
                &mut root,
                flags,
                last.as_ref().map_or(&[][..], |t| t.as_ref().as_bytes()),
                block[0].as_ref().as_bytes(),
            )?;
            last = block.pop();
            self.page(&stored, len)?.write(&mut root)?;
        }
        ensure!(total == n as usize && n > 0);
        if let Some(builder) = &mut self.predicates {
            builder.end_section(n)?;
        }
        self.sizes.terms += n as u64;
        if !pins.is_empty() && root.len() + pins.len() <= MAX_METADATA_BYTES {
            root[MAGIC.len()] |= FRAME_PINS;
            root.extend_from_slice(&pins);
        }
        self.sizes.dictionary_root += root.len() as u64;
        self.directory(&root)
    }
    pub fn prepared(&mut self, dir: &Path, graph: &str) -> Result<Section> {
        let st: prepare::Stats = serde_json::from_slice(&fs::read(dir.join("stats.json"))?)?;
        let start = self.sizes.objects_bytes;
        if let Some(builder) = &mut self.ibf {
            builder.begin(st.terms as usize);
        }
        let mut indexes = Vec::new();
        for (i, order) in prepare::ORDERS.into_iter().enumerate() {
            let mut r = BufReader::new(File::open(dir.join(order))?);
            let it = std::iter::from_fn(|| prepare::read_row(&mut r).transpose());
            indexes.push(self.index(it, st.triples, i)?)
        }
        let mut names = dict::Names::default();
        if self.opts.flags & PREFIX != 0 {
            for (i, t) in prepare::terms(dir)?.enumerate() {
                names.add(t?.as_bytes(), i)
            }
        }
        let root = self.dictionary(
            prepare::terms(dir)?,
            st.terms,
            graph,
            &names.table(),
            st.max_bytes >= u16::MAX as usize,
        )?;
        self.sizes.triples += st.triples;
        Ok(Section {
            ibf: vec![],
            start,
            indexes: indexes.try_into().unwrap(),
            root,
            triples: st.triples,
            predicates: vec![],
            subjects: None,
            objects: vec![],
        })
    }
    /// Write a caller-bounded section with a sorted dictionary and local IDs.
    pub fn memory(&mut self, graph: &str, terms: &[String], rows: &mut [Row]) -> Result<Section> {
        rows.sort_unstable();
        self.write_sorted(graph, terms, rows)
    }

    pub(crate) fn write_sorted(
        &mut self,
        graph: &str,
        terms: &[impl AsRef<str>],
        rows: &mut [Row],
    ) -> Result<Section> {
        let ibf = if self.local_ibf {
            crate::reader::persistent::local(terms, rows)?
        } else {
            Default::default()
        };
        self.write_filtered(graph, terms, rows, ibf)
    }

    pub(crate) fn write_filtered(
        &mut self,
        graph: &str,
        terms: &[impl AsRef<str>],
        rows: &mut [Row],
        (ibf, prefix): (Vec<u8>, Vec<u8>),
    ) -> Result<Section> {
        let start = self.sizes.objects_bytes;
        let triples = rows.len() as u64;
        let mut indexes = Vec::new();
        ensure!(rows.iter().flatten().all(|v| (*v as usize) < terms.len()));
        self.out.write_all(&prefix)?;
        self.sizes.objects_bytes += prefix.len() as u64;
        self.sizes.ibf_bytes += prefix.len() as u64;
        for order in 0..3 {
            if order > 0 {
                rows.sort_unstable();
            }
            indexes.push(self.index(rows.iter().copied().map(Ok), triples, order)?);
            for row in rows.iter_mut() {
                row.rotate_left(1)
            }
        }
        let mut names = dict::Names::default();
        if self.opts.flags & PREFIX != 0 {
            for (i, t) in terms.iter().enumerate() {
                names.add(t.as_ref().as_bytes(), i)
            }
        }
        let root = self.dictionary(
            terms.iter().map(|t| Ok(t.as_ref())),
            terms.len().try_into()?,
            graph,
            &names.table(),
            terms.iter().any(|w| w.as_ref().len() >= u16::MAX as usize),
        )?;
        self.sizes.triples += triples;
        let mut section = Section {
            ibf,
            start,
            indexes: indexes.try_into().unwrap(),
            root,
            triples,
            predicates: vec![],
            subjects: None,
            objects: vec![],
        };
        if !section.ibf.is_empty() {
            crate::reader::persistent::seal(&mut section);
        }
        Ok(section)
    }
    pub fn finish(mut self) -> Result<Sizes> {
        self.out.flush()?;
        Ok(self.sizes)
    }
}
#[derive(Serialize, Deserialize, Debug)]
pub struct Anchor {
    pub bytes: u64,
    pub sha256: String,
}
pub(crate) fn save_catalog(dir: &Path, catalog: &Catalog) -> Result<u64> {
    let b = crate::catalog::encode(catalog)?;
    let anchor = Anchor {
        bytes: b.len() as u64,
        sha256: hex::encode(Sha256::digest(&b)),
    };
    File::create_new(dir.join("catalog.z"))?.write_all(&b)?;
    File::create_new(dir.join("pin.json"))?.write_all(&serde_json::to_vec_pretty(&anchor)?)?;
    Ok(anchor.bytes)
}
pub fn save(dir: &Path, catalog: &Catalog, mut sizes: Sizes) -> Result<Sizes> {
    ensure!(
        sizes.objects_bytes
            == sizes.index_payload
                + sizes.index_metadata
                + sizes.dictionary_payload
                + sizes.dictionary_root
                + sizes.alignment_bytes
    );
    sizes.catalog_bytes = save_catalog(dir, catalog)?;
    File::create_new(dir.join("sizes.json"))?.write_all(&serde_json::to_vec_pretty(&sizes)?)?;
    Ok(sizes)
}
pub fn load_catalog(b: &[u8], anchor: &Anchor) -> Result<Catalog> {
    ensure!(b.len() <= MAX_CATALOG_BYTES, "catalog too large");
    Ok(crate::catalog::CatalogView::open(bytes::Bytes::copy_from_slice(b), anchor)?.into_owned())
}
pub(crate) fn legacy_catalog(b: &[u8]) -> Result<Catalog> {
    let mut dec = flate2::read::ZlibDecoder::new(b);
    let mut buf = Vec::new();
    dec.by_ref().take(64 << 20).read_to_end(&mut buf)?;
    ensure!(buf.len() < 64 << 20 && dec.total_in() == b.len() as u64);
    let catalog: Catalog = serde_json::from_slice(&buf)?;
    validate_catalog(&catalog)?;
    Ok(catalog)
}
pub(crate) fn validate_catalog(catalog: &Catalog) -> Result<()> {
    if let Some(index) = &catalog.predicate_index {
        index.validate(catalog.segments.iter().map(|s| s.sections.len()).sum())?;
    }
    let packed = catalog.format == PACKED_CATALOG;
    ensure!(
        (packed || catalog.format == CATALOG && catalog.objects.is_empty())
            && catalog.layout == "r226dic1-v1"
            && matches!(catalog.alignment, 1 | 8)
    );
    let mut seen = std::collections::HashSet::new();
    for g in &catalog.graphs {
        ensure!(seen.insert(oxrdf::NamedNodeRef::new(g)?))
    }
    let (mut object_id, mut offset) = (0, 0);
    for (i, seg) in catalog.segments.iter().enumerate() {
        ensure!(
            seg.placement.is_some() == packed,
            "wrong placement for catalog version"
        );
        if packed {
            let range = catalog.range(i, 0, seg.bytes)?;
            ensure!(
                range.id == object_id && range.start == offset,
                "non-contiguous segment placement"
            );
            offset = range.end;
            if offset == range.total {
                object_id += 1;
                offset = 0;
            }
        }
        ensure!(
            seg.graph_id
                .is_none_or(|id| (id as usize) < catalog.graphs.len())
                && !seg.sections.is_empty(),
            "invalid graph or empty segment"
        );
        let mut start = 0;
        for sec in &seg.sections {
            ensure!(sec.start == start && sec.triples > 0);
            for p in sec.indexes.iter().chain([&sec.root]) {
                p.check_metadata(start, seg.bytes)?;
                ensure!(p.1 == p.2);
                start = p.end()?
            }
            ensure!(sec.subjects.as_ref().is_none_or(|[a, b]| a <= b))
        }
        ensure!(start == seg.bytes)
    }
    ensure!(
        offset == 0 && object_id == catalog.objects.len(),
        "incomplete object coverage"
    );
    Ok(())
}
pub fn from_prepared<'a>(
    inputs: impl IntoIterator<Item = (&'a Path, &'a str)>,
    out: &Path,
    opts: Options,
) -> Result<Sizes> {
    from_prepared_with_index(inputs, out, opts, PredicateMode::default())
}
pub fn from_prepared_with_index<'a>(
    inputs: impl IntoIterator<Item = (&'a Path, &'a str)>,
    out: &Path,
    opts: Options,
    mode: PredicateMode,
) -> Result<Sizes> {
    fs::create_dir(out)?;
    let mut c = Catalog::new(opts.codec, opts.aligned);
    let mut predicates = PredicateBuilder::new(mode);
    let mut sizes = Sizes::default();
    let inputs: Vec<_> = inputs.into_iter().collect();
    let mut ibf = if inputs.len() >= 8 {
        let mut rows = 0u64;
        for (dir, _) in &inputs {
            rows = rows
                .checked_add(fs::metadata(dir.join("spo"))?.len() / 12)
                .ok_or_else(|| anyhow::anyhow!("IBF size overflow"))?;
        }
        Some(crate::reader::persistent::Builder::new(out, rows)?)
    } else {
        None
    };
    for (dir, g) in inputs {
        let graph_id = if g.is_empty() {
            None
        } else {
            oxrdf::NamedNodeRef::new(g)?;
            Some(c.graphs.iter().position(|s| s == g).unwrap_or_else(|| {
                c.graphs.push(g.to_owned());
                c.graphs.len() - 1
            }) as u32)
        };
        if fs::metadata(dir.join("spo"))?.len() == 0 {
            continue;
        }
        let mut w = Writer::new(
            BufWriter::new(File::create_new(out.join(object(c.segments.len())))?),
            opts,
        )
        .with_predicates(&mut predicates);
        w.ibf = ibf.as_mut();
        let sec = w.prepared(dir, g)?;
        let s = w.finish()?;
        if let Some(builder) = &mut ibf {
            builder.end((&sec).into())?;
        }
        sizes.add(&s);
        c.segments.push(Segment {
            placement: None,
            graph_id,
            bytes: s.objects_bytes,
            sections: vec![sec],
        });
    }
    predicates.finish(&mut c)?;
    if let Some(ibf) = ibf
        && c.segments.len() >= 8
    {
        sizes.ibf_bytes = ibf.finish(out, &mut c)?;
    }
    save(out, &c, sizes)
}
