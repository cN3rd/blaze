# Using Blaze

Blaze is an incremental compiler/build tool for ordinary Rust Cargo packages. For a project with `Cargo.toml` and `Cargo.lock`:

```sh
blaze check
blaze build
blaze run
blaze test
```

`check` checks sources, `build` builds, `run` executes, and `test` runs tests. See `blaze --help` for the options supported by your build. Blaze does **not** generate Cargo.lock yet; in a new project run `cargo generate-lockfile` first. Git dependencies are fetched with the `git` CLI; HTTP uses `ureq`.

Blaze's own sources build with Cargo and a pinned development nightly. It uses the nightly rust-src plus a repository overlay for its toolchain cut, not a vendored standard library. See [toolchain](toolchain.md) and [building from source](rust-build.md). The retired `blaze-2026.11` edition and its custom syntax are not supported. Rust compatibility and tests are still being improved; report small, reproducible failures in the [issue tracker](https://github.com/indexable-inc/blaze/issues).
