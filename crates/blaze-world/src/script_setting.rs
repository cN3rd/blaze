//! What every build-script run of a command is answered with, made once from its world: the
//! probe table of each side and, with the `procs-run` feature, the whole setting
//! ([`ScriptSetup::open_recorded`]: both tables, the spawn setting, the native runner). The one
//! home of it (rule 30): blaze-cli's `Script` task (scripts.rs `Scripts::open_shared`, over the
//! command's store) and blaze-proc-macro's
//! `tempo_scripts` example (the census's exporter) both call it, so a probe the command answers
//! is answered by the example too, from the same world.
//!
//! A side's probe table, sorted by key ([`probe_table`]):
//! - the pinned rows (blaze-build-script `pinned::TEMPO`) whose `needs` the side's sysroot ships
//!   ([`shipped`]: the world's toolchain crates of that side), each keyed for the side's triple
//!   (`probe_ask::Compile::key` holds the target), so a try-compile is answered by a row made
//!   for its target, never by another triple's;
//! - one ships fact per shipped crate (`probe_ask::ships_key`), which lets blaze decide a probe
//!   of no items itself (`probe_ask::decide`: autocfg's empty crate);
//! - the library-feature listings ([`feature_table`]), which answer `#![feature(..)]` probes from
//!   the toolchain's own sources (`probe_ask::feature_rows`), kept as a record keyed from the
//!   world (lib_features_record.rs): a command whose store holds it lexes no toolchain file.
//!
//! A question none answers is the runtime's refusal naming the triple
//! (`SpawnRefusal::CannotAnswerYet`).

use core::convert::Infallible;
use core::fmt;

use alloc::vec::Vec;
use blaze_build_script::probe::Row;
use blaze_build_script::probe_ask::{feature_rows, ships_rows};
use blaze_ids::id::ContentId;
use blaze_scope::lib_features::{LibFeatures, ScanError};
use blaze_scope::resolve::{SourceTexts, Unread};

use crate::lib_features_record::{
    self, FeatureKeyError, FeatureRecordError, FeatureRecordWhy, FeatureRecords, Phase,
    PhaseListing, ShelfTexts, features_key,
};
use crate::{Crate, Origin, Side, World};

/// The toolchain crates the world holds for `side` (its sysroot's), by library name.
pub fn shipped<'r, 'w: 'r>(
    world: &'r World<'w>,
    side: Side,
) -> impl Iterator<Item = &'w str> + Clone + 'r {
    world.crates.iter().filter(move |krate| toolchain_of(krate, side)).map(|krate| krate.input.name)
}

pub(crate) fn toolchain_of(krate: &Crate<'_>, side: Side) -> bool {
    matches!(krate.origin, Origin::Toolchain(_)) && krate.side == side
}

/// The pinned rows whose `needs` `shipped` holds, keyed for `triple`, and one ships fact per
/// shipped crate, unsorted.
pub fn pinned_table<'s>(triple: &str, shipped: impl Iterator<Item = &'s str> + Clone) -> Vec<Row> {
    use blaze_build_script::pinned::TEMPO;
    {
        let pinned = {
            let mut known = Vec::new();
            for row in TEMPO {
                if row.needs.iter().all(|needed| shipped.clone().any(|name| name == *needed)) {
                    known.push(*row);
                }
            }
            blaze_build_script::probe::pinned_rows(triple, &known)
        };
        let ships = ships_rows(triple, shipped);
        let mut rows = crate::initial_vec(pinned.len() + ships.len());
        rows.extend_from_slice(&pinned);
        rows.extend_from_slice(&ships);
        rows
    }
}

/// A toolchain crate's library features could not be listed: the crate, the triple whose cfg
/// it was read under, and the scan's refusal (naming the file and the byte).
#[derive(Debug)]
pub struct ProbeTableError<'w> {
    pub triple: &'w str,
    pub krate: &'w str,
    pub why: ScanError,
}

impl fmt::Display for ProbeTableError<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the toolchain crate `{}` for {}: {}", self.krate, self.triple, self.why)
    }
}

impl core::error::Error for ProbeTableError<'_> {}

