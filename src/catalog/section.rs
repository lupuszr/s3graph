//! Section headers borrow their four directory references and optional summaries.
use super::table::{self, Rows};
use crate::format::{Pin, Placement, Section, Segment, take};
use anyhow::{Result, ensure};
use std::str::from_utf8;

pub(super) fn write(out: &mut Vec<u8>, seg: &Segment) -> Result<()> {
    out.extend(seg.graph_id.unwrap_or(u32::MAX).to_le_bytes());
    out.extend(seg.bytes.to_le_bytes());
    if let Some(p) = seg.placement {
        out.extend(p.object_id.to_le_bytes());
        out.extend(p.offset.to_le_bytes());
    }
    table::write(out, seg.sections.iter(), |out, s| {
        out.extend(s.start.to_le_bytes());
        out.extend(s.triples.to_le_bytes());
        for pin in s.indexes.iter().chain([&s.root]) {
            // Catalog directories are always stored at their decoded length.
            ensure!(pin.1 == pin.2);
            out.extend(pin.0.to_le_bytes());
            out.extend(pin.1.to_le_bytes());
            out.extend(pin.3);
        }
        out.push(
            u8::from(s.subjects.is_some())
                | (u8::from(!s.predicates.is_empty()) << 1)
                | (u8::from(!s.objects.is_empty()) << 2)
                | (u8::from(!s.ibf.is_empty()) << 3),
        );
        if !s.ibf.is_empty() {
            table::put_block(out, &s.ibf)?;
        }
        if let Some(pair) = &s.subjects {
            for value in pair {
                table::put_block(out, value.as_bytes())?;
            }
        }
        for list in [&s.predicates, &s.objects] {
            if !list.is_empty() {
                table::write(out, list.iter(), |out, s| {
                    out.extend(s.as_bytes());
                    Ok(())
                })?;
            }
        }
        Ok(())
    })
}

pub(super) struct Record<'a> {
    pub graph: Option<u32>,
    pub bytes: u64,
    pub placement: Option<Placement>,
    pub sections: Rows<'a>,
}
impl<'a> Record<'a> {
    pub fn read(mut b: &'a [u8], packed: bool) -> Result<Self> {
        let id = u32::from_le_bytes(take(&mut b)?);
        let bytes = u64::from_le_bytes(take(&mut b)?);
        let placement = if packed {
            Some(Placement {
                object_id: u32::from_le_bytes(take(&mut b)?),
                offset: u64::from_le_bytes(take(&mut b)?),
            })
        } else {
            None
        };
        let sections = Rows::read(&mut b)?;
        ensure!(b.is_empty() && sections.len() > 0, "invalid segment");
        Ok(Self {
            graph: (id != u32::MAX).then_some(id),
            bytes,
            placement,
            sections,
        })
    }
    pub fn validate(&self) -> Result<()> {
        self.sections.validate()?;
        let mut start = 0;
        for row in self.sections.iter() {
            let s = SectionRef::parse(row)?;
            ensure!(s.start == start && s.triples > 0, "invalid section bounds");
            for i in 0..4 {
                let p = s.pin(i);
                p.check_metadata(start, self.bytes)?;
                start = p.end()?;
            }
            let summary = s.summary()?;
            ensure!(
                summary.subjects.is_none_or(|[a, b]| a <= b),
                "inverted subject range"
            );
            for list in [summary.predicates, summary.objects] {
                if let Words::Encoded(words) = list {
                    words.validate()?;
                    ensure!(words.len() > 0);
                    for word in words.iter() {
                        from_utf8(word)?;
                    }
                }
            }
        }
        ensure!(start == self.bytes, "invalid segment length");
        Ok(())
    }
    pub fn owned(self) -> Segment {
        Segment {
            graph_id: self.graph,
            bytes: self.bytes,
            placement: self.placement,
            sections: self
                .sections
                .iter()
                .map(|b| SectionRef::parse(b).unwrap().owned())
                .collect(),
        }
    }
}

