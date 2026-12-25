use crate::cap::{FixedState, Map, Set};

#[test]
fn bstd_cap_map_and_set_reexports() {
    let mut map: Map<u32, u32, FixedState> = Map::with_hasher(FixedState::with_seed(0));
    assert!(map.try_insert(1, 10).is_ok());
    assert!(map.try_insert(2, 20).is_ok());
    assert_eq!(map.get(&1), Some(&10));
    assert_eq!(map.get(&2), Some(&20));

    let mut set: Set<u32, FixedState> = Set::with_hasher(FixedState::with_seed(0));
    assert!(set.insert(42));
    assert!(set.contains(&42));
}
