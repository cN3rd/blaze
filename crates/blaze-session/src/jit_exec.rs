//! `blaze jit-exec --exe <path> --arg0 <name> --manifest <hex> [-- <user args...>]`:
//! hidden entry point invoked by self-describing JIT-on-call executables produced by default
//! `blaze build`.
//!
//! Opens the pinned checked answer (`manifest.cert`) directly from the CAS store with ZERO
//! workspace stat sweep or re-checking, spawns `<exe>` itself with `BLAZE_LAUNCH_FD=3` so
//! `std::env::current_exe()` inside the program resolves to the built executable, JIT-compiles
//! only called functions on demand via the shared `HomeCodeStore`, persists the updated start
//! list and `BPG1` PGO profile on exit, and exits with the program's exact exit code.

use blaze_own::cap::VecCompat;
use crate::guarded::Scratch;
use bstd::Cx;
use bstd::args::Args;
use bstd::entry::Status;
use bstd::fs::Fs;
use bstd::out::Out;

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

#[expect(clippy::too_many_arguments, reason = "top-level command entry: each argument one capability extracted at main")]
#[cfg(test)]
pub(crate) fn command(
    cx: &Cx,
    args: &Args,
    fs: &Fs,
    env: Option<&bstd::env::Env>,
    host: &bstd::host::Host,
    clock: &bstd::clock::Clock,
    rng: &mut bstd::rng::Rng,
    out: &Out,
    err: &Out,
    phases: &mut Phases,
    heap: &'static blaze_own::Heap,
) -> Result<Status, CliError> {
    let frame = cx.frame();
    let argv = { let alloc = frame.arena().alloc();
        let mut argv = Scratch::with_capacity(args.len(), alloc);
        argv.extend(args.each().skip(1));
        argv
    };
    let parsed = blaze_cli_spec::clap_app::parse(argv.as_slice())
        .map_err(|error| CliError::UsageText(blaze_tool_rt::cli_util::format_usage_text(&error)))?;
    let exe = parsed
        .opt("exe")
        .ok_or_else(|| CliError::Usage("`blaze jit-exec` requires --exe <path>"))?;
    let arg0 = parsed
        .opt("arg0")
        .ok_or_else(|| CliError::Usage("`blaze jit-exec` requires --arg0 <name>"))?;
    let manifest_hex = parsed
        .opt("manifest")
        .ok_or_else(|| CliError::Usage("`blaze jit-exec` requires --manifest <hex>"))?;
    execute(
        cx, &JitExecOpts { exe, arg0, manifest: manifest_hex, args: parsed.passthrough(), stats: parsed.flag("stats") },
        fs, env, host, clock, rng, out, err, phases, heap,
    )
}

#[expect(clippy::too_many_arguments, reason = "pinned JIT start has distinct capabilities")]
pub(crate) fn execute(
    cx: &Cx,
    opts: &JitExecOpts<'_>,
    fs: &Fs,
    env: Option<&bstd::env::Env>,
    host: &bstd::host::Host,
    clock: &bstd::clock::Clock,
    rng: &mut bstd::rng::Rng,
    out: &Out,
    err: &Out,
    phases: &mut Phases,
    heap: &'static blaze_own::Heap,
) -> Result<Status, CliError> {
    let frame = cx.frame();
    let want_stats = opts.stats
        || crate::env_var(env, blaze_paths::env_vars::BLAZE_STATS)?
            .map_or(false, |v| !v.is_empty() && v != "0");

    let manifest = JitBuildManifest::decode_hex(opts.manifest, frame).map_err(|why| {
        CliError::Export(blaze_own::Box::new_in(
            crate::build::ExportCliError::JitManifest {
                shown: crate::build::owned_fmt_err(format_args!("{why}"), frame, heap.alloc()),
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
        fs,
        env,
        host,
        clock,
        out,
        err,
        select: run_package::Select::NONE,
        open: blaze_run::viewer::OpenExplore::No,
        live: false,
        grants: &[],
        grants_specs: &[],
        raw_grants: &[],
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

    crate::engine_check::open_pinned_standing(
        cx,
        fs,
        env,
        host,
        rng,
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
        |standing, phases, _rng| {
            let checkout = standing.checkout;
            let standing_frame = standing.frame;
            let status = crate::engine_start::run_jit_built(cx, standing, &picked, &launch, overrides, phases)?;
            crate::engine_start::write_start_profile(cx, checkout, phases, standing_frame)?;
            if want_stats {
                phases.write_run_stats(cx, err)?;
            }
            Ok(status)
        },
    )
}
