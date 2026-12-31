---
name: memory-and-data
description: "Allocation, parsing, persistence and cache design in the Rust implementation."
---

# Memory and data

Prefer standard library and crates.io containers and codecs. Bound counts, lengths and recursion for untrusted wire data; use checked arithmetic and validate records before trusting them. Persist content keys with stable hashing and deterministic serialization/ordering, never `RandomState`. Durable writes should be atomic across crashes; test replacement and recovery for changes to store publication. Keep ownership and lifetime decisions local to the data that needs them.
