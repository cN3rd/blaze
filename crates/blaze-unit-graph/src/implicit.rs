//! What a unit is given with nothing in its manifest: the toolchain's crates and its prelude
//! (docs/plan/design/toolchain.md, section 3).
//! The one home of the rule: the driver, the names library and the ladder ask [`implicit`].
//!
//! | unit | `core` | `alloc` | `std` names | prelude |
//! |---|---|---|---|---|
//! | Rust edition | yes | by `extern crate alloc` | Rust's `std` | `std::prelude::rust_20xx` |
//! | a build script | as a Rust edition unit | | | |
//! | a proc macro | also `proc_macro` | | | |
//!
//! The toolchain's own crates (core, alloc, std and what they are built from) are not given
//! this: they say `#![no_core]`/`#![no_std]` and name what they use in their manifests.

use edition::Edition;

use crate::UnitKind;

/// A unit of the toolchain's graph for a target: its index in the toolchain manifest's unit
/// list (blaze-toolchain `ToolchainView::units`), never a [`crate::UnitId`] of the workspace.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct ToolchainUnit(pub u32);

/// The toolchain's library units for one target and side (target, or host for build scripts
/// and proc macros), as the driver found them in the manifest by role.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sysroot {
    pub core: ToolchainUnit,
    pub alloc: ToolchainUnit,
    /// Rust's `std`.
    pub std: ToolchainUnit,
    pub proc_macro: ToolchainUnit,
}

/// Which `std` a unit's code names `std`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StdIs {
    /// Rust's `std`.
    Rust,
}

/// The prelude a unit's modules have in scope: a module of its `std`'s `prelude`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Prelude {
    /// `std::prelude::rust_2015` .. `rust_2024`.
    Rust(Edition),
}

impl Prelude {
    /// The module's name within `std::prelude`.
    pub const fn module(self) -> &'static str {
        match self {
            Prelude::Rust(Edition::Edition2015) => "rust_2015",
            Prelude::Rust(Edition::Edition2018) => "rust_2018",
            Prelude::Rust(Edition::Edition2021) => "rust_2021",
            Prelude::Rust(Edition::Edition2024) => "rust_2024",
        }
    }
}

/// What a unit is given.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Implicit {
    pub std: StdIs,
    pub prelude: Prelude,
    /// `proc_macro` in its extern prelude: a proc-macro unit.
    pub proc_macro: bool,
}

/// What a unit of `edition` and `kind` is given.
pub fn implicit(edition: edition::PackageEdition, kind: &UnitKind) -> Implicit {
    let (std, prelude) = (StdIs::Rust, Prelude::Rust(edition.syntax));
    Implicit { std, prelude, proc_macro: matches!(kind, UnitKind::ProcMacro) }
}

impl Implicit {
    /// The extern prelude it adds, sorted by name: (name, toolchain unit). `alloc` is not in
    /// it; [`Implicit::extern_crate`] gives it to `extern crate alloc;`.
    pub fn externs(
        &self,
        sysroot: &Sysroot,
    ) -> impl Iterator<Item = (&'static str, ToolchainUnit)> {
        let proc_macro = self.proc_macro.then_some(("proc_macro", sysroot.proc_macro));
        [Some(("core", sysroot.core)), proc_macro, Some(("std", sysroot.std))].into_iter().flatten()
    }

    /// The toolchain crate `extern crate <name>;` names beyond the extern prelude: `alloc`,
    /// and `proc_macro`.
    pub fn extern_crate(&self, name: &str, sysroot: &Sysroot) -> Option<ToolchainUnit> {
        match name {
            "alloc" => Some(sysroot.alloc),
            "proc_macro" => Some(sysroot.proc_macro),
            _ => self.externs(sysroot).find(|(it, _)| *it == name).map(|(_, unit)| unit),
        }
    }
}

#[cfg(test)]
mod tests {
    use edition::{Edition, PackageEdition};

    use super::{Implicit, Prelude, StdIs, Sysroot, ToolchainUnit, implicit};
    use crate::{UnitKind, must_ok};

    fn package(written: &str) -> PackageEdition {
        must_ok(PackageEdition::of_manifest(written), written)
    }

    fn check_rust(it: Implicit, syntax: Edition) {
        assert_eq!(it.std, StdIs::Rust);
        assert_eq!(it.prelude, Prelude::Rust(syntax));
    }

    const SYSROOT: Sysroot = Sysroot {
        core: ToolchainUnit(0),
        alloc: ToolchainUnit(1),
        std: ToolchainUnit(2),
        proc_macro: ToolchainUnit(3),
    };

    fn check_externs(edition: &str, kind: &UnitKind, expected: &[(&str, u32)]) {
        let edition = package(edition);
        let it = implicit(edition, kind);
        assert!(
            it.externs(&SYSROOT).map(|(name, unit)| (name, unit.0)).eq(expected.iter().copied())
        );
    }

    #[test]
    fn build_scripts_and_proc_macros_are_rust_units() {
        for written in ["2015", "2024"] {
            check_externs(written, &UnitKind::BuildScript, &[("core", 0), ("std", 2)]);
            check_externs(
                written,
                &UnitKind::ProcMacro,
                &[("core", 0), ("proc_macro", 3), ("std", 2)],
            );
            for kind in [UnitKind::BuildScript, UnitKind::ProcMacro] {
                check_rust(implicit(package(written), &kind), package(written).syntax);
            }
        }
    }

    #[test]
    fn rust_editions_get_rust_std_and_their_prelude() {
        for (written, module) in [
            ("2015", "rust_2015"),
            ("2018", "rust_2018"),
            ("2021", "rust_2021"),
            ("2024", "rust_2024"),
        ] {
            check_externs(written, &UnitKind::Lib, &[("core", 0), ("std", 2)]);
            let edition = package(written);
            let it = implicit(edition, &UnitKind::Lib);
            check_rust(it, edition.syntax);
            assert_eq!(it.prelude.module(), module);
            assert_eq!(it.extern_crate("proc_macro", &SYSROOT), Some(SYSROOT.proc_macro));
        }
    }
}
