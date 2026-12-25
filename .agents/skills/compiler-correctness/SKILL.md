---
name: compiler-correctness
description: "Correctness checks for compiler front end, lowering, code generation, linker, and incremental caches."
---

# Compiler correctness

Trace a change from the real CLI entry point through the affected compiler phase. Preserve Rust semantics for the pinned nightly; use minimized source fixtures and targeted unit tests, then compare observable results with the project's own tests or rustc where appropriate. A passing compile does not validate execution. No Blaze-only proof language, `blaze prove`, or `check --verify` is available.

For incremental changes, derive keys from verified inputs and include every dependency that can affect a result. Never use `RandomState`, unordered iteration, addresses or timestamps for persistent identity. Incomplete walks cannot justify a cached negative answer. Keep errors distinguishable from cache misses; validate full CLI behavior after lower-level tests.