#[derive(Clone, Copy)]
enum Body<'a> {
    Encoded(&'a [u8]),
    Owned(&'a Section),
}
#[derive(Clone, Copy)]
pub struct SectionRef<'a> {
    pub start: u64,
    pub triples: u64,
    body: Body<'a>,
}
impl<'a> From<&'a Section> for SectionRef<'a> {
    fn from(s: &'a Section) -> Self {
        Self {
            start: s.start,
            triples: s.triples,
            body: Body::Owned(s),
        }
    }
}
#[derive(Clone, Copy)]
enum Words<'a> {
    Encoded(Rows<'a>),
    Owned(&'a [String]),
}
impl<'a> Words<'a> {
    fn read(src: &mut &'a [u8], present: bool) -> Result<Self> {
        Ok(if present {
            Self::Encoded(Rows::read(src)?)
        } else {
            Self::Owned(&[])
        })
    }
    fn contains(self, key: &str) -> Option<bool> {
        match self {
            Self::Owned([]) => None,
            Self::Owned(v) => Some(v.iter().any(|s| s == key)),
            Self::Encoded(v) => Some(v.iter().any(|s| s == key.as_bytes())),
        }
    }
    fn owned(self) -> Vec<String> {
        match self {
            Self::Encoded(v) => v.iter().map(|s| from_utf8(s).unwrap().to_owned()).collect(),
            Self::Owned(v) => v.to_vec(),
        }
    }
}
struct Summary<'a> {
    ibf: &'a [u8],
    subjects: Option<[&'a str; 2]>,
    predicates: Words<'a>,
    objects: Words<'a>,
}
const DIRECTORY_REF: usize = 8 + 4 + 32;
const REFERENCES: usize = 4 * DIRECTORY_REF;
impl<'a> SectionRef<'a> {
    pub(super) fn parse(mut b: &'a [u8]) -> Result<Self> {
        let start = u64::from_le_bytes(take(&mut b)?);
        let triples = u64::from_le_bytes(take(&mut b)?);
        ensure!(b.len() > REFERENCES, "short section");
        Ok(Self {
            start,
            triples,
            body: Body::Encoded(b),
        })
    }
    fn pin(self, i: usize) -> Pin {
        match self.body {
            Body::Owned(s) => {
                if i == 3 {
                    s.root.clone()
                } else {
                    s.indexes[i].clone()
                }
            }
            Body::Encoded(b) => {
                let mut r = &b[i * DIRECTORY_REF..];
                let offset = u64::from_le_bytes(take(&mut r).unwrap());
                let n = u32::from_le_bytes(take(&mut r).unwrap());
                Pin(offset, n, n, take(&mut r).unwrap())
            }
        }
    }
    pub fn root(self) -> Pin {
        self.pin(3)
    }
    pub fn index(self, order: usize) -> Pin {
        assert!(order < 3);
        self.pin(order)
    }
    fn summary(self) -> Result<Summary<'a>> {
        match self.body {
            Body::Owned(s) => Ok(Summary {
                ibf: &s.ibf,
                subjects: s.subjects.as_ref().map(|[a, b]| [a.as_str(), b.as_str()]),
                predicates: Words::Owned(&s.predicates),
                objects: Words::Owned(&s.objects),
            }),
            Body::Encoded(b) => {
                let flags = b[REFERENCES];
                ensure!(flags & !15 == 0, "invalid summary flags");
                let mut rest = &b[REFERENCES + 1..];
                let ibf = if flags & 8 != 0 {
                    table::block(&mut rest)?
                } else {
                    &[]
                };
                let subjects = if flags & 1 != 0 {
                    Some([
                        from_utf8(table::block(&mut rest)?)?,
                        from_utf8(table::block(&mut rest)?)?,
                    ])
                } else {
                    None
                };
                let predicates = Words::read(&mut rest, flags & 2 != 0)?;
                let objects = Words::read(&mut rest, flags & 4 != 0)?;
                ensure!(rest.is_empty(), "trailing section bytes");
                Ok(Summary {
                    ibf,
                    subjects,
                    predicates,
                    objects,
                })
            }
        }
    }
    pub(crate) fn subject_bounds(self) -> Option<[&'a str; 2]> {
        self.summary().expect("validated section").subjects
    }
    pub(crate) fn predicate(self, key: &str) -> Option<bool> {
        self.summary().unwrap().predicates.contains(key)
    }
    pub(crate) fn matches(self, pat: &[Option<String>; 3], full: bool) -> bool {
        self.matches_ref(pat.each_ref().map(|v| v.as_deref()), full)
    }
    pub(crate) fn matches_ref(self, pat: [Option<&str>; 3], full: bool) -> bool {
        let s = self.summary().unwrap();
        if pat[1].is_some_and(|p| s.predicates.contains(p) == Some(false)) {
            return false;
        }
        if full {
            return true;
        }
        if let (Some(v), Some([a, b])) = (pat[0], s.subjects)
            && (v < a || v > b)
        {
            return false;
        }
        pat[2].is_none_or(|o| s.objects.contains(o) != Some(false))
    }
    pub(crate) fn ibf(self) -> &'a [u8] {
        self.summary().expect("validated section").ibf
    }
    pub fn owned(self) -> Section {
        let summary = self.summary().unwrap();
        Section {
            start: self.start,
            ibf: summary.ibf.to_vec(),
            triples: self.triples,
            root: self.root(),
            indexes: std::array::from_fn(|i| self.index(i)),
            subjects: summary.subjects.map(|s| s.map(str::to_owned)),
            predicates: summary.predicates.owned(),
            objects: summary.objects.owned(),
        }
    }
}
