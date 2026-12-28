//! Output of a fixture proc macro with no diagnostics or external reads.

use blaze_expand::{GuardedVec, Produced, Reads, TokenOrigin, TokenStream, Transparency};

/// Start with generated tokens. Runners forwarding input spans override those
/// origins in place. All three buffers belong to blaze-expand's output type.
pub(crate) fn produced(tokens: TokenStream, mark: Transparency) -> Produced {
    let mut origins = GuardedVec::empty();
    for _ in tokens.tokens() {
        origins.push(TokenOrigin::Made(mark));
    }
    Produced {
        origins,
        tokens,
        reads: Reads::new(),
        diagnostics: GuardedVec::empty(),
        text: GuardedVec::empty(),
    }
}
