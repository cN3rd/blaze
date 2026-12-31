//! By-need held-body solves avoid building a crate's entire module tree and produce
//! the same record bytes as the whole-tree control.
//!
//! Needs the installed toolchain under `$HOME/.blaze/toolchain`.

use core::fmt::Write as _;

use blaze_ladder::crates::{DirShelf, Inputs, Toolchain, UserCrate};
use blaze_scope::body_scope::body_scope_in;
use blaze_scope::graph::{CrateId, Sysroot};
use blaze_scope::prepares::Prepares;
use blaze_scope::resolve::{
    BodyDeps, CrateInput, CrateNames, Names, ReachPlant, ReadTree, ScopeStorage, SourceTexts,
    resolve_crates,
};
use blaze_scope::surface::BlockScopes;
use blaze_scope::task::{Par, Serial};

/// The modules of the large crate and of its twin.
const MODULES: usize = 256;
const FEW_MODULES: usize = 4;
/// The held bodies of each.
const BODIES: usize = 24;

struct Bodies;

impl Par for Bodies {
    fn map<T, F: Fn(usize) -> T>(&self, n: usize, f: F, out: &mut Vec<T>) {
        Serial.map(n, f, out);
    }

    fn block_scopes(&self) -> BlockScopes {
        BlockScopes::Bodies
    }
}

/// `up`'s text: `modules` modules, each with a glob of the root (so a body's lookups read
/// finished scopes), and `BODIES` held bodies.
fn text(modules: usize) -> String {
    let mut t = String::from("pub trait Tr { fn get(&self) -> u8; }\npub use m0::*;\n");
    for m in 0..modules {
        let _ = writeln!(
            t,
            "pub mod m{m} {{ pub use super::Tr; pub struct S{m}; pub fn g{m}() {{}} }}"
        );
    }
    for b in 0..BODIES {
        let _ = writeln!(
            t,
            "pub fn f{b}() -> u8 {{ struct Local; impl Tr for Local {{ fn get(&self) -> u8 {{ {b} }} }} Local.get() }}"
        );
    }
    t.push_str("pub fn main() {}\n");
    t
}

/// `up` of `modules` modules resolved under `Bodies`, everything a body's solve takes, leaked
/// for the test's life.
struct Up {
    crates: &'static [CrateInput<'static>],
    inputs: &'static Inputs<'static>,
    c: &'static CrateNames<'static>,
    deps: &'static BodyDeps<'static, 'static>,
    tree: &'static ReadTree<'static>,
    prepares: Prepares,
}

fn up(modules: usize) -> Up {
    up_with(modules, 0)
}

/// `up` of `modules` inline modules and `file_mods` more modules each in its own file
/// (`mod f{i};`, `/up/src/f{i}.rs`).
fn up_with(modules: usize, file_mods: usize) -> Up {
    let home_dir = crate::must_ok(std::env::var("HOME"), "HOME is set");
    let shelf = format!("{home_dir}/{}", blaze_paths::home::TOOLCHAIN);
    let tc: &'static Toolchain = Box::leak(Box::new(
        Toolchain::open(&mut DirShelf::new(shelf.clone()))
            .unwrap_or_else(|e| panic!("the toolchain at {shelf}: {e}")),
    ));
    let edition = crate::must_ok(edition::PackageEdition::of_manifest("2021"), "a known edition");
    let mut root = text(modules);
    let mut list = Vec::new();
    for i in 0..file_mods {
        let _ = writeln!(root, "pub mod f{i};");
        list.push((format!("/up/src/f{i}.rs"), format!("pub fn h{i}() {{}}\n")));
    }
    list.insert(0, ("/up/src/main.rs".to_string(), root));
    let files: &'static [(String, String)] = Box::leak(list.into_boxed_slice());
    let up: &'static UserCrate<'static> = Box::leak(Box::new(UserCrate {
        name: "up",
        dir: "/up/",
        root: "/up/src/main.rs",
        files,
        edition,
        panic: blaze_build::Panic::Unwind,
    }));
    let inputs: &'static Inputs<'static> =
        Box::leak(Box::new(Inputs::new(up, tc).unwrap_or_else(|e| panic!("the crates: {e}"))));
    let crates: &'static [CrateInput<'static>] = Vec::leak(inputs.crates());
    let at = |name: &str| {
        crates
            .iter()
            .position(|c| c.name == name)
            .map(|i| CrateId(crate::must_ok(u32::try_from(i), "few crates")))
    };
    let sysroot = Sysroot {
        core: at("core"),
        alloc: at("alloc"),
        std: at("std"),
        proc_macro: at("proc_macro"),
    };
    let storage = &*Box::leak(Box::new(ScopeStorage::default()));
    let names: &'static Names<'static> = Box::leak(Box::new(
        resolve_crates(crates, sysroot, &inputs.texts(), &Bodies, storage)
            .unwrap_or_else(|e| panic!("resolve_crates under Bodies: {e}")),
    ));
    let c = names.crates()[0];
    assert_eq!(c.bodies.len(), BODIES, "every `f` is held under Bodies (its block writes an item)");
    let deps: &'static BodyDeps<'static, 'static> =
        Box::leak(Box::new(BodyDeps::of_names(names, 0)));
    let tree: &'static ReadTree<'static> = Box::leak(Box::new(
        ReadTree::of(c, storage).unwrap_or_else(|e| panic!("up's tree record: {e:?}")),
    ));
    let prepares = Prepares::new();
    Up { crates, inputs, c, deps, tree, prepares }
}

