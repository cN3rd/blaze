//! Record bytes read, written and copied by each stage, plus Names construction accounting.

use blaze_engine::Stage;

pub(crate) use blaze_driver::memory_frames::InStretch;

use crate::engine_names::NamesStage;
use crate::engine_store::Ledger;

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct UpstreamConstruction {
    pub(crate) names: bool,
    pub(crate) heads_once: bool,
    pub(crate) heads: bool,
}

#[cfg(test)]
pub(crate) fn upstream_construction(
    names: Option<&NamesStage<'_>>,
    once: Option<&crate::engine_heads_once::HeadsOnce>,
    heads: &crate::engine_heads::HeadsStage,
) -> UpstreamConstruction {
    UpstreamConstruction {
        names: names.is_some_and(NamesStage::construction_live),
        heads_once: once.is_some(),
        heads: heads.construction_live(),
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct UpstreamRelease {
    pub(crate) before: UpstreamConstruction,
    pub(crate) after: UpstreamConstruction,
    pub(crate) bodies_pending: bool,
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static PLANT_KEEP_UPSTREAM: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    pub(crate) static UPSTREAM_RELEASE: core::cell::Cell<Option<UpstreamRelease>> = const { core::cell::Cell::new(None) };
}

pub(crate) fn keep_upstream_construction() -> bool {
    #[cfg(test)]
    return PLANT_KEEP_UPSTREAM.get();
    #[cfg(not(test))]
    false
}

/// How the names stage reads its dependencies' exports sections (engine_names.rs
/// `ReadExports`): in place in every command; copied, and each copy counted, only in a test that
/// asks ([`with_copying_route`]), the control that the in-place route's 0 is a count.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ExportsRoute {
    InPlace,
    #[cfg(test)]
    Copying,
}

/// The route of the names phase starting now.
pub(crate) fn route_now() -> ExportsRoute {
    #[cfg(test)]
    {
        if COPYING.with(core::cell::Cell::get) {
            return ExportsRoute::Copying;
        }
    }
    ExportsRoute::InPlace
}

#[cfg(test)]
std::thread_local! {
    /// Set by [`with_copying_route`] on the test's thread, which runs the command's names
    /// phases (their preparation is on the coordinator's thread, engine_names.rs `run_phase`).
    static COPYING: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

/// `run` with the names stage reading its dependencies' exports by the copying route (the
/// names stage's route before the in-place reader), each copy counted: the tests' control.
#[cfg(test)]
pub(crate) fn with_copying_route<R>(run: impl FnOnce() -> R) -> R {
    struct Back;
    impl Drop for Back {
        fn drop(&mut self) {
            COPYING.with(|copying| copying.set(false));
        }
    }
    COPYING.with(|copying| copying.set(true));
    let _back = Back;
    run()
}

pub(crate) fn profile(
    ledger: &Ledger,
    names: Option<&NamesStage<'_>>,
    into: &mut impl core::fmt::Write,
) {
    let world = names.and_then(|stage| stage.names.as_ref());
    for stage in Stage::ALL {
        if !ledger.merged_stages[stage.index()] {
            continue;
        }
        let put = ledger.lines[stage.index()];
        let read = ledger.reads[stage.index()];
        let _ = writeln!(
            into,
            "memory ({stage:?}) (bytes): records put {} (copied {}) · records read {} (copied {})",
            put.bytes, put.copy_bytes, read.bytes, read.copied
        );
        if let (Stage::Names, Some(world)) = (stage, world) {
            let (crates, lists, payloads) = world.held();
            let _ = writeln!(
                into,
                "memory (Names) kept to the command's end (bytes): {crates} crates' read lists and findings {lists} · their payloads not yet put {payloads}"
            );
        }
    }
}
