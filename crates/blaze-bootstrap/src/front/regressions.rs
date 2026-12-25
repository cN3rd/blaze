//! Exercise the same name resolution, signature passes and body checker as the binary.
//! The core crate, optional caller and minimal sysroot manifest live in memory.
use blaze_build::layout::Layouts;
use blaze_consteval::{Codes, ConstWorld, FnKind};
use blaze_id::{ContentId, CrateItemKey};
use blaze_scope::graph::{CrateId, Sysroot};
use blaze_scope::resolve::{CrateInput, SourceTexts, resolve_crates};
use blaze_scope::task::Serial;
use blaze_ty::effect_ty::{EffectRow, EffectSet};
use blaze_typeck::{ItemKey, Name, PortableTys};
use blaze_unit_graph::{Implicit, Prelude, StdIs};

use super::{BootstrapWorld, CodeCrate, ConstPurityVerdict, ConstUsingCaps, LoweredFnSig, WorldLayoutFacts};
use crate::error::BootstrapError;
use crate::graph::ExtraCrateEnvs;
use crate::guarded::Buffer;
use crate::scope::BodyLocations;
use crate::{must_ok, must_some};

#[cfg(test)]
mod pointer_macros;

const ROOT: &str = "/core/lib.bl";

struct Source {
    core: &'static str,
    caller: Option<&'static str>,
}

impl<'a> SourceTexts<'a> for Source {
    fn read(&self, krate: usize, path: &str) -> Option<&'a str> {
        if krate == 0 && path == ROOT {
            Some(self.core)
        } else if krate == 1 && path == "/caller/lib.rs" {
            self.caller
        } else {
            None
        }
    }
}

fn implicit() -> Implicit {
    Implicit { std: StdIs::Rust, prelude: Prelude::Rust(edition::Edition::Edition2024), proc_macro: false }
}

// UnitCrates builds the feature-dependent fields of CrateInput. Its sysroot
// lookup needs all five library roles even for a graph with no workspace units.
fn fixture_manifest(triple: &str, core_edition: &'static str, alloc: blaze_own::Alloc<'_>) -> blaze_own::cap::Vec<u8> {
    use blaze_toolchain::record::{CrateIn, TargetIn, UnitIn, write};
    use blaze_toolchain::{ImplicitSysroot, Role, UnitKind};

    let library = |name: &'static str, role, digest| CrateIn {
        name, version: "0.0.0", edition: if role == Role::Core { core_edition } else { "2024" },
        lib: name, root: "src/lib.rs", dir: name,
        role, pack_kind: 3, pack_len: 1, pack: [digest; 32],
    };
    let crates = [
        library("core", Role::Core, 1),
        library("alloc", Role::Alloc, 2),
        library("std", Role::Std, 3),
        library("proc_macro", Role::ProcMacro, 4),
        library("bstd", Role::Library, 5),
    ];
    let units = [0, 1, 2, 3, 4].map(|krate| UnitIn {
        krate, kind: UnitKind::Lib, for_host: false, root: "src/lib.rs",
        features: &[], deps: &[], sysroot: ImplicitSysroot::None,
    });
    let target = TargetIn { triple, units: &units, cfg: &[] };
    must_ok(write(&crates, &[target], alloc), "write fixture manifest")
}

fn with_fixture_units(
    core_edition: &'static str,
    inspect: impl for<'a> FnOnce(&'a blaze_scope::units::UnitCrates<'a>, blaze_own::Bump<'a>),
) {
    use blaze_manifest::lock::Lock;
    use blaze_own::{DropWith, LinearGuard};
    use blaze_scope::units::unit_crates;
    use blaze_toolchain::ToolchainView;
    use blaze_unit_graph::{Resolver, UnitGraph, scratch};

    let arena = blaze_own::HeapArena::new();
    let bump = arena.bump();
    let alloc = bump.alloc();
    let triple = "aarch64-apple-darwin";
    let bytes = LinearGuard::new(fixture_manifest(triple, core_edition, alloc), |v| v.drop_with(alloc));
    let id = ToolchainView::id_of_bytes(bytes.as_slice());
    let manifest = must_ok(ToolchainView::open(bytes.as_slice(), id), "open fixture manifest");
    let lock = must_ok(Lock::read(b"version = 4\n", alloc), "read fixture lock");
    let graph = UnitGraph {
        units: scratch(alloc), resolver: Resolver::V3, meta: scratch(alloc), left_out: scratch(alloc),
    };
    let units = must_ok(unit_crates(&graph, &lock, &[], manifest, triple, alloc), "build fixture units");
    inspect(&units, bump);
}

