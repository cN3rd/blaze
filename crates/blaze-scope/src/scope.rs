//! The result of resolving a module.

use blaze_surface::ScopeBuilder;


/// A module's finished scope.
#[derive(Debug)]
pub struct Resolved<N> {
    pub scope: ScopeBuilder<N>,
}

impl<N: PartialEq> PartialEq for Resolved<N> {
    fn eq(&self, other: &Self) -> bool {
        self.scope == other.scope
    }
}