/// `up`'s texts with each body solve making its crate's whole module tree at its load
/// ([`ReachPlant::WholeTree`]): the CONTROL of the by-need load (rule 23, the cause put back).
struct WholeTree<'t>(blaze_ladder::crates::Texts<'t>);

impl<'t> SourceTexts<'t> for WholeTree<'t> {
    fn read(&self, krate: usize, path: &str) -> Option<&'t str> {
        self.0.read(krate, path)
    }

    fn reach_plant(&self) -> ReachPlant {
        ReachPlant::WholeTree
    }
}

/// Every held body of `up` solved once: each body's "modules made for body solves"
/// (`BodySolved::made_outside`) and its record's bytes; `whole` puts the whole-tree load back.
fn made(up: &Up, whole: bool) -> (Vec<usize>, Vec<Vec<u8>>) {
    let storage = &*Box::leak(Box::new(ScopeStorage::default()));
    let whole_tree = WholeTree(up.inputs.texts());
    let mut made = Vec::new();
    let mut records = Vec::new();
    for held in up.c.bodies.iter() {
        let scope = if whole {
            body_scope_in(
                up.tree,
                up.deps,
                &up.crates[0],
                0,
                *held,
                &whole_tree,
                &up.prepares,
                storage,
            )
        } else {
            body_scope_in(
                up.tree,
                up.deps,
                &up.crates[0],
                0,
                *held,
                &up.inputs.texts(),
                &up.prepares,
                storage,
            )
        }
        .unwrap_or_else(|e| panic!("body_scope: {e}"));
        made.push(scope.solved.made_outside);
        records.push(scope.write().unwrap_or_else(|e| panic!("write: {e:?}")));
    }
    (made, records)
}

/// The modules made for body solves: a body's solve makes its module's chain (`up`'s root)
/// and what its lookups reach (the root's glob source `m0`), never its crate's tree
/// (blaze-scope cells/mod.rs `Cells::load_body`). Each body makes as many at [`MODULES`]
/// modules as at [`FEW_MODULES`], and its record is byte for byte the whole-tree load's.
/// CONTROL (rule 23): the whole-tree load put back makes every module of `up` for every
/// body, so its count per body grows with the modules. NEGATIVE TWIN: at [`FEW_MODULES`] the
/// two loads are near (the tree is small).
#[test]
fn a_body_solve_makes_its_chain_and_reads_not_its_crate_s_tree() {
    let many = up(MODULES);
    let few = up(FEW_MODULES);
    let (by_need, records) = made(&many, false);
    let (whole, whole_records) = made(&many, true);
    let (few_by_need, _) = made(&few, false);
    let (few_whole, _) = made(&few, true);
    let sum = |v: &[usize]| v.iter().sum::<usize>();
    println!(
        "{MODULES} modules: modules made for body solves: {}; bodies: {BODIES} (whole tree: {}); {FEW_MODULES} modules: {} (whole tree: {})",
        sum(&by_need),
        sum(&whole),
        sum(&few_by_need),
        sum(&few_whole)
    );
    assert_eq!(records, whole_records, "the by-need load moves work, never an answer");
    assert_eq!(by_need, few_by_need, "a body's modules made do not grow with its crate's modules");
    assert!(
        by_need.iter().all(|&n| (1..=4).contains(&n)),
        "each body makes its chain (the root) and the glob source it reads: {by_need:?}"
    );
    // The control: the whole tree for every body, so the count follows the crate's modules.
    assert!(
        whole.iter().all(|&n| n > MODULES),
        "the whole-tree load makes every module of `up` for each body: {whole:?}"
    );
    assert!(
        sum(&whole) - sum(&few_whole) >= BODIES * (MODULES - FEW_MODULES),
        "the control's count grows with the modules"
    );
    // The twin: few modules, the two loads near.
    assert!(
        few_whole.iter().zip(few_by_need.iter()).all(|(&w, &b)| w <= b + FEW_MODULES + 1),
        "{few_whole:?} vs {few_by_need:?}"
    );
}

#[test]
fn file_modules_preserve_body_scope_record_bytes() {
    let many = up_with(FEW_MODULES, 128);
    assert_eq!(made(&many, false).1, made(&many, true).1);
}
