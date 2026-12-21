//! Rule 21. Hold the layout digest and lock fixed and change one package fact at a time.

use super::{
    DepKind, DepSource, Edition, ExtraKind, FeatureValue, LockId, Package, PackageEdition, Platform,
    Resolver, Vs, a, dep, pkg, record, scratch, t,
};
use crate::{ArtifactKind, ArtifactSpec, PackageMeta};

fn key(package: Package<'static>) -> blaze_ids::ContentId {
    record::Source::new().resolution(Resolver::V2, &[(LockId(0), package)], &[], &[]).finish()
}

fn artifact<'p>(package: &'p mut Package<'static>) -> &'p mut ArtifactSpec<'static> {
    crate::must_some(package.deps[0].artifact.as_mut(), "fixture artifact")
}

