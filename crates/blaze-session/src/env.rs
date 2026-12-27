//! Shared command-line parsing, diagnostics and environment access.

use std::boxed::Box;
use crate::cpu_slots::MachineCpuSlots;
use blaze_report::frame::Choice;
use blaze_mem::Frame;
use core::fmt;
use core::num::NonZeroU32;

pub(crate) use blaze_tool_rt::cli_util::{EnvReadError as EnvError, env_var};

#[cfg(test)]
/// One-line experimental notice printed on stderr when running on Windows v0.2.
pub(crate) const WINDOWS_EXPERIMENTAL_BANNER: &str =
    "note: Windows support is experimental in v0.2 — please report issues on #1389 or https://discord.gg/KWnzdyJpZ3";

#[cfg(test)]
/// Whether `subcommand` emits [`WINDOWS_EXPERIMENTAL_BANNER`] on stderr on Windows hosts.
/// Machine-consumed and installer-hook commands (`rpc`, `mcp`, `toolchain`) stay clean.
pub(crate) fn show_windows_banner(subcommand: &str) -> bool {
    !matches!(subcommand, "rpc" | "mcp" | "toolchain" | "sysroot")
}

/// A manifest refusal whose diagnostic outlives the frame used to format it.
#[derive(Debug)]
pub(crate) struct ManifestRefused {
    pub(crate) why: Box<str>,
}

impl ManifestRefused {
    pub(crate) fn of(why: &dyn fmt::Display, frame: &Frame) -> Self {
        let words = blaze_own::text::format(frame, core::format_args!("{why}"));
        Self { why: Box::from(words.as_str()) }
    }
}

impl fmt::Display for ManifestRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `RunError::Manifest`'s words (blaze-ladder run.rs).
        write!(f, "the package's manifest: {}", self.why)
    }
}

pub(crate) fn needs_shell_quote(word: &str) -> bool {
    word.is_empty()
        || !word.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':' | b'@' | b'=' | b'+' | b',')
        })
}

pub(crate) fn push_shell_word(out: &mut blaze_own::String<&Frame>, word: &str) {
    if !needs_shell_quote(word) {
        out.push_str(word);
        return;
    }
    out.push('\'');
    for ch in word.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
}

pub(crate) fn push_shell_arg(out: &mut blaze_own::String<&Frame>, word: &str) {
    out.push(' ');
    push_shell_word(out, word);
}

/// The worker budget and any machine CPU slots held for its lifetime.
#[must_use = "keep the lease alive while its workers are running"]
pub(crate) struct SwarmWorkerLease {
    pub(crate) workers: NonZeroU32,
    _slots: Option<MachineCpuSlots>,
}

impl SwarmWorkerLease {
    /// Simulated runs and hosts without CPU slot locks use the requested budget.
    pub(crate) fn unreserved(workers: NonZeroU32) -> Self {
        Self { workers, _slots: None }
    }

    pub(crate) fn reserved(slots: MachineCpuSlots) -> Self {
        Self { workers: slots.count(), _slots: Some(slots) }
    }
}
