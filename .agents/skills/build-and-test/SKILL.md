---
name: build-and-test
description: "Building, checking, testing and smoke-testing Blaze with Cargo and the pinned nightly."
---

# Build and test

Blaze's sources are standard Rust 2024 with remaining nightly features. CI uses `nightly-2026-12-18` at this revision; check `.github/workflows/rustc.yaml` for the active pin. Run small targeted checks first, then:

```sh
cargo +nightly check --workspace --all-targets
cargo +nightly test --workspace --lib --bins
(cd apps && cargo +nightly test --workspace)
```

Some tests remain failing; distinguish checks from test results and report the exact failure. The `apps/` workspace contains `blaze-ctx`, `intern`, `syntax`, `syntax-tree`. For CLI work build `cargo +nightly build --release -p blaze-cli -p blaze-launcher`; smoke with both binaries together, a fresh HOME and a hello crate with `[workspace]` in Cargo.toml. Use `cargo generate-lockfile` for new crates: Blaze cannot create Cargo.lock. See `docs/rust-build.md`. Never describe planned `cargo xtask` commands as available until the migration lands.
