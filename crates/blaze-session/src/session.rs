//! Typed command boundary. Rendered BER5 diagnostics stay in the session until
//! semantic diagnostic records can move presentation into the CLI.

use std::sync::mpsc::{SyncSender, sync_channel};

use bstd::Cx;
use bstd::out::{Out, OutError, OutSink, OutWhy, Stream};
use bstd::term::Tty;

use crate::{BuildOpts, CheckOpts, CleanOpts, CliError, DoctorOpts, GcOpts, JitExecOpts, RunOpts, TestOpts, WarmToolchainOpts, build, clean, doctor_command, engine_check, engine_start, gc, jit_exec, phases::Phases};

pub trait Output: Send {
    fn write(&mut self, stream: Stream, rendered: &[u8]) -> std::io::Result<()>;
}

pub struct SessionConfig<'a> {
    pub cx: &'a Cx,
    pub fs: &'a bstd::fs::Fs,
    pub env: Option<&'a bstd::env::Env>,
    pub net: Option<&'a bstd::net::Net>,
    pub host: &'a bstd::host::Host,
    pub clock: &'a bstd::clock::Clock,
    pub rng: &'a mut bstd::rng::Rng,
    pub heap: &'static blaze_own::Heap,
    pub out_tty: Tty,
    pub err_tty: Tty,
}

pub struct Session<'a> {
    config: SessionConfig<'a>,
}

pub struct Outcome {
    pub status: bstd::entry::Status,
    pub counts: blaze_report::frame::Counts,
    pub tests_passed: u64,
    pub tests_failed: u64,
    pub elapsed_ns: u64,
    pub artifact_paths: std::vec::Vec<std::string::String>,
}

pub struct VersionInfo {
    pub version: &'static str,
    pub toolchain: &'static str,
    pub source_tag: [u8; 4],
    pub date: Option<&'static str>,
    pub revision: Option<&'static str>,
}

pub fn version_info() -> VersionInfo {
    VersionInfo {
        version: crate::BLAZE_VERSION.trim(),
        toolchain: include_str!("../../../pins/toolchain").trim(),
        source_tag: crate::producers::compiler_source_tag(),
        date: option_env!("BLAZE_BUILD_DATE").filter(|value| !value.is_empty()),
        revision: option_env!("BLAZE_GIT_SHA").filter(|value| !value.is_empty()),
    }
}

struct Chunk {
    stream: Stream,
    bytes: std::vec::Vec<u8>,
}

struct Sink {
    stream: Stream,
    queue: SyncSender<Chunk>,
}

impl OutSink for Sink {
    fn write_chunk(&self, _cx: &Cx, bytes: &[u8]) -> Result<(), &'static str> {
        self.queue.send(Chunk { stream: self.stream, bytes: bytes.to_vec() })
            .map_err(|_| "the session output consumer stopped")
    }
}

impl<'a> Session<'a> {
    pub fn open(config: SessionConfig<'a>) -> Self {
        Self { config }
    }

    pub fn check(&mut self, opts: &CheckOpts<'_>, output: &mut dyn Output) -> Result<Outcome, CliError> {
        let config = &mut self.config;
        let _manifest = crate::units::ActiveManifestGuard::enter(opts.manifest_path, config.heap.shared());
        let _packages = crate::units::ActivePackagesGuard::enter(opts.packages.as_slice(), config.heap.shared());
        let mut phases = Phases::new(config.clock.clone());
        let checked = with_output(output, config.heap, config.out_tty, config.err_tty, |out, err| {
            engine_check::check_options(
                config.cx, opts, config.fs, config.env, config.net, config.host,
                config.clock, config.rng, out, err, &mut phases, config.heap,
            )
        })?;
        Ok(Outcome {
            status: checked.status,
            counts: checked.counts,
            tests_passed: 0,
            tests_failed: 0,
            elapsed_ns: phases.in_main(),
            artifact_paths: std::vec::Vec::new(),
        })
    }

