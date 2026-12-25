use blaze_own::AllocFailure;

pub(crate) const WHAT: &str = "blaze_hash table";

#[inline(always)]
pub(crate) const fn u32_usize(v: u32) -> usize {
    #[cfg(target_pointer_width = "32")]
    { usize::from_ne_bytes(v.to_ne_bytes()) }
    #[cfg(target_pointer_width = "64")]
    {
        let [a, b, c, d] = v.to_le_bytes();
        usize::from_le_bytes([a, b, c, d, 0, 0, 0, 0])
    }
}

#[cold]
#[inline(never)]
#[track_caller]
pub(crate) fn fail(failure: AllocFailure) -> ! {
    panic!("blaze_hash: {failure}")
}

#[inline]
pub(crate) fn groups_needed(count: usize, width: usize) -> usize {
    count / width + usize::from(count % width != 0)
}
