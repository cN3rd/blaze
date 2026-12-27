//! Typed command boundary. Rendered BER5 diagnostics stay in the session until
//! semantic diagnostic records can move presentation into the CLI.

use std::{io::Write, sync::Mutex};

use crate::{BuildOpts, CheckOpts, CleanOpts, CliError, DoctorOpts, GcOpts, JitExecOpts, RunOpts, TestOpts, WarmToolchainOpts, build, clean, doctor_command, engine_check, engine_start, gc, jit_exec, phases::Phases};

pub trait Output: Send {
    fn write(&mut self, stream: Stream, rendered: &[u8]) -> std::io::Result<()>;
}

#[derive(Clone, Copy, Debug)]
pub enum Stream {
    Out,
    Err,
}

pub struct SessionConfig {
    pub heap: &'static blaze_own::Heap,
}

pub struct Session {
    config: SessionConfig,
}

pub struct Outcome {
    pub status: u8,
    pub(crate) counts: blaze_report::frame::Counts,
    pub(crate) tests_passed: u64,
    pub(crate) tests_failed: u64,
    pub(crate) elapsed_ns: u64,
    pub(crate) artifact_paths: std::vec::Vec<std::string::String>,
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

impl Session {
    pub fn open(config: SessionConfig) -> Self {
        Self { config }
    }

    pub fn check(&mut self, opts: &CheckOpts<'_>, output: &mut dyn Output) -> Result<Outcome, CliError> {
        let _cargo_lock = crate::units::CargoLockGuard::enter(opts.offline);
        let config = &mut self.config;
        let _manifest = crate::units::ActiveManifestGuard::enter(opts.manifest_path, config.heap.shared());
        let _packages = crate::units::ActivePackagesGuard::enter(opts.packages.as_slice(), config.heap.shared());
        let mut phases = Phases::new();
        let checked = with_output(output, |out, err| {
            engine_check::check_options(opts, out, err, &mut phases, config.heap)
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
        let _cargo_lock = crate::units::CargoLockGuard::enter(opts.check.offline);
        let config = &mut self.config;
        let _manifest = crate::units::ActiveManifestGuard::enter(opts.check.manifest_path, config.heap.shared());
        let _packages = crate::units::ActivePackagesGuard::enter(opts.check.packages.as_slice(), config.heap.shared());
        let mut phases = Phases::new();
        let started = with_output(output, |out, err| {
            engine_start::run_options(opts, out, err, &mut phases, config.heap)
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
        let _cargo_lock = crate::units::CargoLockGuard::enter(opts.run.check.offline);
        let config = &mut self.config;
        let _manifest = crate::units::ActiveManifestGuard::enter(opts.run.check.manifest_path, config.heap.shared());
        let _packages = crate::units::ActivePackagesGuard::enter(opts.run.check.packages.as_slice(), config.heap.shared());
        let mut phases = Phases::new();
        let started = with_output(output, |out, err| {
            engine_start::test_options(opts, out, err, &mut phases, config.heap)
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
        let _cargo_lock = crate::units::CargoLockGuard::enter(opts.run.check.offline);
        let config = &mut self.config;
        let _manifest = crate::units::ActiveManifestGuard::enter(opts.run.check.manifest_path, config.heap.shared());
        let _packages = crate::units::ActivePackagesGuard::enter(opts.run.check.packages.as_slice(), config.heap.shared());
        let mut phases = Phases::new();
        let built = with_output(output, |out, err| {
            build::build_options(opts, out, err, &mut phases, config.heap)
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
        let mut phases = Phases::new();
        let status = with_output(output, |out, err| {
            jit_exec::execute(opts, out, err, &mut phases, config.heap)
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
        let phases = Phases::new();
        let status = with_output(output, |out, err| {
            gc::run_options(out, err, config.heap, opts)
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
        let phases = Phases::new();
        let blaze_home = crate::blaze_home()?;
        let user_home = crate::user_home()?;
        let home = crate::store::HomeRoot::resolve(blaze_home.as_deref(), user_home.as_deref());
        let status = with_output(output, |out, _err| {
            clean::run_options(opts, home, out, config.heap)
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
        let _config = &mut self.config;
        let phases = Phases::new();
        let (status, [_, warnings, errors]) = with_output(output, |out, _err| {
            doctor_command::run_options(out, opts)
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
        let mut phases = Phases::new();
        let checked = with_output(output, |out, err| {
            engine_check::warm_options(opts, out, err, &mut phases, config.heap)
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
    run: impl FnOnce(&mut (dyn Write + Send), &mut (dyn Write + Send)) -> Result<R, CliError>,
) -> Result<R, CliError> {
    struct Shared<'a> {
        output: &'a mut dyn Output,
        error: Option<std::io::Error>,
    }
    struct Forward<'a, 'b> {
        output: &'a Mutex<Shared<'b>>,
        stream: Stream,
    }
    impl Write for Forward<'_, '_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let mut shared = self.output.lock().map_err(|_| std::io::Error::other("output lock poisoned"))?;
            match shared.output.write(self.stream, bytes) {
                Ok(()) => Ok(bytes.len()),
                Err(error) => {
                    shared.error = Some(std::io::Error::new(error.kind(), error.to_string()));
                    Err(error)
                }
            }
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let shared = Mutex::new(Shared { output, error: None });
    let result = run(
        &mut Forward { output: &shared, stream: Stream::Out },
        &mut Forward { output: &shared, stream: Stream::Err },
    );
    if let Some(error) = shared.into_inner().map_err(|_| CliError::Out(std::io::Error::other("output lock poisoned")))?.error {
        return Err(CliError::Out(error));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwards_output_during_execution_in_stream_order() {
        #[derive(Default)]
        struct Recording(Vec<(bool, Vec<u8>)>);
        impl Output for Recording {
            fn write(&mut self, stream: Stream, bytes: &[u8]) -> std::io::Result<()> {
                self.0.push((matches!(stream, Stream::Err), bytes.to_vec()));
                Ok(())
            }
        }
        let mut output = Recording::default();
        with_output(&mut output, |out, err| {
            out.write_all(b"first").map_err(CliError::Out)?;
            err.write_all(b"second").map_err(CliError::Out)?;
            out.write_all(b"third").map_err(CliError::Out)?;
            Ok(())
        }).expect("forward");
        assert_eq!(output.0, [(false, b"first".to_vec()), (true, b"second".to_vec()), (false, b"third".to_vec())]);
    }

    #[test]
    fn output_failure_is_reported_even_if_the_command_ignores_write_errors() {
        struct Failing;
        impl Output for Failing {
            fn write(&mut self, _: Stream, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::Error::other("sink failed"))
            }
        }
        let error = with_output(&mut Failing, |out, _| {
            let _ = out.write_all(b"message");
            Ok(())
        });
        assert!(matches!(error, Err(CliError::Out(_))));
    }
}
