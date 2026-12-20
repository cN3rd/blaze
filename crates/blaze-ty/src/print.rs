//! Printing terms as Rust-like text through a small writer, iteratively: no `core::fmt`
//! machinery on the hot path and no recursion however deep the term.
//!
//! Reference for the forms: rustc_middle/src/ty/print/pretty.rs (cut to what a diagnostic
//! needs; item names come from the caller, which knows them, through [`Names`]).

use blaze_id::ItemKey;
use crate::guarded::guard;
use blaze_own::Alloc;
use blaze_own::cap::Vec;

use crate::ids::{Arg, Def, List, Mutability, Node, TAG_CONST, TAG_LIST, TAG_REGION, TAG_TY};
use crate::tys::{AliasKind, ConstKind, PredKind, RegionKind, TyKind, Tys};

/// Where text goes.
pub trait Out {
    fn str(&mut self, s: &str);
}

/// Names of items and parameters, from the caller.
pub trait Names {
    /// An item's path. By default `item_` and the first four bytes of its key in hex.
    fn item(&mut self, key: ItemKey, out: &mut dyn Out) {
        out.str("item_");
        for b in &key.0.0[..4] {
            out.str(hex(b >> 4));
            out.str(hex(b & 15));
        }
    }

    /// A type parameter's name. By default `T` and its index.
    fn ty_param(&mut self, index: u32, out: &mut dyn Out) {
        out.str("T");
        decimal(u128::from(index), out);
    }

    /// An early-bound region parameter's name, without the `'`. By default `r` and its index.
    fn region_param(&mut self, index: u32, out: &mut dyn Out) {
        out.str("r");
        decimal(u128::from(index), out);
    }

    /// A const parameter's name. By default `N` and its index.
    fn const_param(&mut self, index: u32, out: &mut dyn Out) {
        out.str("N");
        decimal(u128::from(index), out);
    }
}

/// [`Names`] with every default.
pub struct DefaultNames;

impl Names for DefaultNames {}

const DIGITS: &str = "0123456789abcdef";

fn hex(d: u8) -> &'static str {
    let i = usize::from(d & 15);
    &DIGITS[i..i + 1]
}

/// `v` in decimal.
pub fn decimal(mut v: u128, out: &mut dyn Out) {
    let mut buf = [0u8; 39];
    let mut n = buf.len();
    loop {
        n -= 1;
        // `v % 10` is under 10.
        buf[n] = b'0' + blaze_int::Int::truncate_to::<u8>(v % 10);
        v /= 10;
        if v == 0 {
            break;
        }
    }
    for &d in &buf[n..] {
        out.str(hex(d - b'0'));
    }
}

#[derive(Clone, Copy)]
enum Item {
    Node(Node),
    Text(&'static str),
    Effects(crate::effect_ty::EffectSet),
    Num(u128),
    Def(Def),
    TyParam(u32),
    RegionParam(u32),
    ConstParam(u32),
}

struct Printer<'t, 'a> {
    tys: &'t Tys<'a>,
    stack: &'t mut Vec<Item>,
}

impl Printer<'_, '_> {
    fn push(&mut self, i: Item, alloc: Alloc<'_>) {
        self.stack.push(i, alloc);
    }

    /// Pushes, to come out in this order, `items` (pushed in reverse).
    fn seq(&mut self, items: &[Item], alloc: Alloc<'_>) {
        for &i in items.iter().rev() {
            self.stack.push(i, alloc);
        }
    }

    /// Pushes a list's elements `from..to` with `sep` between them.
    fn list(&mut self, l: List, from: u32, to: u32, sep: &'static str, alloc: Alloc<'_>) {
        let mut i = to;
        while i > from {
            i -= 1;
            if let Some(a) = self.tys.list_get(l, i) {
                self.push(Item::Node(a.node()), alloc);
            }
            if i > from {
                self.push(Item::Text(sep), alloc);
            }
        }
    }

    /// `<args>` if there are any.
    fn args(&mut self, l: List, from: u32, alloc: Alloc<'_>) {
        let len = self.tys.list_len(l);
        if len > from {
            self.push(Item::Text(">"), alloc);
            self.list(l, from, len, ", ", alloc);
            self.push(Item::Text("<"), alloc);
        }
    }

    /// `name<args>`, pushed so it comes out next.
    fn path(&mut self, d: Def, l: List, from: u32, alloc: Alloc<'_>) {
        self.args(l, from, alloc);
        self.push(Item::Def(d), alloc);
    }

