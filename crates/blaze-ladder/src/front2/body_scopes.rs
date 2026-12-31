//! D189 S3: the one supplier of each body's `BodyScope` record under `BlockScopes::Bodies`
//! ([`super::locals::BodyScopes`]), for one request.
//!
//! - A SURFACE body's record is read from the store, as the engine's `BodyScope` task wrote it
//!   ([`StoredBodyScopes`]). A surface body with no record is refused
//!   ([`NoBodyScope::NotStored`]); it is never made here instead (rule 3, no fallback).
//! - Every other body's record is made here on its first ask, by the same
//!   `blaze_scope::body_scope::body_scope_in` over its crate's tree record (read once per
//!   crate, rule 74), written and read back as the store would hold it (one reader of a record,
//!   rule 30), and kept for the rest of the request. The second ask answers from the memo,
//!   the refusal too. Each solve drops its temporary work before the next body is solved.
//!
//! A body is asked by its names-library key (`Locals::library_body`): the key its
//! `HeldBody` and its blocks' modules are under. Its crate is the request's crate whose key's
//! prefix the body's key carries.

use core::cell::RefCell;

use blaze_ids::id::ItemKey as LibKey;
use blaze_scope::body_scope::{BodyScopeRefusal, BodyScopeView, body_scope_in};
use blaze_scope::prepares::Prepares;
use blaze_scope::resolve::{
    BodyDeps, CrateInput, HeldBody, Names, ReadTree, ScopeStorage, SourceTexts, aligned,
};
use elsa::FrozenMap;
use hashbrown::HashMap as Map;
use std::vec::Vec;

use super::locals::{BodyScopes, NoBodyScope};

/// What the store holds of a body's `BodyScope` record (the driver's side: the engine's
/// `BodyScope` task writes the records of the surface bodies).
#[derive(Clone, Copy, Debug)]
pub enum Stored<'n> {
    /// Not a surface body: its record is made by the supplier.
    NotSurface,
    /// A surface body's record, placed at a multiple of `blaze_format::ALIGN`.
    Record(&'n [u8]),
    /// A surface body the store holds no record for.
    Missing,
}

/// The store's records of the surface bodies, as the driver reads them.
pub trait StoredBodyScopes<'n> {
    fn stored(&self, body: LibKey) -> Stored<'n>;
}

/// No body is a surface body: every record is made by the supplier (a request with no
/// `BodyScope` task, the tests).
pub struct NoSurface;

impl<'n> StoredBodyScopes<'n> for NoSurface {
    fn stored(&self, _body: LibKey) -> Stored<'n> {
        Stored::NotSurface
    }
}

/// What a crate's bodies are solved against, made on the first ask of one of its bodies.
struct CrateParts<'n> {
    tree: ReadTree<'n>,
    deps: BodyDeps<'n, 'n>,
    held: Map<LibKey, HeldBody<'n>, foldhash::fast::FixedState>,
}

/// The supplier of one request: its names (each crate's solve under `Bodies`, in the order of
/// `crates`), the texts, and the store's records.
pub struct Supplied<'n, S, T> {
    names: &'n Names<'n>,
    crates: &'n [CrateInput<'n>],
    sources: &'n S,
    prepares: &'n Prepares,
    stored: &'n T,
    storage: &'n ScopeStorage<'n>,
    by_prefix: Map<[u8; 8], usize, foldhash::fast::FixedState>,
    views: FrozenMap<LibKey, Box<Result<BodyScopeView<'n>, NoBodyScope>>>,
    crates_by_index: FrozenMap<usize, Box<Result<CrateParts<'n>, NoBodyScope>>>,
    refusals: RefCell<Vec<BodyScopeRefusal<'n>>>,
}

