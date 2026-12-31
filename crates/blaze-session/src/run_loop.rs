//! `blaze run`'s parent loop (docs/plan/design/run.md, "Pieces" item 6; bottom.md section
//! 11): the program started in a process of its own under the launcher's run mode
//! ([`run_program`]), each first call answered through the [`Resolve`] seam
//! ([`crate::run_parent::Lazy`]: one step of the record walk, the record filed before it is
//! published) ([`drive`]), until it ends; its status is `blaze run`'s ([`status_of`]).
//!
//! What the parent forwards: nothing but the answers. The program's standard input, output and
//! error are the command's own ([`Streams::INHERIT`]: `blaze run | consumer` sees the
//! program's output with nothing between); signals from the terminal reach the program as
//! under any shell (it stays in the command's process group: `own_group: false`).
//!
//! The loop, each turn: read the channel up to [`TICK`] for a whole message; serve every whole
//! message there ([`Needs::serve`]) and write the answers by [`WRITE_BOUND`]; then look at the
//! child (at once while the channel is open, up to [`TICK`] once it closed). The run's own
//! deadline (`Bounds::until`) passing kills the child and is [`LoopError::Deadline`]; `blaze
//! run`'s has none (D103: [`Bounds::run`], the one wait rule 18 exempts, named by its span in
//! own_process.rs), and `blaze test` will give each test one.
//!
//! Signals (D103): from just after the start until [`run_program`] returns, the parent ignores
//! SIGINT and SIGQUIT (they reach the program from the terminal: it is in the command's group)
//! and catches SIGTERM ([`Held`]; its drop puts the dispositions back on every path). Each
//! turn first asks the [`ParentSignals`] for a SIGTERM; the first is forwarded to the program
//! once ([`RunChild::terminate`]), its end is then waited for [`Bounds::grace`] (every wait
//! capped by [`Relay::bound`], so the kill is on time), and a program still running then is
//! killed: its status is the kill's (137). A child
//! that closes its channel inside a message (died mid-message) is read to its end and its
//! status returned, with the tear in [`Ran::torn`], never dropped. A write that finds the
//! child's end closed stops the serving and waits for its end.
//!
//! A child never outlives this process: [`ParentDeath::STRONGEST`] (Linux: the kernel's
//! `SIGKILL` when the starting thread ends; macOS: the launcher ends when its descriptor 3
//! hangs up, at its next first call (`ASK_BOUND`): a program that never calls again lives on,
//! the launcher's to close), and the native child's drop kills and reaps it on every return
//! and unwind.

use core::fmt;
use core::time::Duration;

use blaze_cli_core::status::Step;
use blaze_core::interrupt::ForegroundGuard;
use blaze_core::linked::channel::{self, Channel, ChannelError, Message, Write, whole_messages};
use blaze_core::linked::run::{self, ParentDeath, RunLink, Streams};
use blaze_core::linked::{Exit, LinkError, LinkedChild, Waited};
use blaze_core::run_signals::{GRACE, ParentSignals, Relay, RelayAct, SignalError};
use blaze_core::wait::{Clock, Deadline};
use blaze_core::{Command, Sandbox};
use blaze_launch::wire::LONGEST_FRAME;

use crate::run_parent::{Needs, ParentError, Resolve, TICK, WRITE_BOUND, status_of};

/// The loop's bounds: how long one read waits before the child is looked at, how long a write
/// of answers may take, the run's own deadline, and how long a program asked to end by a
/// forwarded SIGTERM has before it is killed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Bounds {
    pub(crate) tick: Duration,
    pub(crate) write: Duration,
    pub(crate) until: Deadline,
    pub(crate) grace: Duration,
}

