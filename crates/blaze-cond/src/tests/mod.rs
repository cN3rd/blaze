mod space;

use crate::portable::{export, import};
use crate::{Atom, Bdd, Cond, Limits, SpaceBuilder, Var};
use alloc::{string::String, vec::Vec};

#[test]
fn portable_round_trip_and_canonical_complements() {
    let mut builder = SpaceBuilder::new();
    builder.switch(Atom::flag("a")).unwrap();
    builder.switch(Atom::flag("b")).unwrap();
    let space = builder.build().unwrap();
    let mut bdd = Bdd::new(space.len(), Limits::SHIPPED).unwrap();
    let a = bdd.var(Var::new(0)).unwrap();
    let b = bdd.var(Var::new(1)).unwrap();
    let both = bdd.and(a, b.not()).unwrap();
    let mut bytes = Vec::new();
    export(&mut bdd, &space, both, &mut bytes).unwrap();
    assert_eq!(import(&mut bdd, &space, &bytes), Ok(both));
    let mut other = Bdd::new(space.len(), Limits::SHIPPED).unwrap();
    let decoded = import(&mut other, &space, &bytes).unwrap();
    assert!(other.eval(decoded, |v| v.index() == 0));
    assert!(!other.eval(decoded, |_| true));
    assert_eq!(other.and(decoded, decoded.not()), Ok(Cond::FALSE));
}

#[test]
fn decoded_cfg_literals_lower_and_report_absence() {
    let mut builder = SpaceBuilder::new();
    builder.switch(Atom::pair("x", "a")).unwrap();
    let space = builder.build().unwrap();
    let expr = crate::cfg::parse_cfg(r#"all(x="\x61", not(y="\x62"))"#).unwrap();
    let mut bdd = Bdd::new(space.len(), Limits::SHIPPED).unwrap();
    let mut absent = Vec::new();
    let cond = crate::cfg::lower(&expr, &space, "p", &mut bdd, &mut absent).unwrap();
    assert_eq!(cond, bdd.var(Var::new(0)).unwrap());
    assert_eq!(absent, [crate::VarKey::of(b"cfg:y=\"b\"")]);
    let mut printed = String::new();
    crate::isop::write_atom(&space, Var::new(0), "p", &mut printed).unwrap();
    assert_eq!(printed, "x = \"a\"");
}

#[test]
fn operations_match_truth_tables_and_node_cap() {
    let mut bdd = Bdd::new(3, Limits { nodes: 1024, cache_bits: 2 }).unwrap();
    let vars: Vec<_> = (0..3).map(|i| bdd.var(Var::new(i)).unwrap()).collect();
    for x in 0..8 {
        for y in 0..8 {
            let make = |bdd: &mut Bdd, mask| {
                let mut result = Cond::FALSE;
                for (i, &var) in vars.iter().enumerate() {
                    if mask & (1 << i) != 0 {
                        result = bdd.or(result, var).unwrap();
                    }
                }
                result
            };
            let a = make(&mut bdd, x);
            let b = make(&mut bdd, y);
            let joined = bdd.and(a, b).unwrap();
            let either = bdd.or(a, b).unwrap();
            for assignment in 0..8 {
                let eval = |c| bdd.eval(c, |v| assignment & (1 << v.index()) != 0);
                assert_eq!(eval(joined), eval(a) && eval(b));
                assert_eq!(eval(either), eval(a) || eval(b));
            }
        }
    }
    let mut capped = Bdd::new(1, Limits::SMALLEST).unwrap();
    assert_eq!(capped.var(Var::new(0)), Err(crate::CondError::NodeCap { cap: 1 }));
}

#[test]
fn malformed_portable_rows_keep_distinct_errors() {
    let mut builder = SpaceBuilder::new();
    builder.switch(Atom::flag("a")).unwrap();
    let space = builder.build().unwrap();
    let mut bdd = Bdd::new(1, Limits::SHIPPED).unwrap();
    assert_eq!(import(&mut bdd, &space, &[0]), Err(crate::ImportError::Length { len: 1 }));
    let var = bdd.var(Var::new(0)).unwrap();
    let mut bytes = Vec::new();
    export(&mut bdd, &space, var, &mut bytes).unwrap();
    bytes[8..16].copy_from_slice(&crate::VarKey::of(b"cfg:unknown").0.to_le_bytes());
    assert!(matches!(
        import(&mut bdd, &space, &bytes),
        Err(crate::ImportError::UnknownVariable { row: 1, .. })
    ));
}