fn lower(
    source: &'static str,
    caller: Option<&'static str>,
    inspect: impl FnOnce(Result<BootstrapWorld<'_, '_>, BootstrapError<'_>>),
) {
    with_fixture_units("2024", |units, bump| {
        let core = must_some(units.inputs().first().copied(), "fixture core");
        lower_in(core, bump, source, caller, inspect);
    });
}

fn lower_in<'a>(
    core: CrateInput<'a>,
    bump: blaze_own::Bump<'a>,
    source: &'static str,
    caller: Option<&'static str>,
    inspect: impl FnOnce(Result<BootstrapWorld<'_, '_>, BootstrapError<'_>>),
) {
    let alloc = bump.alloc();
    let sources = Source { core: source, caller };
    let extra = ExtraCrateEnvs { by_crate: &[] };
    // The .bl suffix enables syntax independently of the edition's semantic defaults.
    let input = CrateInput {
        key: CrateItemKey(ContentId::of("bootstrap test core", source.as_bytes())),
        implicit: implicit(),
        root: ROOT,
        shown_from: "/core",
        cfg: &[],
        ..core
    };
    let mut inputs = Buffer::new_in(alloc);
    inputs.push(input);
    if let Some(text) = caller {
        inputs.push(CrateInput {
            name: "caller",
            key: CrateItemKey(ContentId::of("bootstrap test caller", text.as_bytes())),
            root: "/caller/lib.rs",
            shown_from: "/caller",
            implicit: implicit(),
            deps: &[("core", 0)],
            ..input
        });
    }
    let sysroot = Sysroot { core: Some(CrateId(0)), ..Sysroot::default() };
    let resolved = must_ok(resolve_crates(&inputs, sysroot, &sources, &Serial, bump), "resolve fixture");
    let names = bump.alloc_val(resolved);
    let mut locations = BodyLocations::new(names);
    let mut code = Buffer::new_in(alloc);
    for krate in names.crates().iter() {
        must_ok(locations.index_files(krate), "index fixture");
        code.push(CodeCrate::new(krate.key.0, alloc));
    }
    let linked = Buffer::from_elem_in(true, inputs.len(), alloc);
    inspect(BootstrapWorld::from_linked(
        names, usize::from(caller.is_some()), &sources, &extra, bump, locations, &linked, code,
    ));
}

fn with_world(source: &'static str, inspect: impl FnOnce(&mut BootstrapWorld<'_, '_>)) {
    lower(source, None, |result| {
        let mut world = must_ok(result, "lower fixture");
        inspect(&mut world);
    });
}

fn item(world: &BootstrapWorld<'_, '_>, name: &str) -> ItemKey {
    let found = world.items.iter().find_map(|(&key, info)| (info.name == Some(name)).then_some(key));
    must_some(found, name)
}

fn signature<'w, 'n>(world: &'w BootstrapWorld<'_, 'n>, name: &str) -> &'w LoweredFnSig<'n> {
    must_some(world.fn_sigs.get(&item(world, name)), name)
}

fn check<'n>(world: &mut BootstrapWorld<'_, 'n>, name: &str) -> Result<(), BootstrapError<'n>> {
    let key = item(world, name);
    let mut ground = PortableTys::new_in(world.alloc);
    let mut layouts = Layouts::new_in(world.alloc);
    let mut codes = Codes::new_in(world.alloc);
    world.ensure_body_checked(key, &mut ground, &mut layouts, &mut codes)
}

#[test]
fn intrinsic_fallback_and_panic_use_declarations() {
    with_world(r#"#![no_core]
        #[rustc_intrinsic] const fn future_builtin() {}
        #[rustc_intrinsic] fn other_builtin();
        #[lang = "panic_const_add_overflow"] fn renamed() {}
        fn panic_fmt() {}
    "#, |world| {
        assert!(matches!(world.const_kind(item(world, "future_builtin")), FnKind::Const));
        assert!(matches!(world.const_kind(item(world, "other_builtin")), FnKind::UnknownIntrinsic));
        assert!(matches!(world.const_kind(item(world, "renamed")), FnKind::Panic));
        assert!(matches!(world.const_kind(item(world, "panic_fmt")), FnKind::NotConst));
    });
}