impl Bounds {
    /// `blaze run`'s: [`TICK`], [`WRITE_BOUND`], NO deadline on the program (D103: its
    /// lifetime is the user's; every step of the parent's own keeps its bound), and [`GRACE`].
    pub(crate) fn run() -> Bounds {
        Bounds { tick: TICK, write: WRITE_BOUND, until: Deadline::NEVER, grace: GRACE }
    }
}
/// How a served run ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Ran {
    /// `blaze run`'s status: the program's exit status, or 128 + the signal that ended it.
    pub(crate) status: u8,
    /// Whole messages served.
    pub(crate) served: u64,
    /// Where the child closed its channel inside a message: (bytes that came, bytes the
    /// message has).
    pub(crate) torn: Option<(usize, usize)>,
    /// A SIGTERM sent to the parent was forwarded to the program (D103): its end, by the
    /// signal, its own handling, or the kill after the grace, is `status`.
    pub(crate) terminated: bool,
}

/// What the launcher is started as: the launcher's path, the program's `argv[0]` (the binary
/// target's name), its arguments, its environment ([`crate::run_parent::launch_env`]) and its
/// directory.
pub(crate) struct Launch<'a> {
    pub(crate) launcher: &'a str,
    pub(crate) arg0: &'a str,
    pub(crate) args: &'a [&'a str],
    pub(crate) env: &'a [(&'a str, &'a str)],
    pub(crate) dir: &'a str,
}

/// Why the loop stopped without the program's status.
#[derive(Debug)]
pub enum LoopError {
    /// The child could not be started (the launcher's spawn): own_process.rs names the launcher
    /// it tried and whether the file is there.
    Start(LinkError),
    /// A step on the started child failed.
    Child(LinkError),
    /// The child's descriptor-three control channel failed.
    Channel(ChannelError),
    /// A need could not be answered (a bad message, a slot never declared, the table full).
    Parent(ParentError),
    /// The run's deadline passed at `at`; the child was killed and ended as `killed` (a kill
    /// reaps: always an exit or a signal).
    Deadline { at: Duration, killed: Exit },
    /// The parent's own signal dispositions could not be set (D103); the child was killed.
    Signals(SignalError),
}

impl fmt::Display for LoopError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoopError::Start(error) => {
                write!(f, "blaze run: the program's process did not start: {error}")
            }
            LoopError::Child(error) => write!(f, "blaze run: the program's process: {error}"),
            LoopError::Channel(error) => write!(f, "blaze run: the program's channel: {error}"),
            LoopError::Parent(error) => write!(f, "blaze run: answering the program: {error}"),
            LoopError::Deadline { at, killed } => {
                write!(
                    f,
                    "blaze run: the run's deadline passed at {at:?}; the program was killed ({killed:?})"
                )
            }
            LoopError::Signals(error) => write!(f, "blaze run: {error}; the program was killed"),
        }
    }
}

impl core::error::Error for LoopError {}

/// A bug a test plants in [`drive_with`]: [`Plant::None`] but in the test's control.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Plant {
    None,
    /// After serving, the whole inbox is cleared: the start of a next message that came in the
    /// same read is lost.
    DropPartial,
    /// A SIGTERM kills the program at once instead of forwarding it: a program that would
    /// shut down cleanly is never let.
    KillAtOnce,
    /// The waits after a forward are not capped by the grace's end: the kill comes up to a
    /// tick late.
    GraceUncapped,
}

