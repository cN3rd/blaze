//! Current not-checked items, tasks and waited-task summaries.

/// The most crates (or items) named under one cause; the count past them stays exact. Few: a
/// line names what to look at first, and tempo's one cause named hundreds on one line at 20
/// (2026-11-17); `--each` lists every one. One home, the findings' query module's (D164).
pub(crate) const CRATES_SHOWN: usize = blaze_report::query::SHOWN;

/// The items not checked because a task failed, as the lines under the failures counted them
/// (waited.rs `line`), and how many of those lines counted an item.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Behind {
    pub(crate) items: u32,
    pub(crate) failures: u32,
}

impl Behind {
    /// One failure's line, counting `items`.
    pub(crate) fn add(&mut self, items: u32) {
        if items > 0 {
            self.items = self.items.saturating_add(items);
            self.failures += 1;
        }
    }
}

/// The items the check could not check, by cause: the same line, the same cap.
pub(crate) mod items;

/// The tasks not run because an input they read could not be made, by cause: one line a cause.
pub(crate) mod tasks;

/// The tasks that failed only because a task they need failed: counted under their root.
pub(crate) mod waited;
