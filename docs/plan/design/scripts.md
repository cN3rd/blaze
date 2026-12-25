---
status: current
summary: "The repository's maintenance commands are subcommands of the Cargo workspace xtask."
date: 2026-12-25
---
# Repository maintenance: xtask

The root workspace includes `xtask/`. The `.cargo/config.toml` alias runs its one
binary: `cargo +nightly xtask <command> [arguments]`. No Blaze executable is needed
to build xtask. Commands that exercise Blaze (`smoke`, `corpus`, `perfladder`)
accept the executable path at run time.

The retained commands are `smoke`, `layouts`, `domains`, `sys_imports`, `changed`,
`toolchain_pins`, `clang_answers`, `lint_ratchet`, `lint_table`, `corpus`, and
`perfladder`. Each owns a module in `xtask/src/`; shared file/process helpers
live in `xtask/src/util/`. The existing positional JSON input remains available
for commands that used it. For example:

```sh
cargo +nightly xtask --help
cargo +nightly xtask layouts
cargo +nightly xtask toolchain_pins
cargo +nightly xtask changed '{"base":"origin/main","print":"args"}'
cargo +nightly xtask smoke '{"blaze":"target/release/blaze","work":"target/smoke-work"}'
cargo +nightly test -p xtask
```

`smoke` defaults to `target/release/blaze` and a fresh directory under `target/`;
its optional JSON input still selects the tree, projects, and verification mode.
`sys_imports` needs built target object files, compiler builtins, and `nm`: pass
them in its existing JSON input. The release-only commands in `scripts-release/`
remain separate.