/// The program started under the launcher as `launch` says, and served until it ends, with no
/// deadline on it (D103: [`Bounds::run`]) and the parent's signals held from just after the
/// start to the return ([`Held`]). Held after the start, not before: an ignored disposition
/// survives `execve` and the start keeps it (blaze-core spawn.rs), so the program would never
/// see its Ctrl-C (blaze-core run_signals.rs, the module's doc, names the window this leaves).
/// `ahead` is written to the program right after the start, before any of its messages is
/// read: today's start list placed (`Needs::place_ahead`), or nothing. Each need's symbol not
/// resolved yet is asked of `resolve`.
pub(crate) fn run_program<'a, R: Resolve + ?Sized>(
    launch: &Launch<'_>,
    needs: &mut Needs<'a>,
    resolve: &mut R,
    ahead: &[u8],
) -> Result<Ran, LoopError> {
    let command = Command {
        program: launch.launcher.into(),
        args: launch.args.iter().map(Into::into).collect(),
        env: launch.env.iter().map(|&(key, value)| (key.into(), value.into())).collect(),
        dir: launch.dir.into(),
        stdin: std::vec::Vec::new(),
        sandbox: Sandbox::Off,
        memory: None,
    };
    let (mut channel, child_end) = channel::pair().map_err(LoopError::Channel)?;
    let link = RunLink {
        inherit: &[(child_end.fd(), channel::CHILD_FD)],
        streams: Streams::INHERIT,
        arg0: Some(std::ffi::OsStr::new(launch.arg0)),
        own_group: false,
        parent_death: ParentDeath::STRONGEST,
    };
    // The human-facing progress renderer clears before the program can write.
    resolve.watch().see(Step::Started);
    // Inherited streams: no pipes are given.
    let child = run::start_run(&command, &link).map_err(LoopError::Start)?.child;
    drop(child_end);
    // Enter foreground-child mode on the unified `CommandInterrupt` (or standalone `Held` in
    // isolated tests): interactive child owns Ctrl-C / Ctrl-\ while SIGTERM wakes `poll()` via
    // `wake_fd` and relays with bounded `GRACE` (D103).
    let mut held = ForegroundGuard::enter().map_err(LoopError::Signals)?;
    let mut inbox = std::vec::Vec::new();
    let mut out = std::vec::Vec::new();
    let ran = drive(
        child,
        &mut channel,
        needs,
        resolve,
        ahead,
        &Bounds::run(),
        &mut held,
        &mut inbox,
        &mut out,
    );
    // The dispositions back (on an unwind, the drop does the same), then the program's end.
    drop(held);
    ran
}

/// `child` served from `needs` (asking `resolve`) until it ends, `ahead` written first, the
/// parent's SIGTERM read from `signals`: see the module's doc. The child is taken: its wait
/// and its kill take it in turn, so nothing steps it after its end.
#[expect(
    clippy::too_many_arguments,
    reason = "the loop's edge: each argument one handle or buffer of it"
)]
pub(crate) fn drive<S: ParentSignals, R: Resolve + ?Sized>(
    child: LinkedChild,
    channel: &mut Channel,
    needs: &mut Needs<'_>,
    resolve: &mut R,
    ahead: &[u8],
    bounds: &Bounds,
    signals: &mut S,
    inbox: &mut std::vec::Vec<u8>,
    out: &mut std::vec::Vec<u8>,
) -> Result<Ran, LoopError> {
    drive_with(child, channel, needs, resolve, ahead, bounds, signals, inbox, out, Plant::None)
}

/// Outcome of one non-blocking [`OutFlush::flush`] attempt.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FlushAct {
    /// Proceed with the loop turn (`out` drained, partial write still within bound, or child hung up).
    Continue,
    /// `bounds.until` passed during backpressure; caller must kill `child` and return `LoopError::Deadline`.
    Deadline(Duration),
}

/// Incremental non-blocking wire outbox cursor shared by [`drive_with`] and
/// `own_process::drive_tiered` (Rule 30).
pub(crate) struct OutFlush {
    out_at: usize,
    write_since: Option<Duration>,
}

impl OutFlush {
    pub(crate) const fn new() -> OutFlush {
        OutFlush { out_at: 0, write_since: None }
    }

    /// Validates that `ahead` holds only whole frames and stages it into `out`.
    pub(crate) fn queue_ahead(
        &mut self,
        ahead: &[u8],
        out: &mut std::vec::Vec<u8>,
    ) -> Result<(), LoopError> {
        out.clear();
        self.out_at = 0;
        self.write_since = None;
        if !ahead.is_empty() {
            let whole = whole_messages(ahead);
            if whole != ahead.len() {
                return Err(LoopError::Channel(ChannelError::NotWhole {
                    at: whole,
                    of: ahead.len(),
                }));
            }
            out.extend_from_slice(ahead);
        }
        Ok(())
    }

    /// Compacts already-sent prefix bytes out of `out` before appending new frames.
    pub(crate) fn compact(&mut self, out: &mut std::vec::Vec<u8>) {
        if self.out_at > 0 {
            let rem = out.len().saturating_sub(self.out_at);
            out.copy_within(self.out_at.., 0);
            out.truncate(rem);
            self.out_at = 0;
        }
    }

