//! The new front end of the ladder's runner (README, "For a successor lane (03:30)"): the
//! checker's `World` over every crate's names as the names library (blaze-scope) resolved them.
//! It holds no lookup rule of its own (rule 30): every path goes through [`crate::resolve`],
//! every impl and lang item comes from the library's tables.
//!
//! | module | what |
//! |---|---|
//! | [`texts`] | the one text table: the user's files first, then every crate's files and expansions |
//! | [`keys`] | the one map between library keys (32 bytes) and checker keys (16 bytes); members' keys |
//! | [`index`] | every impl and lang item, from the library's tables |
//! | [`types`] | a written type to a portable one through the resolver; `Why::Need` for a head not lowered yet |

pub(crate) mod adt_facts;
pub mod adt_outlives;
pub mod adt_variance;
pub mod alloc_shim;
pub(crate) mod anon;
pub mod asks;
mod async_output;
mod back_needs;
pub(crate) mod block_crates;
pub mod block_traits;
pub(crate) mod block_type_uses;
pub mod body;
mod body_const_gaps;
pub mod body_host;
#[cfg(test)]
mod body_host_include_tests;
pub mod body_left;
pub mod body_reads;
pub mod body_scopes;
pub(crate) mod borrow_reads;
pub mod borrows;
pub(crate) mod borrows_nested;
pub mod borrows_print;
pub(crate) mod borrows_unmade;
mod bound_kids;
pub mod buckets;
/// The soft-float routines (`__addtf3` ..) bound from the program's compiler_builtins
/// (INTRINSICS.md 3.5, P5b).
pub mod builtins_shim;
pub mod by_origin;
pub(crate) mod call_generics;
pub mod check;
pub(crate) mod code_id;
mod const_args_in_bounds;
pub mod const_at;
mod const_drop;
mod const_enum;
pub mod const_fn_fact;
pub(crate) mod const_inherent;
mod const_open;
mod const_param_ty;
pub(crate) mod const_project;
pub(crate) mod const_qpath;
pub(crate) mod const_select;
mod const_words;
pub mod consts;
pub(crate) mod coroutine_needs;
pub(crate) mod coroutine_recipes;
pub(crate) mod coroutines;
pub mod drop_with;
pub(crate) mod dyn_ty;
pub(crate) mod exact_interior;
pub mod expansion_origin;
pub mod export_shim;
pub mod fill;
pub(crate) mod fmt_template;
pub(crate) mod fn_attrs;
pub mod foreign_closures;
mod foreign_head;
pub(crate) mod foreign_locals;
pub(crate) mod gat;
mod gat_bounds;
pub mod glob_uses;
pub mod head_record;
pub(crate) mod head_text;
pub mod heads;
pub(crate) mod heads_regions;
pub mod index;
pub(crate) mod inline_for;
pub(crate) mod inspect;
#[cfg(test)]
pub(crate) mod inspect_view;
pub mod internal_symbol;
pub(crate) mod intrinsic_rule;
pub mod keys;
pub mod langs;
#[cfg(test)]
mod lifetime_shadow_tests;
pub mod lifetimes;
pub mod linked;
pub(crate) mod links;
pub(crate) mod llvm_intrinsic;
pub mod locals;
pub mod lower_made;
mod member_names;
#[cfg(test)]
mod method_probe_tests;
pub mod nested_exports;
pub(crate) mod on_unimplemented;
pub mod opaque_auto;
pub(crate) mod own_trait;
pub(crate) mod panic_entry;
pub(crate) mod parametric;
pub(crate) mod pattern_ty;
pub mod poly_canon;
pub(crate) mod preds;
pub mod program;
pub mod project;
pub mod project_records;
pub mod reach;
pub mod reads;
pub mod receiver;
pub mod rows;
pub(crate) mod rpitit;
pub mod scope_table;
pub mod scoped;
// D189 point 4: the surface pass over the finished module names.
mod self_size;
pub mod shared_keys;
pub mod source;
pub mod spell;
pub(crate) mod stalled_goals;
pub mod start;
pub(crate) mod statics;
pub mod surface_names;
pub mod tables;
pub mod tait;
pub(crate) mod test_entry;
pub(crate) mod texts;
mod type_expand;
pub(crate) mod type_name;
pub mod types;
pub(crate) use types::target_layout;
/// An E0425 finding's words.
mod path_miss_shown;
pub mod world_items;
/// The world's E0425 answer: the segment a body path stopped at.
mod world_path_miss;
/// The note an E0425 carries when the path's written `std` is bstd.
pub(crate) mod world_paths;
pub use path_miss_shown::MACRO_REFUSED;
mod adt_paths;
/// WHY a census row is left out: the evidence under a build census's `SPLIT` rows.
#[cfg(test)]
pub(crate) mod census_why;
pub(crate) mod header_written;
pub mod item_shown;
/// A token keeps its mark, in an item's head and types (token-mark-F1).
pub mod item_site;
pub mod row_path;
/// What a body's verdict says, as `check` prints it: one home for both paths.
pub mod said;
mod static_shown;
/// A written type that names nothing (E0412).
pub(crate) mod type_miss;
mod witness_spellings;
mod written;

