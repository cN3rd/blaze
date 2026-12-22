//! Refuse each allocation in turn. Check the still-live prefix before the guard frees it.
//! Each workload stays below the Miri sampling threshold.

use crate::cap::VecCompat;
use super::require_success;
use crate::{
    AllocFailure, BrandedAlloc, DropWith, Erased, LinearGuard, cap,
    testing::{TestHeap, every_failure},
};

#[test]
fn branded_vector_and_box_preserve_ownership_on_refusal() {
    let events = every_failure(&TestHeap, |failing| {
        BrandedAlloc::scope(failing, |cx| -> Result<(), AllocFailure> {
            let mut values = LinearGuard::new(cap::BrandedVec::<usize>::new(), |v| v.free(cx));
            for i in 0..41usize {
                if let Err(r) = values.try_push(cx, i) {
                    assert_eq!(r.value, i);
                    assert_eq!(values.len(), i);
                    assert!(values.as_slice().iter().copied().eq(0..i));
                    return Err(r.why);
                }
            }
            match cap::BrandedBox::try_new(cx, LinearGuard::dismiss(values)) {
                Ok(b) => b.drop_with_alloc_inner(cx),
                Err(r) => {
                    assert!(r.value.as_slice().iter().copied().eq(0..41));
                    r.value.free(cx);
                    return Err(r.why);
                }
            }
            Ok(())
        })
    });
    assert!(require_success(events) > 2);
}

#[test]
fn soa_preserves_both_columns_on_refusal() {
    let events = every_failure(&TestHeap, |failing| -> Result<(), AllocFailure> {
        let erased = Erased::new(failing);
        let handle = erased.handle();
        {
            let mut rows = LinearGuard::new(cap::Soa::<(u8, (), u64)>::new(), |s| s.drop_with(handle));
            for i in 0..41u8 {
                let row = (i, (), !u64::from(i));
                if let Err(r) = rows.try_insert_shift(0, row, handle) {
                    assert_eq!(r.value, row);
                    assert_eq!(rows.len(), usize::from(i));
                    assert!(rows.column::<0>().iter().copied().eq((0..i).rev()));
                    assert!(rows.column::<2>().iter().copied().eq((0..i).rev().map(|n| !u64::from(n))));
                    return Err(r.why);
                }
            }
            let copy = rows.try_clone_in(handle)?;
            assert_eq!(copy.columns(), rows.columns());
            copy.free(handle);
            // Shrinking a slab allocates a fresh layout with different column offsets.
            let capacity = rows.capacity();
            assert!(capacity > rows.len());
            if let Err(why) = rows.try_shrink_to(0, handle) {
                assert_eq!(rows.capacity(), capacity);
                assert!(rows.column::<0>().iter().copied().eq((0..41u8).rev()));
                assert!(rows.column::<2>().iter().copied().eq((0..41u8).rev().map(|n| !u64::from(n))));
                return Err(why);
            }
            assert_eq!(rows.capacity(), rows.len());
            Ok(())
        }
    });
    assert!(require_success(events) > 2);
}

