
use std::string::String;

/// Keep the rendering buffer alive through writes, re-lexing and assertions.
pub(crate) struct ScratchText(pub(crate) String);

impl ScratchText {
    pub(crate) fn new() -> Self {
        Self(String::new())
    }
}