use blaze_scope::resolve::Names;

use crate::refusal::SourceFile;
use crate::resolve::Resolver;

/// A synthetic, target-independent unit may have no width. A malformed
/// declaration must never be mistaken for such a unit.
pub(crate) fn optional_target_layout<'n>(
    names: impl source::NamesSource<'n>,
    module: blaze_ids::id::ItemKey,
) -> Result<Option<blaze_ty::TargetLayout>, &'static str> {
    let atoms = types::module_cfg(names, module)?;
    if atoms.is_empty() { Ok(None) } else { types::layout_from_cfg(atoms).map(Some) }
}

fn target_ptr_bits(target: blaze_ty::TargetLayout) -> blaze_air::checked_arith::TargetPtrBits {
    use blaze_air::checked_arith::TargetPtrBits;
    match target.ptr_bytes {
        blaze_ty::PtrBytes::B4 => TargetPtrBits::Bits32,
        blaze_ty::PtrBytes::B8 => TargetPtrBits::Bits64,
    }
}

#[cfg(test)]
pub(crate) fn build_layout(target: blaze_ty::TargetLayout) -> blaze_build::layout::TargetLayout {
    use blaze_build::layout::{PtrBytes, TargetLayout};
    TargetLayout::new(match target.ptr_bytes {
        blaze_ty::PtrBytes::B4 => PtrBytes::B4,
        blaze_ty::PtrBytes::B8 => PtrBytes::B8,
    })
}

/// Why the front end could not start.
#[derive(Debug)]
pub enum FrontError {
    Texts(texts::TextsError),
    Key(keys::KeyClash),
    Lang(index::LangTwice),
    /// The program's roots name no crate set (linked.rs).
    Roots(linked::RootsError),
}

impl core::fmt::Display for FrontError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            FrontError::Texts(e) => write!(f, "{e}"),
            FrontError::Key(e) => write!(f, "{e}"),
            FrontError::Lang(e) => write!(f, "{e}"),
            FrontError::Roots(e) => write!(f, "{e}"),
        }
    }
}

/// The front end over one program's names, from the source `S` ([`source::NamesSource`]): the
/// names this command solved (`Front2<'n>`, made by [`Front2::new`]) or each crate's records
/// (`Front2<'n, &source::Records>`, made by [`Front2::from_records`]).
pub struct Front2<'n, S = &'n Names<'n>> {
    pub names: S,
    pub resolver: crate::resolve::Paths<S>,
    pub texts: texts::Texts<'n>,
    pub keys: keys::Keys,
    pub index: index::Index<'n>,
    /// The command's frame: what a body's lowering keeps for the command (its local items'
    /// rows and an expansion's text, [`locals`]); a [`heads::Store`] is made over it.
    pub frame: &'n crate::front2::locals::LocalSources,
}

