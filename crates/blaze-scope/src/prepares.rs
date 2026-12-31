//! Each `macro_rules!` and `macro` definition lexed and compiled (blaze-expand's `prepare`) once
//! per build, not at each call: [`Prepares`] holds each by the key of the item that defines it,
//! found before any work. The one home for item-position expansions (resolve.rs) and for the
//! calls in function bodies (blaze-ladder's `ScopedBy`).

use alloc::boxed::Box;

use crate::shards::{SHARDS, ShardedReadMap, shard_of_item_key};
use blaze_expand::{
    Call, ExpandCx, ExpandError, Expanded, MacroDefinition, Prepared, expand, expand_prepared,
    prepare,
};
use blaze_ids::id::ItemKey;
use blaze_zir::nested::TextualEffect;
use elsa::sync::FrozenMap;

/// Cached static textual-transparency classification for one macro definition.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CachedTextualEffect {
    pub effect: TextualEffect,
    /// `true` when the definition makes an unqualified `<self>!` self-call at item position
    /// (sound to skip only when invoked by its exact unaliased single-segment name, or under
    /// `#[macro_export(local_inner_macros)]`).
    pub bare_self_call: bool,
}

/// Each declarative definition a call named, prepared once, by the key of its defining item:
/// its definition does not depend on the call's shape or site, so the key covers every input
/// of the value (rule 21). The cache owns the definitions and programs. Preparation happens
/// outside the shard locks; concurrent preparers share the first entry inserted.
pub struct Prepares {
    by_item: [FrozenMap<ItemKey, Box<PreparedDefinition>>; SHARDS],
    /// Per definition, by the same key: whether its text may write an item
    /// ([`Prepares::may_declare`]). A property of the definition alone (rule 65).
    declares: ShardedReadMap<ItemKey, bool>,
    /// Per definition, by the same key: conservative static classification of whether expanding
    /// the definition can add textual-scope entries ([`Prepares::textual_effect`]).
    textual_effects: ShardedReadMap<ItemKey, CachedTextualEffect>,
}

type Program<'d> = Result<Prepared<'d>, ExpandError>;

self_cell::self_cell! {
    struct PreparedDefinition {
        owner: MacroDefinition,
        #[covariant]
        dependent: Program,
    }
}

impl PreparedDefinition {
    fn kept(&self) -> Kept<'_> {
        match self.borrow_dependent() {
            Ok(program) => Kept::Prepared(program),
            Err(error) => Kept::Failed { def: self.borrow_owner(), error: *error },
        }
    }
}

/// One definition as an expansion takes it: prepared once, borrowed as written, or failed
/// to compile.
#[derive(Clone, Copy)]
pub enum Kept<'d> {
    Prepared(&'d Prepared<'d>),
    Written(&'d MacroDefinition),
    /// Its rules do not compile: the error [`prepare`] gave, kept once by the definition's key.
    /// Every call of it answers this error (what an unprepared [`expand`] gives first), never a
    /// compile tried again at each call.
    Failed {
        def: &'d MacroDefinition,
        error: ExpandError,
    },
}

impl<'d> Kept<'d> {
    /// The definition, compiled or not.
    pub fn def(self) -> &'d MacroDefinition {
        match self {
            Kept::Prepared(prepared) => prepared.def(),
            Kept::Written(def) | Kept::Failed { def, .. } => def,
        }
    }

    /// `call` of this definition expanded: [`expand_prepared`] when it is compiled, [`expand`]
    /// of one as written, and the kept compile error of one that failed.
    pub fn expand(self, call: &Call<'_>, cx: &impl ExpandCx) -> Result<Expanded, ExpandError> {
        match self {
            Kept::Prepared(prepared) => expand_prepared(prepared, call, cx),
            Kept::Written(def) => expand(def, call, cx),
            Kept::Failed { error, .. } => Err(error),
        }
    }
}

impl Default for Prepares {
    fn default() -> Self {
        Self::new()
    }
}

impl Prepares {
    pub fn new() -> Self {
        Self {
            by_item: core::array::from_fn(|_| FrozenMap::new()),
            declares: ShardedReadMap::new(),
            textual_effects: ShardedReadMap::new(),
        }
    }

