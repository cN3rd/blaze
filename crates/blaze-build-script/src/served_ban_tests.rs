#[test]
fn dependency_mounts_cannot_alias_the_served_root() {
    use crate::dep_paths::{DepPathError, Producer, Sight, plan_seen};
    use crate::env::DepMetadata;
    use blaze_expand::seen::SeenRoot;

    let alloc = blaze_own::testing::heap().alloc();
    for (links, out_dir, value) in [
        ("../other", "/target/out", "/package/include"),
        ("sys", "/", "/unrelated/include"),
        ("sys", "", "/unrelated/include"),
        ("sys", "/target/../out", "/target/../out/include"),
        ("sys", "/target/out", r"/package/..\other"),
    ] {
        let producers = [Producer { links, seen: SeenRoot::Package, out_dir }];
        let deps = [DepMetadata { links, key: "include", value }];
        for sight in [Sight::Wasm, Sight::Native { root: "/deps" }] {
            assert!(matches!(plan_seen(sight, &producers, &deps, alloc), Err(DepPathError::Outside { .. })));
        }
    }
}
