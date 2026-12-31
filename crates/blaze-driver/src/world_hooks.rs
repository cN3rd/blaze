//! Borrowed facts from a lowered function head. Source and persisted heads
//! use the same parameter names and trailing capability slots.

use blaze_air::const_eval_seam::{ConstPurityVerdict, ConstUsingCaps, evaluate_const_call_purity};
use blaze_typeck::{Name, UsingParam};

/// The owned trailing slots used by both source and persisted heads.
pub type UsingParams<'a> = alloc::vec::Vec<UsingParam>;

// Only these representations guarantee that shared access always yields the
// same slots. Keep the trait private to prevent downstream implementations.
mod sealed {
    use super::{UsingParam, UsingParams};

    pub trait Column: Clone {
        fn params(&self) -> &[UsingParam];
    }

    impl Column for &[UsingParam] {
        fn params(&self) -> &[UsingParam] {
            self
        }
    }

    impl Column for UsingParams<'_> {
        fn params(&self) -> &[UsingParam] {
            self.as_slice()
        }
    }
}

/// Keep the trailing signature slots and their CTFE summary inseparable.
/// The column is immutable after lowering, including across specialization.
#[derive(Debug)]
pub struct FnAuthority<P> {
    explicit_empty_using: bool,
    using_caps: ConstUsingCaps,
    using_params: P,
}

impl<P: sealed::Column> FnAuthority<P> {
    pub fn from_head(using_params: P, explicit_empty_using: bool) -> Self {
        let using_caps = using_params
            .params()
            .iter()
            .fold(ConstUsingCaps::EMPTY, |caps, param| caps.union(capability(param.name)));
        Self { using_caps, using_params, explicit_empty_using }
    }

    pub fn inherit_from(source: &Self) -> Self {
        Self::from_head(source.using_params.clone(), source.explicit_empty_using)
    }

    pub fn using_params(&self) -> &[UsingParam] {
        self.using_params.params()
    }
}

impl<P> FnAuthority<P> {
    pub fn explicit_empty_using(&self) -> bool {
        self.explicit_empty_using
    }

    pub fn using_caps(&self) -> ConstUsingCaps {
        self.using_caps
    }
}

/// A complete head. Absence of a head is different from a head with no marks.
#[derive(Debug)]
pub struct FrontFunction<'a, P> {
    pub param_names: &'a [Option<Name>],
    pub authority: &'a FnAuthority<P>,
    pub is_const_fn: bool,
    pub is_unsafe: bool,
    pub is_initializer: bool,
}

impl<P> Copy for FrontFunction<'_, P> {}

impl<P> Clone for FrontFunction<'_, P> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, P> FrontFunction<'a, P> {
    pub fn fn_param_names(&self) -> &'a [Option<Name>] {
        self.param_names
    }

    pub fn fn_using_caps(&self) -> ConstUsingCaps {
        self.authority.using_caps()
    }

    /// An unsafe function needs an explicit const qualifier. Withhold the
    /// capability proof so typeck cannot infer const eligibility from purity.
    pub fn const_using_caps(&self) -> Option<ConstUsingCaps> {
        (!self.is_unsafe || self.is_const_fn).then(|| self.fn_using_caps())
    }

    /// Typeck asks for initializer identity independently of scalar evaluation.
    /// In particular, a const fn is not itself a constant initializer.
    pub fn const_(&self) -> Option<()> {
        self.is_initializer.then_some(())
    }

    /// Rust editions grant const evaluation only through an explicit const qualifier.
    pub fn const_eval_call_decision(&self) -> ConstCallDecision {
        ConstCallDecision::Evaluated(evaluate_const_call_purity(
            false,
            self.is_const_fn,
            0,
            ConstUsingCaps::EMPTY,
        ))
    }
}