    pub fn run(&mut self, opts: &RunOpts<'_>, output: &mut dyn Output) -> Result<Outcome, CliError> {
        let config = &mut self.config;
        let _manifest = crate::units::ActiveManifestGuard::enter(opts.check.manifest_path, config.heap.shared());
        let _packages = crate::units::ActivePackagesGuard::enter(opts.check.packages.as_slice(), config.heap.shared());
        let mut phases = Phases::new(config.clock.clone());
        let started = with_output(output, config.heap, config.out_tty, config.err_tty, |out, err| {
            engine_start::run_options(
                config.cx, opts, config.fs, config.env, config.net, config.host,
                config.clock, config.rng, out, err, &mut phases, config.heap,
            )
        })?;
        let counts = blaze_report::frame::Counts {
            errors: started.errors,
            warnings: started.warnings,
            failures: started.failures,
            ..Default::default()
        };
        Ok(Outcome {
            status: started.status,
            counts,
            tests_passed: 0,
            tests_failed: 0,
            elapsed_ns: phases.in_main(),
            artifact_paths: std::vec::Vec::new(),
        })
    }

    pub fn test(&mut self, opts: &TestOpts<'_>, output: &mut dyn Output) -> Result<Outcome, CliError> {
        let config = &mut self.config;
        let _manifest = crate::units::ActiveManifestGuard::enter(opts.run.check.manifest_path, config.heap.shared());
        let _packages = crate::units::ActivePackagesGuard::enter(opts.run.check.packages.as_slice(), config.heap.shared());
        let mut phases = Phases::new(config.clock.clone());
        let started = with_output(output, config.heap, config.out_tty, config.err_tty, |out, err| {
            engine_start::test_options(
                config.cx, opts, config.fs, config.env, config.net, config.host,
                config.clock, config.rng, out, err, &mut phases, config.heap,
            )
        })?;
        let execution = phases.test_stats.unwrap_or_default();
        Ok(Outcome {
            status: started.status,
            counts: blaze_report::frame::Counts {
                errors: started.errors, warnings: started.warnings, failures: started.failures, ..Default::default()
            },
            tests_passed: execution.tests_passed,
            tests_failed: execution.tests_failed,
            elapsed_ns: phases.in_main(),
            artifact_paths: std::vec::Vec::new(),
        })
    }

    pub fn build(&mut self, opts: &BuildOpts<'_>, output: &mut dyn Output) -> Result<Outcome, CliError> {
        let config = &mut self.config;
        let _manifest = crate::units::ActiveManifestGuard::enter(opts.run.check.manifest_path, config.heap.shared());
        let _packages = crate::units::ActivePackagesGuard::enter(opts.run.check.packages.as_slice(), config.heap.shared());
        let mut phases = Phases::new(config.clock.clone());
        let built = with_output(output, config.heap, config.out_tty, config.err_tty, |out, err| {
            build::build_options(
                config.cx, opts, config.fs, config.env, config.net, config.host,
                config.clock, config.rng, out, err, &mut phases, config.heap,
            )
        })?;
        Ok(Outcome {
            status: built.status,
            counts: blaze_report::frame::Counts {
                errors: built.errors, warnings: built.warnings, failures: built.failures, ..Default::default()
            },
            tests_passed: 0,
            tests_failed: 0,
            elapsed_ns: phases.in_main(),
            artifact_paths: built.artifacts,
        })
    }

    pub fn jit_exec(&mut self, opts: &JitExecOpts<'_>, output: &mut dyn Output) -> Result<Outcome, CliError> {
        let config = &mut self.config;
        let mut phases = Phases::new(config.clock.clone());
        let status = with_output(output, config.heap, config.out_tty, config.err_tty, |out, err| {
            jit_exec::execute(
                config.cx, opts, config.fs, config.env, config.host, config.clock,
                config.rng, out, err, &mut phases, config.heap,
            )
        })?;
        Ok(Outcome {
            status,
            counts: blaze_report::frame::Counts::default(),
            tests_passed: 0,
            tests_failed: 0,
            elapsed_ns: phases.in_main(),
            artifact_paths: std::vec::Vec::new(),
        })
    }

