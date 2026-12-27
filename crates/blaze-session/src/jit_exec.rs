//! `blaze jit-exec --exe <path> --arg0 <name> --manifest <hex> [-- <user args...>]`:
//! hidden entry point invoked by self-describing JIT-on-call executables produced by default
//! `blaze build`.
//!
//! Opens the pinned checked answer (`manifest.cert`) directly from the CAS store with ZERO
//! workspace stat sweep or re-checking, spawns `<exe>` itself with `BLAZE_LAUNCH_FD=3` so
//! `std::env::current_exe()` inside the program resolves to the built executable, JIT-compiles
//! only called functions on demand via the shared `HomeCodeStore`, persists the updated start
//! list and `BPG1` PGO profile on exit, and exits with the program's exact exit code.

use std::io::Write;

use blaze_mem::{Frame, Tag};

use crate::engine_check::CheckScope;
use crate::launcher_stub::{JitBuildManifest, JitScopeKind};
use crate::own_process::OwnOverrides;
use crate::phases::Phases;
use crate::{CliError, program, run_package};

pub struct JitExecOpts<'a> {
    pub exe: &'a str,
    pub arg0: &'a str,
    pub manifest: &'a str,
    pub args: &'a [&'a str],
    pub stats: bool,
}

pub(crate) fn execute(
    opts: &JitExecOpts<'_>,
    _out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
    phases: &mut Phases,
    heap: &'static blaze_own::Heap,
) -> Result<u8, CliError> {
    let frame = Frame::new(Tag::Other).map_err(|_| CliError::Text { what: "cannot allocate JIT manifest frame" })?;
    let want_stats = opts.stats
        || crate::env_var(blaze_paths::env_vars::BLAZE_STATS)?
            .is_some_and(|v| !v.is_empty() && v != "0");

    let manifest = JitBuildManifest::decode_hex(opts.manifest, &frame).map_err(|why| {
        CliError::Export(std::boxed::Box::new_in(
            crate::build::ExportCliError::JitManifest {
                shown: crate::build::owned_fmt_err(format_args!("{why}"), &frame, heap.alloc()),
            },
            heap.alloc(),
        ))
    })?;

    let picked = run_package::Program {
        package: manifest.package,
        bin: manifest.bin,
        manifest: manifest.manifest,
        root: manifest.root,
        edition: manifest.edition,
    };
    let scope = match manifest.scope_kind {
        JitScopeKind::Whole => CheckScope::Whole,
        JitScopeKind::Bin => CheckScope::Bin { package: picked.package, root: picked.root },
    };
    let cert = blaze_ids::ContentId(manifest.cert);
    let toolchain = blaze_toolchain::ToolchainId(manifest.toolchain);
    let pgo_key = blaze_cas::Key(blaze_ids::ContentId(manifest.pgo_key));

    let launch = program::Launch {
        grants_wire: None,
        select: run_package::Select::NONE,
        open: blaze_run::viewer::OpenExplore::No,
        live: false,
        pgo_profile: None,
        args: opts.args,
    };
    let overrides = OwnOverrides {
        launcher: Some(opts.exe),
        arg0: Some(opts.arg0),
        store_home: manifest.home_root(),
        pgo_key: Some(pgo_key),
        workspace_root: Some(manifest.checkout),
        ..OwnOverrides::default()
    };

    let status = crate::engine_check::open_pinned_standing(
        err,
        phases,
        heap,
        manifest.checkout,
        manifest.store_home,
        manifest.blaze_home,
        manifest.cargo_home,
        manifest.sdk_root,
        manifest.reflect_patches,
        cert,
        toolchain,
        scope,
        picked,
        |standing, phases| {
            let checkout = standing.checkout;
            let standing_frame = standing.frame;
            let status = crate::engine_start::run_jit_built(standing, &picked, &launch, overrides, phases)?;
            crate::engine_start::write_start_profile(checkout, phases, standing_frame)?;
            Ok(status)
        },
    )?;
    if want_stats {
        phases.write_run_stats(err)?;
    }
    Ok(status)
}
