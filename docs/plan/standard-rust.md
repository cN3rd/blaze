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
| 2 | Allocator model: measure allocations per warm edit and peak memory per request; pilot std + `mimalloc` against context-held `bumpalo` arenas on a leaf crate and a hot core slice; write an ADR | next |
| 3 | Replace in-house crates with ecosystem crates, leaf-first (table below) | |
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

### Phase 4: attributes

| Kind | Examples | Standard form |
|---|---|---|
| Effect marks | `noalloc`, `nopanic`, `nonblocking`, `pure`, `sans_io`, `cost` | delete; clippy `unwrap_used`/`panic`/`disallowed_methods` where the rule matters; `assert_no_alloc` in tests |
| Ownership | `consumes`, `linear`, `drop_with`, `immovable` | go away with Phase 5: `Drop`, `#[must_use]`, `PhantomPinned` |
| Code generation | `args`, `reflect`, `records`, `pod`, `zeroable`, `soa`, `test` | derives: `clap`, `serde`, `bytemuck`, `soa_derive` or a small proc macro; `#[test]` |
| Verification | `proof`, `theorem`, `verified_by`, `holds`, `trust` | `kani` proofs, `proptest` laws, `debug_assert!` |
| Secrets | `secret` | `zeroize`, `secrecy` |
| Lint levels | `allow/deny/expect(blaze::..)` | delete, or map to `[workspace.lints.clippy]` |
