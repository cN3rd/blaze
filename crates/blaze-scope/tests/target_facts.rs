//! blaze-scope's `aarch64-apple-darwin` target facts are the pinned toolchain's, so the code a
//! crate's `cfg` picks is the code its authors built and tested.
//!
//! The rule, from the Rust Reference (conditional-compilation.html, "`target_feature`"):
//! "Key-value option set for each platform feature available for the current compilation
//! target." The target's CPU is `apple-m1` (the pinned rustc's target spec for
//! `aarch64-apple-darwin`, `"cpu": "apple-m1"`). The pinned answers record that CPU under
//! its LLVM alias `apple-a14`, with the features from `rustc --print cfg -C target-cpu=apple-a14`.
//!
//! `target_has_reliable_f128` and `target_has_reliable_f128_math` are the library's own cfgs
//! (library/core/Cargo.toml: "Internal features aren't marked known config by default, we use
//! these to gate tests." then `'cfg(target_has_reliable_f128)'`,
//! `'cfg(target_has_reliable_f128_math)'`). The pinned rustc's `--print cfg` for
//! `aarch64-apple-darwin` (rustc.json `nightly_cfg`) holds `target_has_reliable_f128` and
//! not `target_has_reliable_f128_math`: f128 is reliable there, its math functions are not.
//!
//! Expected line: `test blaze-scope: exit 0; 1 passed, 0 failed`.

use blaze_scope::task::{Cfg, Target};

/// The triple and CPU the facts are of.
const TRIPLE: &str = "aarch64-apple-darwin";
const CPU: &str = "apple-m1";

#[test]
fn aarch64_apple_darwin_features_match_table() {
    let target = Target::AARCH64_APPLE_DARWIN;
    let answers: serde_json::Value =
        serde_json::from_str(include_str!("../../../pins/answers/rustc.json"))
            .expect("pinned rustc answers");
    let pinned = &answers["targets"][TRIPLE];
    let cpu_index = pinned["cpus"]["apple-a14"].as_u64().expect("pinned Apple A14 CPU index");
    let table: Vec<_> = pinned["cpu_features"]
        [usize::try_from(cpu_index).expect("CPU index fits usize")]
    .as_array()
    .expect("pinned Apple A14 features")
    .iter()
    .map(|feature| feature.as_str().expect("feature name"))
    .collect();

    // The constant is written sorted, as the table is, so the two compare as slices.
    assert!(
        target.target_features.windows(2).all(|pair| pair[0] < pair[1]),
        "Target::AARCH64_APPLE_DARWIN.target_features is not sorted and unique: {:?}",
        target.target_features
    );
    assert_eq!(
        target.target_features, table,
        "Target::AARCH64_APPLE_DARWIN.target_features differs from pinned rustc for {TRIPLE} {CPU}"
    );
    for name in ["dit", "sb", "fp16", "sha3", "neon", "aes", "sha2", "crc", "lse"] {
        assert!(target.target_features.contains(&name), "`{name}` missing from {TRIPLE}");
    }
    assert!(
        !target.target_features.contains(&"fp-armv8"),
        "`fp-armv8` is no cfg target feature of {TRIPLE}"
    );
    assert!(target.reliable_f128, "{TRIPLE} has target_has_reliable_f128");
    assert!(!target.reliable_f128_math, "{TRIPLE} has no target_has_reliable_f128_math");

    // What the configuration sets: each feature as `target_feature = ".."`, and the f128 atom.
    let cfg = Cfg::of(&target, &[]);
    let atoms = cfg.atoms();
    for &name in &table {
        assert!(
            atoms.contains(&("target_feature", Some(name))),
            "cfg of {TRIPLE} lacks target_feature = \"{name}\""
        );
    }
    let feature_atoms =
        atoms.iter().filter(|(key, value)| *key == "target_feature" && value.is_some()).count();
    assert_eq!(feature_atoms, table.len(), "cfg of {TRIPLE} sets features beyond {CPU}'s");
    assert!(
        atoms.contains(&("target_has_reliable_f128", None)),
        "cfg of {TRIPLE} lacks target_has_reliable_f128"
    );
    assert!(
        !atoms.contains(&("target_has_reliable_f128_math", None)),
        "cfg of {TRIPLE} sets target_has_reliable_f128_math, which the pinned rustc does not"
    );
    assert!(
        atoms.contains(&("target_has_reliable_f16", None)),
        "cfg of {TRIPLE} lacks target_has_reliable_f16"
    );
}
