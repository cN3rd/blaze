---
status: plan
summary: "Move Blaze's own sources to stable Rust and the standard crate ecosystem: why the custom allocators exist, which in-house crates give way to which crates, how #[blaze::..] attributes map, and the phases with their status."
date: 2026-12-20
---
# Blaze on standard Rust

Blaze builds with stock Cargo and rustc on a pinned nightly ([rust-build.md](../rust-build.md)).
This plan takes its own sources the rest of the way: to **stable** Rust, and to the standard
crate ecosystem where Blaze reimplemented it. The compiler core stays Blaze's own: parser/ZIR,
typeck, borrow checker, LIR and optimizer, encoders, linker, store, JIT. It is ported, not
replaced. The Zig compiler in `compiler/` is unaffected.

## Where it stands

| | |
|---|---|
| Workspace packages | 226, about 30 external crates |
| Rust lines | about 4.16M; 3.76M reachable from `blaze-cli` and `blaze-launcher` |
| Nightly gates | about 60 distinct; about 20 load-bearing |
| `#[blaze::..]` attributes | about 14.5k, about 90 kinds, inert under rustc |
| `Alloc<` mentions | 25.6k in 2,488 files; `LinearGuard` 7.7k; `blaze_own::` 23.5k |

## Why Blaze has its own allocators

`crates/blaze-mem` is a game-engine memory model ([memory.md](design/memory.md)): about 20
allocators chosen by how long data lives. Examples are a per-task bump `Frame` (about 2 ns per
allocation, freed in bulk), request and revision arenas, size-class `Kept` blocks with stable
addresses, and a program `Root`. The `alloc: Alloc<'_>` parameter on almost every function says
which region to use. Containers (`cap::Vec`) store no allocator, so every growth and free is
passed one.

What each goal buys, and what standard Rust does instead:

| Goal | Standard practice | Verdict |
|---|---|---|
| A fast warm edit loop (bump allocation, bulk reset) | arenas (`bumpalo`), as rustc's `'tcx` arenas do; `mimalloc` | keep the idea |
| Bounded memory in a long-lived daemon | a per-request `Bump` dropped at the end; a counting `#[global_allocator]` | keep the idea |
| Stable addresses, mmapped records | `memmap2` for the store | keep for the store |
| Out-of-memory as a value (about 22k `try_*`/`Refused` sites) | abort by default; `try_reserve` at input-size boundaries | mostly drop |
| An allocator on every call, allocator-less containers, brands | collections own their allocator (`Vec`, `bumpalo::collections::Vec<'bump, T>`) | drop |

The last row is the expensive part. Its safety comes from Blaze's compiler (`DropWith`
elaboration, linear checks, `using` inference). Under rustc it is manual memory management: the
`LinearGuard` wrappers, and frees into the wrong heap when an `alloc` resolves to an outer one.

## Phases

