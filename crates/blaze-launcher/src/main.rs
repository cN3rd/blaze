//! blaze's launcher: the process a program runs in under `blaze run` and `blaze test`
//! (docs/plan/design/launcher.md, section 2).

// allocator_api: sans-IO `BootstrapUnpacker<A: Allocator>`;
// default_field_values: comptime.rs `Limits { page, .. }` (rule 83);
#![feature(default_field_values)]
#![feature(allocator_ext)]
#![deny(unsafe_code)]

#[forbid(unsafe_code)]
fn write_stderr_line(prefix: &str, body: &dyn core::fmt::Display) {
    use std::io::Write as _;
    if writeln!(std::io::stderr().lock(), "{prefix}{body}").is_err() {
        // No other diagnostic channel. Preserve the caller's exit status.
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")),
))]
#[allow(unsafe_code)]
mod comptime;

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")),
))]
#[allow(unsafe_code)]
mod unix;

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")),
))]
#[forbid(unsafe_code)]
fn main() {
    unix::main();
}

#[cfg(not(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")),
)))]
#[forbid(unsafe_code)]
fn main() {
    write_stderr_line(
        "error: ",
        &"blaze-launcher slot-based JIT execution is not yet supported on this target \
          (Windows experimental v0.2) — please track & report issues at \
          https://github.com/indexable-inc/blaze/issues/1389 or https://discord.gg/KWnzdyJpZ3",
    );
    std::process::exit(127);
}
