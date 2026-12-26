//! Ordinary native child process and its bounded output/read record.

use super::*;

/// Run an ordinary child, retaining bounded output capture and the existing
/// read-list/output record consumed by native scripts and C compiles.
pub(super) fn run<'a>(
    clock: &crate::clock::Clock,
    spec: &'a HermeticSpec<'a>,
    files: &dyn RootFiles,
    alloc: Alloc<'a>,
) -> Result<HermeticRun<'a>, HermeticError<'a>> {
    use std::{io::Read as _, os::fd::AsRawFd as _};
    use std::process::{Command, Stdio};
    let name = spec.program().name();
    let failed = |call, error: std::io::Error| Fault::Host {
        call,
        code: error.raw_os_error().and_then(|code| u16::try_from(code).ok()).unwrap_or(5),
    };
    let result = || -> Result<_, Fault> {
        let Program::Stored { path, .. } = spec.program() else {
            return Err(Fault::RecordsNeedExecution);
        };
        #[cfg(target_os = "linux")]
        let pinned = spec.verified_exec_fd().map(|fd| std::format!("/proc/self/fd/{}", fd.as_raw_fd()));
        #[cfg(target_os = "linux")]
        let path = pinned.as_deref().unwrap_or(path);
        let mut command = Command::new(path);
        command.args(spec.args()).current_dir(spec.cwd()).env_clear().envs(spec.env().iter().copied())
            .stdin(Stdio::null());
        let streams = spec.streams();
        command.stdout(if matches!(streams.stdout, Capture::Keep { .. }) { Stdio::piped() } else { Stdio::null() })
            .stderr(if matches!(streams.stderr, Capture::Keep { .. }) { Stdio::piped() } else { Stdio::null() });
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
            #[cfg(target_os = "linux")]
            if let Some(arg0) = spec.arg0() { command.arg0(arg0); }
        }
        let mut child = command.spawn().map_err(|e| failed("spawn build child", e))?;
        struct PipeCapture {
            task: std::thread::JoinHandle<std::io::Result<std::vec::Vec<u8>>>,
            exceeded: std::sync::Arc<std::sync::atomic::AtomicBool>,
        }
        fn capture<R: std::io::Read + Send + 'static>(
            pipe: Option<R>,
            cap: Capture,
        ) -> Option<PipeCapture> {
            match (pipe, cap) {
                (Some(pipe), Capture::Keep { most }) => {
                    let exceeded = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let flag = std::sync::Arc::clone(&exceeded);
                    let task = std::thread::spawn(move || {
                        let mut bytes = std::vec::Vec::new();
                        pipe.take(u64::from(most) + 1).read_to_end(&mut bytes)?;
                        flag.store(bytes.len() > usize::try_from(most).unwrap_or(usize::MAX), std::sync::atomic::Ordering::Release);
                        Ok(bytes)
                    });
                    Some(PipeCapture { task, exceeded })
                }
                (None, Capture::Null) => None,
                (Some(_) | None, Capture::Null | Capture::Keep { .. }) => None,
            }
        }
        let out = capture(child.stdout.take(), streams.stdout);
        let err = capture(child.stderr.take(), streams.stderr);
        let stop = |child: &mut std::process::Child| {
            #[cfg(unix)]
            {
                let _ = rustix::process::kill_process_group(
                    rustix::process::Pid::from_child(child),
                    rustix::process::Signal::KILL,
                );
            }
            let _ = child.kill();
            let _ = child.wait();
        };
        let status = loop {
            for (pipe, stream) in [(&out, Stream::Stdout), (&err, Stream::Stderr)] {
                if pipe.as_ref().is_some_and(|pipe| pipe.exceeded.load(std::sync::atomic::Ordering::Acquire)) {
                    stop(&mut child);
                    let most = match stream {
                        Stream::Stdout => streams.stdout,
                        Stream::Stderr => streams.stderr,
                    };
                    if let Capture::Keep { most } = most {
                        return Err(Fault::Stopped(Stop::Stream { stream, most }));
                    }
                }
            }
            let status = match child.try_wait() {
                Ok(status) => status,
                Err(error) => {
                    stop(&mut child);
                    return Err(failed("wait build child", error));
                }
            };
            if status.is_some() && out.as_ref().is_none_or(|pipe| pipe.task.is_finished())
                && err.as_ref().is_none_or(|pipe| pipe.task.is_finished()) {
                break status.ok_or(Fault::Host { call: "child exit disappeared", code: 5 })?;
            }
            if spec.deadline().passed(clock.now().since_start()) {
                stop(&mut child);
                return Err(Fault::Stopped(Stop::Deadline));
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        let join = |task: Option<PipeCapture>,
                    capture: Capture, stream| -> Result<std::vec::Vec<u8>, Fault> {
            let Some(task) = task else { return Ok(std::vec::Vec::new()) };
            let bytes = task.task.join().map_err(|_| Fault::Host { call: "read child pipe panicked", code: 5 })?
                .map_err(|e| failed("read child pipe", e))?;
            if let Capture::Keep { most } = capture {
                if bytes.len() > usize::try_from(most).unwrap_or(usize::MAX) {
                    return Err(Fault::Stopped(Stop::Stream { stream, most }));
                }
            }
            Ok(bytes)
        };
        let stdout = join(out, streams.stdout, Stream::Stdout)?;
        let stderr = join(err, streams.stderr, Stream::Stderr)?;
        #[cfg(unix)]
        let exit = {
            use std::os::unix::process::ExitStatusExt as _;
            match status.signal() {
                Some(signal) => Exit::Signaled(signal),
                None => Exit::Exited(status.code().unwrap_or(1)),
            }
        };
        #[cfg(not(unix))]
        let exit = Exit::Exited(status.code().unwrap_or(1));
        let mut reads = blaze_roots::ReadList::new(blaze_roots::ReadListOpts { limits: blaze_roots::Limits::SHIPPED, alloc });
        match spec.report() {
            ReportSpec::WholeRoots => {
                for (root, info) in spec.roots().iter() {
                    if matches!(info.kind, blaze_roots::RootKind::Package { .. }) {
                        files.package_files(root, &mut |path, digest, len| {
                            reads.push(root, path, Seen::File { digest, len }).map_err(Fault::ReadListFull)
                        })?;
                    }
                }
            }
            ReportSpec::Program { file, parser } => {
                let mut text = Vec::new();
                files.read_output(file, MOST_REPORT, &mut text, alloc)?;
                let mut rel = blaze_own::Vec::new_in(alloc);
                parser.paths(&text, &mut |spelling| {
                    if spelling.first() != Some(&b'/') {
                        return Err(Fault::Report(ReportError::Relative { at: 0 }));
                    }
                    let Some((root, rest)) = mount_under(spec.mounts(), spelling) else {
                        return Err(Fault::ReadUnmounted(Unmounted::Outside));
                    };
                    rel.clear();
                    blaze_roots::normalize_into(rest, blaze_roots::Limits::SHIPPED.most_path, &mut rel)
                        .map_err(|why| Fault::ReadUnmounted(Unmounted::Path(why)))?;
                    let path = RelPath::from_bytes(&rel, blaze_roots::Limits::SHIPPED.most_path)
                        .map_err(|why| Fault::ReadUnmounted(Unmounted::Path(why)))?;
                    reads.push(root, path, files.seen(root, path)?).map_err(Fault::ReadListFull)
                })?;
            }
        }
        let checked = reads.under(&spec.roots()).map_err(|refused| Fault::ReadOutside(refused.why()))?;
        let mut outputs = Outputs::new();
        if matches!(exit, Exit::Signaled(_)) {
            files.clear_output()?;
        } else {
            files.list_output(&mut |path, digest, len| outputs.push(path, digest, len, blaze_roots::Limits::SHIPPED.most_entries))?;
            outputs.sort();
        }
        Ok(HermeticRun { exit, outputs, stdout, stderr, reads: match spec.report() {
            ReportSpec::WholeRoots => Reads::WholeRoots(checked),
            ReportSpec::Program { .. } => Reads::Exact(checked),
        } })
    };
    result().map_err(|fault| HermeticError::new(name, fault))
}