impl<'n> Front2<'n> {
    /// The front end over `names`, the program's crate at index 0 and its files `user` as the
    /// caller gave them: [`Front2::for_program_in`] for the program crate 0 links. `frame` is
    /// the caller's, alive for the command; `alloc` holds the link closure (a bitmap for this
    /// call) and the key map's tables, which live as long as the front end (so `'static`, as
    /// the head store's tables are).
    pub fn new(
        names: &'n Names<'n>,
        frame: &'n crate::front2::locals::LocalSources,
        user: &[SourceFile<'_>],
    ) -> Result<Front2<'n>, FrontError> {
        let linked = linked::Linked::of(names, &[0]).map_err(FrontError::Roots)?;
        Self::for_program_in(names, frame, user, &linked)
    }

    /// The front end over `names` for ONE program, the crates `linked` links (linked.rs), and
    /// its files `user`. Its lang rows are the linked crates' alone (the per-program ones,
    /// `#[global_allocator]` and `#[panic_handler]`, are one per program, not per workspace);
    /// a library-only survey passes the library crates as its roots. Every item, variant and
    /// impl the library keys is filed in the key map here, so a clash stops the program before
    /// any item is lowered. `frame` is the caller's, alive for the command; `keys_alloc`
    /// backs the key map's tables, alive as long as the front end.
    pub fn for_program_in(
        names: &'n Names<'n>,
        frame: &'n crate::front2::locals::LocalSources,
        user: &[SourceFile<'_>],
        linked: &linked::Linked,
    ) -> Result<Front2<'n>, FrontError> {
        let texts = texts::Texts::new(names, user).map_err(FrontError::Texts)?;
        let index = index::Index::new(names, linked).map_err(FrontError::Lang)?;
        let keys = keys::Keys::new_in();
        for (krate, c) in names.crates().iter().enumerate() {
            for (key, _, _) in names.items(krate) {
                keys.item(key).map_err(FrontError::Key)?;
            }
            for vs in c.tables.enums.values() {
                for v in vs.iter() {
                    keys.item(v.key).map_err(FrontError::Key)?;
                }
            }
            for m in names.modules(krate) {
                keys.item(m.key).map_err(FrontError::Key)?;
            }
        }
        for i in index.impls.iter() {
            keys.item(i.key).map_err(FrontError::Key)?;
        }
        Ok(Front2 { names, resolver: Resolver { names }, texts, keys, index, frame })
    }
}

impl<'n> Front2<'n, &'n source::Records<'n>> {
    /// The front end over each crate's records, nothing solved in this command. Per crate it
    /// does NOTHING up front: no key is filed (a key is filed in `keys` when a head or a body
    /// first meets it, where a clash is then reported), no text is listed (`texts` starts
    /// empty), no impl is filed (`buckets::Buckets::lazy_in` files a crate's impls the first
    /// time a question's home admits that crate).
    ///
    /// The one thing read here: the lang rows of `lang_crates` (the crates that can declare a
    /// lang item: core, alloc, std and the program's own, as the driver's crate graph names
    /// them), from their items records, which this opens. A lang item declared in a crate not
    /// listed is not found; two crates declaring one name differently is `FrontError::Lang`.
    /// `keys_alloc` backs the key map's tables, alive as long as the front end.
    ///
    /// A crate with no record, a record that does not read and a question no record answers
    /// are in `records.errors()` (see [`source`]): read it after each body.
    pub fn from_records(
        records: &'n source::Records<'n>,
        frame: &'n crate::front2::locals::LocalSources,
        lang_crates: &[usize],
    ) -> Result<Front2<'n, &'n source::Records<'n>>, FrontError> {
        let index = index::Index::from_source_in(records, lang_crates).map_err(FrontError::Lang)?;
        // The same crates' records (opened just above) say which may write incoherent impls:
        // one fact for the whole graph, so no inherent question opens every crate's record.
        records.name_lang_crates(lang_crates);
        Ok(Front2 {
            names: records,
            resolver: crate::resolve::Paths { names: records },
            texts: texts::Texts::empty(),
            keys: keys::Keys::new_in(),
            index,
            frame,
        })
    }
}

