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
| 0 | Outside checker: stock-rustc CI job; stale tests caught up with their APIs | done; three stale tests need their owners ([rust-build.md](../rust-build.md)) |
| 0.5 | Subsystem audit: what the CLI does not need, proposed for deletion | proposal: [standard-rust-audit.md](standard-rust-audit.md) |
| 1 | Cargo/rustc build path: syntax lowered by codemods; documented; rules updated | done |
| 1.5 | Retire the blaze edition: port the twelve edition apps; convert the edition fixtures; refuse `blaze-*` manifests; delete `BlazeEdition`, its policies, checks and lints (22 rules) and the tests of them; drop the implicit bstd and bstd from the toolchain shelf (96 packs, 23 MiB → 30 packs, 8.8 MiB) | done, except the parser's blaze syntax extensions (`Extensions`, `using`/`with`, effects, …), which go next |
| 2 | Allocator model: measure allocations per warm edit and peak memory per request; pilot; write an ADR | decided: [allocator-model.md](design/allocator-model.md); pilot on `blaze-enc-x64` landed |
| 3 | Replace in-house crates with ecosystem crates, leaf-first (table below) | in progress: URL and regex parsers bridged; other batteries remain |
| 4 | `#[blaze::..]` attributes, case by case (table below); then drop `register_tool` | |
| 5 | Allocator migration per the ADR, by codemod: drop `alloc` parameters, `cap::Vec` → `Vec`, `LinearGuard`/`DropWith` → `Drop` | |
| 6 | Remaining nightly gates → stable (`portable_simd` → `core::arch`/`wide`, reflection → derives, `default_field_values` → `Default`, `#[thread_local]` → `thread_local!`, `core_float_math` → `libm`, …); switch the toolchain to stable | |
| 7 | Dead code, `private_interfaces`, clippy at the workspace levels | |

### Phase 3: crates

| In-house | Replacement |
|---|---|
| blaze-hash (replaced); blaze-swiss, blaze-hashcons (pending) | `hashbrown`, `foldhash`, `indexmap`, `papaya` for concurrent maps; fixed seeds for anything that keys the store |
| blaze-base64, blaze-hex, blaze-url, blaze-bitflags, blaze-phf, blaze-leb128 | `base64`, `hex`, `url`, `bitflags`, `phf`, `leb128` |
| blaze-rng | `rand_xoshiro::SplitMix64` and `rand`; preserved seeded sampling in `blaze_int::splitmix` |
| blaze-unicode | `unicode-ident`, `unicode-width`, `unicode-segmentation` |
| blaze-spin, blaze-lock | `parking_lot`, `spin` |
| blaze-queue | `crossbeam-queue` (`ArrayQueue` and `SegQueue`; swapped) |
| JSON, TOML and deterministic CBOR | `serde` + `serde_json`, `toml` + `toml_edit`, `minicbor` with a canonical check at persisted boundaries |
| blaze-tar, blaze-deflate, blaze-zstd | `tar`, `flate2`, `zstd` |
| blaze-regex-dfa, blaze-glob | `regex-syntax` + `regex` (DFA's HIR and capture extraction), `globset` |
| blaze-http, blaze-h1, blaze-h2, blaze-quic, blaze-tls | `hyper`/`h2`/`http`, `quinn`, `rustls` |
| blaze-blake3, blaze-ed25519, blaze-pqc | `blake3`, `ed25519-dalek`, `ml-kem`/`ml-dsa` |
| blaze-git, blaze-git-fetch | `gix` |
| blaze-native-object (linker-specific relocation mapping) | `object` |
| blaze-cli-spec, blaze-trace, REPL line editing, blaze-mcp, blaze-sys | `clap`, `tracing`, `reedline`, `rmcp`, `rustix`/`libc` |

`blaze-meter`'s measured counters remain in `blaze_mem::meter` because `--stats` and
telemetry read them programmatically. Event-only spans use `tracing`.

Each swap keeps the in-house tests that still apply as differential tests, because edge cases
differ.
`blaze-ar` has moved to `object::read::archive` in `blaze-native`, with thin archives,
malformed member boundaries and names rejected before native symbol resolution.
`blaze-coff` was an uncalled re-export; it has been deleted. Windows PE export code
uses its own image writer and does not consume COFF objects or import archives.
`blaze-dwarf` now decodes line rows with `gimli::read`; it retains its strict
input validation, address-range index, and the final-placement line writer,
whose byte-level layout is consumed by the in-house executable exporter.
`blaze-native-object` uses `object::read` for ELF and Mach-O format, architecture,
and relocatable-kind validation after the native reader's precise error checks.
The native linker still needs its index-preserving model of relocations, COMDAT,
TLS and compact-unwind rows; these format-specific mappings remain local.
`blaze-unwind` reads standard CIE/FDE initial addresses with `gimli::read`.
Its existing reader retains `zRN`/`zPLR` and other native augmentation forms
that gimli does not cover. Mach-O `__unwind_info` and ELF `.eh_frame_hdr`
index writers remain in-house: neither is emitted by `gimli::write`, and both
are inserted into already placed image sections by the native linker.
`blaze-screen` is replaced by `indicatif` for interactive progress and `crossterm` for terminal
color/size. The status event vocabulary lives in `blaze-cli-core::status`; the full-screen
dashboard, split-pane PTY, test TUI, theme and live-slot monitor were removed. Piped status is
plain text and JSON/agent views do not create a progress renderer.
`blaze-text-size`, `blaze-sha1`, `blaze-sha256`, `blaze-bzip2`, `blaze-semver`, and `blaze-memchr` have moved to `text-size`, `sha1`, `sha2`, `bzip2`, `semver`, and `memchr` (with lexer-specific scanners now in `blaze-lex`).
`blaze-url` uses `url` behind `blaze-core::url`'s strict validation and raw-target
bridge; `blaze-regex-dfa` consumes `regex-syntax` HIR with ASCII shorthand classes.
Two differences still prevent byte-preserving swaps: `blaze-base64` permits control-byte alphabets used by the JSON writer (`blaze-json` tests);
`blaze-zstd` emits different frame bytes from libzstd, which are included in the
`BLZFPK05` record trailer hash (`blaze-zstd` differential test, `blaze-pack/src/pack.rs`).

Two rules decide a swap:

- **Blaze must compile the replacement** only for Blaze to build itself, which is now a test,
  not a constraint: the shelf no longer carries bstd, so no user program builds the crates
  beneath it.
- **The replacement must cover what Blaze uses.** Where the in-house crate adds a panic-free or
  const-evaluable form that its callers rely on, the swap waits for a reason to change them.

`blaze check` with a Cargo-built blaze, one crate at a time:

| Crate | Blaze checks it | Swap |
|---|---|---|
| `memchr` 2 | yes | done: `bstd::search` and callers; lexer-specific structural scanners live in `blaze-lex`. `memchr` is about 2× faster on 64 KiB |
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
