//! R226DIC1 dictionary. Terms are compared as complete serialized RDF values.
use crate::format::*;
use anyhow::{Context, Result, ensure};
use std::{borrow::Cow, collections::HashMap};

pub fn namespace(t: &[u8]) -> &[u8] {
    if t.first() == Some(&b'<')
        && let Some(i) = t.iter().rposition(|b| matches!(b, b'/' | b'#' | b':'))
        && i > 0
    {
        return &t[..=i];
    }
    &[]
}
#[derive(Default)]
pub struct Names(HashMap<Vec<u8>, (usize, usize)>);
pub const MAX_CANDIDATES: usize = 4096;
pub const MAX_PREFIX_BYTES: usize = 1024;
impl Names {
    pub fn add(&mut self, t: &[u8], i: usize) {
        let p = namespace(t);
        if p.is_empty() || p.len() > MAX_PREFIX_BYTES {
            return;
        }
        // A prefix outside the budget only loses a compression opportunity.
        if let Some((n, _)) = self.0.get_mut(p) {
            *n += 1;
            return;
        }
        self.0.insert(p.to_vec(), (1, i));
        if self.0.len() > MAX_CANDIDATES {
            self.0.retain(|_, (n, _)| {
                *n -= 1;
                *n > 0
            })
        }
    }
    pub fn table(self) -> Vec<Vec<u8>> {
        let mut a: Vec<_> = self
            .0
            .into_iter()
            .filter_map(|(p, (n, i))| {
                let score = (n as i64 - 1) * p.len() as i64 - n as i64 - 2;
                (score > 0).then_some((-score, i, p))
            })
            .collect();
        a.sort_unstable();
        a.into_iter().take(63).map(|x| x.2).collect()
    }
}
fn put_word(out: &mut Vec<u8>, flags: u8, word: &[u8]) -> Result<()> {
    if flags & WIDE != 0 && word.len() >= u16::MAX as usize {
        out.extend(u16::MAX.to_le_bytes());
        out.extend(u32::try_from(word.len())?.to_le_bytes());
        out.extend(word);
        Ok(())
    } else {
        put_cell(out, word)
    }
}

fn word_cell<'a>(b: &mut &'a [u8], flags: u8) -> Result<&'a [u8]> {
    if flags & WIDE != 0 && b.starts_with(&u16::MAX.to_le_bytes()) {
        take::<2>(b)?;
        let n = u32::from_le_bytes(take(b)?) as usize;
        ensure!(n >= u16::MAX as usize, "noncanonical extended cell");
        b.split_off(..n).context("short extended cell")
    } else {
        cell(b)
    }
}

/// In wide sections the shortest separating prefix avoids copying a large
/// literal into the root. The key is compared as bytes, never as UTF-8.
pub(crate) fn separator(out: &mut Vec<u8>, flags: u8, prev: &[u8], key: &[u8]) -> Result<()> {
    if flags & WIDE == 0 {
        return put_cell(out, key);
    }
    let common = prev.iter().zip(key).take_while(|(a, b)| a == b).count();
    put_word(out, flags, &key[..=common])
}

