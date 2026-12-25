---
status: plan
summary: "Phase 0.5 of the standard-Rust plan: which workspace packages the product binaries reach, and a keep/move/delete proposal for the rest. A proposal for review; nothing is deleted by it."
date: 2026-12-20
---
# Standard-Rust audit: what the CLI needs

Phase 0.5 of [standard-rust.md](standard-rust.md). It asks which packages the product
binaries need, so later phases do not port code that should go.

**This is a proposal.** Nothing below is deleted or moved until its owners agree.

## Method

The packages reachable from `blaze-cli` and `blaze-launcher` through normal (not dev or build)
dependencies, from `cargo metadata`. "Rust lines" counts every `.rs` line under the package,
tests included.

| | Packages | Rust lines |
|---|---|---|
| Reachable from `blaze-cli`/`blaze-launcher` | 180 | about 3.76M |
| Not reachable | 46 | about 0.41M |

Pruning alone shrinks the migration by about a tenth: the compiler is the bulk. The larger
lever is inside the reachable set, below.

## Reached only through bstd's batteries or a side feature

These sit inside the CLI's graph only through bstd's batteries or a side feature, judging by their
paths; confirm each before gating it:

| Package | Lines | Path from `blaze-cli` | Proposal |
|---|---|---|---|
| `blaze-ecs` | 23k | `blaze-cli → blaze-std → blaze-ecs` | make bstd's ECS battery an optional feature |
| `blaze-algebra`, `blaze-math`, `blaze-units` | 9k, 4k, 1k | `blaze-cli → blaze-std → …` | optional bstd features |
| `blaze-pqc` | 18k | `blaze-cli → blaze-remote → blaze-pqc` | replace with `ml-kem`/`ml-dsa` (Phase 3), or a remote-cache feature |
| `blaze-parquet`, `blaze-columns` | 8k, 8k | `blaze-cli → blaze-causal → …` | feature-gate the causal profiler's export |

## Not reached by the product binaries

### Product subcommands (keep; Git-style split)

| Package | Rust lines | Used by |
|---|---|---|
| `blaze-mux` | 409 | — |
| `blaze-repl` | 16,943 | `blaze-mcp`, `blaze-tool-repl` |
| `blaze-mcp` | 2,085 | `blaze-tool-mcp`, `blaze-tool-repl` |
| `blaze-replay` | 4,080 | `blaze-tool-replay` |
| `blaze-new` | 1,737 | — |
| `blaze-tool-repl` | 4,288 | `blaze-tool-mcp` |
| `blaze-tool-mcp` | 599 | — |
| `blaze-tool-replay` | 330 | — |
| `blaze-tool-shell` | 2,298 | — |
| `blaze-tool-query` | 1,973 | — |
| `blaze-tool-size` | 1,957 | — |
| `blaze-tool-env` | 1,438 | — |
| `blaze-tool-top` | 1,009 | — |
| `blaze-tool-prof` | 954 | — |
| `blaze-tool-inspect` | 829 | — |
| `blaze-tool-codemod` | 749 | — |
| `blaze-tool-deploy` | 4,174 | — |
| `blaze-codemod` | 4,554 | `blaze-tool-codemod` |

50,406 lines.

### Repository tooling (keep; not product)

| Package | Rust lines | Used by |
|---|---|---|
| `scripts` | 98,542 | — |
| `scripts-release` | 4,366 | — |
| `blaze-script` | 8,516 | `scripts`, `scripts-release` |
| `blaze-bench` | 3,950 | — |
| `blaze-audit` | 5,227 | — |
| `test-utils` | 1,638 | `parser`, `rustc_lexer` |
| `blaze-text-size` | 568 | `test-utils` |

122,807 lines.

### Verification stack (keep if `blaze prove` stays in the product; else split out)

| Package | Rust lines | Used by |
|---|---|---|
| `blaze-verify` | 20,908 | `blaze-tool-prove` |
| `blaze-tool-prove` | 14,173 | — |
| `blaze-kernel` | 8,267 | — |
| `blaze-qtt` | 7,331 | `blaze-kernel` |
| `blaze-frost` | 3,730 | — |
| `blaze-ifc` | 4,444 | — |
| `blaze-security` | 7,681 | — |
| `blaze-state` | 14,178 | — |

80,712 lines.

### Stage-1 bootstrap compiler (confirm, then delete)

| Package | Rust lines | Used by |
|---|---|---|
| `blaze-bootstrap` | 33,011 | — |

33,011 lines.

### Standalone subsystems with no user in the CLI (propose moving out of the workspace)

| Package | Rust lines | Used by |
|---|---|---|
| `blaze-gpu-emit` | 45,974 | `blaze-tts` |
| `blaze-tts` | 6,182 | — |
| `blaze-silicon` | 14,951 | — |
| `blaze-hw-probe` | 2,631 | `blaze-gpu-emit`, `blaze-silicon` |
| `blaze-db` | 11,975 | — |
| `blaze-sql` | 11,634 | `blaze-db` |
| `blaze-ecs-explorer` | 7,072 | — |
| `blaze-js` | 6,547 | — |
| `blaze-p2p` | 6,500 | — |
| `blaze-site-gen` | 5,171 | — |
| `blaze-site-wasm` | 1,279 | — |

119,916 lines.

### Other

| Package | Rust lines | Used by |
|---|---|---|
| `target-features` | 0 | `blaze-scope` |

## Proposed order

1. Confirm `blaze-bootstrap` is unused now that `compiler/` replaced `mblaze`, then delete it.
2. Move the standalone subsystems to their own workspace, or delete those with no owner.
3. Make bstd's batteries (`ecs`, `algebra`, `math`, `units`) optional features the CLI does not
   enable.
4. Port what is left (Phases 2–7).