/// Why a side's library-feature listings are not made: no key covers the walk, the walk's
/// refusal, the store's, or a record under the key that does not read (each names it).
#[derive(Debug)]
pub enum FeatureTableError<'w, E> {
    Key(FeatureKeyError<'w>),
    Unread(Unread<'w>),
    Scan(ProbeTableError<'w>),
    Store { key: ContentId, why: E },
    Record(FeatureRecordError),
}

impl<E: fmt::Display> fmt::Display for FeatureTableError<'_, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FeatureTableError::Key(error) => write!(f, "{error}"),
            FeatureTableError::Unread(error) => write!(f, "library features: {error}"),
            FeatureTableError::Scan(error) => write!(f, "{error}"),
            FeatureTableError::Store { key, why } => {
                write!(f, "the library-features record {key:x}: the store: {why}")
            }
            FeatureTableError::Record(error) => write!(f, "{error}"),
        }
    }
}

impl<E: fmt::Display + fmt::Debug> core::error::Error for FeatureTableError<'_, E> {}

/// The library-feature listings of `side` for `triple` (`probe_ask::feature_rows`), unsorted:
/// for each crate a probe of no items loads (`core` under `#![no_std]`, else `std`), every
/// toolchain crate of the side it reaches by its dependencies (the crates rustc's `lib_features`
/// reads), each read under its own cfg and features by blaze-scope's `lib_features`. `core`'s
/// closure is read first and `std`'s listing goes on from it (std's closure holds core's).
///
/// A record (lib_features_record.rs, rule 77): keyed from the world before any file is read
/// (`features_key`: `tool`, the triple, the shelf's packs, each visited crate's root, cfg and
/// features), read from `records` when it holds it (no file is lexed), else walked, written
/// there and answered. A record that does not read is the typed error naming it, never a walk
/// in its place (rule 3).
pub fn feature_table<'w, S: FeatureRecords>(
    world: &World<'w>,
    side: Side,
    triple: &'w str,
    tool: ContentId,
    records: &mut S,
) -> Result<Vec<Row>, FeatureTableError<'w, S::Error>> {
    feature_table_by(world, side, triple, tool, records, |phases| {
        scan_phases(world, phases, triple)
    })
}

/// [`feature_table`] walking by `scan`: the seam by which a test shows a hit never walks.
pub(crate) fn feature_table_by<'w, S: FeatureRecords>(
    world: &World<'w>,
    side: Side,
    triple: &'w str,
    tool: ContentId,
    records: &mut S,

    scan: impl FnOnce(&[Phase]) -> Result<Vec<PhaseListing<'w>>, FeatureTableError<'w, Infallible>>,
) -> Result<Vec<Row>, FeatureTableError<'w, S::Error>> {
    let phases = lib_features_record::phases(world, side);
    let key = features_key(world, &phases, triple, tool).map_err(FeatureTableError::Key)?;
    // The codec checks phase order. Only the world can tell whether a well-formed
    // listing actually has all and only the phases named by this key.
    let validate = |listed: &[PhaseListing<'_>]| -> Result<(), FeatureRecordError> {
        if listed.len() != phases.len() {
            let count = u32::try_from(listed.len())
                .map_err(|_| FeatureRecordError { key, why: FeatureRecordWhy::TooLarge })?;
            return Err(FeatureRecordError { key, why: FeatureRecordWhy::Phases { count } });
        }
        for (index, (row, phase)) in listed.iter().zip(phases.iter()).enumerate() {
            if row.needs != phase.needs {
                let at = lib_features_record::HEADER + index * lib_features_record::PHASE_ROW;
                let found = lib_features_record::needs_code(row.needs);
                return Err(FeatureRecordError { key, why: FeatureRecordWhy::Needs { at, found } });
            }
        }
        Ok(())
    };
    if let Some(bytes) = records.get(key).map_err(|why| FeatureTableError::Store { key, why })? {
        let listed = lib_features_record::decode(key, bytes).map_err(FeatureTableError::Record)?;
        validate(&listed).map_err(FeatureTableError::Record)?;
        return ({ rows_of(key, triple, &listed) }).map_err(FeatureTableError::Record);
    }
    let listed = match scan(&phases) {
        Ok(listed) => listed,
        Err(FeatureTableError::Key(why)) => return Err(FeatureTableError::Key(why)),
        Err(FeatureTableError::Unread(why)) => return Err(FeatureTableError::Unread(why)),
        Err(FeatureTableError::Scan(why)) => return Err(FeatureTableError::Scan(why)),
        Err(FeatureTableError::Record(why)) => return Err(FeatureTableError::Record(why)),
        Err(FeatureTableError::Store { why, .. }) => match why {},
    };
    validate(&listed).map_err(FeatureTableError::Record)?;
    let bytes = lib_features_record::encode(key, &listed).map_err(FeatureTableError::Record)?;
    let rows = ({ rows_of(key, triple, &listed) }).map_err(FeatureTableError::Record)?;
    drop(listed);
    records.put(key, &bytes).map_err(|why| FeatureTableError::Store { key, why })?;
    Ok(rows)
}

