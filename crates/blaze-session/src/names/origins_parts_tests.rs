//! The store load hands an expansion's origins as the TWO parts they are stored in (front_load.rs
//! `StoreLoad::expansion`'s `LoadedExpansion::origins`, lane M14): the crate directory's call part and the expansion
//! record's column, read where they lie, never joined into a new block.
//!
//! The call part borrows the directory and both parts decode to the solve's joined origins.

use blaze_ladder::front2::source::Load;
use blaze_scope::expansion_origins::OriginsView;
use blaze_scope::resolve::ScopeStorage;

use super::tests::{Files, kept, payloads, scope_name, solved};
use super::{StoreLoad, StoreLoadStorage, crate_records};

#[test]
fn a_store_loads_origins_are_two_parts_and_no_copy() {
    let scope_storage = ScopeStorage::default();
    let names = solved(&scope_storage);
    let payloads = payloads(&names);
    let snapshot = kept(&names, true);
    let mut read = Vec::with_capacity(names.crates().len());
    for (c, payload) in names.crates().iter().zip(payloads.iter()) {
        let records = match crate_records(scope_name(c.key), payload, c.key, &scope_storage) {
            Ok(records) => records,
            Err(e) => panic!("crate '{}': {e}", c.name),
        };
        read.push(records);
    }
    let packages = vec!["/"; read.len()];
    let load_storage = StoreLoadStorage::default();
    let load =
        StoreLoad::from_parts(&read, &packages, &Files, Some(&snapshot), None, None, &load_storage);
    let mut calls = 0usize;
    let mut with_column = 0usize;
    // Twice, as the ladder asks again at each mark it reads (front2 source.rs `text_marks`).
    for round in 0..2 {
        for (krate, c) in names.crates().iter().enumerate() {
            for (call, expansion) in c.expansions.iter() {
                let Some(made) = expansion.made else { continue };
                // One read serves the text and its origins (F4).
                let expansion = load.expansion(krate, *call).unwrap_or_else(|| {
                    panic!("crate '{}' call {call:?}: no expansion served", c.name)
                });
                assert_eq!(
                    expansion.text, made.text,
                    "crate '{}' call {call:?}: its text over the store",
                    c.name
                );
                let (call_part, column) = expansion.origins.unwrap_or_else(|| {
                    panic!("crate '{}' call {call:?}: no origins served", c.name)
                });
                let entry = read[krate]
                    .expansions
                    .entry(*call)
                    .expect("verified directory")
                    .expect("expansion entry");
                assert!(
                    core::ptr::eq(call_part, entry.call_part),
                    "the call part must borrow the directory"
                );
                if round == 0 {
                    calls += 1;
                }
                match made.origins {
                    Ok(bytes) if !bytes.is_empty() => {
                        // The oracle: the parts are the joined bytes, cut where the column starts.
                        assert_eq!(
                            call_part,
                            &bytes[..call_part.len()],
                            "crate '{}' call {call:?}: the call part",
                            c.name
                        );
                        assert_eq!(
                            column,
                            &bytes[call_part.len()..],
                            "crate '{}' call {call:?}: the column",
                            c.name
                        );
                        let parts =
                            OriginsView::open_parts(call_part, column).unwrap_or_else(|e| {
                                panic!("crate '{}' call {call:?}: the parts open: {e}", c.name)
                            });
                        let whole = OriginsView::open(bytes).unwrap_or_else(|e| {
                            panic!("crate '{}' call {call:?}: the solve's bytes open: {e}", c.name)
                        });
                        assert_eq!(
                            (
                                parts.text,
                                parts.item,
                                parts.input_start,
                                parts.input_len,
                                parts.macro_name
                            ),
                            (
                                whole.text,
                                whole.item,
                                whole.input_start,
                                whole.input_len,
                                whole.macro_name
                            )
                        );
                        if round == 0 {
                            with_column += 1;
                        }
                    }
                    // A text that keeps none: an empty call part (the trait's docs).
                    Ok(_) | Err(_) => assert!(
                        call_part.is_empty(),
                        "crate '{}' call {call:?}: a text with no origins handed a call part",
                        c.name
                    ),
                }
            }
        }
    }
    assert!(
        with_column >= 1,
        "the fixture's macro call (`lib`'s `write_two!`) keeps a column: {calls} calls, none with one"
    );
    assert!(load.unserved().is_empty(), "a call was not served: {:?}", &*load.unserved());
}
