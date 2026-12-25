# Blaze

Blaze is an incremental Rust compiler and build tool. In a Cargo project with a lockfile, use `blaze check`, `blaze build`, `blaze run`, or `blaze test`. It is under active development; Rust compatibility and tests are not yet complete. Report reproducible issues in the [issue tracker](https://github.com/indexable-inc/blaze/issues).

## Build from source

The implementation uses standard Rust 2024 plus nightly features. Install a Rust nightly named `nightly` (CI currently uses `nightly-2026-12-18`; substitute `+nightly-2026-12-18` to match CI exactly), then run:

```sh
cargo +nightly check --workspace --all-targets
cargo +nightly build --release -p blaze-cli -p blaze-launcher
```

Keep the two release binaries together. To use Blaze on a fresh Cargo project, generate its lockfile with `cargo generate-lockfile` first; Blaze does not create it yet. For tests and a fresh-home hello-world smoke, see [building with Cargo](docs/rust-build.md). See [usage](docs/usage.md), [toolchain details](docs/toolchain.md), and [contributing](.github/CONTRIBUTING.md).

Blaze's own sources build with Cargo, not with a Blaze bootstrap or Zig. The old Blaze-only language edition and extra applications are retired; `docs/plan/` preserves historical designs, not current capabilities.

Licensed MIT OR Apache-2.0.
