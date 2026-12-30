//! Rule 21. Hold the layout digest and lock fixed and change one package fact at a time.

use super::{LockId, Package, Resolver, record};
use crate::ArtifactSpec;
