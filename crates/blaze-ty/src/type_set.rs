//! Region erasure for canonical type identity.

use core::convert::Infallible;

use crate::cx::TyCx;
use crate::fold::{AllInvariant, Hook, Step};
use crate::ids::{Node, Region, TAG_REGION, Ty};
use crate::infer::Vars;
use crate::tys::Tys;

/// Hook that replaces every region in a type with [`Region::ERASED`].
struct EraseRegions;

impl Hook for EraseRegions {
    type Error = Infallible;

    #[inline]
    fn pre(
        &mut self,
        _tys: &mut Tys,
        _vars: &mut Vars,
        n: Node,
        _: u32,
        _: u8,
    ) -> Result<Step, Infallible> {
        if n.tag() == TAG_REGION {
            if n == Region::ERASED.node() {
                return Ok(Step::Keep);
            }
            return Ok(Step::Replace(Region::ERASED.node()));
        }
        if n.as_ty().is_some_and(|ty| ty.index() < Ty::PRESET) {
            return Ok(Step::Keep);
        }
        Ok(Step::Descend)
    }
}

/// Returns `ty` with all lifetimes replaced by [`Region::ERASED`].
///
/// Reuses `cx.eng` (and short-circuits in O(1) for primitive types) so
/// callers never leak a fresh 64 KiB fold cache into `scratch` per call.
pub(crate) fn erase_regions(cx: &mut TyCx, ty: Ty) -> Ty {
    // A closed binder can hide bound regions from both FREE_REGIONS and outer_binder.
    if ty.index() < Ty::PRESET {
        return ty;
    }
    let mut vo = AllInvariant;
    let mut hook = EraseRegions;
    let Ok(node) = cx.eng.run(&mut cx.tys, &mut cx.vars, &mut vo, &mut hook, ty.node(), 0);
    let Some(root) = node.as_ty() else {
        unreachable!("region erasure must preserve the root type node");
    };
    root
}