#[test]
fn pointer_bounds_follow_input_slots() {
    with_world("#![no_core]
        type Callback<T = fn() / {block}> = T;
        type Handler = pure fn();
        fn apply(x: u8, f: pure fn(), g: fn() / {panic}, h: fn()) {}
        fn aliases(f: Callback, g: Callback<fn() / {panic}>, h: Callback<fn()>, k: Handler) {}
    ", |world| {
        let sig = signature(world, "apply");
        assert_eq!(sig.fn_ptr_effects.as_slice(), &[(1, EffectSet::PURE), (2, EffectSet::PANIC)]);
        let aliases = signature(world, "aliases");
        assert_eq!(aliases.fn_ptr_effects.as_slice(), &[
            (0, EffectSet::BLOCK), (1, EffectSet::PANIC), (3, EffectSet::PURE),
        ]);
    });
}

#[test]
fn unstable_const_calls_use_the_enclosing_function() {
    with_world(r#"#![no_core]
        #[rustc_const_unstable(feature = "unstable_f", issue = "1", implied_by = "umbrella")]
        const fn restricted() {}
        const fn denied() { restricted() }
        #[rustc_allow_const_fn_unstable(umbrella)]
        const fn permitted() { restricted() }
    "#, |world| {
        let restricted = item(world, "restricted");
        let facts = WorldLayoutFacts::new(world, world.alloc);
        assert_eq!(
            facts.const_unstable_denied(item(world, "denied"), restricted),
            Some(Name::of("unstable_f"))
        );
        assert_eq!(facts.const_unstable_denied(item(world, "permitted"), restricted), None);
        must_ok(check(world, "permitted"), "allowed unstable call");
        let Err(BootstrapError::Typeck(message)) = check(world, "denied") else {
            panic!("expected a const stability diagnostic")
        };
        assert!(message.as_str().contains("UnstableConstFn"), "{message}");
    });
}

#[test]
fn body_annotations_cannot_erase_callback_bounds() {
        with_world("#![no_core]
            type Quiet = fn() / {};
            fn noisy() / {panic} {}
            fn consume<T>(value: T) {}
            fn probe() { let bad: Quiet = noisy; }
            fn cast() { let bad = noisy as Quiet; }
            fn explicit() { consume::<Quiet>(noisy); }
        ", |world| {
            for name in ["probe", "cast", "explicit"] {
                let Err(BootstrapError::Front(message)) = check(world, name) else {
                    panic!("expected a bounded body annotation refusal in {name}")
                };
                assert!(message.as_str().contains("function pointer effect bounds in body annotations"), "{message}");
            }
        });
}

#[test]
fn unmarked_rust_pointers_accept_ordinary_functions_and_closures() {
    with_world("#![no_core]
        fn take(f: fn()) { f(); }
        fn ordinary() {}
        fn probe() { take(ordinary); take(|| ordinary()); }
    ", |world| {
        must_ok(check(world, "take"), "unmarked Rust pointer call");
        must_ok(check(world, "probe"), "ordinary Rust callbacks");
    });
}

fn assert_refusal(source: &'static str, expected: &str) {
    lower(source, None, |result| {
        let Err(BootstrapError::Front(message)) = result else {
            panic!("expected front-end refusal for {source}")
        };
        // The surrounding item key and item-relative range vary with the fixture.
        let reason = message.as_str().split_once("Form { what: \"")
            .and_then(|(_, rest)| rest.split_once("\", range: "))
            .map(|(what, _)| what);
        assert_eq!(reason, Some(expected), "{source}: {message}");
    });
}

