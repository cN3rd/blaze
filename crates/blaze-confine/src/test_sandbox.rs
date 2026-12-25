//! Temporary directories masked from Linux test children by read-only mounts.

use core::ffi::CStr;

/// Roots masked with fresh empty read-only mounts so host sockets and files stay invisible.
pub const MASKED_DIRS: [(&CStr, &[u8]); 4] = [
    (c"/run", b"/run/"),
    (c"/var/tmp", b"/var/tmp/"),
    (c"/dev/shm", b"/dev/shm/"),
    (c"/tmp", b"/tmp/"),
];

/// Length of the masked directory prefix, including its trailing slash.
/// A test cannot open a path beneath it unless the mount was explicitly preserved.
pub fn masked_prefix_len(bytes: &[u8]) -> Option<usize> {
    MASKED_DIRS.iter().find_map(|&(_, prefix)| bytes.starts_with(prefix).then_some(prefix.len()))
}

#[cfg(test)]
mod tests {
    use super::masked_prefix_len;

    #[test]
    fn masked_roots_match_children_but_not_siblings() {
        assert_eq!(masked_prefix_len(b"/tmp/session"), Some(5));
        assert_eq!(masked_prefix_len(b"/run/user/1000"), Some(5));
        assert_eq!(masked_prefix_len(b"/var/tmp/cache"), Some(9));
        assert_eq!(masked_prefix_len(b"/dev/shm/entry"), Some(9));
        assert_eq!(masked_prefix_len(b"/tmpfiles/cache"), None);
        assert_eq!(masked_prefix_len(b"/home/user/.blaze/store"), None);
    }
}
