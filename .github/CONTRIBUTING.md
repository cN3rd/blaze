# Contributing

Blaze is written in standard Rust 2024 with nightly features. Use an installed `nightly` and Cargo. CI pins `nightly-2026-12-18`; substitute that dated toolchain in the commands below to match CI exactly:

```sh
cargo +nightly check --workspace --all-targets
cargo +nightly test --workspace --lib --bins
(cd apps && cargo +nightly test --workspace)
cargo +nightly xtask layouts
cargo +nightly xtask domains
cargo +nightly xtask lint_table
cargo +nightly xtask toolchain_pins
```

For the built-rlib `cargo +nightly xtask sys_imports` invocation, see
[development scripts](../docs/rust-build.md).

Some tests still fail; describe exact failures rather than claiming a clean suite. For a CLI change, build the CLI and launcher and smoke a hello crate as in [building from source](../docs/rust-build.md). The active CI is [rustc.yaml](workflows/rustc.yaml).

Make narrow, root-cause changes with a focused regression when behavior changes. Prefer established crates over private reimplementations. Explain what you changed, why, what you ran, and what could not be verified in your pull request. See [contributor guide](../docs/contributing.md) and [security reporting](SECURITY.md). Contributions are MIT OR Apache-2.0. Credit other people's work with `Co-authored-by:` trailers.