#[test]
fn callback_bounds_cover_const_and_static_initializers_and_reads() {
        with_world("#![no_core]
            type Quiet = fn() / {};
            fn quiet() / {} {}
            fn noisy() / {panic} {}
            const BAD: Quiet = noisy;
            static BAD_STATIC: Quiet = noisy;
            const OK: Quiet = quiet;
            static OK_STATIC: Quiet = quiet;
            const FORWARDED: Quiet = OK;
            static LOUD: fn() / {panic} = noisy;
            fn invoke() / {} { OK(); OK_STATIC(); }
            fn denied() -> Quiet { LOUD }
        ", |world| {
            assert!(world.has_bounded_fn_ptrs);
            for name in ["OK", "OK_STATIC", "FORWARDED", "LOUD", "invoke"] {
                must_ok(check(world, name), name);
            }
            for name in ["BAD", "BAD_STATIC", "denied"] {
                let Err(BootstrapError::Typeck(message)) = check(world, name) else {
                    panic!("expected callback bound violation in {name}")
                };
                assert!(message.as_str().contains("first Mismatch at"), "{message}");
            }
        });
}

#[test]
fn mutable_static_callback_bounds_require_write_checks() {
    lower("#![no_core]
        type Quiet = fn() / {};
        fn quiet() / {} {}
        static mut SLOT: Quiet = quiet;
    ", None, |result| {
        let Err(BootstrapError::Front(message)) = result else {
            panic!("expected refusal of a mutable bounded callback")
        };
        assert!(message.as_str().contains("cannot enforce callback bounds on writes"), "{message}");
    });
}

#[test]
fn alias_substitution_preserves_only_root_callback_bounds() {
    for source in [
        "#![no_core]\ntype Caller<T> = fn(T); fn invoke(k: Caller<fn() / {}>) {}",
        "#![no_core]\ntype Caller<T = fn() / {}> = fn(T); fn invoke(k: Caller) {}",
        "#![no_core]\ntype Caller<T> = fn(T); type Via<T> = Caller<T>; type Bad = Via<fn() / {}>;",
        "#![no_core]\ntype Pick<T, U = T, V = fn(U)> = V; fn invoke(k: Pick<fn() / {}>) {}",
        "#![no_core]\ntype Pick<T = fn() / {}, U = (T,)> = U; fn invoke(k: Pick) {}",
    ] {
        assert_refusal(source, "nested function pointer effect bounds are unsupported");
    }
    with_world("#![no_core]
        type Id<T> = T;
        type Pick<T, U = T> = U;
        fn accept(a: Id<fn() / {}>, b: Pick<Id<fn() / {panic}>>) {}
    ", |world| {
        assert_eq!(signature(world, "accept").fn_ptr_effects.as_slice(), &[
            (0, EffectSet::PURE), (1, EffectSet::PANIC),
        ]);
    });
}

#[test]
fn composite_callback_bounds_are_refused_before_erasure() {
    for source in [
        "#![no_core]\ntype Quiet = fn() / {}; fn noisy() / {panic} {} const BAD: [Quiet; 1] = [noisy];",
        "#![no_core]\ntype Quiet = fn() / {}; fn probe(x: (Quiet,)) {}",
        "#![no_core]\ntype Quiet = fn() / {}; fn probe(x: &[Quiet]) {}",
        "#![no_core]\ntype Quiet = fn() / {}; fn probe(x: &Quiet) {}",
        "#![no_core]\ntype Quiet = fn() / {}; fn probe(x: &mut Quiet) {}",
        "#![no_core]\ntype Quiet = fn() / {}; fn probe(x: *const Quiet) {}",
        "#![no_core]\ntype Quiet = fn() / {}; fn probe(x: *mut Quiet) {}",
        "#![no_core]\ntype Quiet = fn() / {}; struct Wrap<T>(T); fn probe(x: Wrap<Quiet>) {}",
        "#![no_core]\ntype Quiet = fn() / {}; trait Use<T> {} fn probe<T: Use<Quiet>>() {}",
        "#![no_core]\ntype Quiet = fn() / {}; struct Wrap { callback: Quiet }",
    ] {
        assert_refusal(source, "nested function pointer effect bounds are unsupported");
    }
}