    fn ty(&mut self, n: Node, alloc: Alloc<'_>) {
        let t = n.ty();
        use Item::{Node as N, Num, Text};
        match self.tys.ty_kind(t) {
            TyKind::Bool => self.push(Text("bool"), alloc),
            TyKind::Char => self.push(Text("char"), alloc),
            TyKind::Int(i) => self.push(Text(["isize", "i8", "i16", "i32", "i64", "i128"][crate::ids::ix(i.code())]), alloc),
            TyKind::Uint(u) => self.push(Text(["usize", "u8", "u16", "u32", "u64", "u128"][crate::ids::ix(u.code())]), alloc),
            TyKind::Float(f) => self.push(Text(["f16", "f32", "f64", "f128"][crate::ids::ix(f.code())]), alloc),
            TyKind::SubByteInt(sb) => {
                self.seq(&[Text(if sb.signed { "i" } else { "u" }), Num(u128::from(sb.bits))], alloc);
            }
            TyKind::SmallFloat(sf) => self.push(Text(sf.name()), alloc),
            TyKind::Str => self.push(Text("str"), alloc),
            TyKind::Never => self.push(Text("!"), alloc),
            TyKind::Adt(d, l) | TyKind::FnDef(d, l) => self.path(d, l, 0, alloc),
            TyKind::Foreign(d) => self.push(Item::Def(d), alloc),
            TyKind::Array(e, c) => self.seq(&[Text("["), N(e.node()), Text("; "), N(c.node()), Text("]")], alloc),
            TyKind::Slice(e) => self.seq(&[Text("["), N(e.node()), Text("]")], alloc),
            TyKind::Pat(b, l) => self.seq(&[Text("pattern_type!("), N(b.node()), Text(" is "), N(l.node()), Text(")")], alloc),
            TyKind::RawPtr(e, m) => {
                let p = if m == Mutability::Mut { "*mut " } else { "*const " };
                self.seq(&[Text(p), N(e.node())], alloc);
            }
            TyKind::Ref(r, e, m) => {
                let mt = if m == Mutability::Mut { " mut " } else { " " };
                self.seq(&[Text("&"), N(r.node()), Text(mt), N(e.node())], alloc);
            }
            TyKind::OutRef(r, e) => {
                self.seq(&[Text("&"), N(r.node()), Text(" out "), N(e.node())], alloc);
            }
            TyKind::FnPtr(sig, h) => {
                if let Some(effs) = h.declared_effects() {
                    self.push(Item::Effects(effs), alloc);
                    self.push(Text(" "), alloc);
                }
                let len = self.tys.list_len(sig);
                let out = len.saturating_sub(1);
                if let Some(o) = self.tys.list_get(sig, out) {
                    self.push(N(o.node()), alloc);
                }
                self.push(Text(") -> "), alloc);
                self.list(sig, 0, out, ", ", alloc);
                self.push(Text(if h.is_unsafe() { "unsafe fn(" } else { "fn(" }), alloc);
            }
            TyKind::Dynamic(preds, r) => {
                self.seq(&[N(r.node())], alloc);
                self.push(Text(" + "), alloc);
                let len = self.tys.list_len(preds);
                self.list(preds, 0, len, " + ", alloc);
                self.push(Text("dyn "), alloc);
            }
            TyKind::Closure(d, l) => self.wrapped("{closure ", d, l, alloc),
            TyKind::CoroutineClosure(d, l) => self.wrapped("{async closure ", d, l, alloc),
            TyKind::Coroutine(d, l) => self.wrapped("{coroutine ", d, l, alloc),
            TyKind::CoroutineWitness(d, l) => self.wrapped("{witness ", d, l, alloc),
            TyKind::Tuple(l) => {
                let len = self.tys.list_len(l);
                self.push(Text(if len == 1 { ",)" } else { ")" }), alloc);
                self.list(l, 0, len, ", ", alloc);
                self.push(Text("("), alloc);
            }
            TyKind::Record(_, l) => {
                let len = self.tys.list_len(l);
                self.push(Text("}"), alloc);
                self.list(l, 0, len, ", ", alloc);
                self.push(Text("{"), alloc);
            }
            TyKind::Union(l) => {
                let len = self.tys.list_len(l);
                self.list(l, 0, len, " | ", alloc);
            }
            // Rigid aliases print as the others: rigidness is the solver's knowledge.
            TyKind::Alias { kind, rigid: _, def, args } => {
                match kind {
                    AliasKind::Projection | AliasKind::Inherent => {
                        // `<Self as ..>::Item<rest>`: the item's path, its arguments, `Self` first.
                        self.push(Text(">"), alloc);
                        self.args(args, 0, alloc);
                        self.push(Item::Def(def), alloc);
                        self.push(Text("<"), alloc);
                    }
                    AliasKind::Opaque => {
                        self.push(Text("}"), alloc);
                        self.path(def, args, 0, alloc);
                        self.push(Text("{opaque "), alloc);
                    }
                    AliasKind::Free => self.path(def, args, 0, alloc),
                }
            }
            TyKind::Param(i) => self.push(Item::TyParam(i), alloc),
            TyKind::Bound(d, v) => self.seq(&[Text("^"), Num(u128::from(d)), Text("_"), Num(u128::from(v))], alloc),
            TyKind::Canonical(v) => self.seq(&[Text("^c"), Num(u128::from(v))], alloc),
            TyKind::Placeholder(u, v) => self.seq(&[Text("!"), Num(u128::from(u.0)), Text("_"), Num(u128::from(v))], alloc),
            TyKind::TyVar(v) => self.seq(&[Text("?"), Num(u128::from(v)), Text("t")], alloc),
            TyKind::IntVar(v) => self.seq(&[Text("?"), Num(u128::from(v)), Text("i")], alloc),
            TyKind::FloatVar(v) => self.seq(&[Text("?"), Num(u128::from(v)), Text("f")], alloc),
            TyKind::Error => self.push(Text("{type error}"), alloc),
            TyKind::NotAType => self.pred(t, alloc),
        }
    }

