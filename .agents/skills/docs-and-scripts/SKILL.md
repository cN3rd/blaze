---
name: docs-and-scripts
description: "Updating documentation and development scripts as the Cargo xtask migration proceeds."
---

# Docs and scripts

Check live code, manifests and CI before writing a command or capability claim. Label future interfaces explicitly: `cargo xtask` is being migrated and may not exist in this checkout. Keep user and contributor guides concise; historical designs belong under `docs/plan/` and must be labeled as such. Prefer standard Rust and Cargo for scripts; use established dependencies rather than custom replacements. Verify internal links and paths after deleting obsolete docs. If a documented command cannot be run, state why and do not present it as verified.
