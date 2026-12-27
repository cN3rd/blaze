//! Integration tests, examples and benches as units (docs/plan/design/test.md, "The other
//! targets"): each target the layout finds in `tests/`, `examples/` or `benches/` (or a
//! `[[test]]`, `[[example]]`, `[[bench]]` table writes) is a unit of its own kind, depending on
//! its package's plain library unit and on the package's dev-dependencies, made only when tests
//! are asked ([`crate::Ask::tests`]), as the library's test unit is.

use alloc::string::String;
use alloc::vec::Vec;
use blaze_manifest::layout::ExtraKind;

use crate::UnitKind;

/// An integration test, example or bench of a package, as the rules read it.
#[derive(Clone, Debug)]
pub struct Extra {
    pub kind: ExtraKind,
    pub name: String,
    /// The root file, relative to the package's directory.
    pub root: String,
    pub harness: bool,
    pub test: bool,
    /// `required-features`, as written (sorted here).
    pub required_features: Vec<String>,
}

impl Extra {
    /// The layout's target; `root` is its root relative to the package's directory.
    pub fn of(target: &blaze_manifest::layout::ExtraTarget, root: String) -> Extra {
        Extra {
            kind: target.kind,
            name: String::from(&target.name),
            root,
            harness: target.harness,
            test: target.test,
            required_features: crate::input::feature_names(target.required_features.as_slice()),
        }
    }

    /// The unit's kind.
    pub(crate) fn unit_kind(&self) -> UnitKind {
        let unit = ExtraUnit {
            name: self.name.clone(),
            harness: self.harness,
            test: self.test,
            required_features: self.required_features.clone(),
        };
        match self.kind {
            ExtraKind::Test => UnitKind::IntegrationTest(unit),
            ExtraKind::Example => UnitKind::Example(unit),
            ExtraKind::Bench => UnitKind::Bench(unit),
        }
    }
}

/// What a unit of an integration test, example or bench carries beyond its kind: its target's
/// name (two of one package are two units), and as data for the runner, which decides later,
/// `harness`, `test` and `required-features`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ExtraUnit {
    pub name: String,
    pub harness: bool,
    pub test: bool,
    /// Sorted.
    pub required_features: Vec<String>,
}

/// Whether a unit of `kind` is compiled with `test` in its cfg: the library's and a binary's
/// test units, and an integration test or bench with a harness ("The `harness` field indicates
/// that the `--test` flag will be passed to `rustc`", the Cargo Book, "Cargo Targets"; `--test`
/// is what sets `cfg(test)`). An example is compiled as a program, as is a harness-less test.
pub(crate) fn has_test_cfg(kind: &UnitKind) -> bool {
    match kind {
        UnitKind::Test { .. } => true,
        UnitKind::IntegrationTest(unit) | UnitKind::Bench(unit) => unit.harness,
        UnitKind::Lib
        | UnitKind::ProcMacro
        | UnitKind::Bin(_)
        | UnitKind::BuildScript
        | UnitKind::Example(_) => false,
    }
}