    /// Conservative static classification of whether expanding macro definition `item` (with
    /// name `name`, `local_inner` flag, and `body`) can emit a textual-scope entry
    /// (`macro_rules!`, `#[macro_use] mod`, or non-transparent item-position macro call).
    /// Cached once per definition `ItemKey` across crates (rule 21).
    pub fn textual_effect(
        &self,
        item: ItemKey,
        name: &str,
        local_inner: bool,
        body: crate::task::MacroBody<'_>,
    ) -> CachedTextualEffect {
        if let Some(known) = self.textual_effects.get(item) {
            return known;
        }
        let answer = match body {
            crate::task::MacroBody::Rules(rules) => {
                let (effect, bare_self_call) =
                    blaze_zir::nested::textual_effect_rules_for(name, rules, local_inner);
                CachedTextualEffect { effect, bare_self_call }
            }
            crate::task::MacroBody::Macro2 { params, body } => {
                let (effect, bare_self_call) =
                    blaze_zir::nested::textual_effect_macro2_for(name, params, body);
                CachedTextualEffect { effect, bare_self_call }
            }
            crate::task::MacroBody::BuiltinFn(builtin) => {
                let effect = if blaze_zir::nested::is_non_textual_builtin(builtin) {
                    TextualEffect::Never
                } else {
                    TextualEffect::Always
                };
                CachedTextualEffect { effect, bare_self_call: false }
            }
            crate::task::MacroBody::BuiltinDerive { .. } => {
                CachedTextualEffect { effect: TextualEffect::Never, bare_self_call: false }
            }
            crate::task::MacroBody::BuiltinOther(_) | crate::task::MacroBody::Proc { .. } => {
                CachedTextualEffect { effect: TextualEffect::Always, bare_self_call: false }
            }
        };
        self.textual_effects.get_or_insert(item, answer)
    }

    /// Whether the definition kept under `item`, whose text `text` is (a `macro_rules!`'s
    /// rules, or a `macro`'s parameters and body), may write an item
    /// ([`blaze_zir::nested::may_declare`]): read once per definition per build, by its
    /// defining item's key, which covers the text (the key is the item's). The lock is held for
    /// the lookup and the insert, not across the read; two threads reading one definition at
    /// once find equal answers.
    pub fn may_declare(&self, item: ItemKey, text: &[&str]) -> bool {
        if let Some(known) = self.declares.get(item) {
            return known;
        }
        let answer = text.iter().any(|t| blaze_zir::nested::may_declare(t));
        self.declares.get_or_insert(item, answer)
    }

    /// How many distinct definitions were prepared.
    pub fn len(&self) -> usize {
        self.by_item.iter().map(FrozenMap::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The definition kept under `item`, if one is.
    pub fn get(&self, item: ItemKey) -> Option<Kept<'_>> {
        self.by_item[shard_of_item_key(item)].get(&item).map(PreparedDefinition::kept)
    }

    /// Prepare `def` under `item`, keeping even a compile
    /// error as [`Kept::Failed`]. Concurrent callers share the first entry inserted.
    pub fn keep(&self, item: ItemKey, def: MacroDefinition) -> Kept<'_> {
        if let Some(known) = self.get(item) {
            return known;
        }
        let prepared = Box::new(PreparedDefinition::new(def, prepare));
        self.by_item[shard_of_item_key(item)].insert(item, prepared).kept()
    }

    /// Lex and prepare on the resolver's cold path.
    pub(crate) fn keep_source<'m>(
        &self,
        item: ItemKey,
        mac: crate::task::MacroSrc<'m>,
        krate: blaze_ids::id::CrateItemKey,
        runner: Option<blaze_ids::id::CrateItemKey>,
        edition: blaze_surface::Edition,
        shape: blaze_surface::CallShape,
        library_macro: bool,
    ) -> Result<Kept<'_>, crate::resolve::ExpandNote<'m>> {
        let def = crate::resolve::definition_of(mac, krate, runner, edition, shape)?
            .with_library_macro(library_macro);
        Ok(self.keep(item, def))
    }
}

#[cfg(all(test, feature = "parallel"))]
mod tests {
    use super::{Kept, Prepares, prepare};
    use blaze_expand::{
        Ctx, DefAt, DefSite, Delim, Edition, Export, LocalInner, MacroDefinition, ProcKind,
        TokenKind, TokenStream, lex,
    };
    use blaze_ids::id::{ContentId, ItemKey};
    use blaze_zir::nested::TextualEffect;
    use std::sync::{Arc, Barrier};

    fn def_at() -> DefAt {
        DefAt {
            site: DefSite { krate: blaze_ids::id::CrateItemKey(ContentId([3; 32])), module: None },
            edition: Edition::E2021,
            export: Export::Exported,
            local_inner: LocalInner::No,
            transparency: None,
        }
    }