    fn wrapped(&mut self, open: &'static str, d: Def, l: List, alloc: Alloc<'_>) {
        self.push(Item::Text("}"), alloc);
        self.path(d, l, 0, alloc);
        self.push(Item::Text(open), alloc);
    }

    fn pred(&mut self, t: crate::ids::Ty, alloc: Alloc<'_>) {
        use Item::{Node as N, Text};
        let Some(p) = self.tys.as_pred(t) else { return };
        let a = |x: Arg| N(x.node());
        match self.tys.pred_kind(p) {
            PredKind::Trait(d, l) | PredKind::NotTrait(d, l) => {
                let neg = matches!(self.tys.pred_kind(p), PredKind::NotTrait(..));
                self.path(d, l, 1, alloc);
                if neg {
                    self.push(Text("!"), alloc);
                }
                self.push(Text(": "), alloc);
                if let Some(s) = self.tys.list_get(l, 0) {
                    self.push(a(s), alloc);
                }
            }
            PredKind::Projection(x, y) | PredKind::NormalizesTo(x, y) | PredKind::AliasEq(x, y) => {
                self.seq(&[a(x), Text(" == "), a(y)], alloc);
            }
            PredKind::RegionOutlives(x, y) => self.seq(&[N(x.node()), Text(": "), N(y.node())], alloc),
            PredKind::TypeOutlives(x, y) => self.seq(&[N(x.node()), Text(": "), N(y.node())], alloc),
            PredKind::WellFormed(x) => self.seq(&[Text("wf("), a(x), Text(")")], alloc),
            PredKind::ConstHasType(c, x) => self.seq(&[N(c.node()), Text(": "), N(x.node())], alloc),
            PredKind::ConstEvaluatable(c) => self.seq(&[Text("evaluatable("), N(c.node()), Text(")")], alloc),
            PredKind::Subtype(x, y) | PredKind::AliasSub(x, y) => self.seq(&[N(x.node()), Text(" <: "), N(y.node())], alloc),
            PredKind::Coerce(x, y) => self.seq(&[N(x.node()), Text(" -> "), N(y.node())], alloc),
            PredKind::DynCompatible(d) => self.seq(&[Text("dyn-compatible("), Item::Def(d), Text(")")], alloc),
            PredKind::ConstEquate(x, y) => self.seq(&[N(x.node()), Text(" == "), N(y.node())], alloc),
            PredKind::Ambiguous => self.push(Text("{ambiguous}"), alloc),
            PredKind::ExTrait(d, l) => self.path(d, l, 0, alloc),
            PredKind::ExProjection(d, l) => {
                let len = self.tys.list_len(l);
                let last = len.saturating_sub(1);
                if let Some(term) = self.tys.list_get(l, last) {
                    self.push(a(term), alloc);
                }
                self.push(Text(" = "), alloc);
                if last > 0 {
                    self.push(Text(">"), alloc);
                    self.list(l, 0, last, ", ", alloc);
                    self.push(Text("<"), alloc);
                }
                self.push(Item::Def(d), alloc);
            }
            PredKind::ExAuto(d) => self.push(Item::Def(d), alloc),
            PredKind::NotAPred => {}
        }
    }

