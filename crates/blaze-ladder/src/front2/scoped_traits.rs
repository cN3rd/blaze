//! Trait discipline and canonical impl ownership.

use super::Want;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TraitDiscipline {
    GlobalRust,
    CanonicalTypeOwned,
    ScopedWitness,
}

#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisciplinePlan {
    GlobalRust([Option<Want>; 2]),
    CanonicalTypeOwned(usize),
    ScopedWitness,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ConflictingAttributes;

impl ConflictingAttributes {
    pub(super) fn message(self, name: Option<&str>) -> &'static str {
        if name.is_some_and(is_builtin_canonical) {
            "conflicting #[blaze::canonical] and #[blaze::scoped] on a law trait"
        } else {
            "a trait cannot be both #[blaze::canonical] and #[blaze::scoped]"
        }
    }
}

pub(crate) fn is_builtin_canonical(name: &str) -> bool {
    matches!(name, "Eq" | "Ord" | "Hash" | "Copy" | "Send" | "Sync" | "Drop" | "DropWith")
}

impl TraitDiscipline {
    pub(crate) fn attribute(self, path: &str) -> Result<Self, ConflictingAttributes> {
        let lexed = parser::LexedStr::new(parser::Edition::Edition2024, path);
        let mut tokens =
            (0..lexed.len()).filter(|&i| !lexed.kind(i).is_trivia()).map(|i| lexed.text(i));
        let (Some("blaze"), Some(":"), Some(":"), Some(mark), None) =
            (tokens.next(), tokens.next(), tokens.next(), tokens.next(), tokens.next())
        else {
            return Ok(self);
        };
        match self {
            Self::GlobalRust => {
                if mark == "canonical" {
                    Ok(Self::CanonicalTypeOwned)
                } else if mark == "scoped" {
                    Ok(Self::ScopedWitness)
                } else {
                    Ok(self)
                }
            }
            Self::CanonicalTypeOwned if mark == "scoped" => Err(ConflictingAttributes),
            Self::ScopedWitness if mark == "canonical" => Err(ConflictingAttributes),
            Self::CanonicalTypeOwned | Self::ScopedWitness => Ok(self),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnershipError {
    UnknownImplCrate,
    Remote { owner: usize, defining: usize },
}

pub(crate) fn check_canonical_impl_ownership(
    owner: usize,
    defining: Option<usize>,
) -> Result<(), OwnershipError> {
    let defining = defining.ok_or(OwnershipError::UnknownImplCrate)?;
    if owner == defining { Ok(()) } else { Err(OwnershipError::Remote { owner, defining }) }
}

#[cfg(test)]
mod discipline_tests {
    use super::{
        ConflictingAttributes, OwnershipError,
        TraitDiscipline::{CanonicalTypeOwned, GlobalRust, ScopedWitness},
        check_canonical_impl_ownership, is_builtin_canonical,
    };

    #[test]
    fn only_explicit_marks_change_rust_coherence() {
        for name in ["Eq", "Ord", "Hash", "Copy", "Send", "Sync", "Drop", "DropWith"] {
            assert!(is_builtin_canonical(name));
            assert_eq!(GlobalRust.attribute(name), Ok(GlobalRust));
        }
        for other in ["scoped", "other::canonical", "blaze::scoped_impl", "blaze::canonical::extra"]
        {
            assert_eq!(GlobalRust.attribute(other), Ok(GlobalRust));
        }
        assert_eq!(GlobalRust.attribute("blaze :: canonical"), Ok(CanonicalTypeOwned));
        assert_eq!(GlobalRust.attribute("blaze /* :: */ :: scoped"), Ok(ScopedWitness));
        assert_eq!(GlobalRust.attribute("blaze::scoped"), Ok(ScopedWitness));
        assert_eq!(CanonicalTypeOwned.attribute("blaze::scoped"), Err(ConflictingAttributes));
        assert_eq!(ScopedWitness.attribute("blaze::canonical"), Err(ConflictingAttributes));
    }

    #[test]
    fn ownership_includes_local_expansions_and_fails_closed() {
        assert_eq!(check_canonical_impl_ownership(4, Some(4)), Ok(()));
        assert_eq!(
            check_canonical_impl_ownership(4, Some(7)),
            Err(OwnershipError::Remote { owner: 4, defining: 7 })
        );
        assert_eq!(check_canonical_impl_ownership(4, None), Err(OwnershipError::UnknownImplCrate));
    }
}