#[cfg(test)]
mod split_outline_tests {
    use blaze_build::layout::{LayoutFacts, Missing, ReprAttrs, ValidRange};
    use blaze_build::{Abi, Adts, BuildError, OverflowChecks, Panic, UbChecks};
    use blaze_typeck::{Adt, ExprId, ItemKey, Name, PTy, PortableTys};

    use crate::crates::{Inputs, Toolchain, UserCrate};
    use crate::front2::program::Front2Program;
    use crate::refusal::SourceFile;
    use crate::seam::FrontEnd;

    const EDITION: &str = "2024";

    /// Thin `blaze_build::Adts` adapter over a resolved [`Front2Program`].
    struct ProgramAdts<'a, 'n>(&'a Front2Program<'n>, blaze_build::layout::TargetLayout);

    impl<'a, 'n> ProgramAdts<'a, 'n> {
        fn new(program: &'a Front2Program<'n>, names: &'n super::Names<'n>) -> Self {
            use super::source::NamesSource;
            let root = crate::must_some(names.root_module(0), "program crate root");
            let target = crate::must_ok(super::target_layout(names, root), "program target");
            Self(program, super::build_layout(target))
        }
    }

    impl LayoutFacts for ProgramAdts<'_, '_> {
        fn adt(&self, key: ItemKey) -> Option<Adt<'_>> {
            self.0.adt(key)
        }

        fn repr(&self, key: ItemKey) -> Result<ReprAttrs, Missing> {
            self.0.repr(key)
        }

        fn discriminant(&self, key: ItemKey, variant: u32) -> Result<Option<i128>, Missing> {
            self.0.discriminant(key, variant)
        }

        fn valid_range(&self, key: ItemKey) -> Result<ValidRange, Missing> {
            self.0.valid_range(key)
        }