    pub fn gc(&mut self, opts: GcOpts, output: &mut dyn Output) -> Result<Outcome, CliError> {
        let config = &mut self.config;
        let phases = Phases::new(config.clock.clone());
        let status = with_output(output, config.heap, config.out_tty, config.err_tty, |out, err| {
            gc::run_options(
                config.cx, config.fs, config.env, config.host, config.clock,
                config.rng, out, err, config.heap, opts,
            )
        })?;
        Ok(Outcome {
            status,
            counts: blaze_report::frame::Counts::default(),
            tests_passed: 0,
            tests_failed: 0,
            elapsed_ns: phases.in_main(),
            artifact_paths: std::vec::Vec::new(),
        })
    }

    pub fn clean(&mut self, opts: CleanOpts<'_>, output: &mut dyn Output) -> Result<Outcome, CliError> {
        let config = &mut self.config;
        let phases = Phases::new(config.clock.clone());
        let home = crate::user_home(config.env)?;
        let status = with_output(output, config.heap, config.out_tty, config.err_tty, |out, _err| {
            clean::run_options(
                config.cx, config.fs, opts, home, out,
                Some(clean::StoreClean { host: config.host, rng: config.rng, heap: config.heap }),
            )
        })?;
        Ok(Outcome {
            status,
            counts: blaze_report::frame::Counts::default(),
            tests_passed: 0,
            tests_failed: 0,
            elapsed_ns: phases.in_main(),
            artifact_paths: std::vec::Vec::new(),
        })
    }

    pub fn doctor(&mut self, opts: DoctorOpts, output: &mut dyn Output) -> Result<Outcome, CliError> {
        let config = &mut self.config;
        let phases = Phases::new(config.clock.clone());
        let (status, [_, warnings, errors]) = with_output(output, config.heap, config.out_tty, config.err_tty, |out, _err| {
            doctor_command::run_options(config.cx, config.fs, config.env, config.clock, out, opts)
        })?;
        let warnings = u32::try_from(warnings).map_err(|_| CliError::Text { what: "doctor warning count exceeds u32" })?;
        let errors = u32::try_from(errors).map_err(|_| CliError::Text { what: "doctor failure count exceeds u32" })?;
        Ok(Outcome {
            status,
            counts: blaze_report::frame::Counts { errors, warnings, ..Default::default() },
            tests_passed: 0,
            tests_failed: 0,
            elapsed_ns: phases.in_main(),
            artifact_paths: std::vec::Vec::new(),
        })
    }

    pub fn warm_toolchain(&mut self, opts: &WarmToolchainOpts<'_>, output: &mut dyn Output) -> Result<Outcome, CliError> {
        let config = &mut self.config;
        let mut phases = Phases::new(config.clock.clone());
        let checked = with_output(output, config.heap, config.out_tty, config.err_tty, |out, err| {
            engine_check::warm_options(
                config.cx, opts, config.fs, config.env, config.net, config.host,
                config.rng, out, err, &mut phases, config.heap,
            )
        })?;
        Ok(Outcome {
            status: checked.status,
            counts: checked.counts,
            tests_passed: 0,
            tests_failed: 0,
            elapsed_ns: phases.in_main(),
            artifact_paths: std::vec::Vec::new(),
        })
    }
}

fn with_output<R>(
    output: &mut dyn Output,
    heap: &'static blaze_own::Heap,
    out_tty: Tty,
    err_tty: Tty,
    run: impl FnOnce(&Out, &Out) -> Result<R, CliError>,
) -> Result<R, CliError> {
    std::thread::scope(|scope| {
        let (tx, rx) = sync_channel::<Chunk>(64);
        let consumer = scope.spawn(move || -> Result<(), (Stream, std::io::Error)> {
            while let Ok(chunk) = rx.recv() {
                output.write(chunk.stream, &chunk.bytes).map_err(|error| (chunk.stream, error))?;
            }
            Ok(())
        });
        let out = Out::with_sink_in(Stream::Out, out_tty, Sink { stream: Stream::Out, queue: tx.clone() }, heap.shared());
        let err = Out::with_sink_in(Stream::Err, err_tty, Sink { stream: Stream::Err, queue: tx }, heap.shared());
        let result = run(&out, &err);
        drop(out);
        drop(err);
        match consumer.join() {
            Ok(Ok(())) => result,
            Ok(Err((stream, error))) => Err(CliError::Out(OutError { stream, why: OutWhy::Host(error.to_string()) })),
            Err(_) => Err(CliError::Text { what: "session output consumer panicked" }),
        }
    })
}
