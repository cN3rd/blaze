# Compiler map

The live implementation is standard Rust. Start at the [CLI crate](../../../crates/blaze-cli/src/main.rs) and trace calls into `blaze-ladder`, `blaze-world`, and `blaze-build` for compilation/build orchestration, or `blaze-cas` for stored results. Confirm exact dependencies in Cargo manifests; this is a navigation hint, not an architecture contract. The custom Blaze edition and language/proof features in old designs are retired. See [current guidance](../../../AGENTS.md).
