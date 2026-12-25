---
status: decided
summary: "ADR for the standard-Rust port: std collections on the global allocator by default, arenas only where a profile shows allocation cost, sinks and contexts that own their allocator instead of an alloc argument on every call, abort on OOM except at input-size boundaries. Measurements, the blaze-enc-x64 pilot, and the phase-5 codemods."
date: 2026-12-21
---
# Allocator model on standard Rust

Part of [standard-rust.md](../standard-rust.md), phase 2. It revisits [memory.md](memory.md) for
the Cargo/rustc build. It does not change what memory.md wants (a fast warm loop and bounded
daemon memory), only the mechanism.

## Decision

1. **Default: std collections on the global allocator.** `Vec`, `String` and `Box` own their
   allocation. Pick a fast global allocator (`mimalloc`) once, in the binaries.
2. **Arenas where a profile shows allocation cost.** A hot pass gets a `bumpalo::Bump` held by
   its context struct (`&'a Bump`, the way rustc holds `'tcx`), not passed to every call. A
   daemon request owns a `Bump` and drops it when the request ends.
3. **Sinks and contexts own their allocator.** Output-only code writes to a trait object or
   generic that carries its own storage (`blaze_code::ByteSink` is the model). Nothing takes an
   `alloc: Alloc<'_>` argument just to grow a buffer.
4. **Out-of-memory aborts**, as in std. `try_reserve` stays only where an input's size decides
   the allocation (archive entries, wire lengths, file reads), so a hostile size fails as a
   value.
5. **Keep the store's mmapped records** (`BZEX01` extents) as they are; they are I/O, not
   allocation.

What goes: the `alloc` parameter on every function, allocator-less `cap::Vec`, `LinearGuard`,
`DropWith`, `Covariant`/`Scratch` wrappers, and branded allocators. Their safety came from
Blaze's own compiler (`DropWith` elaboration, linear checks, `using` inference). Under rustc they
are manual memory management. During the port they caused frees into the wrong heap whenever an
`alloc` resolved to an outer one.

## Measurements

`blaze run --stats` on the hello crate, a debug Cargo build of `blaze-cli`:

| Run | Allocations | Heap bytes | Task-frame bytes |
|---|---|---|---|
| No-op | about 600 | about 6 MB | 0 |
| Warm run | 3,018 | 11 MB | 7.8 kB |
| Comment edit | 10,194 | 33 MB | 348 kB |
| Body edit | 13,494 | 34 MB | 408 kB |

- **Per-task bump frames carry about 1% of the bytes** of an edit. The general heap carries the
  rest already. The warm loop is not frame-allocation-bound today, so dropping the per-call
  `alloc` costs nothing measurable. Arenas stay a tool for passes a profile names.
- **OOM-as-value is mostly propagation.** Of 8,740 `try_*` call sites:

  | Handling | Sites |
  |---|---|
  | `?` | 5,957 |
  | Branch | 721 |
  | Panic | 61 |
  | Multi-line, unclassified | 1,997 |

  Only the branching sites need a look; the rest become plain calls.

## Pilot: blaze-enc-x64

The x86-64 encoder is a leaf with one dependent (`blaze-emit`). It is the shape most of Blaze
has: about 120 functions of the form `fn op(buf: &mut cap::Vec<u8>, ..., alloc: Alloc<'_>)`.

- A regex codemod turned them into `fn op(buf: &mut impl ByteSink, ...)`.
  `tools/rustify rustc-args` then dropped the surplus `alloc` arguments.
- `blaze-code` gained `impl ByteSink for Vec<u8>`. The tuple
  `(&mut cap::Vec<u8>, Alloc<'_>)` already was one, so unported callers keep working.
- Results:
  - `alloc` mentions in the crate went from 446 to 14, all in tests and docs.
  - The crate no longer depends on `blaze-own`.
  - Its tests build on a std `Vec<u8>` without `LinearGuard`.
  - `cargo test -p blaze-enc-x64`: 14 pass.
- In `blaze-emit`, 1,100 call sites were rewritten from rustc E0277/E0308 spans to pass
  `&mut (&mut code, alloc)`.
  - Closures over the buffer use a named `CapSink` tuple, because a closure cannot be generic
    over `ByteSink`.
  - `cargo test -p blaze-emit`: 521 pass, and the same 7 fail as before the change.

The pilot shows the boundary works and that adapters let callers move one crate at a time. It
also shows the remaining cost. The emitters' own buffers are still `cap::Vec`, because
`Emitted.code` is. The next step is a std `Vec<u8>` owner in `Emitted`; after it, the adapters
and `CapSink` disappear.

## Phase 5 codemods, in order

1. **Sinks.** For each leaf that only appends, switch `&mut cap::Vec<T>` parameters to a sink
   trait or `&mut Vec<T>`, then run `rustc-args` to drop surplus `alloc` arguments, as in the
   pilot.
2. **Owners.** Switch fields and locals from `cap::Vec`/`CapVec`/`Scratch` to `Vec` (and
   `String` likewise), leaf-first. Use rustc E0061/E0308 spans to drop `alloc` from
   `push`/`extend_from_slice`/`with_capacity` and to remove the adapters.
3. **Parameters.** Delete `alloc: Alloc<'_>` parameters that become unused, which
   `unused_variables` reports. Then run `rustc-args` on the callers, repeating to a fixpoint.
4. **Guards.** Rewrite `LinearGuard`/`guard()`/`scratch_vec`/`DropWith` wrappers to plain values,
   with `.0` projections removed.
5. **Fallibility.** Make `try_*` calls whose result is only propagated with `?` plain calls.
   Rewrite those that branch to `try_reserve` or delete them, by hand.
6. **Delete.** When a crate has no `Alloc` left, drop its `blaze-own`/`blaze-mem` dependency.
   When no crate depends on them, delete those crates and the allocator parts of `bstd`.

Every step ends with the crate's tests green against their earlier pass/fail set, and
`cargo check --workspace --all-targets` showing no new errors.