    fn region(&mut self, n: Node, alloc: Alloc<'_>) {
        use Item::{Num, Text};
        match self.tys.region_kind(n.region()) {
            RegionKind::EarlyParam(i) => self.seq(&[Text("'"), Item::RegionParam(i)], alloc),
            RegionKind::Bound(d, v) => self.seq(&[Text("'^"), Num(u128::from(d)), Text("_"), Num(u128::from(v))], alloc),
            RegionKind::LateParam(d, v) => self.seq(&[Text("'{"), Item::Def(d), Text(" "), Num(u128::from(v)), Text("}")], alloc),
            RegionKind::Static => self.push(Text("'static"), alloc),
            RegionKind::Var(v) => self.seq(&[Text("'?"), Num(u128::from(v))], alloc),
            RegionKind::Placeholder(u, v) => {
                self.seq(&[Text("'!"), Num(u128::from(u.0)), Text("_"), Num(u128::from(v))], alloc);
            }
            RegionKind::Erased => self.push(Text("'_"), alloc),
            RegionKind::Error => self.push(Text("'{region error}"), alloc),
            RegionKind::Canonical(v) => self.seq(&[Text("'^c"), Num(u128::from(v))], alloc),
        }
    }

    fn konst(&mut self, n: Node, alloc: Alloc<'_>) {
        use Item::{Num, Text};
        match self.tys.const_kind(n.konst()) {
            ConstKind::Param(i) => self.push(Item::ConstParam(i), alloc),
            ConstKind::Var(v) => self.seq(&[Text("?"), Num(u128::from(v)), Text("c")], alloc),
            ConstKind::Bound(d, v) => self.seq(&[Text("^"), Num(u128::from(d)), Text("_"), Num(u128::from(v))], alloc),
            ConstKind::Placeholder(u, v) => self.seq(&[Text("!"), Num(u128::from(u.0)), Text("_"), Num(u128::from(v))], alloc),
            ConstKind::Value(_, v) => self.push(Num(v), alloc),
            ConstKind::Unevaluated(d, l) => self.wrapped("{const ", d, l, alloc),
            ConstKind::Error => self.push(Text("{const error}"), alloc),
            ConstKind::Canonical(v) => self.seq(&[Text("^c"), Num(u128::from(v))], alloc),
        }
    }
}

/// Prints `n` (a type, region, const, predicate or list) to `out`.
pub fn print(tys: &Tys<'_>, n: Node, names: &mut dyn Names, out: &mut dyn Out) {
    let alloc = tys.allocator();
    // Names and Out are caller callbacks and may unwind during traversal.
    let mut stack = guard(Vec::new(), alloc);
    {
        let mut p = Printer { tys, stack: &mut stack.0 };
        p.push(Item::Node(n), alloc);
        while let Some(i) = p.stack.pop() {
            match i {
                Item::Text(s) => out.str(s),
                Item::Effects(effs) => effs.emit_canonical(|s| out.str(s)),
                Item::Num(v) => decimal(v, out),
                Item::Def(d) => names.item(tys.item_key(d), out),
                Item::TyParam(i) => names.ty_param(i, out),
                Item::RegionParam(i) => names.region_param(i, out),
                Item::ConstParam(i) => names.const_param(i, out),
                Item::Node(n) => match n.tag() {
                    TAG_TY => p.ty(n, alloc),
                    TAG_REGION => p.region(n, alloc),
                    TAG_CONST => p.konst(n, alloc),
                    _ => {
                        debug_assert!(n.tag() == TAG_LIST);
                        let l = n.list();
                        let len = tys.list_len(l);
                        p.push(Item::Text("]"), alloc);
                        p.list(l, 0, len, ", ", alloc);
                        p.push(Item::Text("["), alloc);
                    }
                },
            }
        }
    }
}
