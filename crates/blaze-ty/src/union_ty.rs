//! Errors used by the live union checking path.

use crate::Ty;

/// Errors produced by union construction, widening, narrowing, impl checks, or branch inference.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UnionError {
    /// The overlap walk exhausted its budget before reaching a decision.
    StepLimitExceeded,
    /// Local tags and widening maps can address at most 65,536 distinct members.
    TooManyMembers { count: usize },
    /// Two members have the same lifetime-erased key under the duplicate policy.
    DuplicateMember { key: Ty },
    /// Two members (involving generic params, aliases, or infer vars) might instantiate to the
    /// same type and no `T != U` a disjointness bound rules out overlap.
    ParamOverlap { lhs: Ty, rhs: Ty },
    /// Source union contains a member not present in the target union.
    NotSubset { missing_member: Ty },
    /// Widening behind a reference (`&(A | B)` -> `&(A | B | C)`) is forbidden because local tags
    /// differ between distinct unions.
    RefCannotWiden,
    /// Queried or narrowed member is not present in this union.
    UnknownMember { key: Ty },
    /// A `match` arm matched a union member that was already covered by an earlier arm.
    RedundantArm { key: Ty },
    /// User-written `impl` blocks (inherent or trait) on a union type are forbidden.
    ImplForbidden,
    /// Unannotated heterogeneous branches (`if c { 1u8 } else { "x" }`) do not implicitly infer a
    /// union type.
    NoImplicitUnion { lhs: Ty, rhs: Ty },
}