impl<'n, S: SourceTexts<'n>, T: StoredBodyScopes<'n>> Supplied<'n, S, T> {
    /// `names` must be the solve of `crates`, crate `k` of one at index `k` of the other.
    pub fn new(
        names: &'n Names<'n>,
        crates: &'n [CrateInput<'n>],
        sources: &'n S,
        prepares: &'n Prepares,
        stored: &'n T,
        storage: &'n ScopeStorage<'n>,
    ) -> Supplied<'n, S, T> {
        let mut by_prefix = Map::with_hasher(foldhash::fast::FixedState::with_seed(0));
        for (k, c) in crates.iter().enumerate() {
            by_prefix.insert(c.key.prefix(), k);
        }
        Supplied {
            names,
            crates,
            sources,
            prepares,
            stored,
            storage,
            by_prefix,
            views: FrozenMap::new(),
            crates_by_index: FrozenMap::new(),
            refusals: RefCell::new(Vec::new()),
        }
    }

    /// The bodies `body_scope` refused so far, with its words (rule 19), in the order asked.
    pub fn refusals(&self) -> usize {
        self.refusals.borrow().len()
    }

    /// How many bodies' records were asked (made, read or refused).
    pub fn asked(&self) -> usize {
        self.views.len()
    }

    /// Crate `krate`'s tree record, dependencies and held bodies, made once.
    fn parts(&self, krate: usize) -> Result<&CrateParts<'n>, NoBodyScope> {
        if let Some(known) = self.crates_by_index.get(&krate) {
            return known.as_ref().map_err(|e| *e);
        }
        let c = *self.names.crates().get(krate).ok_or(NoBodyScope::NotHeld)?;
        let made = match ReadTree::of(c, self.storage) {
            Ok(tree) => {
                let deps = BodyDeps::of_names(self.names, krate);
                let mut held = Map::with_hasher(foldhash::fast::FixedState::with_seed(0));
                for h in c.bodies.iter() {
                    held.insert(h.src.key, *h);
                }
                Ok(CrateParts { tree, deps, held })
            }
            Err(_) => Err(NoBodyScope::NoTreeRecord),
        };
        self.crates_by_index.insert(krate, Box::new(made)).as_ref().map_err(|e| *e)
    }

    /// The record of `body`, read from the store or made here.
    fn make(&self, body: LibKey) -> Result<BodyScopeView<'n>, NoBodyScope> {
        match self.stored.stored(body) {
            Stored::Record(bytes) => {
                return BodyScopeView::read(bytes).map_err(|_| NoBodyScope::Unreadable);
            }
            Stored::Missing => return Err(NoBodyScope::NotStored),
            Stored::NotSurface => {}
        }
        let krate = *self.by_prefix.get(&body.crate_prefix()).ok_or(NoBodyScope::NotHeld)?;
        let parts = self.parts(krate)?;
        let held = parts.held.get(&body).copied().ok_or(NoBodyScope::NotHeld)?;
        let input = self.crates.get(krate).ok_or(NoBodyScope::NotHeld)?;
        match body_scope_in(
            &parts.tree,
            &parts.deps,
            input,
            krate,
            held,
            self.sources,
            self.prepares,
            self.storage,
        ) {
            Ok(scope) => {
                let bytes = scope.write().map_err(|_| NoBodyScope::Unwritable)?;
                let bytes = aligned(&bytes, self.storage);
                BodyScopeView::read(bytes).map_err(|_| NoBodyScope::Unreadable)
            }
            Err(refusal) => {
                self.refusals.borrow_mut().push(refusal);
                Err(NoBodyScope::Refused)
            }
        }
    }
}

impl<'n, S: SourceTexts<'n>, T: StoredBodyScopes<'n>> BodyScopes for Supplied<'n, S, T> {
    fn of(&self, body: LibKey) -> Result<&BodyScopeView<'_>, NoBodyScope> {
        let known = self
            .views
            .get(&body)
            .unwrap_or_else(|| self.views.insert(body, Box::new(self.make(body))));
        known.as_ref().map_err(|e| *e)
    }
}
