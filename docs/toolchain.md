---
status: current
summary: "blaze's own pinned nightly: what it is, how it is fetched and checked, and how its pin moves."
---
# blaze's own toolchain

blaze is its own Rust toolchain. It builds every project with one toolchain that blaze
controls, names and ships, whatever the project pins: `blaze-2026-10-27` today. It is not the
project's toolchain and it does not try to be. The project's own toolchain, and its CI, stay
the final word on whether the code builds.

Andrew, 2026-10-26, answering "blaze uses its pinned nightly even when the project pins stable":
"you should use YOUR OWN NIGHTLY that you control since you are trying to replace rustc".
Andrew, 2026-10-28 03:30Z: zero Rust toolchain pinning. blaze uses the language and std its own
binary ships, ignores rust-toolchain, rust-toolchain.toml, rustup's settings and
`RUSTUP_TOOLCHAIN`, and never runs or asks rustc, not even with rustup installed.

## Why one toolchain, and why blaze's

blaze compiles your code itself (through its own LIR), the standard
library too (from verified rust-src plus `toolchain/library-overlay/`, below), and must behave as that nightly's rustc would: how types
are laid out, how functions are called, what a `TypeId` hashes, the names of symbols, libtest's
entry point, the proc-macro bridge and what rustc answers about targets. blaze knows those facts
for one toolchain, and that toolchain is the base blaze replaces piece by piece
([no-rustc.md](no-rustc.md): cargo, then rustc, then the standard library's build). Following
each project's pin would mean knowing every release's facts and checking every release; the
goal is the reverse, no rustc at all. So the toolchain is part of blaze, versioned with it, like
the standard library is part of a compiler.

## What it is today

- **Name:** `blaze-<date>` (`blaze-2026-10-27`), after the date of the Rust nightly it is built
  from (`pins/toolchain`, `nightly-2026-10-27`). `blaze toolchain` prints the pin
  (`Rust nightly-2026-10-27`) and takes no flags.
- **Bytes:** the upstream nightly's archives are named with their sha256 in `pins/rust.txt`
  (written by `scripts/src/bin/toolchain_pins.rs`, read at compile time by `crates/blaze-pins`, the one
  Rust reader of `pins/`; [pins/README.md](../pins/README.md)), with its version line,
  `1.101.0-nightly (16d1ffac1 2026-10-26)`.
- **Where:** the cutter stores verified source packs in the per-user shelf
  `~/.blaze/toolchain/`. At toolchain-cut time it prefers the pinned nightly's locally installed
  rustup `rust-src`, checking every file against `toolchain/rust-src.sha256` and
  `toolchain/vendor.sha256`; a mismatched installation is refused, while an absent
  installation triggers download of the exact tarball and verification of the SHA-256
  in `toolchain/UPSTREAM`. It caches pristine and patched source under the Blaze source cache.
  `RUST_SRC_PATH` and a project's Rust pin are not read.
- **Who uses it:** a build script's `RUSTC` and `RUSTDOC` are answered by blaze itself
  (`crates/blaze-build-script`), from the recorded answers `pins/answers/rustc.json`
  (`crates/blaze-pins`). The user's `cargo`, `rustc` and pins are untouched, and blaze reads none
  of them. No rustc is run to find any of it ([no-rustc.md](no-rustc.md), step B).
- **Bumps:** by hand, to a newer nightly ([Moving the pin](#moving-the-pin)).

## The C toolchain and pinned LLVM metadata

Blaze compiles native code with its own back end (`crates/blaze-emit`) and no longer links LLVM
(the legacy LLVM tier was deleted; [contributing.md](contributing.md#llvm)).
`pins/llvm.json` and `pins/clang.json` pin the reference LLVM/Clang version (23.1.4) used for
CPU-alias tables and C-import / native-linking tooling. What else blaze still takes from the
machine's C toolchain (the C driver the linker asks for crt files, the macOS SDK, MSVC's
libraries, build scripts' `CC`) and the plan to replace it with one hermetic C toolchain:
[c.md](plan/design/c.md).

## Moving the pin

The daily bump workflow was deleted on 2026-11-15 and the legacy Python bump wrappers were
removed; the pin moves by hand. Update `pins/toolchain` and `pins/rust.txt`
(`scripts/src/bin/toolchain_pins.rs`), update `toolchain/UPSTREAM`, regenerate the pristine
file manifests and the changed-file `toolchain/library-overlay/`, refresh
`toolchain/overlay.sha256`, `toolchain/patched.sha256`, the two executable-file
inventories, and `toolchain/DIGEST`
(`scripts-release/src/bin/library_archive.rs`), and regenerate blaze's registry of rustc's lints
(`crates/blaze-lint-defs/src/rustc.rs`, `scripts/src/bin/lint_table.rs`).
The gate's `lint_table check` fails a tree whose registry was written from another commit than
`toolchain/UPSTREAM`'s, or was edited.

## The standard library: pinned rust-src and a small overlay

The repository stores only Blaze's changed library files in `toolchain/library-overlay/`
and two upstream-only files to omit in `toolchain/library-remove.txt`. The upstream nightly
and tarball checksum are pinned in `toolchain/UPSTREAM`; the clean base, its 31 registry
crates in `vendor/`, and the complete patched result each have a file-by-file SHA-256
inventory (`rust-src.sha256`, `vendor.sha256`, `patched.sha256`) and executable
mode inventories (`executable-files.txt`, `patched-executable-files.txt`);
`overlay.sha256` separately checks the tracked patch files. The pinned rust-src tarball
contains its vendor directory; no separate crates.io download is needed for this nightly.
The compiler also keeps the small, unchanged compile-time proc-macro bridge in
`toolchain/bridge/` because its protocol table is compiled into the Blaze binary.
`bridge.sha256` checks it against the verified rust-src at cut time.

At cut time, both the in-process cutter and release cutter verify the source, copy it into
the Blaze source cache (the patched directory is keyed by the full result inventory), apply
the overlay, verify the complete patched tree and pack it
into the toolchain shelf. The generated manifest still has the same
`crates/blaze-toolchain/PINNED` digest as the old checked-in library. The release's
`library-<digest>.tar.xz` now contains this small patch bundle, not the upstream
standard-library source.

To change the standard library, edit an overlay file, regenerate `overlay.sha256`,
`patched.sha256` and the executable inventory if modes changed, run
`blaze run -q -p scripts-release --bin library_archive -- '{"command": "digest"}'`,
and cut and check the shelf again. A stale file inventory fails closed rather than
silently consuming a different upstream source.
For an isolated cold-source check, set `BLAZE_RUST_SRC_DOWNLOAD_ONLY=1`
with a fresh Blaze source cache; the cutter then downloads the pinned tarball.

## What it means for a project

- A project that pins another toolchain (a stable release, an older nightly, in a
  rust-toolchain file, `rustup override` or `RUSTUP_TOOLCHAIN`) builds with blaze's. The pin is
  not read: blaze runs nothing to learn what it names, and says nothing about the file.
- `edition` applies as cargo applies it. `rust-version` is read for resolving dependencies
  (cargo's `incompatible-rust-versions`), but v2 does not yet refuse a member whose
  `rust-version` is newer than blaze's Rust, as cargo does.
- Rust keeps building old code, so stable code builds; `#![feature(...)]` code builds too.
- Code blaze's toolchain cannot build (a nightly feature it removed, a library item newer than
  it) fails with blaze's error. A project that needs another Rust pins another blaze.
- Keep `cargo build`/`cargo test` with the project's toolchain in CI. blaze is for the edit
  loop; the project's toolchain decides.

## Where it goes: no rustc

blaze is moving off rustc ([no-rustc.md](no-rustc.md)); the rule is in [AGENTS.md](../AGENTS.md).
blaze's nightly is the definition of the language and the standard library blaze matches while
rustc is still in the tree: its layouts, ABI, `TypeId`s and answers are what blaze agrees with.
It is not a rustc blaze maintains. As the no-rustc steps land its pieces go: cargo, then rustc
with rust-lld, then `rust-std`. The standard library's source is
already blaze's (`library/`, not the nightly's `rust-src`), so what is left then is blaze
alone.

- [#402](https://github.com/indexable-inc/blaze/issues/402): ship the standard library's
  source with blaze's release, so blaze's toolchain needs no upstream download once rustc is
  gone. Done: `library/`, the release's `library-<digest>.tar.xz`.
- [#403](https://github.com/indexable-inc/blaze/issues/403): shrink the download as each
  no-rustc step removes a piece (`cargo`, `rustc`, `rust-std`), down to blaze alone.
- [#404](https://github.com/indexable-inc/blaze/issues/404): the bump
  ([Moving the pin](#moving-the-pin)), the `blaze-<date>` name moving with it.
