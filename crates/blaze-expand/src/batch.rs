//! Indexed execution of independent, prepared macro calls.

use crate::guarded::GuardedVec;

use alloc::vec::Vec;

use crate::{Call, ExpandCx, ExpandError, Expanded, Prepared, expand_prepared};

/// Evaluate each index exactly once and append its result in index order.
///
/// A driver may use threads only when it can establish that the specific work
/// and the transfer of its results are safe across workers.
pub trait BatchPar {
    fn map<T, F: Fn(usize) -> T>(&self, n: usize, f: F, out: &mut Vec<T>);
}

pub struct SerialPar;

impl BatchPar for SerialPar {
    fn map<T, F: Fn(usize) -> T>(&self, n: usize, f: F, out: &mut Vec<T>) {
        out.extend((0..n).map(f));
    }
}

pub struct BatchCall<'c> {
    pub prepared: &'c Prepared<'c>,
    pub call: &'c Call<'c>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchPlant {
    None,
    ReverseOutput,
}

/// Ordered expansion results.
pub type BatchResults = GuardedVec<Result<Expanded, ExpandError>>;

pub fn expand_batch_prepared<C: ExpandCx + Sync, P: BatchPar>(
    calls: &[BatchCall<'_>],
    cx: &C,
    par: &P,
) -> BatchResults {
    expand_batch_prepared_with_plant(calls, cx, par, BatchPlant::None)
}

pub fn expand_batch_prepared_with_plant<C: ExpandCx + Sync, P: BatchPar>(
    calls: &[BatchCall<'_>],
    cx: &C,
    par: &P,
    plant: BatchPlant,
) -> BatchResults {
    let mut out = Vec::<Result<Expanded, ExpandError>>::with_capacity(calls.len().min(4096));
    par.map(
        calls.len(),
        |index| {
            let call = calls
                .get(index)
                .ok_or(crate::StreamError::TooLarge { table: crate::error::Table::Tokens })?;
            expand_prepared(call.prepared, call.call, cx)
        },
        &mut out,
    );
    if plant == BatchPlant::ReverseOutput {
        out.reverse();
    }
    GuardedVec::new(out)
}

#[cfg(test)]
mod tests {

    use super::{
        BatchCall, BatchPar, BatchPlant, Call, ExpandCx, Expanded, SerialPar, Vec,
        expand_batch_prepared, expand_batch_prepared_with_plant,
    };
    use crate::{
        BuiltinDerive, BuiltinFn, CallSite, DefAt, DefSite, Edition, Export, HostError, IncludeAs,
        Included, ItemAttrs, LocalInner, MacroDefinition, Place, PlaceOf, ProcCall, Produced,
        TokenStream, lex, lex_inside, prepare,
    };
    use blaze_ids::id::{ContentId, CrateItemKey};
    use blaze_sim::{Config, Tape, Verdict, check, search};

    struct Cx;

    impl ExpandCx for Cx {
        fn env(&self, _: &str) -> Result<Option<&str>, HostError> {
            Ok(None)
        }
        fn cfg(&self, _: &TokenStream) -> Result<bool, HostError> {
            Ok(false)
        }
        fn include(&self, _: &str, _: IncludeAs) -> Result<Included<'_>, HostError> {
            Ok(Included::Missing)
        }
        fn place(&self, _: PlaceOf) -> Result<Place<'_>, HostError> {
            Ok(Place::Number(1))
        }
        fn run_proc_macro(
            &self,
            _: &MacroDefinition,
            _: ProcCall<'_>,
        ) -> Result<Produced, HostError> {
            panic!("the fixture has no proc macros")
        }
    }

    struct Shuffled<'a>(&'a Tape);

    impl BatchPar for Shuffled<'_> {
        fn map<T, F: Fn(usize) -> T>(&self, n: usize, f: F, out: &mut Vec<T>) {
            let mut order = Vec::<usize>::with_capacity(n);
            order.extend(0..n);
            let mut slots = Vec::<Option<T>>::with_capacity(n);
            slots.extend((0..n).map(|_| None));
            for remaining in (1..=n).rev() {
                let bound = crate::ok(u64::try_from(remaining));
                let selected = crate::ok(usize::try_from(self.0.below(bound, "next worker index")));
                order.swap(selected, remaining - 1);
                let index = order[remaining - 1];
                slots[index] = Some(f(index));
            }
            for slot in slots.iter_mut() {
                out.push(crate::some(Option::take(slot)));
            }
        }
    }

    fn agrees(par: &impl BatchPar, plant: BatchPlant) -> bool {
        let edition = Edition::E2021;
        let at = DefAt {
            site: DefSite { krate: CrateItemKey(ContentId([1; 32])), module: None },
            edition,
            export: Export::Local,
            local_inner: LocalInner::No,
            transparency: None,
        };
        let source = "#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)] struct Value(u8);";
        let mut derives = crate::some(crate::ok(
            ItemAttrs::new(crate::ok(lex(source, edition)))
                .derives(&mut |_, _| Ok::<_, core::convert::Infallible>(false)),
        ));
        let rules = crate::ok(lex("($name:ident) => { struct $name; };", edition));
        let rule_input = crate::ok(lex_inside("Made", edition));
        let builtin_input = crate::ok(lex_inside(r#""hello", " world""#, edition));
        let defs = [
            MacroDefinition::builtin_derive(BuiltinDerive::Debug, at),
            MacroDefinition::builtin_derive(BuiltinDerive::Clone, at),
            MacroDefinition::builtin_derive(BuiltinDerive::Copy, at),
            MacroDefinition::builtin_derive(BuiltinDerive::PartialEq, at),
            MacroDefinition::builtin_derive(BuiltinDerive::Eq, at),
            MacroDefinition::builtin_derive(BuiltinDerive::PartialOrd, at),
            MacroDefinition::builtin_derive(BuiltinDerive::Ord, at),
            MacroDefinition::builtin_derive(BuiltinDerive::Hash, at),
            MacroDefinition::builtin_derive(BuiltinDerive::Default, at),
            MacroDefinition::rules(rules, at),
            MacroDefinition::builtin_fn(BuiltinFn::Concat, at),
        ];
        let prepared: [_; 11] = core::array::from_fn(|i| crate::ok(prepare(&defs[i])));
        let sites: [CallSite; 9] =
            core::array::from_fn(|i| crate::ok(derives.call_site(i, edition)));
        let calls: [Call<'_>; 11] = core::array::from_fn(|i| match i {
            9 => Call::fn_like(&rule_input, CallSite::root(edition)),
            10 => Call::fn_like(&builtin_input, CallSite::root(edition)),
            _ => Call::derive(&derives.input, derives.facts(&derives.uses[i]), sites[i]),
        });
        let batch: [BatchCall<'_>; 11] =
            core::array::from_fn(|i| BatchCall { prepared: &prepared[i], call: &calls[i] });
        let serial = { expand_batch_prepared(&batch, &Cx, &SerialPar) };
        let actual = { expand_batch_prepared_with_plant(&batch, &Cx, par, plant) };
        assert!(serial.iter().all(|result| matches!(result, Ok(Expanded::Expansion(exp))
            if !exp.tokens.is_empty() && !exp.diagnostics.iter().any(|diag| diag.is_error()))));
        actual.len() == serial.len()
            && serial.iter().zip(actual.iter()).all(|(expected, got)| match (expected, got) {
                (Ok(Expanded::Expansion(a)), Ok(Expanded::Expansion(b))) => a == b,
                (Err(_) | Ok(Expanded::NeedsExpanded(_)), _)
                | (Ok(Expanded::Expansion(_)), Err(_) | Ok(Expanded::NeedsExpanded(_))) => false,
            })
    }

    #[test]
    fn serial_batch_preserves_index_order() {
        assert!(agrees(&SerialPar, BatchPlant::None));
        assert!(!agrees(&SerialPar, BatchPlant::ReverseOutput));
    }

    #[test]
    fn shuffled_batch_matches_serial_and_the_oracle_detects_reversed_slots() {
        check(Config::cases(32), |tape| assert!(agrees(&Shuffled(tape), BatchPlant::None)));
        let verdict = search(Config::cases(32), |tape| {
            assert!(agrees(&Shuffled(tape), BatchPlant::ReverseOutput))
        });
        assert!(matches!(verdict, Verdict::Failed(_)));
    }
}