    /// Returns `true` when unsent bytes remain in `out`.
    pub(crate) fn has_pending(&self, out: &[u8]) -> bool {
        self.out_at < out.len()
    }

    /// Next write-progress deadline if a partial write is currently in progress.
    pub(crate) fn write_bound(&self, write_limit: Duration) -> Deadline {
        self.write_since.map_or(Deadline::NEVER, |since| Deadline::after(since, write_limit))
    }

    /// Attempts one non-blocking `send_some` of pending bytes in `out` to `child`.
    /// When `check_deadline` is `true`, enforces `bounds.until` and `bounds.write` on backpressure.
    pub(crate) fn flush(
        &mut self,
        channel: &mut Channel,
        clock: &impl Clock,
        out: &mut std::vec::Vec<u8>,
        bounds: &Bounds,
        open: &mut bool,
        check_deadline: bool,
    ) -> Result<FlushAct, LoopError> {
        if !*open {
            return Ok(FlushAct::Continue);
        }
        let Some(pending) = out.get(self.out_at..) else {
            return Ok(FlushAct::Continue);
        };
        if pending.is_empty() {
            return Ok(FlushAct::Continue);
        }
        match channel.send_some(pending, Deadline::PASSED, clock) {
            Ok(Write::Bytes(n)) if n > 0 => {
                self.out_at += n;
                if self.out_at >= out.len() {
                    out.clear();
                    self.out_at = 0;
                    self.write_since = None;
                } else {
                    self.write_since = Some(clock.now());
                }
                Ok(FlushAct::Continue)
            }
            Ok(Write::Bytes(_) | Write::Deadline) => {
                let cur = clock.now();
                if check_deadline {
                    if bounds.until.passed(cur) {
                        return Ok(FlushAct::Deadline(cur));
                    }
                    let since = *self.write_since.get_or_insert(cur);
                    if cur.saturating_sub(since) >= bounds.write {
                        return Err(LoopError::Channel(ChannelError::WriteDeadline {
                            sent: self.out_at,
                            of: out.len(),
                        }));
                    }
                } else {
                    self.write_since.get_or_insert(cur);
                }
                Ok(FlushAct::Continue)
            }
            Err(ChannelError::Hangup) => {
                *open = false;
                out.clear();
                self.out_at = 0;
                self.write_since = None;
                Ok(FlushAct::Continue)
            }
            Err(error) => Err(LoopError::Channel(error)),
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "`drive` and the test's plant")]
fn drive_with<S: ParentSignals, R: Resolve + ?Sized>(
    mut child: LinkedChild,
    channel: &mut Channel,
    needs: &mut Needs<'_>,
    resolve: &mut R,
    ahead: &[u8],
    bounds: &Bounds,
    signals: &mut S,
    inbox: &mut std::vec::Vec<u8>,
    out: &mut std::vec::Vec<u8>,
    plant: Plant,
) -> Result<Ran, LoopError> {
    let mut open = true;
    let mut served = 0u64;
    let mut torn = None;
    let mut relay = Relay::new(bounds.grace);
    let mut out_flush = OutFlush::new();
    // Today's start list, queued before any of the program's messages is read (run.md D124),
    // and flushed incrementally alongside reads so arbitrary payload sizes never deadlock.
    out_flush.queue_ahead(ahead, out)?;
    loop {
        let now = child.clock().now();
        if bounds.until.passed(now) {
            let killed = child.kill_now().map_err(LoopError::Child)?;
            return Err(LoopError::Deadline { at: now, killed });
        }
        // D103: a SIGTERM to the parent ends the program first. Forwarded once; then the
        // program's end is waited for the grace (the parent's own bounded step); then a kill,
        // whose end is the run's status. SIGINT and SIGQUIT never show here: ignored while held.
        let terminate = signals.take_terminate(now);
        match (relay.turn(now, terminate), plant) {
            (RelayAct::Nothing, _) => {}
            (RelayAct::Kill, _) | (RelayAct::Forward, Plant::KillAtOnce) => {
                // A kill reaps: its end is always known.
                let killed = child.kill_now().map_err(LoopError::Child)?;
                return Ok(Ran { status: status_of(killed), served, torn, terminated: true });
            }
            (RelayAct::Forward, _) => child.terminate().map_err(LoopError::Child)?,
        }
        let grace_end = match plant {
            Plant::GraceUncapped => Deadline::NEVER,
            Plant::None | Plant::DropPartial | Plant::KillAtOnce => relay.bound(),
        };
        if let FlushAct::Deadline(at) =
            out_flush.flush(channel, child.clock(), out, bounds, &mut open, true)?
        {
            let killed = child.kill_now().map_err(LoopError::Child)?;
            return Err(LoopError::Deadline { at, killed });
        }
        let write_bound = out_flush.write_bound(bounds.write);
        let tick =
            Deadline::after(now, bounds.tick).min(bounds.until).min(grace_end).min(write_bound);
        if open {
            let mut try_recv = true;
            let mut recv_deadline = tick;
            if out_flush.has_pending(out) {
                let ready = channel
                    .wait_ready(true, true, tick, child.clock())
                    .map_err(LoopError::Channel)?;
                if ready.writable && !ready.readable {
                    continue;
                }
                try_recv = ready.readable;
                recv_deadline = Deadline::PASSED;
            }
            if try_recv {
                match channel.recv_message(inbox, LONGEST_FRAME, recv_deadline, child.clock()) {
                    Ok(Message::Whole { .. }) => {
                        out_flush.compact(out);
                        // The program is blocked on its need while it is served: the live line may
                        // show, and is erased before the answer frees it.
                        resolve.watch().see(Step::Waits);
                        let taken =
                            needs.serve(resolve, &inbox[..], out).map_err(LoopError::Parent)?;
                        resolve.watch().see(Step::Answers);
                        let prefix = inbox.get(..taken).ok_or_else(|| {
                            LoopError::Parent(ParentError::Wire(
                                blaze_launch::wire::WireError::Short { at: inbox.len() },
                            ))
                        })?;
                        served += count(prefix).map_err(LoopError::Parent)?;
                        match plant {
                            // The served prefix out, the rest kept in order (`drain` wants the
                            // nightly-only allocator trait of `A`).
                            Plant::None | Plant::KillAtOnce | Plant::GraceUncapped => {
                                let left = inbox.len() - taken;
                                inbox.copy_within(taken.., 0);
                                inbox.truncate(left);
                            }
                            Plant::DropPartial => inbox.clear(),
                        }
                        let _ = out_flush.flush(
                            channel,
                            child.clock(),
                            out,
                            bounds,
                            &mut open,
                            false,
                        )?;
                        continue;
                    }
                    Ok(Message::Deadline) => {}
                    Ok(Message::Closed) => open = false,
                    Err(ChannelError::Torn { have, want }) => {
                        torn = Some((have, want));
                        inbox.clear();
                        open = false;
                    }
                    Err(error) => return Err(LoopError::Channel(error)),
                }
            }
            if out_flush.has_pending(out) {
                continue;
            }
        }
        // While the channel is open the read was the wait: one look. Once it closed, the
        // child's end is all that is left: wait for it a tick at a time, by the run's deadline.
        let look = match open {
            true => Deadline::PASSED,
            false => {
                Deadline::after(child.clock().now(), bounds.tick).min(bounds.until).min(grace_end)
            }
        };
        child = match child.wait_until(look).map_err(LoopError::Child)? {
            Waited::Ended(ended) => {
                return Ok(Ran {
                    status: status_of(ended),
                    served,
                    torn,
                    terminated: relay.forwarded(),
                });
            }
            Waited::Running(running) => running,
        };
    }
}

/// How many messages `bytes` holds: what `serve` took, whole ones only, each a four-byte
/// big-endian length and that many bytes (`blaze_launch::wire::split`).
fn count(mut bytes: &[u8]) -> Result<u64, ParentError> {
    let mut n = 0;
    while !bytes.is_empty() {
        let (_, len) = blaze_launch::wire::split(bytes)?
            .ok_or(blaze_launch::wire::WireError::Short { at: bytes.len() })?;
        bytes = bytes.get(len..).ok_or(blaze_launch::wire::WireError::Short { at: bytes.len() })?;
        n += 1;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::{Bounds, FlushAct, GRACE, LoopError, OutFlush, Ran, drive};
    use crate::run_parent::{Needs, ParentError, Resolve, Resolved};
    use blaze_core::linked::channel::{self, DeadlineFd, Read};
    use blaze_core::linked::run::{self, ParentDeath, RunLink, Streams};
    use blaze_core::run_signals::{Arrived, ParentSignals, Scripted};
    use blaze_core::wait::{Clock, Deadline, Monotonic};
    use blaze_core::{Command, Sandbox};
    use blaze_launch::Thread;
    use blaze_launch::wire::run::{Needed, Symbol, Up};
    use std::time::Duration;

    struct NoNeeds;

    impl Resolve for NoNeeds {
        fn resolve(&mut self, _: &Symbol) -> Result<Resolved<'_>, ParentError> {
            panic!("the shell never sends a Blaze need")
        }
    }

    struct UnknownNeeds;
    impl Resolve for UnknownNeeds {
        fn resolve(&mut self, _: &Symbol) -> Result<Resolved<'_>, ParentError> {
            Ok(Resolved::Unknown)
        }
    }

