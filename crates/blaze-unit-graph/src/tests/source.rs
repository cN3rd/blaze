//! Rule 21. Hold the layout digest and lock fixed and change one package fact at a time.

use super::{
    LockId, Package,
    Resolver, record,
};
use crate::ArtifactSpec;

fn key(package: Package<'static>) -> blaze_ids::ContentId {
    record::Source::new().resolution(Resolver::V2, &[(LockId(0), package)], &[], &[]).finish()
}

fn artifact<'p>(package: &'p mut Package<'static>) -> &'p mut ArtifactSpec<'static> {
    crate::must_some(package.deps[0].artifact.as_mut(), "fixture artifact")
}

