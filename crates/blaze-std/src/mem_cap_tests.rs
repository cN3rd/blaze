use blaze_own::cap::StringCompat;
use blaze_own::cap::VecCompat;
use core::mem::size_of;

use super::{Alloc, Frame, Provide, ScratchBuf, Tag, with_alloc};
use crate::cap::{Box as CapBox, String as CapString, Vec as CapVec};

fn build_packet_payload(count: u8, alloc: Alloc<'_>) -> CapVec<u8> {
    let mut v = CapVec::with_capacity(usize::from(count));
    for i in 0..count {
        v.push(i);
    }
    v
}

fn format_label(prefix: &str, suffix: &str, alloc: Alloc<'_>) -> CapString {
    let mut s = CapString::with_capacity(prefix.len() + suffix.len());
    s.push_str(prefix);
    s.push_str(suffix);
    s
}

fn exercise_frame_vec(count: u8, alloc: Alloc<'_>) -> (usize, u8, u8) {
    let v = build_packet_payload(count, alloc);
    let summary = (v.len(), v[0], v[v.len() - 1]);
    v.drop_in_bump();
    summary
}

fn exercise_frame_string(alloc: Alloc<'_>) -> (usize, bool) {
    let s = format_label("blaze-", "using-alloc", alloc);
    let out = (s.len(), s.as_str() == "blaze-using-alloc");
    s.drop_in_bump();
    out
}

#[test]
fn bstd_cap_frame_using_alloc_and_o1_reset() {
    assert_eq!(size_of::<CapVec<u8>>(), 3 * size_of::<usize>());
    assert_eq!(size_of::<CapString>(), 3 * size_of::<usize>());
    assert_eq!(size_of::<CapBox<u64>>(), size_of::<usize>());

    let mut frame = Frame::with_reserve(64 * 1024, Tag::Other).expect("frame");
    assert_eq!(frame.used(), 0);

    // Scoped marker reset via `with_alloc` + `Provide<Alloc<'_>>`.
    let mark = frame.mark();
    let (len, first, last) = with_alloc(&frame, |a| {
        exercise_frame_vec(32, a)
    });
    assert_eq!((len, first, last), (32, 0, 31));
    assert!(frame.used() > 0);
    frame.reset_to(mark);
    assert_eq!(frame.used(), 0);

    // Direct `Provide<Alloc<'_>>` binding with `using alloc: Alloc<'_>` string builder + O(1) reset.
    let alloc_handle: Alloc<'_> = frame.provide();
    let (slen, matched) = {
        exercise_frame_string(alloc_handle)
    };
    assert_eq!(slen, "blaze-using-alloc".len());
    assert!(matched);
    assert!(frame.used() > 0);
    frame.reset();
    assert_eq!(frame.used(), 0);

    // Zero-alloc reusable `ScratchBuf` hot packet encoder.
    let mut raw = [0u8; 32];
    let mut sb = ScratchBuf::new(&mut raw);
    let slot = sb.reserve_patch::<2>().expect("patch");
    sb.try_write_str("ok").expect("str");
    assert!(sb.patch(slot, 2u16.to_be_bytes()));
    assert_eq!(sb.as_slice(), &[0x00, 0x02, b'o', b'k']);
    sb.reset();
    assert!(sb.is_empty());
}