    #[cfg(unix)]
    fn shell_run(script: &str, until: Duration) -> Result<Ran, LoopError> {
        shell_run_with(
            script,
            Deadline::after(Monotonic::new().now(), until),
            Duration::from_millis(100),
            None,
        )
    }

    #[cfg(unix)]
    fn shell_run_with(
        script: &str,
        until: Deadline,
        grace: Duration,
        terminate_at: Option<Duration>,
    ) -> Result<Ran, LoopError> {
        struct TimedTerminate {
            started: std::time::Instant,
            at: Option<Duration>,
        }
        impl ParentSignals for TimedTerminate {
            fn take_terminate(&mut self, _now: Duration) -> bool {
                if self.at.is_some_and(|at| self.started.elapsed() >= at) {
                    self.at = None;
                    true
                } else {
                    false
                }
            }
        }
        shell_run_signalled(
            script,
            until,
            grace,
            &mut TimedTerminate { started: std::time::Instant::now(), at: terminate_at },
        )
    }

    #[cfg(unix)]
    fn shell_run_signalled(
        script: &str,
        until: Deadline,
        grace: Duration,
        signals: &mut impl ParentSignals,
    ) -> Result<Ran, LoopError> {
        shell_run_resolving(script, until, grace, signals, &mut NoNeeds)
    }

