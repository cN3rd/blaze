# Contributing

Blaze is a Rust compiler, builder, runner and tester written in standard Rust (edition 2024). Nightly features remain in use; see [building with Cargo](rust-build.md) for CI's pinned nightly and the check, test and release smoke commands. There is no Blaze-builds-Blaze requirement. Do not write new code in the retired Blaze-only edition or assume inert `#[blaze::*]` attributes enforce proofs.

## Where changes go

- `crates/` contains the compiler, CLI, build planner, cache and launcher.
- `apps/` is a second Cargo workspace containing `blaze-ctx`, `intern`, `syntax` and `syntax-tree`.
- `toolchain/UPSTREAM` and `toolchain/library-overlay/` describe pinned upstream rust-src plus local changes; `crates/blaze-toolchain/PINNED` pins the cut shelf.
- `.github/workflows/rustc.yaml` is the active CI workflow.
- `xtask/` holds the development scripts, run as `cargo xtask <name>` (see [building with Cargo](rust-build.md#development-scripts)). `docs/plan/` holds design history, not current rules.

## Changing code

Prefer standard Rust and established crates.io libraries; avoid in-house rewrites. Remove obsolete paths and migrate callers rather than retaining duplicate implementations. Keep cache identities deterministic and store commits atomic. Add focused regression cases for changed behavior and verify at the command boundary when behavior is user-visible. Run targeted Cargo checks/tests first, then relevant workspace commands; some tests still fail, so include exact results and any unrun checks in the PR. For security issues use [private reporting](../.github/SECURITY.md). Contributions are MIT OR Apache-2.0. Credit other contributors' ideas or patches using `Co-authored-by:` trailers.

## Next steps

Finish ecosystem swaps (BLAKE3, RNG, PHF, tracing, screen, sys/spawn via rustix, and object parsing via gimli/object); remove inert `#[blaze::*]` annotations and `blaze-own`/`blaze-mem` allocator plumbing (`Alloc<'a>`); fix remaining tests and move to stable Rust. Hash tables use fixed-seed `hashbrown`/`indexmap`, shared tables use `papaya`, and persisted FNV/SipHash encodings retain their pinned implementations in `blaze-fnv`/`blaze-ids`. Possible later simplifications include merging `blaze-ladder` into world/build and splitting the CLI. These are **roadmap items**, not completed capabilities.
