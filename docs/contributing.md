# Contributing

Blaze is a Rust compiler, builder, runner and tester written in standard Rust (edition 2024). Nightly features remain in use; see [building with Cargo](rust-build.md) for CI's pinned nightly and the check, test and release smoke commands. Do not assume inert `#[blaze::*]` attributes enforce proofs.

## Where changes go

- `crates/` contains the compiler, CLI, build planner, cache and launcher.
- `toolchain/UPSTREAM` and `toolchain/library-overlay/` describe pinned upstream rust-src plus local changes; `crates/blaze-toolchain/PINNED` pins the cut shelf.
- `.github/workflows/rustc.yaml` is the active CI workflow.
- `xtask/` holds the development scripts, run as `cargo xtask <name>` (see [building with Cargo](rust-build.md#development-scripts)). `docs/plan/` holds design history, not current rules.

## Changing code

Prefer standard Rust and established crates.io libraries; avoid in-house rewrites. Remove obsolete paths and migrate callers rather than retaining duplicate implementations. Keep cache identities deterministic and store commits atomic. Add focused regression cases for changed behavior and verify at the command boundary when behavior is user-visible. Run targeted Cargo checks/tests first, then relevant workspace commands; some tests still fail, so include exact results and any unrun checks in the PR. For security issues use [private reporting](../.github/SECURITY.md). Contributions are MIT OR Apache-2.0. Credit other contributors' ideas or patches using `Co-authored-by:` trailers.

## Next steps

Remove remaining inert `#[blaze::*]` annotations, fix failing tests and work toward stable Rust. These are **roadmap items**, not completed capabilities.
