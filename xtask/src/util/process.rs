//! Captured std::process children with bounded output-pipe draining.

use super::child::{self, GroupMode};
use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Debug)]
pub(crate) struct Ran {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Ran {
    pub(crate) fn out(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
    pub(crate) fn err(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        status.code().or_else(|| status.signal().map(|signal| -signal)).unwrap_or(-1)
    }
    #[cfg(not(unix))]
    {
        status.code().unwrap_or(-1)
    }
}

pub(crate) fn run(argv: &[&str], cwd: &Path) -> Result<Ran, String> {
    let (program, args) = argv.split_first().ok_or("no program to run")?;
    let output = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|error| format!("{program} did not start in {}: {error}", cwd.display()))?;
    Ok(Ran { status: exit_code(output.status), stdout: output.stdout, stderr: output.stderr })
}

pub(crate) fn run_within(
    argv: &[&str],
    cwd: &Path,
    limit: Duration,
) -> Result<Option<Ran>, String> {
    let (program, args) = argv.split_first().ok_or("no program to run")?;
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let began = Instant::now();
    let mut child = command
        .spawn()
        .map_err(|error| format!("{program} did not start in {}: {error}", cwd.display()))?;
    let stdout = child.stdout.take().ok_or("stdout pipe missing")?;
    let stderr = child.stderr.take().ok_or("stderr pipe missing")?;
    let read = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || -> std::io::Result<Vec<u8>> {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes)?;
            Ok(bytes)
        })
    };
    let out = read(Box::new(stdout));
    let err = read(Box::new(stderr));
    loop {
        if out.is_finished() && err.is_finished() {
            let done = child.try_wait().map_err(|error| {
                let cleanup = child::kill_and_reap(&mut child, GroupMode::Isolated);
                format!("waiting for {program}: {error}; cleanup: {cleanup:?}")
            })?;
            if let Some(status) = done {
                let stdout = out
                    .join()
                    .map_err(|_| "stdout reader panicked")?
                    .map_err(|error| format!("reading stdout: {error}"))?;
                let stderr = err
                    .join()
                    .map_err(|_| "stderr reader panicked")?
                    .map_err(|error| format!("reading stderr: {error}"))?;
                return Ok(Some(Ran { status: exit_code(status), stdout, stderr }));
            }
        }
        if began.elapsed() >= limit {
            child::kill_and_reap(&mut child, GroupMode::Isolated)?;
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
