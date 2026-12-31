//! Extracts `DropWith<C>` impl patterns and resolves contextual drop instances.

use blaze_typeck as tc;

pub(crate) const MAX_DELEGATES: usize = 8;
const MAX_TY_DEPTH: u32 = 64;

/// A `DropWith<C>` impl header with its types in the head store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImplPattern {
    pub(crate) generics: u32,
    pub(crate) self_ty: tc::PTy,
    pub(crate) ctx_ty: tc::PTy,
    pub(crate) delegates: [Option<tc::PTy>; MAX_DELEGATES],
}

pub(crate) fn extract_pattern(
    drop_with_tr: tc::ItemKey,
    store_tys: tc::PTys<'_>,
    generics: u32,
    self_ty: tc::PTy,
    trait_args: tc::ArgsAfterSelf,
    clauses: &[tc::PClause],
) -> Result<ImplPattern, tc::CheckError> {
    let malformed = |column: &'static str, list: tc::List| {
        tc::CheckError::Malformed(tc::Malformed::List { column, start: list.start, len: list.len })
    };
    let args = trait_args.list();
    let &[ctx_ty] = store_tys.list(args)? else {
        return Err(malformed("DropWith context", args));
    };
    let mut delegates = [None; MAX_DELEGATES];
    let mut slots = delegates.iter_mut();
    for clause in clauses {
        let tc::PClause::Trait { trait_, args } = *clause else { continue };
        if trait_ != drop_with_tr {
            continue;
        }
        let &[inner, context] = store_tys.list(args)? else {
            return Err(malformed("DropWith delegate arguments", args));
        };
        if context == ctx_ty || ptys_equal(store_tys, context, store_tys, ctx_ty, 0) {
            let Some(slot) = slots.next() else {
                return Err(tc::CheckError::Malformed(tc::Malformed::List {
                    column: "DropWith delegates",
                    start: u32::try_from(MAX_DELEGATES)
                        .map_err(|_| tc::CheckError::Limit(tc::Limit::Table))?,
                    len: 1,
                }));
            };
            *slot = Some(inner);
        }
    }
    Ok(ImplPattern { generics, self_ty, ctx_ty, delegates })
}

fn ptys_equal(
    tys_a: tc::PTys<'_>,
    a: tc::PTy,
    tys_b: tc::PTys<'_>,
    b: tc::PTy,
    depth: u32,
) -> bool {
    if depth > MAX_TY_DEPTH {
        return false;
    }
    let (Some(&x), Some(&y)) = (tys_a.get(a), tys_b.get(b)) else { return false };
    compare_nodes(&tys_a, x, &tys_b, y, |p, q| ptys_equal(tys_a, p, tys_b, q, depth + 1))
}

fn compare_nodes(
    left: &tc::PTys<'_>,
    a: tc::PNode,
    right: &tc::PTys<'_>,
    b: tc::PNode,
    mut child: impl FnMut(tc::PTy, tc::PTy) -> bool,
) -> bool {
    use tc::PNode as N;
    if tc::node_shape(a) != tc::node_shape(b) {
        return false;
    }
    let (la, lb) = match (a, b) {
        (N::Ref(_, x), N::Ref(_, y))
        | (N::Ptr(_, x), N::Ptr(_, y))
        | (N::OutRef(x), N::OutRef(y))
        | (N::Slice(x), N::Slice(y))
        | (N::ConstValue { ty: x, .. }, N::ConstValue { ty: y, .. }) => return child(x, y),
        (N::Array(x, n), N::Array(y, m)) => return child(x, y) && child(n, m),
        (N::Tuple(x), N::Tuple(y))
        | (N::Adt(_, x), N::Adt(_, y))
        | (N::Record(_, x), N::Record(_, y))
        | (N::Union(x), N::Union(y))
        | (N::FnPtr(x, _), N::FnPtr(y, _))
        | (N::Opaque(_, x), N::Opaque(_, y)) => (x, y),
        (
            N::Bool
            | N::Char
            | N::Str
            | N::Never
            | N::Int(_)
            | N::Uint(_)
            | N::Float(_)
            | N::Param(_)
            | N::ConstParam(_),
            _,
        ) => return true,
        (
            N::Tuple(..)
            | N::Record(..)
            | N::Union(..)
            | N::Ref(..)
            | N::OutRef(..)
            | N::Ptr(..)
            | N::Array(..)
            | N::Slice(..)
            | N::Pat(..)
            | N::Adt(..)
            | N::FnDef(..)
            | N::FnPtr(..)
            | N::Closure { .. }
            | N::Future(..)
            | N::Coroutine { .. }
            | N::Alias { .. }
            | N::Opaque(..)
            | N::Infer
            | N::Error
            | N::ConstValue { .. }
            | N::Dynamic(..)
            | N::ExTrait(..)
            | N::ExProj { .. }
            | N::ExAuto(..)
            | N::Foreign(..),
            _,
        ) => return false,
    };
    let (Ok(xs), Ok(ys)) = (left.list(la), right.list(lb)) else { return false };
    xs.iter().zip(ys).all(|(&x, &y)| child(x, y))
}