    #[cfg(unix)]
    fn shell_run_resolving(
        script: &str,
        until: Deadline,
        grace: Duration,
        signals: &mut impl ParentSignals,
        resolve: &mut impl Resolve,
    ) -> Result<Ran, LoopError> {
        let (mut channel, end) = channel::pair().expect("socket pair");
        let command = Command {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            env: vec![],
            dir: env!("CARGO_MANIFEST_DIR").into(),
            stdin: vec![],
            sandbox: Sandbox::Off,
            memory: None,
        };
        let link = RunLink {
            inherit: &[(end.fd(), channel::CHILD_FD)],
            streams: Streams::INHERIT,
            arg0: None,
            own_group: true,
            parent_death: ParentDeath::STRONGEST,
        };
        let child = run::start_run(&command, &link).expect("start shell").child;
        drop(end);
        let bounds =
            Bounds { tick: Duration::from_millis(5), write: Duration::from_secs(1), until, grace };
        let mut needs = Needs::new();
        let mut inbox = std::vec::Vec::new();
        let mut out = std::vec::Vec::new();
        drive(child, &mut channel, &mut needs, resolve, &[], &bounds, signals, &mut inbox, &mut out)
    }

    #[cfg(unix)]
    #[test]
    fn three_functions_then_exit_7() {
        let mut script = String::new();
        for (id, delay) in [(1_u8, false), (2, false), (3, true)] {
            let mut frame = Vec::new();
            Up::Need { need: Needed::Symbol(Symbol([id; 32])), thread: Thread(u64::from(id)) }
                .encode(u64::from(id), &mut frame)
                .expect("encode need");
            if delay {
                script.push_str("sleep 0.02; ");
            }
            script.push_str("printf '");
            for byte in frame {
                use std::fmt::Write;
                write!(script, "\\{:03o}", byte).expect("octal frame");
            }
            script.push_str("' >&3; ");
        }
        script.push_str("sleep 0.05; exit 7");
        let ran = shell_run_resolving(
            &script,
            Deadline::after(Monotonic::new().now(), Duration::from_secs(5)),
            GRACE,
            &mut Scripted::new(&[]),
            &mut UnknownNeeds,
        )
        .expect("three framed needs");
        assert_eq!(ran, Ran { status: 7, served: 3, torn: None, terminated: false });
    }

