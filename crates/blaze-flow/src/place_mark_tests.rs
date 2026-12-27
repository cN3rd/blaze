// Test code (lib.rs declares it under `cfg(test)`), said here so the file alone reads as such.
#![cfg(test)]
//! Place marks distinguish drop types from slice elements; repeated projections reuse their row.


use crate::must_ok;
use crate::flow::{FlowBuilder, PlaceMark, Proj, Span};

const S: Span = Span { lo: 0, hi: 0 };

#[test]
fn a_field_cannot_claim_the_shared_deref_exemption() {
    let mut b = FlowBuilder::new(2, 1);
    let root = b.local(1);
    b.project_in(root, Proj::Field(0), PlaceMark::SharedDeref);
    let bb = b.block();
    b.start(bb);
    b.ret(S);
    assert!(b.finish().is_err());
}

/// Prints `place_marks: ok` after the asserts.
#[test]
fn each_mark_is_its_own_fact() {
    let mut b = FlowBuilder::new(2, 1);
    let root = b.local(1);
    let elem = b.project(root, Proj::Index);
    assert_eq!(elem, b.project_in(root, Proj::Index, PlaceMark::SliceElement));
    let unmarked = b.project(root, Proj::Field(0));
    let field = b.project_in(root, Proj::Field(0), PlaceMark::DropField);
    assert_eq!(unmarked, field);
    let plain = b.project_in(root, Proj::Field(1), PlaceMark::None);
    let again = b.project_in(root, Proj::Index, PlaceMark::None);
    let old = b.project_marked(root, Proj::Field(2), true);
    let bb = b.block();
    b.start(bb);
    b.ret(S);
    let f = must_ok(b.finish(), "a well-formed flow");
    crate::loans::assert_tiers_equal_for_fixture(&f);
    let (e, d, p, o) = (f.place(elem), f.place(field), f.place(plain), f.place(old));
    assert!(e.of_slice && !e.of_drop_type, "{e:?}");
    // CONTROL: the `Drop` field mark is not the slice fact (before item 6 one bit meant both).
    assert!(d.of_drop_type && !d.of_slice, "{d:?}");
    assert!(!p.of_drop_type && !p.of_slice, "{p:?}");
    assert!(o.of_drop_type && !o.of_slice, "`project_marked(.., true)` is `DropField`: {o:?}");
    assert_eq!(again, elem, "interned: the first row, its mark kept");
    std::println!("place_marks: ok");
}
