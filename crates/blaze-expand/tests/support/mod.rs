use blaze_own::{Alloc, cap::String};

/// Keep the rendering buffer alive through writes, re-lexing and assertions.
pub(crate) struct ScratchText(pub(crate) String);

impl ScratchText {
    pub(crate) fn new(_alloc: Alloc<'_>) -> Self {
        Self(String::new())
    }
}