    #[test]
    fn stage_owns_streams_and_proc_names_after_input_drops()
    -> Result<(), alloc::boxed::Box<dyn core::error::Error>> {
        let owner = Arc::new(Prepares::new());
        let stage = owner.clone();
        let key = ItemKey(ContentId([5; 32]));
        let proc_key = ItemKey(ContentId([6; 32]));
        let at = def_at();
        {
            let input = alloc::string::String::from("$x:expr");
            let params = lex(&input, at.edition)?;
            let body = lex(&input[..2], at.edition)?;
            owner.keep(
                key,
                MacroDefinition::macro2(Some(params), body, at).with_library_macro(true),
            );
            let derive = MacroDefinition::proc_macro(
                at.site.krate,
                ProcKind::Derive,
                "Encode",
                &["skip", "rename"],
                at,
            )?;
            owner.keep(proc_key, derive);
        }
        drop(owner);
        let Some(Kept::Prepared(program)) = stage.get(key) else {
            panic!("missing prepared macro");
        };
        let def = program.def();
        assert!(def.is_library_macro());
        assert_eq!(def.body(), &lex("$x", at.edition)?);
        assert_eq!(def.params(), Some(&lex("$x:expr", at.edition)?));
        let derive = stage.get(proc_key).ok_or("missing derive macro")?.def();
        assert_eq!(derive.proc_name(), Some("Encode"));
        assert!(derive.helpers().eq(["skip", "rename"]));
        assert!(!derive.is_library_macro());
        Ok(())
    }

    #[test]
    fn cache_keeps_the_original_compile_refusal()
    -> Result<(), alloc::boxed::Box<dyn core::error::Error>> {
        let cache = Prepares::new();
        let at = def_at();
        let key = ItemKey(ContentId([7; 32]));
        let mut unbalanced = TokenStream::new();
        unbalanced.push(TokenKind::Open(Delim::Paren), "", Ctx::root(at.edition))?;
        let invalid = MacroDefinition::rules(unbalanced, at);
        let expected = prepare(&invalid).err().expect("unbalanced rules must fail preparation");
        let first = cache.keep(key, invalid);
        let next = cache.keep(key, MacroDefinition::rules(lex("() => {};", at.edition)?, at));
        let Kept::Failed { def, error } = next else {
            panic!("compile refusal was replaced");
        };
        assert_eq!(error, expected);
        assert!(core::ptr::eq(def, first.def()));
        assert_eq!(cache.len(), 1);
        Ok(())
    }

    #[test]
    fn sharded_prepares_caches_consistently_across_threads() {
        let stage = Prepares::new();
        let barrier = Barrier::new(8);
        let macro_key = ItemKey(ContentId([8; 32]));
        let mut keys = [ItemKey(ContentId([0; 32])); 128];
        for (i, key) in (0u64..).zip(keys.iter_mut()) {
            *key = ItemKey(ContentId::of("sharded-prepares-test", &i.to_le_bytes()));
        }
        let check = |worker| {
            let at = def_at();
            let body = alloc::format!("() => {{ {worker} }};");
            let def = MacroDefinition::rules(lex(&body, at.edition).unwrap(), at);
            barrier.wait();
            let Kept::Prepared(compiled) = stage.keep(macro_key, def) else {
                panic!("expected compiled rules");
            };
            for (idx, &key) in keys.iter().enumerate() {
                let declares_struct = idx % 2 == 0;
                let (body, expected) = if declares_struct {
                    ("() => { pub struct S; };", TextualEffect::Never)
                } else {
                    ("($x:expr) => { $x + 1 };", TextualEffect::IfInputMay)
                };
                assert_eq!(stage.may_declare(key, &[body]), declares_struct);
                let eff =
                    stage.textual_effect(key, "m", false, crate::task::MacroBody::Rules(body));
                assert_eq!(eff.effect, expected);
            }
            compiled
        };
        std::thread::scope(|scope| {
            let mut workers =
                (0..8).map(|i| scope.spawn(move || check(i))).collect::<alloc::vec::Vec<_>>();
            let first = workers.pop().unwrap().join().unwrap();
            for worker in workers {
                assert!(core::ptr::eq(first, worker.join().unwrap()));
            }
            let Some(Kept::Prepared(kept)) = stage.get(macro_key) else {
                panic!("missing shared program");
            };
            assert!(core::ptr::eq(kept, first));
        });
        assert_eq!(stage.declares.len(), keys.len());
        assert_eq!(stage.textual_effects.len(), keys.len());
        assert_eq!(stage.len(), 1);
    }
}
