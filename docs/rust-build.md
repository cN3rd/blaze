# Building Blaze with Cargo

The compiler is written in standard Rust 2024 with remaining nightly features. Stable Rust is a goal, not yet a supported build. Install a Rust nightly named `nightly`, including Cargo. [CI](../.github/workflows/rustc.yaml) pins `nightly-2026-12-18` at this revision; substitute `+nightly-2026-12-18` in the commands below to match CI exactly. From the repository root:

```sh
cargo +nightly check --workspace --all-targets
cargo +nightly test --workspace --lib --bins
(cd apps && cargo +nightly test --workspace)
cargo +nightly build --release -p blaze-cli -p blaze-launcher
```

`apps/Cargo.toml` defines a second workspace for `blaze-ctx`, `intern`, `syntax` and `syntax-tree`. The release build places `blaze` and `blaze-launcher` together in `target/release/`. Some tests remain failing; record the exact result instead of substituting a check for tests. CI's only workflow is `.github/workflows/rustc.yaml`; consult it for its currently enforced and report-only steps.

`blaze-cli` owns clap commands and terminal output. `blaze-session` exposes typed `Session::check`, `run`, `test` and `build` operations plus maintenance commands. The caller supplies process capabilities and an `Output` sink; outcomes include status, counts and elapsed time. The incremental BER5 cache still stores rendered diagnostics, so the session currently emits view-specific bytes rather than semantic diagnostic records. A few worker cleanup/unwind failures still write directly to stderr; those paths need an output handle or a lossless deferred error channel.

## Smoke a release binary

In a **separate, disposable directory** under a fresh HOME, create a hello Cargo crate with its own `[workspace]` table. Make a Cargo.lock using `cargo generate-lockfile` before using Blaze. From the repository root, with a release build already completed:

```sh
mkdir -p smoke-local/home smoke-local/hello/src
printf '[package]\nname = "blaze-smoke-hello"\nversion = "0.1.0"\nedition = "2024"\n[workspace]\n' > smoke-local/hello/Cargo.toml
printf 'fn main() { println!("hello from Blaze"); }\n#[test] fn works() { assert_eq!(2 + 2, 4); }\n' > smoke-local/hello/src/main.rs
(cd smoke-local/hello && cargo generate-lockfile && HOME="$(realpath ../home)" ../../target/release/blaze run && HOME="$(realpath ../home)" ../../target/release/blaze check && HOME="$(realpath ../home)" ../../target/release/blaze test)
rm -rf smoke-local
```

Use this only from a clean `smoke-local` path you own; `rm -rf` deletes it. Keep `blaze-launcher` beside `blaze`. Do not infer security guarantees from a successful smoke. For the toolchain shelf and nightly source details see [toolchain](toolchain.md).

## Development scripts

Development scripts live in the `xtask` crate and run through a Cargo alias:
`cargo +nightly xtask <smoke|layouts|domains|sys_imports|changed|toolchain_pins|clang_answers|lint_ratchet|lint_table|corpus|perfladder> [args]`.
`cargo +nightly xtask --help` lists them; `cargo +nightly test -p xtask` runs their tests.
`sys_imports` takes a JSON argument naming the target, built `blaze-sys` rlib, the target's
`compiler_builtins` rlib and `llvm-nm`; see `xtask/src/sys_imports.rs` for the exact schema.
`smoke`, `corpus` and `perfladder` take a built `blaze` (default `target/release/blaze`).