| Phase | What | Status |
|---|---|---|
| 0 | Outside checker: stock-rustc CI job; stale tests caught up with their APIs | done; three stale tests need their owners ([rust-build.md](../rust-build.md#check)) |
| 0.5 | Subsystem audit: what the CLI does not need, proposed for deletion | proposal: [standard-rust-audit.md](standard-rust-audit.md) |
| 1 | Cargo/rustc build path: syntax lowered by codemods; documented; rules updated | done |
| 1.5 | Retire the blaze edition (agreed order): port the twelve edition apps; turn the 87 edition fixtures into deletions or flagged regression tests; drop the implicit bstd and the edition's front-end paths; then phase 5 without the shelf constraint | apps ported (Cargo checks and tests them; [rust-build.md](../rust-build.md#check)) |
| 2 | Allocator model: measure allocations per warm edit and peak memory per request; pilot; write an ADR | decided: [allocator-model.md](design/allocator-model.md); pilot on `blaze-enc-x64` landed |
| 3 | Replace in-house crates with ecosystem crates, leaf-first (table below) | in progress: memchr, bitflags |
| 4 | `#[blaze::..]` attributes, case by case (table below); then drop `register_tool` | |
| 5 | Allocator migration per the ADR, by codemod: drop `alloc` parameters, `cap::Vec` → `Vec`, `LinearGuard`/`DropWith` → `Drop` | |
| 6 | Remaining nightly gates → stable (`portable_simd` → `core::arch`/`wide`, reflection → derives, `default_field_values` → `Default`, `#[thread_local]` → `thread_local!`, `core_float_math` → `libm`, …); switch the toolchain to stable | |
| 7 | Dead code, `private_interfaces`, clippy at the workspace levels | |

### Phase 3: crates

| In-house | Replacement |
|---|---|
| blaze-hash, blaze-swiss, blaze-hashcons | `hashbrown`, `foldhash`; `indexmap` for ordered maps (fixed seeds for anything that keys the store) |
| blaze-base64, blaze-hex, blaze-memchr, blaze-semver, blaze-url, blaze-bitflags, blaze-phf, blaze-leb128, blaze-text-size | `base64`, `hex`, `memchr`, `semver`, `url`, `bitflags`, `phf`, `leb128`, `text-size` |
| blaze-rng | `rand`/`rand_chacha` |
| blaze-unicode | `unicode-ident`, `unicode-width`, `unicode-segmentation` |
| blaze-spin, blaze-lock, blaze-queue | `parking_lot`, `crossbeam` |
| blaze-json, blaze-toml, blaze-cbor | `serde` + `serde_json`, `toml`, `ciborium` |
| blaze-tar, blaze-deflate, blaze-bzip2, blaze-zstd | `tar`, `flate2`, `bzip2`, `zstd` |
| blaze-regex, blaze-regex-dfa, blaze-glob | `regex`, `regex-automata`, `globset` |
| blaze-http, blaze-h1, blaze-h2, blaze-quic, blaze-tls | `hyper`/`h2`/`http`, `quinn`, `rustls` |
| blaze-sha1, blaze-sha256, blaze-blake3, blaze-ed25519, blaze-pqc | `sha1`, `sha2`, `blake3`, `ed25519-dalek`, `ml-kem`/`ml-dsa` |
| blaze-git, blaze-git-fetch | `gix` |
| blaze-dwarf, blaze-unwind (parsing), blaze-coff, blaze-native-object, blaze-ar | `gimli`, `object` |
| blaze-cli-spec, blaze-screen/vt, blaze-trace/meter, REPL line editing, blaze-mcp, blaze-sys | `clap`, `ratatui`/`crossterm`, `tracing`, `reedline`, `rmcp`, `rustix`/`libc` |

Each swap keeps the in-house tests that still apply as differential tests, because edge cases
differ.

Two rules decide a swap:

- **Blaze must compile the replacement.** Most of these crates sit beneath bstd, so the toolchain
  shelf carries the replacement and Blaze's own front end builds it for every bstd user. The
  shelf takes registry crates (`toolchain_cut` with `"fetch": true`); Blaze's front end does not
  yet take every crate.
- **The replacement must cover what Blaze uses.** Where the in-house crate adds a panic-free or
  const-evaluable form that its callers rely on, the swap waits for a reason to change them.

`blaze check` with a Cargo-built blaze, one crate at a time:

| Crate | Blaze checks it | Swap |
|---|---|---|
| `memchr` 2 | yes | done: `bstd::search` and callers; `blaze-memchr` keeps only the lexer scanners (newlines, JSON), which `memchr` lacks. `memchr` is about 2× faster on 64 KiB |
| `bitflags` 2 | yes | done: `bstd::bitflags`; `blaze-bitflags` deleted |
| `hex` 0.4 | yes | kept: callers use const decoding (`decode_array` in consts), the `Hex` `Display` wrapper (243 uses) and fixed-array encoding |
| `text-size` 1 | yes | kept: 23 callers use the panic-free `checked_new`, `checked_at`, `checked_slice` |
| `semver` 1 | yes | after phase 5: `Version<A>` is allocator-parameterised and stored in fetch and manifest records |
| `base64` 0.22, `leb128` 0.2, `phf` 0.13, `globset` 0.4, `unicode-ident` 1, `unicode-width` 0.2 | yes | next |
| `sha2` 0.10 / 0.11, `sha1` 0.11 | no: `generic-array`'s build script hits a `const impl Index for [T; N]` inference gap; 0.11 fails name resolution (`call_outside`) | waits for the front end |
| `url` 2 | no: `icu_normalizer`, `idna_adapter` fail name resolution | waits for the front end |
| `rand_chacha` 0.9 | no: `ppv-lite86` fails name resolution | waits for the front end |

The failures are Blaze front-end gaps on real crates.io code. They are worth fixing for their
own sake, since Blaze is meant to compile any crate.

### Phase 4: attributes

| Kind | Examples | Standard form |
|---|---|---|
| Effect marks | `noalloc`, `nopanic`, `nonblocking`, `pure`, `sans_io`, `cost` | delete; clippy `unwrap_used`/`panic`/`disallowed_methods` where the rule matters; `assert_no_alloc` in tests |
| Ownership | `consumes`, `linear`, `drop_with`, `immovable` | go away with Phase 5: `Drop`, `#[must_use]`, `PhantomPinned` |
| Code generation | `args`, `reflect`, `records`, `pod`, `zeroable`, `soa`, `test` | derives: `clap`, `serde`, `bytemuck`, `soa_derive` or a small proc macro; `#[test]` |
| Verification | `proof`, `theorem`, `verified_by`, `holds`, `trust` | `kani` proofs, `proptest` laws, `debug_assert!` |
| Secrets | `secret` | `zeroize`, `secrecy` |
| Lint levels | `allow/deny/expect(blaze::..)` | delete, or map to `[workspace.lints.clippy]` |
