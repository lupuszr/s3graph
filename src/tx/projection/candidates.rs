use super::Statement;
use oxrdf::vocab::rdfs;

/// Filter only the returned triple. Labels remain available as context.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, clap::ValueEnum)]
pub enum Candidates {
    #[default]
    All,
    Relations,
    Labels,
}

impl Candidates {
    pub(super) fn accepts(self, fact: &Statement) -> bool {
        match self {
            Self::All => true,
            Self::Labels => fact.predicate == rdfs::LABEL,
            Self::Relations => fact.predicate != rdfs::LABEL,
        }
    }
}