pub fn encode(words: &[impl AsRef<str>], flags: u8, table: &[Vec<u8>]) -> Result<Vec<u8>> {
    ensure!((1..=TERMS).contains(&words.len()) && flags & !WIDE <= 7);
    let base = 4 * words.len().div_ceil(RESTART);
    let mut out = vec![0; base];
    let mut prev = Vec::new();
    let mut sub = Vec::new();
    for (i, t) in words.iter().enumerate() {
        let t = t.as_ref();
        sub.clear();
        if flags & PREFIX != 0 {
            let ns = namespace(t.as_bytes());
            if let Some(k) = table.iter().position(|p| p == ns) {
                sub.push((k + 1) as u8);
                sub.extend(&t.as_bytes()[ns.len()..])
            } else {
                sub.push(0);
                sub.extend(t.as_bytes())
            }
        } else {
            sub.extend(t.as_bytes())
        }
        let mut common = 0;
        if i % RESTART == 0 {
            let j = 4 * (i / RESTART);
            let offset = (out.len() - base) as u32;
            out[j..j + 4].copy_from_slice(&offset.to_le_bytes());
        } else if flags & FRONT != 0 {
            common = sub
                .iter()
                .zip(&prev)
                .take(255)
                .take_while(|(a, b)| a == b)
                .count();
            out.push(common as u8)
        }
        put_word(&mut out, flags, &sub[common..])?;
        std::mem::swap(&mut prev, &mut sub)
    }
    Ok(out)
}
pub fn header(flags: u8, n: u32, graph: &str, prefixes: &[Vec<u8>]) -> Result<Vec<u8>> {
    crate::frames::frame_terms(flags)?;
    ensure!(prefixes.len() <= 63);
    let mut out = MAGIC.to_vec();
    out.push(flags);
    out.extend(n.to_le_bytes());
    put_cell(&mut out, graph.as_bytes())?;
    out.push(prefixes.len() as u8);
    for p in prefixes {
        put_cell(&mut out, p)?
    }
    Ok(out)
}
/// The authenticated, immutable payload. Lookup diagnostics stay per reader.
#[derive(Clone)]
pub struct DictionaryData {
    pub flags: u8,
    pub frame_terms: usize,
    pub n: usize,
    pub prefixes: Vec<Vec<u8>>,
    pub keys: Vec<Vec<u8>>,
    pub pages: Vec<Pin>,
    pub sparse_at: usize,
    pub(crate) frames: crate::frames::pins::Directory,
}
pub struct Dict {
    pub(crate) data: std::sync::Arc<DictionaryData>,
    pub lookups: std::cell::Cell<u64>,
    pub(crate) diagnostics: bool,
}
impl std::ops::Deref for Dict {
    type Target = DictionaryData;
    fn deref(&self) -> &Self::Target {
        &self.data
    }
}
impl std::ops::DerefMut for Dict {
    fn deref_mut(&mut self) -> &mut Self::Target {
        std::sync::Arc::make_mut(&mut self.data)
    }
}
impl Dict {
    pub(crate) fn shared(data: std::sync::Arc<DictionaryData>) -> Self {
        Self {
            data,
            lookups: Default::default(),
            diagnostics: true,
        }
    }
    pub fn parse(mut b: &[u8], graph: &str, lo: u64, hi: u64) -> Result<Self> {
        let total = b.len();
        ensure!(&take::<8>(&mut b)? == MAGIC, "wrong dictionary version");
        let [flags] = take(&mut b)?;
        let frame_terms = crate::frames::frame_terms(flags)?;
        let n = u32::from_le_bytes(take(&mut b)?) as usize;
        ensure!(
            n > 0 && cell(&mut b)? == graph.as_bytes(),
            "dictionary graph mismatch"
        );
        let [np] = take(&mut b)?;
        ensure!(np <= 63 && (np == 0 || flags & PREFIX != 0));
        let mut prefixes = vec![vec![]];
        for _ in 0..np {
            let p = cell(&mut b)?;
            ensure!(p.starts_with(b"<"));
            prefixes.push(p.to_vec())
        }
        let sparse_at = total - b.len();
        let mut keys = vec![];
        let mut pages = vec![];
        let mut next = lo;
        for i in 0..n.div_ceil(TERMS) {
            let k = word_cell(&mut b, flags)?.to_vec();
            ensure!(
                !k.is_empty() && keys.last().is_none_or(|p| p < &k),
                "invalid sparse key"
            );
            keys.push(k);
            let pin = Pin::read(&mut b)?;
            pin.check(next, hi)?;
            let count = TERMS.min(n - i * TERMS);
            let decoded = pin.2 as usize;
            let min = 4 * count.div_ceil(RESTART) + 2 * count;
            ensure!(
                (min..=dictionary_bound(count, flags)).contains(&decoded),
                "impossible dictionary length for term count"
            );
            if flags & ZSTD != 0 {
                let max = if frame_terms == TERMS {
                    zstd::zstd_safe::compress_bound(decoded)
                } else {
                    crate::frames::stored_bound(decoded, count.div_ceil(frame_terms))
                };
                ensure!(pin.1 as usize <= max, "oversize dictionary frame");
            } else {
                ensure!(pin.1 == pin.2);
            }
            next = pin.end()?;
            pages.push(pin)
        }
        let frames = if flags & FRAME_PINS != 0 {
            crate::frames::pins::Directory::parse(b, flags, n, &pages, &keys)?
        } else {
            ensure!(b.is_empty(), "unexpected dictionary trailer");
            Default::default()
        };
        Ok(Self::shared(std::sync::Arc::new(DictionaryData {
            flags,
            frame_terms,
            n,
            prefixes,
            keys,
            pages,
            sparse_at,
            frames,
        })))
    }
    pub fn candidate(&self, key: &[u8]) -> Option<usize> {
        self.keys
            .partition_point(|k| k.as_slice() <= key)
            .checked_sub(1)
    }
    pub fn page<'a>(&'a self, i: usize, b: &'a [u8]) -> Result<Page<'a>> {
        ensure!(self.frame_terms == TERMS, "expected whole-page dictionary");
        self.block(i, 0, b)
    }
    pub fn block<'a>(&'a self, i: usize, frame: usize, b: &'a [u8]) -> Result<Page<'a>> {
        ensure!(i < self.pages.len() && frame < TERMS / self.frame_terms);
        let first = frame * self.frame_terms;
        let n = TERMS.min(self.n - i * TERMS);
        ensure!(first < n);
        let count = self.frame_terms.min(n - first);
        let implicit = usize::from(self.frame_terms != TERMS);
        if implicit == 0 {
            ensure!(b.len() == self.pages[i].2 as usize);
        }
        let (offsets, body) = b
            .split_at_checked(4 * (count.div_ceil(RESTART) - implicit))
            .context("short restarts")?;
        let page = Page {
            dict: self,
            offsets,
            body,
            count,
        };
        ensure!(page.offset(0)? == 0);
        if frame == 0 {
            let first = page.word(0)?;
            let key = self.keys[i].as_slice();
            ensure!(
                if self.flags & WIDE != 0 {
                    first.starts_with(key)
                } else {
                    first.as_ref() == key
                },
                "wrong dictionary first key"
            );
        }
        if frame != 0
            && let Some(group) = self.frames.page(i)
        {
            ensure!(
                group[frame].matches_first(&page.word(0)?),
                "wrong frame separator"
            );
        }
        Ok(page)
    }
}
pub struct Page<'a> {
    dict: &'a Dict,
    offsets: &'a [u8],
    body: &'a [u8],
    pub count: usize,
}
impl<'a> Page<'a> {
    fn offset(&self, i: usize) -> Result<usize> {
        let i = if self.dict.frame_terms == TERMS {
            i
        } else if i == 0 {
            return Ok(0);
        } else {
            i - 1
        };
        if i * 4 == self.offsets.len() {
            return Ok(self.body.len());
        }
        Ok(u32::from_le_bytes(self.offsets[i * 4..i * 4 + 4].try_into()?) as usize)
    }
    fn expand(&self, w: Cow<'a, [u8]>) -> Result<Cow<'a, [u8]>> {
        ensure!(!w.is_empty());
        if self.dict.flags & PREFIX == 0 {
            return Ok(w);
        }
        if self.dict.diagnostics && w[0] != 0 {
            self.dict.lookups.set(self.dict.lookups.get() + 1)
        }
        let p = self
            .dict
            .prefixes
            .get(w[0] as usize)
            .context("unknown prefix")?;
        if let Cow::Borrowed(s) = w
            && p.is_empty()
        {
            return Ok(Cow::Borrowed(&s[1..]));
        }
        Ok(Cow::Owned([p.as_slice(), &w[1..]].concat()))
    }
    pub fn word(&self, i: usize) -> Result<Cow<'a, [u8]>> {
        ensure!(i < self.count);
        let g = i / RESTART;
        let mut b = self
            .body
            .get(self.offset(g)?..self.offset(g + 1)?)
            .context("bad restart")?;
        let mut w = Cow::Borrowed(word_cell(&mut b, self.dict.flags)?);
        for _ in 0..i % RESTART {
            if self.dict.flags & FRONT != 0 {
                let [k] = take(&mut b)?;
                let n = k as usize;
                ensure!(n <= w.len(), "invalid front code");
                let tail = word_cell(&mut b, self.dict.flags)?;
                if n == 0 {
                    w = Cow::Borrowed(tail)
                } else {
                    let v = w.to_mut();
                    v.truncate(n);
                    v.extend(tail)
                }
            } else {
                w = Cow::Borrowed(word_cell(&mut b, self.dict.flags)?)
            }
        }
        if i + 1 == self.count || (i + 1).is_multiple_of(RESTART) {
            ensure!(b.is_empty(), "bad restart end")
        }
        self.expand(w)
    }
    pub fn find(&self, key: &[u8]) -> Result<Option<usize>> {
        let (mut l, mut r) = (0, self.count);
        while l < r {
            let m = (l + r) / 2;
            match self.word(m)?.as_ref().cmp(key) {
                std::cmp::Ordering::Equal => return Ok(Some(m)),
                std::cmp::Ordering::Less => l = m + 1,
                _ => r = m,
            }
        }
        Ok(None)
    }
}
