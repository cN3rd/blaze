---
name: testing
description: "Writing or updating Rust tests for Blaze compiler and build behavior."
---

# Testing

Start with the smallest failing case that exercises the changed behavior, including an end-to-end CLI path when a public command is involved. Test edge cases that would fail without the fix, not implementation constants. Use standard Rust tests; run focused `cargo +nightly test -p <package> ...` before workspace suites. The main workspace and `apps/` are separate Cargo workspaces. For storage/concurrency code include crash or interleaving cases. Quote actual exit status and known failures rather than masking them. See `docs/rust-build.md` for workspace commands.
