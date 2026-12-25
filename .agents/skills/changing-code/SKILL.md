---
name: changing-code
description: "Changing or refactoring the Blaze compiler and its Rust crates; load before code changes."
---

# Change code

Use standard Rust and established crates.io libraries; avoid in-house rewrites when a maintained crate fits. Blaze's old custom edition, language semantics and `bstd`-as-std are retired; existing inert attributes are not proofs. Remove dead paths rather than adding compatibility wrappers. Change a shared contract together with its live callers, add focused behavioral regressions, and prefer a root-cause fix over a local fallback. Preserve error context and use explicit limits for untrusted inputs.

Keep deterministic results independent of machine, process, iteration order and incidental timing. Use sans-IO cores where useful, with IO at explicit boundaries. Validate actual behavior with Cargo and, for user-facing paths, a CLI smoke. See `docs/contributing.md`.
