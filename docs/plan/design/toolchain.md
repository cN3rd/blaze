---
status: historical
summary: "The toolchain shelf holds Rust's core, alloc, std, proc_macro and their dependencies, pinned by crates/blaze-toolchain/PINNED. bstd is an ordinary workspace dependency, not a shelf crate."
---
# The toolchain as records

Every unit uses Rust's `core`, `alloc` and `std`. A package that needs bstd declares an ordinary
workspace or registry dependency on `blaze-std`; bstd is not in the shelf.

## 1. Identity

- **A pack per crate.** Each crate's files are one blaze-fetch pack (`BLZFPK03`, fetch.md), read
  in place by `PackView`. At cut time, `toolchain/UPSTREAM` and the complete file manifests
  select a verified rust-src tree; `toolchain/library-overlay/` changes only Blaze's files.
  A crate cut from that materialized library (including rust-src's `vendor/`) is
  kind 3, *a tree of blaze's toolchain*: its source digest is its own listing digest. Its pack
  holds its folder and what its sources reach outside it by `#[path]` (the package folder: core
  takes stdarch's `core_arch`, std takes `backtrace`) or by `include*!` (the one file), at paths
  relative to its tree, with the crate's `dir` in its row; a file two crates reach is in both. A
  registry crate needed by Rust's sysroot (libc) is kind 1, made by blaze-fetch's unpack from the `.crate`
  the lock pins. A pack is named by its
  footer, the BLAKE3 of its bytes, which `PackView::open` checks: opening is verifying.
- **One manifest record** (`BLZTCH04`, crates/blaze-toolchain) lists every crate: name,
  version, edition, role (`core`, `alloc`, `std`, `proc_macro`, `library`), library name and root
  file, its pack's digest and length; and per target triple
  the sysroot's units as blaze-unit-graph's `Resolution` made them on library/'s lock
  (features chosen once, when the toolchain is cut, as rust-src's
  prebuilt std is one configuration), with the target's cfg atoms as the pinned nightly prints
  them (`ToolchainView::cfg`; a reader needs no rustc answers of its own). Its footer is the BLAKE3 of its bytes: the **toolchain
  id**. Two cuts of one tree write equal bytes (rule 25). Earlier `BLZTCH03` manifests are refused
  by version rather than interpreted with a missing bstd unit.
- **Made by a tool** with one typed JSON input (scripts.md, tier 0's input form):
  `toolchain_cut {"tree": .., "targets": [..], "registry": .., "shelf": .., "write_pin": true}`
  (scripts-release/src/bin/toolchain_cut.rs)
  cuts the packs, writes the manifest, places them on the shelf, and writes the id as 64 hex
  digits to `crates/blaze-toolchain/PINNED` (data, not Rust). `"check"` instead recomputes the
  id and fails when `PINNED` differs: the gate's row.
- **The binary knows its toolchain by that id**: `blaze_toolchain::PINNED` is `PINNED`'s bytes
  read at compile time, to know which manifest to open. The id is in exactly one key: that of
  the record saying which crates and packs make the sysroot of a unit graph (the units record),
  so another toolchain gives another graph. Everything downstream is keyed and validated by the
  text it read, as for a registry dependency (rules 65, 77): an upgrade that leaves an item's
  text unchanged leaves the records that read it valid. It is not in the tool key.

## 2. Where an installed blaze finds it

The **shelf**: `<home>/.blaze/toolchain/`, flat, one file per record named by its 64-hex
digest: the manifest and every pack. Read-only to a build. Decided against the others:

- *beside the binary*: the driver has no capability naming the executable's folder, and `~/.cargo/bin`
  is no place for 100 MB of data;
- *the checkout's store* (`.blaze/records`): one copy per project, not per user;
- *the shared cache*: no bucket exists, and a private build must work offline. It is designed
  as an option to fill the shelf, off unless chosen and never a build's dependency: `blaze toolchain fetch <id>`, started
  in the shelf (its start folder, the only place it writes), reads the manifest and each pack by
  digest through blaze-remote's read path, verifies each as `open` does, and publishes it.

The home is a driver fact: `main` reads `HOME` at the edge, beside `PWD`, and the shelf is
reached through bstd's home capability, `Fs::home`, as a read-only folder handle on the shelf
(`crates/blaze-cli/src/toolchain.rs`, `HomeShelf`); every name read is 64 hex digits. Neither the
path nor the home enters a key or a record. Two blaze versions coexist: two ids, two manifests, shared packs. `~/.blaze`'s
other folders and `~/.cache/blaze` are the old blaze's and are never read.

**Opening** (`blaze_toolchain::shelf`, sans-IO over a `Shelf` trait the cli implements):
the manifest by its id, held to 4 MiB before it is read, its footer compared with the pinned
id; a pack only when a task needs a toolchain crate's text (a miss of its records), its length
compared with the manifest's before a byte is read, then `PackView::open`. Verified once per
command that opens it. Absent or other
bytes is `ToolchainError` naming the id or the crate, the digest and the folder looked in.
Never rustup, a path, `RUSTC` or another version (rules 3, 8).

## 3. What each unit is given (blaze-unit-graph, `implicit`)

One function, `implicit(edition, kind) -> Implicit`, used by the driver, the names library and
the ladder:

| unit | `core` | `alloc` | `std` names | prelude |
|---|---|---|---|---|
| Rust edition | yes | by `extern crate alloc` | Rust's `std` | `std::prelude::rust_20xx` |
| its build script, its proc-macro target | as a Rust edition crate | | | |
| a proc macro | also `proc_macro` | | | |

The toolchain's units stay the manifest's list per target (`ToolchainView::units`), indexed by
`ToolchainUnit`. `blaze_toolchain::sysroot(view, triple, for_host)` names the four a unit may be
given, as a `Sysroot`, and `Implicit::externs(&Sysroot)` and `extern_crate(name, &Sysroot)`
give what each unit has with no line, in name order. The workspace's graph is not merged with
them. The driver's units record hashes `PINNED` and each target's `implicit`, so a change to either reruns
every reader once.

## Install

`toolchain_cut` writes `PINNED` and fills the shelf. A removed shelf file is reported by name.