    #[cfg(unix)]
    #[test]
    fn a_child_killed_by_a_signal() {
        assert_eq!(
            shell_run("kill -KILL $$", Duration::from_secs(5)).expect("signal status"),
            Ran { status: 137, served: 0, torn: None, terminated: false }
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_child_that_never_asks_nor_ends_meets_the_deadline() {
        assert!(matches!(
            shell_run("exec sleep 30", Duration::from_millis(100)),
            Err(LoopError::Deadline { killed: blaze_core::linked::Exit::Signaled(9), .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_sigterm_is_forwarded_and_the_programs_end_is_the_status() {
        let ran = shell_run_with(
            "exec sleep 30",
            Deadline::after(Monotonic::new().now(), Duration::from_secs(5)),
            Duration::from_millis(250),
            Some(Duration::from_millis(30)),
        )
        .expect("forward SIGTERM");
        assert_eq!(ran, Ran { status: 143, served: 0, torn: None, terminated: true });
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_ignores_sigterm_is_killed_at_the_grace() {
        let ran = shell_run_with(
            "trap '' TERM; exec sleep 30",
            Deadline::after(Monotonic::new().now(), Duration::from_secs(5)),
            Duration::from_millis(80),
            Some(Duration::from_millis(30)),
        )
        .expect("graceful kill");
        assert_eq!(ran, Ran { status: 137, served: 0, torn: None, terminated: true });
    }

    #[cfg(unix)]
    #[test]
    fn blaze_runs_bounds_put_no_deadline_on_the_program() {
        let ran = shell_run_with("exec sleep 0.15", Bounds::run().until, GRACE, None)
            .expect("unbounded program");
        assert_eq!(ran, Ran { status: 0, served: 0, torn: None, terminated: false });
    }

    #[cfg(unix)]
    #[test]
    fn interrupts_during_the_wait_leave_the_program_alone() {
        let mut signals =
            Scripted::new(&[(Duration::ZERO, Arrived::Interrupt), (Duration::ZERO, Arrived::Quit)]);
        let ran = shell_run_signalled(
            "sleep 0.05; exit 7",
            Deadline::after(Monotonic::new().now(), Duration::from_secs(2)),
            GRACE,
            &mut signals,
        )
        .expect("interrupts belong to the foreground child, not the parent");
        assert_eq!(ran, Ran { status: 7, served: 0, torn: None, terminated: false });
        assert_eq!(signals.ignored(), 2);
    }

    #[cfg(unix)]
    #[test]
    #[expect(unsafe_code, reason = "test resets inherited SIGINT and raises it on the test thread")]
    fn foreground_guard_coexists_with_command_interrupt_and_relays_sigterm() {
        if std::env::var_os("BLAZE_SIGNAL_TEST_CHILD").is_none() {
            let status = std::process::Command::new(std::env::current_exe().expect("test binary"))
                .args(["--exact", "run_loop::tests::foreground_guard_coexists_with_command_interrupt_and_relays_sigterm"])
                .env("BLAZE_SIGNAL_TEST_CHILD", "1")
                .status()
                .expect("isolated signal test");
            assert!(status.success(), "isolated signal test: {status}");
            return;
        }
        use blaze_core::interrupt::{CommandInterrupt, CommandInterruptOpts, ForegroundGuard};
        use blaze_core::run_signals::By;
        let signal = |name| {
            assert!(
                std::process::Command::new("/bin/kill")
                    .args(["-s", name, &std::process::id().to_string()])
                    .status()
                    .expect("send signal")
                    .success()
            );
        };
        fn wait_for(mut ready: impl FnMut() -> bool) -> bool {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !ready() {
                if std::time::Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            true
        }
        // Background shells can pass SIG_IGN to Cargo and its test children. The command
        // deliberately preserves ignored dispositions; this test must actually install a handler.
        // SAFETY: reset only in the isolated child before installing its signal guard.
        unsafe {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
        }
        let command =
            CommandInterrupt::install_with(CommandInterruptOpts { tty_restore: Some(false) })
                .expect("install command signals");
        let token = command.token();
        {
            let mut foreground = ForegroundGuard::enter().expect("foreground command");
            // This ignored signal has no observable event. Deliver it on this thread before
            // changing modes so a later command SIGINT cannot coalesce with it while pending.
            // SAFETY: the foreground guard handles SIGINT in the current thread.
            assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
            assert!(!token.is_cancelled(), "foreground SIGINT belongs to the program");
            assert!(!foreground.take_terminate(Duration::ZERO));
            signal("TERM");
            assert!(
                wait_for(|| foreground.take_terminate(Duration::from_millis(1))),
                "SIGTERM reaches run-loop relay"
            );
            assert!(!foreground.take_terminate(Duration::ZERO), "taken only once");
        }
        signal("INT");
        assert!(wait_for(|| token.is_cancelled()), "command SIGINT reaches the token");
        assert!(token.is_cancelled());
        assert_eq!(token.reason(), Some(By::Interrupt));
        assert_eq!(token.exit_code(), Some(130));
    }

    #[test]
    fn large_ahead_across_real_channel_never_deadlocks() {
        let (mut parent, end) = channel::pair().expect("socket pair");
        let peer = DeadlineFd::new(end.into_fd(), "peer").expect("peer fd");
        let clock = Monotonic::new();
        let bytes = vec![42; 2 << 20];
        let mut expected = Vec::with_capacity(bytes.len() + 4);
        expected.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        expected.extend_from_slice(&bytes);
        std::thread::scope(|scope| {
            let received = scope.spawn(|| {
                let mut received = Vec::with_capacity(expected.len());
                let mut buffer = [0u8; 16 << 10];
                while received.len() < expected.len() {
                    match peer
                        .read_some(
                            &mut buffer,
                            Deadline::after(clock.now(), Duration::from_secs(10)),
                            &clock,
                        )
                        .expect("read from channel")
                    {
                        Read::Bytes(n) => received.extend_from_slice(&buffer[..n]),
                        other => panic!("channel closed or timed out: {other:?}"),
                    }
                }
                assert_eq!(received, expected);
            });
            let bounds = Bounds {
                tick: Duration::from_millis(50),
                write: Duration::from_secs(5),
                until: Deadline::after(clock.now(), Duration::from_secs(10)),
                grace: GRACE,
            };
            let mut flush = OutFlush::new();
            let mut out = Vec::new();
            flush.queue_ahead(&expected, &mut out).expect("valid frame");
            let mut open = true;
            while flush.has_pending(&out) {
                assert!(matches!(
                    flush
                        .flush(&mut parent, &clock, &mut out, &bounds, &mut open, true)
                        .expect("send"),
                    FlushAct::Continue
                ));
                if flush.has_pending(&out) {
                    parent
                        .wait_ready(
                            false,
                            true,
                            Deadline::after(clock.now(), Duration::from_millis(50)),
                            &clock,
                        )
                        .expect("writable channel");
                }
            }
            assert!(open);
            received.join().expect("peer");
        });
    }
}
