//! Recognize built-in contextual-destructor types by defining path.

/// Roles of library definitions in contextual teardown. Match defining paths,
/// never an imported spelling (in particular, never a bare `Vec` or `Arena`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropItem {
    Unknown,
    Bump,
    BrandedBump,
    Buffer,
    IndexedVec,
    IndexedString,
    Bits,
    Buckets,
    Map,
    Set,
    FixedState,
}

impl DropItem {
    pub fn from_path(path: &str) -> Self {
        match path {
            "blaze_own::alloc_ref::Bump" => Self::Bump,
            "blaze_own::brand::BrandedBump" => Self::BrandedBump,
            "blaze_own::cap::Box"
            | "blaze_own::cap::Soa"
            | "blaze_own::cap::Lists"
            | "blaze_own::cap::RawBuf" => Self::Buffer,
            "blaze_own::cap::VecIdx" => Self::IndexedVec,
            "blaze_own::cap::StringIdx" => Self::IndexedString,
            "blaze_own::cap::BitCol" => Self::Bits,
            "blaze_own::cap::Buckets" => Self::Buckets,
            "hashbrown::HashMap" => Self::Map,
            "hashbrown::HashSet" => Self::Set,
            "foldhash::fast::FixedState" => Self::FixedState,
            _other => Self::Unknown,
        }
    }
}
