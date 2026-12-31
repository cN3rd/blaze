# Blaze contributor guide

Blaze is an incremental Rust compiler, builder, runner, and tester (`blaze check`, `build`, `run`, `test`). Its implementation is standard Rust 2024, built with Cargo on nightly; stable Rust is the goal. This file describes the working tree, not historical designs in `docs/plan/`.

## Build and verify

Install a Rust nightly named `nightly` for the local commands below. CI pins `nightly-2026-12-18` in `.github/workflows/rustc.yaml`; use `+nightly-2026-12-18` instead of `+nightly` to match CI exactly. From the repository root:

```sh
cargo +nightly check --workspace --all-targets
cargo +nightly test --workspace --lib --bins
cargo +nightly build --release -p blaze-cli -p blaze-launcher
```

The last command produces `target/release/blaze` and `target/release/blaze-launcher`; keep both together. Smoke a separate hello crate with its own `[workspace]` table using `blaze run`, `blaze check`, and `blaze test` under a fresh HOME. See [building from source](docs/rust-build.md). Run targeted checks first, then relevant workspace commands; report failures and commands not run. Some tests remain failing; do not claim the entire suite passes without checking.

## Map

- `crates/blaze-ladder`, `crates/blaze-typeck`, `crates/blaze-build`: front end, checking and lowering.
- `crates/blaze-cas`: shared store and its `Storage` implementations (`StdStorage`, `FaultStorage`).
- `crates/blaze-core`, `crates/blaze-session`: process primitives and build operations.
- `crates/blaze-cli`, `crates/blaze-launcher`: command-line interface and launcher.
- `toolchain/UPSTREAM`, `toolchain/library-overlay/`, `crates/blaze-toolchain/PINNED`: pinned nightly rust-src, local changes and cut-shelf digest. The complete standard library is not vendored here.
- `xtask/`: development scripts (`cargo xtask --help`). `docs/plan/` is historical design material, not a feature list.
- `.github/workflows/rustc.yaml`: the active CI workflow.

## Changes

Use standard Rust and crates.io libraries before building an in-house substitute. Remove dead paths rather than maintaining compatibility shells; fix causes and migrate callers together. Keep sans-IO transformations separate from filesystem/process drivers where the boundary exists. Cache keys and persisted results must be deterministic: never key the shared store with `RandomState`, iteration order, time, or machine-local facts. Validate inputs before trusting them; publish durable records atomically. Preserve error context; add focused regression tests for changed behavior. Treat build scripts, proc macros and executed programs as untrusted inputs and verify confinement claims against code before making them.

Do not revive the retired Blaze-only edition or its `using`, effects, refinement, linear-type, `bstd`-as-std or proof syntax. Inert `#[blaze::*]` annotations remain in some Rust sources pending removal; do not interpret them as enforced semantics. Rust nightly features remain until the stable migration is complete. Git dependencies use `git`; HTTP uses `ureq`. Blaze cannot yet generate `Cargo.lock`: use `cargo generate-lockfile` when a project needs one.

When committing, include `Co-authored-by: Copilot <223556219+Copilot@users.noreply.github.com>` (and credit other contributors whose work you use). Do not claim a command or path works without checking it in this tree.