/// Persisted names are stable hashes, with no source text required for lookup.
/// Unknown names (including unnamed inputs) cannot grant arena authority.
pub fn capability(name: Name) -> ConstUsingCaps {
    const HOST: [(Name, ConstUsingCaps); 7] = [
        (Name::of("fs"), ConstUsingCaps::FS),
        (Name::of("net"), ConstUsingCaps::NET),
        (Name::of("clock"), ConstUsingCaps::CLOCK),
        (Name::of("env"), ConstUsingCaps::ENV),
        (Name::of("rand"), ConstUsingCaps::RAND),
        (Name::of("out"), ConstUsingCaps::OUT),
        (Name::of("cx"), ConstUsingCaps::CX),
    ];
    if name == UsingParam::ALLOC_NAME {
        return ConstUsingCaps::ALLOC;
    }
    HOST.into_iter()
        .find(|(key, _)| *key == name)
        .map_or(ConstUsingCaps::OTHER_HOST, |(_, cap)| cap)
}

/// Keep malformed marks distinct from a well-formed, impure declaration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConstCallDecision {
    Evaluated(ConstPurityVerdict),
    OpenRow,
    UnsafeUnmarked,
}

impl ConstCallDecision {
    /// Only a proof by purity can promote a previously unmarked callee.
    pub fn is_pure_consteval(self) -> bool {
        matches!(self, Self::Evaluated(ConstPurityVerdict::AllowedByPurity))
    }

    /// Legacy rejection stays with the evaluator's ordinary const fn gate.
    pub fn const_purity_denied(self) -> bool {
        matches!(
            self,
            Self::Evaluated(ConstPurityVerdict::RejectedImpure { .. })
                | Self::OpenRow
                | Self::UnsafeUnmarked
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{FnAuthority, FrontFunction};
    use blaze_air::const_eval_seam::ConstUsingCaps;
    use blaze_typeck::{Mutbl, Name, UsingParam};

    fn function<P>(authority: &FnAuthority<P>) -> FrontFunction<'_, P> {
        FrontFunction {
            param_names: &[],
            authority,
            is_const_fn: false,
            is_unsafe: false,
            is_initializer: false,
        }
    }

    const NO_PARAMS: &[UsingParam] = &[];

    #[test]
    fn owned_parameter_view_is_copy() {
        fn _assert_copy<T: Copy>() {}
        _assert_copy::<FrontFunction<'static, super::UsingParams<'static>>>();
    }

    fn unmarked() -> FnAuthority<&'static [UsingParam]> {
        FnAuthority::from_head(NO_PARAMS, false)
    }

    fn param(name: &str, param_index: u32) -> UsingParam {
        UsingParam { name: Name::of(name), mutbl: Mutbl::Not, param_index }
    }

    #[test]
    fn head_queries_keep_names_and_initializer_identity() {
        let names = [None, Some(Name::of("n"))];
        let authority = FnAuthority::from_head(NO_PARAMS, false);
        let head = FrontFunction { param_names: &names, is_const_fn: true, ..function(&authority) };
        assert_eq!(head.fn_param_names(), names.as_slice());
        assert_eq!(head.const_(), None);
        assert_eq!(FrontFunction { is_initializer: true, ..head }.const_(), Some(()));
    }

    #[test]
    fn specialization_preserves_an_explicit_empty_using_clause() {
        let source = FnAuthority::from_head(NO_PARAMS, true);
        let inherited = FnAuthority::inherit_from(&source);
        assert!(inherited.explicit_empty_using());
        assert!(!unmarked().explicit_empty_using());
    }

    #[test]
    fn capability_names_agree_with_air_and_unknowns_fail_closed() {
        assert_eq!(unmarked().using_caps(), ConstUsingCaps::EMPTY);
        for word in ["alloc", "fs", "net", "clock", "env", "rand", "out", "cx", "unknown", ""] {
            let params = [param("alloc", 0), param(word, 1)];
            let source = FnAuthority::from_head(params.as_slice(), false);
            let inherited = FnAuthority::inherit_from(&source);
            assert_eq!(inherited.using_params(), params.as_slice());
            let head = function(&inherited);
            assert_eq!(
                head.fn_using_caps(),
                ConstUsingCaps::ALLOC.union(ConstUsingCaps::from_cap_name(word))
            );
            assert_eq!(head.fn_using_caps().is_consteval_compatible(), word == "alloc");
        }
    }
}
