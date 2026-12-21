//! Checked callers of synthesized nominal types with no ordinary ADT at build time.

use super::{
    Arm, BinOp, BodyBuf, CapVec, Expr, Global, Guarded, I32, InferCtx, ItemKey, List, MAIN, Name, Needs, Outcome,
    PNode, PTy, PTys, Pat, PortableTys, Stmt, Struct, Subst, test_adts, TestWorld, emits, fixture_ok, guard, one,
    p_lit, variant_pat,
};
use blaze_ids::ContentId;
use blaze_typeck::comptime_types::{ComptimeTypeError, ComptimeTypeResolver};
use blaze_typeck::typed_body::comptime_type::{
    ComptimeTypeDef, ComptimeTypeKey, SynthEnumDef, SynthField, SynthRepr, SynthStructDef,
    SynthTypeError, SynthVariant, SynthVariantFields, SynthVisibility,
};
use crate::comptime_type::{ComptimeAdts, ComptimeTypes, Error};

pub(super) struct NominalAlias {
    pub(super) name: Name,
    pub(super) item: ItemKey,
    pub(super) ty: PTy,
    pub(super) edition: blaze_typeck::BlazeEdition,
    pub(super) types: Guarded<'static, ComptimeTypes<'static>>,
}