/// Resolve the contextual drop call emitted by Stage B using the ordinary
/// trait-instance solver and its ground type table.
pub(crate) fn resolve_instance<P: crate::seam::FrontEnd>(
    program: &P,
    row: usize,
    ty: tc::PTy,
    context: tc::PTy,
    ground: &mut tc::PortableTys<'_>,
) -> Result<blaze_build::Instance, blaze_build::BuildError> {
    use blaze_build::BuildError;

    let method = program
        .lang_trait_fn(tc::LangItem::DropWith, "drop_with")
        .ok_or(BuildError::NoLangFn { expr: None, name: "drop_with" })?;
    let args = ground
        .intern_list(&[ty, context])
        .map_err(|_| BuildError::Malformed { what: "the AIR DropWith instance arguments" })?;
    let (item, args) = program.resolve(row, method, args, ground).map_err(BuildError::Select)?;
    Ok(blaze_build::Instance { item, args })
}

#[cfg(test)]
mod tests {
    use super::{MAX_DELEGATES, extract_pattern, ptys_equal};
    use blaze_typeck as tc;

    #[test]
    fn extracts_live_delegate_obligations_and_rejects_overflow() {
        let trait_ = tc::ItemKey(0xD777);
        let mut store = tc::PortableTys::new();
        let inner = crate::must_ok(store.intern(tc::PNode::Param(0)), "inner");
        let context = crate::must_ok(store.intern(tc::PNode::Param(1)), "context");
        let self_ty = crate::must_ok(store.intern(tc::PNode::Param(2)), "self");
        let args = crate::must_ok(store.intern_list(&[self_ty, context]), "trait args");
        let args =
            crate::must_ok(tc::ArgsAfterSelf::split(store.view(), args, self_ty), "split Self");
        let delegate = tc::PClause::Trait {
            trait_,
            args: crate::must_ok(store.intern_list(&[inner, context]), "delegate args"),
        };
        let pattern = crate::must_ok(
            extract_pattern(trait_, store.view(), 3, self_ty, args, &[delegate]),
            "extract obligation",
        );
        assert_eq!(pattern.delegates[0], Some(inner));
        assert!(matches!(
            extract_pattern(trait_, store.view(), 3, self_ty, args, &[delegate; MAX_DELEGATES + 1]),
            Err(tc::CheckError::Malformed(tc::Malformed::List {
                column: "DropWith delegates",
                ..
            }))
        ));
    }

    #[test]
    fn structural_context_equality_rejects_different_function_safety() {
        use tc::{FnPtrHeader, List, PNode, PTy, PTys, Safety};
        let nodes = [
            PNode::Bool,
            PNode::Tuple(List { start: 0, len: 1 }),
            PNode::Tuple(List { start: 1, len: 1 }),
            PNode::FnPtr(List::EMPTY, FnPtrHeader::RUST),
            PNode::FnPtr(List::EMPTY, FnPtrHeader { safety: Safety::Unsafe, ..FnPtrHeader::RUST }),
        ];
        let tys = PTys::flat(&nodes, &[PTy(0), PTy(0)]);
        assert!(ptys_equal(tys, PTy(1), tys, PTy(2), 0));
        assert!(!ptys_equal(tys, PTy(3), tys, PTy(4), 0));
    }
}