        fn normalize(
            &self,
            trait_: ItemKey,
            name: Name,
            args: &[PTy],
            ground: &mut PortableTys<'_>,
        ) -> Result<blaze_build::NormStep, BuildError> {
            match self.0.normalize(trait_, name, args, ground) {
                Ok(Some(t)) => Ok(blaze_build::NormStep::Reduced(t)),
                Ok(None) => Err(BuildError::Projection { trait_, name }),
                Err(e) => Err(BuildError::Select(e)),
            }
        }
    }

    impl Adts for ProgramAdts<'_, '_> {
        fn target_layout(&self) -> blaze_build::layout::TargetLayout {
            self.1
        }

        fn fn_call_sig(&self, item: ItemKey) -> Option<blaze_typeck::FnSig<'_>> {
            self.0.sig(self.0.fn_index(item)?)
        }

        fn call_arg_binding(
            &self,
            owner: ItemKey,
            call: ExprId,
        ) -> Option<&blaze_typeck::ArgBindingPlan> {
            self.0.call_arg_binding(owner, call)
        }

        fn fn_param_default(
            &self,
            item: ItemKey,
            slot: usize,
        ) -> Option<blaze_build::ParamDefault> {
            self.0.fn_param_default(item, slot)
        }

        fn adt(&self, key: ItemKey) -> Option<Adt<'_>> {
            self.0.adt(key)
        }

        fn facts(&self) -> &dyn LayoutFacts {
            self
        }

        fn overflow_checks(&self) -> OverflowChecks {
            OverflowChecks::Off
        }

        fn ub_checks(&self) -> UbChecks {
            UbChecks::Off
        }

        fn panic(&self) -> Panic {
            Panic::Abort
        }

        fn int_lit(&self, owner: ItemKey, expr: ExprId) -> Option<u128> {
            self.0.int_lit(owner, expr)
        }

        fn drop_impl(
            &self,
            _: PTy,
            _: &mut PortableTys<'_>,
        ) -> Result<Option<ItemKey>, BuildError> {
            Ok(None)
        }

        fn abi(&self, item: ItemKey) -> Option<Abi> {
            self.0.fn_abi(item)
        }

        fn fn_sig_meta(&self, item: ItemKey) -> blaze_build::FnSigMeta<'_> {
            self.0.fn_sig_meta(item)
        }
    }

    fn path_matches(path: &str, name: &str) -> bool {
        path == name || path.strip_suffix(name).is_some_and(|prefix| prefix.ends_with("::"))
    }
    #[test]
    fn parsed_cold_variants_select_the_split_outline_abi() {
        use blaze_build::abi_split_result::{SplitColdVariantAbi, SplitColdVariantPlan};
        use blaze_build::layout::{LayoutCx, Layouts};
        use blaze_build::{MonoOutlineTarget, UsingCapList, mono_outline_instance};
        use blaze_typeck::{List, PNode};

        let source = r#"#![feature(no_core, lang_items)]
            #![no_core]
            #[lang = "sized"] trait Sized {}
            #[lang = "copy"] trait Copy {}
            enum MyRes { Fast(u64), #[cold] Slow([u64; 16]) }
            enum Plain { Fast(u64), Slow([u64; 16]) }
            enum Rev { #[cold] Slow([u64; 16]), Fast(u64) }
            fn forward() -> MyRes { MyRes::Fast(1) }
            fn plain() -> Plain { Plain::Fast(2) }
            fn reverse() -> Rev { Rev::Fast(3) }
            fn main() {
                let _ = forward();
                let _ = plain();
                let _ = reverse();
            }
        "#;
        let tc = Toolchain::none();
        let root = "/split/src/main.rs";
        let files = [(root.to_owned(), source.to_owned())];
        let user = UserCrate {
            name: "split",
            dir: "/split/",
            root,
            files: &files,
            edition: crate::must_ok(edition::PackageEdition::of_manifest(EDITION), "blaze edition"),
            panic: Panic::Abort,
        };
        let inputs = crate::must_ok(Inputs::new(&user, &tc), "inputs");
        let crates = inputs.crates();
        let names = crate::must_ok(inputs.resolve(&crates), "resolve names");
        let sources = [SourceFile { path: "src/main.rs", text: source }];
        let frame = crate::front2::locals::LocalSources::default();
        let program =
            crate::must_ok(Front2Program::new(&names, &frame, &sources), "front2 program");
        let facts = ProgramAdts::new(&program, &names);
        for (name, cold) in [("forward", Some(1)), ("plain", None), ("reverse", Some(0))] {
            let idx = (0..program.fn_count())
                .find(|&i| {
                    path_matches(
                        crate::must_some(program.function(i), "function in program").path,
                        name,
                    )
                })
                .unwrap_or_else(|| panic!("missing {name}"));
            let sig = crate::must_some(program.sig(idx), "function signature");
            let Ok(PNode::Adt(key, _)) = sig.types.node(sig.output) else {
                panic!("{name}: expected enum")
            };
            let adt = crate::must_some(program.adt(key), "enum head");
            assert_eq!(adt.variants.len(), 2);
            for (i, variant) in adt.variants.iter().enumerate() {
                assert_eq!(variant.is_cold, Some(i) == cold, "{name} variant {i}");
            }
            let mut ground = PortableTys::new();
            let result = crate::must_ok(ground.intern(PNode::Adt(key, List::EMPTY)), "ground enum");
            let function = crate::must_some(program.function(idx), "function in program");
            let outline = crate::must_ok(
                mono_outline_instance(
                    MonoOutlineTarget {
                        owner: function.key,
                        region_index: 0,
                        region_key: ItemKey(109),
                        caps: UsingCapList::EMPTY,
                    },
                    &mut ground,
                ),
                "outline",
            );
            let mut layouts = Layouts::with_target_layout_in(facts.target_layout());
            let mut cx = LayoutCx { ground: &mut ground, facts: &facts };
            let plan = crate::must_ok(
                SplitColdVariantPlan::new(
                    SplitColdVariantAbi::NativePair,
                    outline,
                    function.abi,
                    result,
                    &mut layouts,
                    &mut cx,
                ),
                "plan split",
            );
            assert_eq!(plan.is_some(), cold.is_some(), "{name}");
        }
    }
}