/// The walk of `phases` (`lib_features_record::phases` of `world`): each phase's listing,
/// read from the shelf's trees alone (`ShelfTexts`, the trees the key covers).
pub(crate) fn scan_phases<'w>(
    world: &World<'w>,
    phases: &[Phase],
    triple: &'w str,
) -> Result<Vec<PhaseListing<'w>>, FeatureTableError<'w, Infallible>> {
    let texts = ShelfTexts::new(&world.texts);
    let mut features = LibFeatures::new();
    let mut out = { Vec::with_capacity(phases.len()) };
    let mut atoms = Vec::new();
    for phase in phases {
        for &at in phase.crates.iter() {
            let krate = phase.krate(world, at).map_err(FeatureTableError::Key)?;
            // Only a crate of `#![feature(staged_api)]` may carry a stability attribute (rustc
            // refuses one elsewhere, E0734): the registry crates beneath std (libc, cfg-if,
            // hashbrown, ...) declare no feature and are not read.
            // A missing root must reach scan, which returns ScanError::Missing.
            let root = texts.source(at, krate.input.root).map_err(FeatureTableError::Unread)?;
            if matches!(root, Some(text) if !text.contains("staged_api")) {
                continue;
            }
            atoms.clear();
            atoms.extend_from_slice(krate.input.cfg);
            atoms.extend(krate.input.features.iter().map(|feature| ("feature", Some(*feature))));
            let cfg = blaze_scope::task::Cfg::from_atoms(&atoms);
            let scan = features.scan(&texts, at, krate.input.root, &cfg);
            // An unreadable probe takes precedence over a derived Missing or even success.
            texts.check_reads().map_err(FeatureTableError::Unread)?;
            if let Err(why) = scan {
                return Err(FeatureTableError::Scan(ProbeTableError {
                    triple,
                    krate: krate.input.name,
                    why,
                }));
            }
        }
        let listed = features.listed();
        let listing = PhaseListing {
            needs: phase.needs,
            declared: <[_]>::to_vec(&listed.declared),
            mentioned: <[_]>::to_vec(&listed.mentioned),
        };
        out.push(listing);
    }
    Ok(out)
}

/// Each phase's rows (`probe_ask::feature_rows`), in phase order.
fn rows_of(
    key: ContentId,
    triple: &str,
    listed: &[PhaseListing<'_>],
) -> Result<Vec<Row>, FeatureRecordError> {
    let count = listed
        .iter()
        .try_fold(listed.len(), |count, phase| {
            count.checked_add(phase.declared.len())?.checked_add(phase.mentioned.len())
        })
        .ok_or(FeatureRecordError { key, why: FeatureRecordWhy::TooLarge })?;
    core::alloc::Layout::array::<Row>(count)
        .map_err(|_| FeatureRecordError { key, why: FeatureRecordWhy::TooLarge })?;
    let mut rows = crate::initial_vec(count);
    for phase in listed {
        rows.extend_from_slice(&feature_rows(
            triple,
            phase.needs,
            &phase.declared,
            &phase.mentioned,
        ));
    }
    Ok(rows)
}

/// The probe table of `side` for `triple`, sorted by key: [`pinned_table`] over [`shipped`] and
/// [`feature_table`] (its record in `records`, keyed with `tool`).
pub fn probe_table<'w, S: FeatureRecords>(
    world: &World<'w>,
    side: Side,
    triple: &'w str,
    tool: ContentId,
    records: &mut S,
) -> Result<Vec<Row>, FeatureTableError<'w, S::Error>> {
    let mut rows = pinned_table(triple, shipped(world, side));
    rows.extend_from_slice(&feature_table(world, side, triple, tool, records)?);
    rows.sort_unstable_by_key(|row| row.key);
    Ok(rows)
}

#[cfg(feature = "procs-run")]
pub use setup::{NativeRefused, ScriptSetup, ScriptSetupError, ScriptSetupOpts};

#[cfg(feature = "procs-run")]
mod setup {
    use alloc::sync::Arc;
    use alloc::vec::Vec;

    use blaze_build_script::probe::Row;
    use blaze_proc_macro::fact_pins::{CommandPinsError, command_spawn_setting};
    use blaze_proc_macro::native_setting::{NativeRun, NativeRunError, NativeRunOpts};
    use blaze_proc_macro::spawn_route::SpawnSetting;

    use blaze_ids::id::ContentId;

