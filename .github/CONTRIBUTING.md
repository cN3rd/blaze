# Contributing

The long version, with the rules for code and how to change the vendored rust-analyzer, is
[docs/contributing.md](../docs/contributing.md). The short version:

## Build

```
git clone https://github.com/indexable-inc/blaze
cd blaze
cargo +nightly build --release -p blaze-cli -p blaze-launcher
```

The repository maintenance commands are in the workspace `xtask` package;
run `cargo +nightly xtask --help` for the retained subcommands.

## Test

```
cargo +nightly test -p xtask
cargo +nightly xtask layouts
cargo +nightly xtask toolchain_pins
```

CI (`.github/workflows/rustc.yaml`) builds with stock Cargo and checks every workspace target.

The real gate is real crates' own test suites passing under blaze, and tests that state their
expected result: see [docs/harness.md](../docs/harness.md). Run what fits your change and say in the pull request
what you ran and on which platform.

## Changes

- Add a reduced case that fails before your change and passes after.
- Credit anyone whose idea, diagnosis or patch the change carries with a `Co-authored-by:`
  trailer: [docs/contributing.md](../docs/contributing.md#credit).
- Contributions are accepted under MIT OR Apache-2.0, the project's licence.

Security problems go through [SECURITY.md](SECURITY.md), not public issues.
