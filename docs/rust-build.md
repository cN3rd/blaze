---
status: current
summary: "Blaze builds with stock Cargo and rustc as well as with itself: commands, the pinned nightly, the CI job, the codemod pipeline that made the sources Rust 2024, and the bootstrap from source through mrustc."
---
# Building Blaze with Cargo and rustc

Blaze has two ways to build its own sources:

- **with blaze** (`blaze build -p blaze-cli`), as `docs/toolchain.md` describes, or the Zig
  compiler in `compiler/`;
- **with standard Rust tooling**: stock Cargo and rustc on a pinned nightly.

The second path is the outside checker blaze lacked. Blaze's own front end accepted code that
Rust does not: drop order its borrow checker allowed, a shared writer that was not `Sync`,
trait methods found without their import, generic helpers inferred through coercions. The
`rustc` CI job keeps those from coming back. It also lets anyone build Blaze from source with
nothing but a Rust toolchain.

## Build

```sh
rustup toolchain install nightly-2026-12-18
cargo +nightly-2026-12-18 build -p blaze-cli --bin blaze -p blaze-launcher
```

`blaze` needs `blaze-launcher` beside it to run tests. To run anything, blaze needs the toolchain
shelf whose digest is in `crates/blaze-toolchain/PINNED`. The shelf holds Rust's core, alloc, std,
proc_macro and their dependencies, not bstd or its workspace dependencies. Cut it locally with

```sh
cargo +nightly-2026-12-18 build -p scripts-release --bin toolchain_cut
target/debug/toolchain_cut '{"tree": ".", "shelf": "<home>/.blaze/toolchain", "registry": "<scratch dir>", "write_pin": true, "fetch": true}'
```

and rebuild `blaze`, which compiles the pin in.

## Check

```sh
cargo +nightly-2026-12-18 check --workspace --lib --bins       # gating in CI
cargo +nightly-2026-12-18 check --workspace --all-targets      # tests and examples too
```

`.github/workflows/rustc.yaml` runs both. Libraries and binaries gate; every target, clippy and
the library tests report only until three stale tests are rewritten by their owners:

- blaze-cas `phase_commit_tests`: `Sim::fail_syncs` now lasts until a crash;
- blaze-cli `engine_check/global`: an `ExtentLend` no longer lets a test replace its proved bytes;
- blaze-world's `names` example shares a non-`Sync` tree across threads.

The second workspace, `apps/Cargo.toml` (harness, shell, UI, CAD, site and other apps), builds
with Cargo only in part. The crates once on the blaze edition (blaze-cad-poly, blaze-diag-parse,
blaze-dust, blaze-html, blaze-preview, blaze-shell-config, blaze-site, blaze-sniff,
blaze-sysmon, blaze-term-api, blaze-ui, blaze-vim) and the apps crates they depend on (gpu,
gpu-macros, blaze-cad-mesh, blaze-cad-field) are Rust 2024; the rest is still Blaze syntax. The
job checks and tests that set by name (`APPS_PORTED`):

```sh
cd apps && cargo +nightly-2026-12-18 check --lib $APPS_PORTED
```

gpu's `storm_vessel_120hz` example and bin exceed gpu-macros' IR nesting limit (20 frames), so
build that crate's library, not every target.

## What the sources needed

Blaze's edition is a superset of Rust. To build with rustc, the sources were lowered to
Rust 2024 by codemods (`tools/rustify/rustify.py`, run with `uv run`; `--help` lists the rules
in the order they must run). Each run is its own commit, and each message says how to
reproduce it:

1. `edition = "blaze-2026.11"` → `"2024"` for Cargo workspace members, then for the twelve apps
   crates (the same pipeline, scoped to their files and to the apps crates they depend on).
   Manifests that are inputs to Blaze's own tests keep the edition they exercise.
2. `using-params`: `fn f(..) using alloc: Alloc<'_>` → a trailing `alloc` parameter.
3. `with-scopes`: `with alloc = X { .. }` → `{ let alloc = X; .. }`.
4. `strip-pure`: `pure fn` → `fn`.
5. `register-tool`: crate roots declare `#![register_tool(blaze)]`, so `#[blaze::..]` attributes
   stay inert under rustc.
6. `alloc-args`: pass `alloc` to callees that now take it, decided from a signature index.
7. `rustc-args`, round by round until it applies nothing: missing or surplus `Alloc` arguments,
   `alloc` filled from the enclosing `with` of the pre-migration source (`--base`), place
   arguments hoisted out of borrow conflicts, `Guarded` values reached through `.as_ref()`.
   rustc only reaches a crate once its dependencies compile, hence the rounds.
8. `inline-alloc`, `unwrap-blocks`, `parse-semis`: fold the temporary `let alloc` scopes back
   out once step 7 is at its fixpoint (never before: a binding removed early makes rustc
   suggest an outer `alloc`, which compiles and frees into the wrong heap).
9. Lint fixes (`rustc-args` fed one lint group at a time). A site is fixed only when every
   compiled unit whose dep-info lists its file reports it, so code used under `cfg(test)` stays.

What codemods could not decide is in separate `fix:` and `test:` commits. These are mostly Rust
semantics that Blaze's checker accepted (drop order, missing trait imports, `Sync`, `const fn`,
`impl Trait` captures), plus tests that had drifted from the APIs they call.

## Nightly features

The sources still need nightly. Some gates are load-bearing: the allocator API, `portable_simd`,
compile-time reflection (`type_info`), specialization, `may_dangle`, custom smart pointers.
Others are Blaze-only (`register_tool` and `custom_inner_attributes`, for about 14k
`#[blaze::..]` attributes). The plan to reach stable Rust and the standard crate ecosystem is
`docs/plan/standard-rust.md`.

## Bootstrapping from source

Nothing in Blaze's sources needs a prebuilt Blaze or Zig. From a C++ compiler alone, mrustc
bootstraps rustc 1.90 (binary-equal to 1.91.1), rustc builds its successors up to the pinned
toolchain, and Cargo builds `blaze-cli`. Once the sources need only stable Rust, the chain ends
at the first stable release they need.