    use super::{FeatureTableError, probe_table};
    use crate::lib_features_record::FeatureRecords;
    use crate::{Side, World};

    /// What [`ScriptSetup::open_recorded`] is made from: what the caller's edge read (rule 75).
    pub struct ScriptSetupOpts<'w, 's, R> {
        pub world: &'w World<'w>,
        /// The triple the target side's scripts run for (the host's: `HOST` and `TARGET`).
        pub target: &'w str,
        /// The triple the macro side's scripts run for (`wasm32-wasip1`, D89 (a)).
        pub macro_target: &'w str,
        /// What the native runner is opened from, or the caller's refusal `R` saying why its
        /// edge has no setting (no SDK, no shim beside it); a script placed native then fails
        /// with it, never run as wasm (D112).
        pub native: Result<NativeRunOpts<'s>, R>,
        /// Pre-opened command spawn setting (derived-fact pins) to share with native dependency
        /// build-script keying and execution; when `None`, opened here via `command_spawn_setting`.
        pub spawn: Option<SpawnSetting>,
    }

    /// Why the command's native runner is not open: the caller's own refusal, or the opening's.
    #[derive(Debug)]
    pub enum NativeRefused<R> {
        Caller(R),
        Open(NativeRunError),
    }

    impl<R: core::fmt::Display> core::fmt::Display for NativeRefused<R> {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            match self {
                NativeRefused::Caller(why) => write!(f, "{why}"),
                NativeRefused::Open(error) => write!(f, "{error}"),
            }
        }
    }

    /// Everything a command's build-script runs share, made once: each side's probe table
    /// ([`super::probe_table`]), the spawn setting (the derived facts' pins,
    /// `fact_pins::command_spawn_setting`) and the native runner, or why it is not open. A
    /// `script_unit::Setting` is made from these for each run.
    pub struct ScriptSetup<R> {
        pub table: Arc<Vec<Row>>,
        pub macro_table: Arc<Vec<Row>>,
        pub spawn: Arc<SpawnSetting>,
        pub native: Result<NativeRun, NativeRefused<R>>,
    }

    /// Why no build script of the command can be answered: every one fails with these words.
    /// `E` is the library-features store's refusal ([`FeatureRecords::Error`]).
    #[derive(Debug)]
    pub enum ScriptSetupError<'w, E> {
        Table(FeatureTableError<'w, E>),
        Spawn(CommandPinsError),
    }

    impl<E: core::fmt::Display> core::fmt::Display for ScriptSetupError<'_, E> {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            match self {
                ScriptSetupError::Table(error) => write!(f, "the probe table: {error}"),
                ScriptSetupError::Spawn(error) => {
                    write!(f, "the command's spawn setting (the derived facts' pins): {error}")
                }
            }
        }
    }

    impl<E: core::fmt::Display + core::fmt::Debug> core::error::Error for ScriptSetupError<'_, E> {}

    impl<R> ScriptSetup<R> {
        /// The setting of the scripts of `opts.world`, each side's library-features record read
        /// from `records` or made and written there (keyed with `tool`, the caller's identity of
        /// blaze's build: script_setting.rs `feature_table`). A table or the spawn setting that
        /// cannot be made stops every script ([`ScriptSetupError`]); a native runner that
        /// cannot be opened stops only the scripts placed native ([`ScriptSetup::native`]). The
        /// runner is opened last, so a failure before it leaves no jobserver fifo behind.
        pub fn open_recorded<'w, S: FeatureRecords>(
            opts: ScriptSetupOpts<'w, '_, R>,
            tool: ContentId,
            records: &mut S,
        ) -> Result<ScriptSetup<R>, ScriptSetupError<'w, S::Error>> {
            let ScriptSetupOpts { world, target, macro_target, native, spawn } = opts;
            let table = probe_table(world, Side::Target, target, tool, records)
                .map_err(ScriptSetupError::Table)?;
            let macro_table = probe_table(world, Side::Macro, macro_target, tool, records)
                .map_err(ScriptSetupError::Table)?;
            let spawn = match spawn {
                Some(existing) => existing,
                None => command_spawn_setting(target).map_err(ScriptSetupError::Spawn)?,
            };
            let native = match native {
                Ok(opts) => NativeRun::new(opts).map_err(NativeRefused::Open),
                Err(why) => Err(NativeRefused::Caller(why)),
            };
            Ok(ScriptSetup {
                table: Arc::new(table),
                macro_table: Arc::new(macro_table),
                spawn: Arc::new(spawn),
                native,
            })
        }
    }
}
