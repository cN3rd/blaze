//! Opt-in directory children for a single fragment or a whole crate walk.

use crate::resolve::ScopeStorage;
use alloc::string::String;
use alloc::vec::Vec;
use blaze_ids::id::{CrateItemKey, ItemKey};
use blaze_surface::{ChildModDecl, DirModule, DirModuleError, WrittenVis};
use hashbrown::HashMap;
use hashbrown::HashSet;

use crate::task::{
    Cfg, Files, Fragment, Loc, LowerCx, Lowered, MOST_MODULES, Module, Tree, WalkNote, Walked,
    file_attrs, inventory_target, joined, key_of, lower, module_candidates, pop_dir,
    read_item_attrs, unraw,
};

/// The fragment has insufficient source positions for its implicit children.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PositionOverflow;

/// Failure to discover the inventory or place implicit children after written items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LowerDirModulesError<'t> {
    Discovery(DirModuleError<'t>),
    PositionOverflow(PositionOverflow),
}

/// Lower one module with implicit children from a source inventory.
/// Both directories are relative to the inventory root. `parent_dir` is the
/// logical module path for discovery, and `path_dir` is the walk's base for
/// explicit paths. For `src/pkg.rs` pass `"pkg"` and `""`, for `src/pkg/mod.rs`
/// pass `"pkg"` twice, and for the crate root pass `""` twice.
/// Only missing children request keys. For a crate walk, share claims across modules.
pub fn lower_with_dir_modules<'p: 't, 't, 'a: 't, W: Walked + ?Sized>(
    cx: LowerCx<'_, 'p, W>,
    fragment: Fragment<'_, 't>,
    bump: &'a ScopeStorage<'a>,
    paths: &[&'t str],
    parent_dir: &str,
    path_dir: &str,
    key: impl FnMut(DirModule<'t>) -> ItemKey,
) -> Result<Lowered<'t>, LowerDirModulesError<'t>> {
    let mut claims = Claims::new("");
    for (_, item) in fragment.outline.children(fragment.items) {
        if let blaze_surface::ItemDetail::Mod { inline: false, .. } = item.detail {
            let mut attrs = read_item_attrs(cx.cfg, fragment.outline, item, fragment.text, true);
            // Ordinary lowering reports refused expressions. They claim no file.
            if attrs.resolve_path(cx.edition, bump).is_err() {
                continue;
            }
            if let Some(path) = attrs.path {
                if let Some(target) = inventory_target(path_dir, path) {
                    claims.insert(&target);
                }
            } else if let Some(range) = item.name {
                let name = unraw(item.text(fragment.text, range));
                for candidate in module_candidates("", name) {
                    if let Some(target) = inventory_target(parent_dir, &candidate) {
                        claims.insert(&target);
                    }
                }
            }
        }
    }
    let tree = claims.discover(paths).map_err(LowerDirModulesError::Discovery)?;
    finish_lowering(lower(cx, fragment, bump), tree.children(parent_dir), key)
}

fn finish_lowering<'t>(
    mut lowered: Lowered<'t>,
    children: &[DirModule<'t>],
    key: impl FnMut(DirModule<'t>) -> ItemKey,
) -> Result<Lowered<'t>, LowerDirModulesError<'t>> {
    lowered.merge_dir_modules(children, key).map_err(LowerDirModulesError::PositionOverflow)?;
    Ok(lowered)
}

impl<'t> Lowered<'t> {
    /// Append missing private children from one [`blaze_surface::DirModules::children`]
    /// slice after lowering explicit declarations. Written modules always win, including
    /// inline modules and unwalked `#[path]` overrides. The caller assigns each new child's
    /// key and provides its facts, using empty declarations for directory-only nodes.
    /// A cfg-disabled root and position overflow both leave declarations and keys untouched.
    pub fn merge_dir_modules(
        &mut self,
        children: &[DirModule<'t>],
        mut key: impl FnMut(DirModule<'t>) -> ItemKey,
    ) -> Result<(), PositionOverflow> {
        let decls = &self.decls;
        let written =
            decls.mods.iter().map(|m| m.name).chain(self.reserved_mod_names.iter().copied());
        let names = WrittenNames::new(written);
        let missing = children.iter().copied().filter(|child| !names.contains(child.name));
        self.lower_with_dir_modules(missing, |child| (child.name, key(child), false))
    }

    /// Both entry points supply only missing children. The crate walk already
    /// knows their keys and inner macro_use flags. The single-fragment caller
    /// assigns keys lazily, after the entire position range has been checked.
    pub(crate) fn lower_with_dir_modules<C>(
        &mut self,
        missing: impl Iterator<Item = C> + Clone,
        mut declaration: impl FnMut(C) -> (&'t str, ItemKey, bool),
    ) -> Result<(), PositionOverflow> {
        let count = missing.clone().count();
        if self.cfg_disabled || count == 0 {
            return Ok(());
        }
        let decls = &mut self.decls;
        let last = decls
            .mods
            .iter()
            .map(|m| m.pos)
            .chain(decls.uses.iter().map(|u| u.pos))
            .chain(decls.extern_crates.iter().map(|e| e.pos))
            .chain(decls.macro_rules.iter().map(|r| r.pos))
            .chain(decls.calls.iter().map(|c| c.pos))
            .max();
        let start = match last {
            Some(pos) => pos.checked_add(1).ok_or(PositionOverflow)?,
            None => 0,
        };
        let offset = u32::try_from(count - 1).map_err(|_| PositionOverflow)?;
        let end = start.checked_add(offset).ok_or(PositionOverflow)?;
        for (child, pos) in missing.zip(start..=end) {
            let (name, module, macro_use) = declaration(child);
            decls.mods.push(ChildModDecl {
                name,
                module,
                vis: WrittenVis::Private,
                macro_use,
                pos,
            });
        }
        Ok(())
    }
}

fn relative(file: &str) -> &str {
    file.strip_prefix("src/").unwrap_or(file)
}

fn canonical(text: &str) -> String {
    if text.is_ascii() {
        return String::from(text);
    }
    unicode_normalization::UnicodeNormalization::nfd(text).collect()
}

/// Compare in the same path space as explicit file lookup. Inventory spellings
/// stay intact for surface diagnostics and are never normalized into valid paths.
struct Claims<'a> {
    root: &'a str,
    paths: HashSet<String, foldhash::fast::FixedState>,
    slots: HashMap<String, HashSet<String, foldhash::fast::FixedState>, foldhash::fast::FixedState>,
}

impl<'a> Claims<'a> {
    fn new(root: &'a str) -> Self {
        Self {
            root,
            paths: HashSet::with_hasher(foldhash::fast::FixedState::default()),
            slots: HashMap::with_hasher(foldhash::fast::FixedState::default()),
        }
    }

    fn file<'f>(&self, target: &'f str) -> Option<&'f str> {
        let rest = target.strip_prefix(self.root)?;
        if self.root.is_empty() || self.root.ends_with('/') {
            Some(rest)
        } else {
            rest.strip_prefix('/')
        }
    }

    fn insert(&mut self, target: &str) {
        let Some(file) = self.file(target) else { return };
        if !self.paths.contains(file) {
            self.paths.insert(String::from(file));
        }
    }

    fn discover<'t>(
        &self,
        paths: &[&'t str],
    ) -> Result<blaze_surface::DirModules<'t>, DirModuleError<'t>> {
        let mut candidates = Vec::with_capacity(paths.len());
        for file in paths {
            if self.paths.contains(relative(file)) {
                // Explicit paths waive module naming rules only.
                blaze_surface::validate_dir_module_path(*file)?;
            } else {
                candidates.push(*file);
            }
        }
        blaze_surface::discover_dir_modules(&candidates)
    }
}

/// Explicit and inline descendants share the reachability of their nearest
/// implicit ancestor. Node zero owns the unconditional root declarations.
struct ClaimOwner {
    parent: Option<usize>,
    next_parent: Option<usize>,
    targets: Vec<String>,
    slots: Vec<(String, String)>,
}

/// Only children queued by the final walk get declarations, so a file
/// disabled by inner cfg cannot leave a dangling key.
pub(crate) struct DirWalk<'t, 'a> {
    inventory: HashMap<&'t str, Vec<(&'t str, usize, &'t str)>, foldhash::fast::FixedState>,
    claims: Claims<'a>,
    owners: Vec<ClaimOwner>,
    current: HashMap<usize, usize, foldhash::fast::FixedState>,
    previous: Vec<Claims<'a>>,
    implicit: HashMap<&'t str, usize, foldhash::fast::FixedState>,
    directories: HashMap<&'t str, usize, foldhash::fast::FixedState>,
    pub(crate) synthetic: HashMap<String, u32, foldhash::fast::FixedState>,
    pending_seen: HashSet<(&'t str, bool), foldhash::fast::FixedState>,
    pub(crate) pending: Vec<(String, Option<&'t str>)>,
    pub(crate) children: HashMap<usize, Vec<(&'t str, ItemKey, bool)>, foldhash::fast::FixedState>,
}

impl<'t, 'a> DirWalk<'t, 'a> {
    pub(crate) fn new(root: &'a str, paths: &[&'t str]) -> Self {
        let mut walk = Self {
            inventory: HashMap::with_hasher(foldhash::fast::FixedState::default()),
            claims: Claims::new(root),
            owners: Vec::new(),
            current: HashMap::with_hasher(foldhash::fast::FixedState::default()),
            previous: Vec::new(),
            implicit: HashMap::with_hasher(foldhash::fast::FixedState::default()),
            directories: HashMap::with_hasher(foldhash::fast::FixedState::default()),
            synthetic: HashMap::with_hasher(foldhash::fast::FixedState::default()),

            pending_seen: HashSet::with_hasher(foldhash::fast::FixedState::default()),
            pending: Vec::new(),
            children: HashMap::with_hasher(foldhash::fast::FixedState::default()),
        };
        walk.owners.push(ClaimOwner {
            parent: None,
            next_parent: None,
            targets: Vec::new(),
            slots: Vec::new(),
        });
        // Index without validating identifiers. A parent file must get to
        // reserve its targets before we interpret any deeper file as a module.
        for &file in paths {
            let Some(stem) = relative(file).strip_suffix(".rs") else { continue };
            if matches!(stem, "lib" | "main") {
                continue;
            }
            let mut path = stem.strip_suffix("/mod").unwrap_or(stem);
            for depth in 0..=path.matches('/').count() {
                let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
                walk.inventory
                    .entry(parent)
                    .or_insert_with(|| Vec::new())
                    .push((name, depth, file));
                path = parent;
            }
        }
        for rows in walk.inventory.values_mut() {
            rows.sort_unstable();
        }
        walk
    }

    pub(crate) fn begin_walk(&mut self) {
        self.current.clear();
        self.current.insert(0, 0);
        if let Some(root) = self.owners.first_mut() {
            root.targets.clear();
            root.slots.clear();
        }
        self.pending_seen.clear();
        self.pending.clear();
        self.children.clear();
    }

    /// Tree indices change on every walk. Refresh only visited owners,
    /// retaining the requirements of temporarily suppressed subtrees.
    pub(crate) fn enter(&mut self, at: usize, parent: Option<usize>) {
        let Some(parent) = parent.and_then(|p| self.current.get(&p).copied()) else { return };
        if let Some(&id) = self.current.get(&at) {
            if let Some(node) = self.owners.get_mut(id) {
                node.targets.clear();
                node.slots.clear();
            }
        } else {
            self.current.insert(at, parent);
        }
    }

    pub(crate) fn claim_target(&mut self, at: usize, target: &str) {
        let Some(&id) = self.current.get(&at) else { return };
        // An explicit module outside the inventory can point back into it.
        let Some(file) = self.claims.file(target) else { return };
        if let Some(node) = self.owners.get_mut(id) {
            node.targets.push(String::from(file));
        }
    }

    /// A plain declaration also owns the directory-only fallback at this level.
    pub(crate) fn claim_plain(
        &mut self,
        at: usize,
        dir: &str,
        name: &str,
        candidates: &[String; 4],
    ) {
        let Some(&id) = self.current.get(&at) else { return };
        let Some(node) = self.owners.get_mut(id) else { return };
        let parent = if dir == self.claims.root {
            ""
        } else {
            let Some(parent) = self.claims.file(dir) else { return };
            parent
        };
        node.slots.push((canonical(parent), canonical(name)));
        for candidate in candidates {
            if let Some(file) = self.claims.file(candidate) {
                node.targets.push(String::from(file));
            }
        }
    }

    /// Each module needs a reachable parent and no reachable claimant of
    /// its implicit file. One failed requirement decides absence immediately.
    /// Visit each edge once. A cycle without an outside decision stays pending.
    pub(crate) fn stabilize(&mut self) -> ClaimStatus {
        // A visited owner replaces its entire set of structural children.
        // Keep an old edge only inside a suppressed subtree. A fresh edge
        // always wins, including moves between a file and a synthetic parent.
        let mut visited = Vec::new();
        visited.resize(self.owners.len(), false);
        for &owner in self.current.values() {
            if let Some(mark) = visited.get_mut(owner) {
                *mark = true;
            }
        }
        for node in self.owners.iter_mut() {
            node.parent = node
                .next_parent
                .take()
                .or_else(|| node.parent.filter(|&parent| visited.get(parent) == Some(&false)));
        }
        if self.claims.paths.is_empty()
            && self.claims.slots.is_empty()
            && self.owners.iter().all(|node| node.targets.is_empty() && node.slots.is_empty())
        {
            self.previous.clear();
            return ClaimStatus::Stable;
        }
        let mut remaining = Vec::new();
        let mut edges = HashMap::with_hasher(foldhash::fast::FixedState::default());
        let mut ready = Vec::new();
        for (at, module) in self.owners.iter().enumerate() {
            remaining.push(usize::from(module.parent.is_some()));
            if let Some(parent) = module.parent {
                edges.entry(parent).or_insert_with(|| Vec::new()).push(Requirement::Parent(at));
            } else {
                // Only the root is reachable without a structural parent.
                ready.push((at, at == 0));
            }
        }
        for (at, owner) in self.owners.iter().enumerate() {
            for file in &owner.targets {
                let target = self.implicit.get(file.as_str()).copied();
                if let Some(count) = target.and_then(|i| remaining.get_mut(i)) {
                    // Detached owners are already decided absent.
                    if *count != 0 {
                        *count += 1;
                    }
                }
                edges
                    .entry(at)
                    .or_insert_with(|| Vec::new())
                    .push(Requirement::Claim(file, target));
            }
        }
        let mut fresh = Claims::new(self.claims.root);
        while let Some((at, reachable)) = ready.pop() {
            if let Some(owner) = self.owners.get(at).filter(|_| reachable) {
                for (dir, name) in &owner.slots {
                    fresh
                        .slots
                        .entry(dir.clone())
                        .or_insert_with(|| {
                            HashSet::with_hasher(foldhash::fast::FixedState::default())
                        })
                        .insert(name.clone());
                }
            }
            let Some(outgoing) = edges.get(&at) else { continue };
            for edge in outgoing.iter() {
                let (child, satisfied) = match *edge {
                    Requirement::Parent(child) => (child, reachable),
                    Requirement::Claim(file, target) => {
                        if reachable {
                            fresh.paths.insert(String::from(file));
                        }
                        let Some(child) = target else { continue };
                        (child, !reachable)
                    }
                };
                let Some(count) = remaining.get_mut(child) else { continue };
                if *count > 0 {
                    *count = if satisfied { *count - 1 } else { 0 };
                    if *count == 0 {
                        ready.push((child, satisfied));
                    }
                }
            }
        }
        let same = |claims: &Claims<'a>| claims.paths == fresh.paths && claims.slots == fresh.slots;
        // A changed claim can restore a file parent that shadows a provisional cycle.
        if same(&self.claims) {
            self.previous.clear();
            if remaining.iter().any(|&count| count != 0) {
                return ClaimStatus::Cycle;
            }
            return ClaimStatus::Stable;
        }
        // Switching between a directory and a file can change parent edges.
        // Detect repeated selections between discoveries by exact equality.
        if self.previous.iter().any(same) {
            self.previous.clear();
            return ClaimStatus::Cycle;
        }
        self.previous.push(core::mem::replace(&mut self.claims, fresh));
        ClaimStatus::Changed
    }

    pub(crate) fn validate(&self, paths: &[&'t str]) -> Result<(), DirModuleError<'t>> {
        self.claims.discover(paths).map(|_| ())
    }

    pub(crate) fn append<F: Files<'t> + ?Sized>(
        &mut self,
        tree: &mut Tree<'t>,
        at: usize,
        depth: usize,
        files: &F,
        cfg: &Cfg<'_>,
        krate: CrateItemKey,
    ) {
        let Some(parent) = tree.modules.get(at) else { return };
        let Some(&parent_owner) = self.current.get(&at) else { return };
        let (file, key) = (parent.file, parent.key);
        let text = files.text(file);
        let mut path = String::new();
        for segment in parent.path.split("::").skip(1) {
            if !path.is_empty() {
                path.push('/');
            }
            // Inventory identifiers are ASCII, so their NFD is already the key.
            if segment.is_ascii() {
                path.push_str(segment);
            } else {
                for ch in unicode_normalization::UnicodeNormalization::nfd(segment) {
                    path.push(ch);
                }
            }
        }
        let Some(rows) = self.inventory.get(path.as_str()) else { return };
        let slots = self.claims.slots.get(path.as_str());
        let written = files.outline(file).children(parent.item).filter_map(|(_, item)| {
            let blaze_surface::ItemDetail::Mod { .. } = item.detail else { return None };
            Some(unraw(item.text(text, item.name?)))
        });
        let names = WrittenNames::new(written);
        // Use all direct sources (including conflicts), or the shallowest
        // valid descendant as evidence for a directory-only edge.
        let mut accepted = Vec::new();
        let mut candidates = Vec::new();
        for group in rows.chunk_by(|a, b| a.0 == b.0) {
            let Some(&(name, ..)) = group.first() else { continue };
            if names.contains(name) || slots.is_some_and(|claimed| claimed.contains(name)) {
                continue;
            }
            candidates.clear();
            let (direct, descendants) = group.split_at(group.partition_point(|row| row.1 == 0));
            let unclaimed = |file: &&str| !self.claims.paths.contains(relative(file));
            // Written names above remove the edge even when the source
            // is also claimed. Claims alone must not erase a cycle.
            for &(_, _, source) in direct {
                if unclaimed(&source) {
                    candidates.push(source);
                } else if let Some(node) = self
                    .implicit
                    .get(relative(source))
                    .and_then(|&owner| self.owners.get_mut(owner))
                {
                    node.next_parent = Some(parent_owner);
                }
            }
            // This is a provisional edge only. A sibling may still claim an
            // invalid spelling. validate() checks every unclaimed source,
            // including those that supplied no edge, before lowering.
            let edge = |sources: &[&'t str]| match blaze_surface::discover_dir_modules(sources) {
                Ok(found) => found.children(&path).first().copied(),
                Err(
                    DirModuleError::InvalidIdentifier { .. }
                    | DirModuleError::InvalidPath { .. }
                    | DirModuleError::Duplicate { .. },
                ) => None,
            };
            let child = if candidates.is_empty() {
                descendants.iter().map(|row| row.2).filter(unclaimed).find_map(|file| edge(&[file]))
            } else {
                edge(&candidates)
            };
            let Some(child) = child else {
                // A directory can disappear solely because all its valid
                // descendants were claimed. Retain its subtree in that case.
                if candidates.is_empty() && !self.directories.is_empty() {
                    let directory = descendants
                        .iter()
                        .map(|row| row.2)
                        .filter(|file| !unclaimed(file))
                        .find_map(|file| edge(&[file]));
                    if let Some(node) = directory
                        .and_then(|dir| self.directories.get(dir.path))
                        .and_then(|&owner| self.owners.get_mut(owner))
                    {
                        node.next_parent = Some(parent_owner);
                    }
                }
                continue;
            };
            if depth >= crate::MAX_MODULE_DEPTH || tree.modules.len() >= MOST_MODULES {
                tree.notes.push(WalkNote::TooManyModules { at: Loc { file, offset: 0 } });
                break;
            }
            let relative_target = child.file.map_or(child.path, relative);
            let target = joined(self.claims.root, &[relative_target]);
            let id = match child.file {
                Some(_) => files.find(&target),
                None => self.synthetic.get(target.as_str()).copied(),
            };
            let Some(id) = id else {
                if self.pending_seen.insert((relative_target, child.file.is_some())) {
                    self.pending.push((target, child.file));
                }
                continue;
            };
            let attrs = file_attrs(cfg, files.outline(id), files.text(id));
            if attrs.cfg_version_gated {
                tree.notes.push(WalkNote::UnstableCfgVersion { at: Loc { file: id, offset: 0 } });
            }
            if !attrs.cfg_ok {
                continue;
            }
            let dir = joined(self.claims.root, &[child.path]);
            let mut path_dir = target;
            if child.file.is_some() {
                pop_dir(&mut path_dir);
            }
            let Some(parent) = tree.modules.get(at) else { return };
            let mut path = parent.path.clone();
            path.push_str("::");
            path.push_str(child.name);
            let module = key_of(krate, key, "mod", child.name, 0);
            let next = self.owners.len();
            let owner = match child.file {
                Some(source) => *self.implicit.entry(relative(source)).or_insert(next),
                None => *self.directories.entry(child.path).or_insert(next),
            };
            if owner == next {
                self.owners.push(ClaimOwner {
                    parent: None,
                    next_parent: None,
                    targets: Vec::new(),
                    slots: Vec::new(),
                });
                self.previous.clear();
            }
            if let Some(node) = self.owners.get_mut(owner) {
                node.next_parent = Some(parent_owner);
            }
            self.current.insert(tree.modules.len(), owner);
            tree.modules.push(Module {
                key: module,
                parent: Some(at),
                name: Some(child.name),
                file: id,
                item: None,
                dir,
                path_dir,
                path,
                no_implicit_prelude: attrs.no_implicit_prelude,
                macro_use: attrs.macro_use,
            });
            accepted.push((child.name, module, attrs.macro_use));
        }
        if !accepted.is_empty() {
            self.children.insert(at, accepted);
        }
    }
}

enum Requirement<'a> {
    Parent(usize),
    Claim(&'a str, Option<usize>),
}

pub(crate) enum ClaimStatus {
    Stable,
    Changed,
    Cycle,
}

struct WrittenNames<'t> {
    ascii: Vec<&'t str>,
    non_ascii: Vec<&'t str>,
}

impl<'t> WrittenNames<'t> {
    fn new(written: impl Iterator<Item = &'t str>) -> Self {
        let mut ascii = Vec::with_capacity(written.size_hint().0);
        let mut non_ascii = Vec::new();
        for name in written {
            if name.is_ascii() {
                ascii.push(name);
            } else {
                non_ascii.push(name);
            }
        }
        ascii.sort_unstable();
        Self { ascii, non_ascii }
    }

    fn contains(&self, name: &str) -> bool {
        self.ascii.binary_search(&name).is_ok()
            || self.non_ascii.iter().any(|w| {
                unicode_normalization::UnicodeNormalization::nfd(*w)
                    .eq(unicode_normalization::UnicodeNormalization::nfd(name))
            })
    }
}

#[cfg(test)]
mod tests;
