# Toolchain sources

Blaze's toolchain cut uses the pinned upstream nightly's **unmodified rust-src**, including its vendored crates and Cargo configuration. [`toolchain/UPSTREAM`](../toolchain/UPSTREAM) records the upstream commit, nightly and tarball checksum (currently `nightly-2026-10-27`). [`toolchain/rust-src.sha256`](../toolchain/rust-src.sha256), [`toolchain/vendor.sha256`](../toolchain/vendor.sha256), and [`toolchain/executable-files.txt`](../toolchain/executable-files.txt) verify its file contents and modes. The cutter uses the pinned nightly's installed rustup rust-src, or fetches the pinned tarball. The cut shelf's expected digest is [`crates/blaze-toolchain/PINNED`](../crates/blaze-toolchain/PINNED); source selection and verification are implemented in [`source.rs`](../crates/blaze-toolchain/src/source.rs).

[`toolchain/bridge/`](../toolchain/bridge/) remains because the proc-macro bridge protocol embeds those pinned upstream files; it is verified against rust-src, not applied as an overlay.

This source pin is distinct from the nightly used **to build Blaze itself** with Cargo (`nightly-2026-12-18` in [CI](../.github/workflows/rustc.yaml) at this revision). Changing either pin requires updating its corresponding sources, checksums and consumers together. See [building with Cargo](rust-build.md).
