//! The expansion lane's census: every fn body of the toolchain's `core`, `alloc` and `bstd`
//! (free fns and members of impls and traits), lowered as front2's `body::lower_at` lowers it
//! (blaze-zir's `lower_body_expanding` with `ByName` over `ScopedBy` names and a host that
//! refuses every read, front2's `NoHost`), and each macro call that does not expand tallied by
//! its path as written and its typed cause (`by_name::NotExpanded`), largest first. Lowering
//! only: no check. A measurement, not a test of a property: it asserts nothing but that the
//! toolchain loads.
//!
//! Environment: `EXPAND_CENSUS_CRATES` (default `core,alloc,bstd`), `EXPAND_CENSUS_OUT` (the
//! file the table is written to). It needs the installed toolchain under
//! `$HOME/.blaze/toolchain`, as tests/front2_census.rs does.

use crate::test_assert::Must;
use std::collections::BTreeMap;
use std::time::Instant;

use blaze_expand::{ExpandCx, HostAsk, HostError, HostWhy, IncludeAs, Included, MacroDefinition, Place, PlaceOf, ProcCall, Produced, TokenStream};
use blaze_ladder::crates::{DirShelf, Inputs, Toolchain, UserCrate};
use blaze_ladder::front2::Front2;
use blaze_ladder::front2::heads::CrateCfg;
use blaze_ladder::front2::scoped::ScopedBy;
use blaze_ladder::refusal::SourceFile;
use blaze_zir::body::by_name::{ByName, NotExpanded};
use blaze_scope::body_macros::Prepares;
use blaze_own::Alloc;
use blaze_scope::resolve::Names;
use blaze_surface::ItemDetail;

const EDITION: &str = "2024";
const MAIN: &str = "fn main(cx: &Cx, io: Io) -> Result<(), Error> {
    io.need_out()?.line(cx, \"Hello, world!\")?;
    Ok(())
}
";
const EXAMPLES: usize = 2;

/// front2's host (body.rs `NoHost`): every read refused, by what it asked.
struct NoHost(Option<blaze_expand::BlazeEdition>);

fn refused(ask: HostAsk) -> HostError {
    HostError { ask, why: HostWhy::Refused }
}

impl ExpandCx for NoHost {
    fn blaze_edition(&self) -> Option<blaze_expand::BlazeEdition> {
        self.0
    }
    fn env(&self, _: &str) -> Result<Option<&str>, HostError> {
        Err(refused(HostAsk::Env))
    }
    fn cfg(&self, _: &TokenStream<'_>) -> Result<bool, HostError> {
        Err(refused(HostAsk::Cfg))
    }
    fn include(&self, _: &str, _: IncludeAs) -> Result<Included<'_>, HostError> {
        Err(refused(HostAsk::Include))
    }
    fn place(&self, _: PlaceOf) -> Result<Place<'_>, HostError> {
        Err(refused(HostAsk::Place))
    }
    fn run_proc_macro<'a>(&self, _: &MacroDefinition<'_>, _: ProcCall<'_>, _: Alloc<'a>) -> Result<Produced<'a>, HostError> {
        Err(refused(HostAsk::ProcMacro))
    }
}

/// A path as written, its spaces gone (`$crate :: panic :: panic_2021` -> `$crate::panic::panic_2021`).
fn squeeze(path: &str) -> String {
    path.chars().filter(|c| !c.is_whitespace()).collect()
}

/// The cause without the numbers that differ per call (offsets, token indices).
fn cause_class(why: &str) -> String {
    let mut out = String::new();
    let mut digits = false;
    for c in why.chars() {
        if c.is_ascii_digit() {
            if !digits {
                out.push('N');
            }
            digits = true;
        } else {
            digits = false;
            out.push(c);
        }
    }
    if out.len() > 200 { format!("{}..", &out[..out.char_indices().nth(200).map_or(out.len(), |(i, _)| i)]) } else { out }
}

#[derive(Default)]
struct Row {
    calls: usize,
    bodies: usize,
    examples: Vec<String>,
}

