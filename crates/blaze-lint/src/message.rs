//! A finding's message, written from its template and arguments at print time: the words are the
//! template's, the arguments a range of the item's text or a row of the rule set's tables.

use core::fmt;

use crate::{Arg, Finding, Findings, RuleSet, Template};

/// Writes `finding`'s message to `out`. `item` is the text of the item it was found in (its
/// ranges are relative to it); `rules` the rule set it was found by (its tables' rows).
pub fn show_message(
    rules: &RuleSet,
    item: &str,
    findings: &Findings,
    finding: &Finding,
    out: &mut (impl fmt::Write + ?Sized),
) -> fmt::Result {
    let args = findings.args_of(finding);
    let span = |at: usize| match args.get(at) {
        Some(Arg::Span(span)) if crate::index(span.end) <= item.len() && span.start <= span.end => Some(span.of(item)),
        Some(Arg::Span(_) | Arg::Int(_) | Arg::Text(_)) | None => None,
    };
    let row = |at: usize| match args.get(at) {
        Some(Arg::Int(row)) => rules.renames().get(crate::index(*row)),
        Some(Arg::Span(_) | Arg::Text(_)) | None => None,
    };
    let range = finding.range.of(item);
    // A sequence's row: what to write instead of it.
    let instead = || match args.first() {
        Some(Arg::Int(row)) => crate::sequences::SEQS.get(crate::index(*row)).map_or("?", |seq| seq.instead),
        Some(Arg::Span(_) | Arg::Text(_)) | None => "?",
    };
    match finding.template {
        Template::EagerOkOrConstruct => {
            out.write_str("`.ok_or(...)` evaluates its argument even on `Some`. ")?;
            out.write_str("Use `.ok_or_else(|| ...)` if the work can wait until `None`")?;
        }
        Template::LargeResultErr => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` may make every result large. Check for payloads over 64 bytes, ")?;
            out.write_str("multiple inline errors, or an inline cause of unknown size. ")?;
            out.write_str("Consider a smaller error type or move large, rarely used fields into `Box<...>`")?;
        }
        Template::CastToInt => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("`: a bare cast to `")?;
            out.write_str(span(0).unwrap_or("?"))?;
            out.write_str("` can truncate or wrap; convert with `from`, `try_from` or a named truncation")?;
        }
        Template::CloneHandle => {
            out.write_str("clone of a refcounted handle: use `.share()` for capability `Rc` or `Arc`")?;
        }
        Template::CloneErrorPath => {
            out.write_str("clone on the error path")?;
        }
        Template::CloneDeep => {
            out.write_str("clone that copies an allocation: borrow, move, or use `.clone_in()` on a capability vector with `using alloc: Alloc<'_>`")?;
        }
        Template::CloneUnknown => {
            out.write_str("clone of unknown kind: say what it copies with `// clone: <why>` above it")?;
        }
        Template::AllocGlobal => {
            out.write_str("`Global` names the global heap: take `using alloc: Alloc<'_>`")?;
        }
        Template::AllocSignature => {
            out.write_str("signature fixes its caller's allocator with `")?;
            out.write_str(span(0).unwrap_or("?"))?;
            out.write_str("`: use a `bstd::cap` collection with `using alloc: Alloc<'_>`")?;
        }
        Template::AllocComment => {
            out.write_str("an `// alloc:` hatch: name the allocator in code instead")?;
        }
        Template::AllocExpect => {
            out.write_str("`blaze::implicit_allocator` allowed here: name the allocator instead")?;
        }
        Template::UntypedString | Template::UntypedStr | Template::UntypedBoxed | Template::UntypedAnyhow => {
            out.write_str("untyped error `")?;
            out.write_str(span(0).unwrap_or("?"))?;
            out.write_str("`: return an error type naming what failed and where")?;
        }
        Template::UntypedAlias => {
            out.write_str("alias of a result with an untyped error: `")?;
            out.write_str(span(0).unwrap_or("?"))?;
            out.write_str("`")?;
        }
        Template::Recursion => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` calls itself (at `")?;
            out.write_str(span(0).unwrap_or("?"))?;
            out.write_str("`): use a loop over an explicit stack, or mark another impl's call")?;
        }
        Template::StopUnwrap | Template::StopExpect => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` stops the program: return a typed error")?;
        }
        Template::StopPanic | Template::StopUnreachable | Template::StopTodo | Template::StopUnimplemented => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` stops the program: return a typed error")?;
        }
        Template::StopIndex => {
            out.write_str("index `")?;
            out.write_str(range)?;
            out.write_str("` can be out of bounds: use `get` or a checked length")?;
        }
        Template::AmbientStd | Template::AmbientAlloc => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("`")?;
            if let Some(segment) = span(0) {
                out.write_str("::")?;
                out.write_str(segment)?;
            }
            out.write_str(" is ambient: use the bstd or blaze-own form")?;
        }
        Template::AmbientCollection => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` allocates in the global heap: use `bstd::cap` collections with `using alloc: Alloc<'_>`")?;
        }
        Template::UnsafeNoComment => {
            out.write_str("`unsafe` with no `// SAFETY:` comment above it stating what it assumes")?;
        }
        Template::FormatMacro => {
            out.write_str("`")?;
            out.write_str(span(0).unwrap_or(range))?;
            out.write_str("!` outside tests: write with blaze-text's `Writes`")?;
        }
        Template::RenamedFixed | Template::RenamedReport => match row(0) {
            Some(rename) => {
                out.write_str("`")?;
                out.write_str(rename.old)?;
                out.write_str("` was renamed `")?;
                out.write_str(rename.new)?;
                out.write_str("`")?;
                if !rename.suffix.is_empty() {
                    out.write_str(" (then `")?;
                    out.write_str(rename.suffix)?;
                    out.write_str("`)")?;
                }
                if finding.template == Template::RenamedReport {
                    out.write_str(": the receiver's type is not known here, so it is not fixed")?;
                }
            }
            None => {
                out.write_str("`")?;
                out.write_str(range)?;
                out.write_str("` was renamed")?;
            }
        },
        Template::HeapReach => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` reaches for the process's heap: take ")?;
            out.write_str(instead())?;
        }
        Template::HeapConstructor => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` may use the global heap. Use `blaze_own::cap::{Vec, String, Box}` or `bstd::cap::{Map, Set}` with `using alloc: Alloc<'_>` and `DropWith<Alloc<'_>>` for teardown.")?;
        }
        Template::HeapMacro | Template::HeapMethod => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` allocates in the global heap if it is std's: use ")?;
            out.write_str(instead())?;
        }
        Template::Async => {
            out.write_str("`async` code: write the explicit state machine (blaze's own code is sans-IO state machines)")?;
        }
        Template::Await => {
            out.write_str("`.await`: write the explicit state machine (blaze's own code is sans-IO state machines)")?;
        }
        Template::ReadClock
        | Template::ReadEnv
        | Template::ReadRandom
        | Template::ReadHashSeed
        | Template::ReadProcess => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` reads the process's state where nothing passed it in: use ")?;
            out.write_str(instead())?;
        }
        Template::UndoneTodo | Template::UndoneUnimplemented => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` is work left undone")?;
        }
        Template::UndoneDbg => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` is a debugging print left in")?;
        }
        Template::UndoneUnreachable => {
            out.write_str("`unreachable!()` with no message: say why it cannot be reached")?;
        }
        Template::WaitCall => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` waits with no deadline: use ")?;
            out.write_str(instead())?;
        }
        Template::WaitLoop => {
            out.write_str("`loop` with no `break`, `return` or `?`: bound it (a count, a deadline) or say what ends it")?;
        }
        Template::HasherStd => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` leaves the hashing policy implicit. Use ")?;
            out.write_str(instead())?;
        }
        Template::HasherDefault => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` builds its hasher from `Default`. Choose it explicitly with ")?;
            out.write_str(instead())?;
        }
        Template::StaticThreadLocal | Template::StaticMut => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` is state the process keeps with no owner (D170 C3): pass it in as a value its caller owns")?;
        }
        Template::StaticState => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` holds `")?;
            out.write_str(span(0).unwrap_or("?"))?;
            out.write_str("`, state the process keeps with no owner (D170 C3): pass it in as a value its caller owns")?;
        }
        Template::SansIoPath => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` does IO in a sans-IO core (if it is std's or the system's): return it as the ")?;
            out.write_str("machine's output and let the driver (`#![blaze::driver]`) do it")?;
        }
        Template::SansIoBlocking => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` blocks the thread in a sans-IO core: return what is waited for as the machine's ")?;
            out.write_str("output and take its answer as an input")?;
        }
        Template::SansIoClock => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` reads the wall clock in a sans-IO core: take the time as an input")?;
        }
        Template::SansIoPrint => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` prints in a sans-IO core: return what to say as the machine's output")?;
        }
        Template::LockNoReason => {
            // The lock's name (its first argument's string), else the constructor's path.
            out.write_str("`")?;
            out.write_str(span(0).unwrap_or(range))?;
            out.write_str("`: a lock with no reason: say which D179 shape it could not be")?;
            out.write_str(" (`#[blaze::lock_exception(tried = \"published\"|\"gathered\"|\"claimed\", why = \"..\")]`)")?;
        }
        Template::LockBadReason => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("`: a lock's reason says `tried = \"published\"`, `\"gathered\"` or `\"claimed\"` ")?;
            out.write_str("and a `why` that is not empty, each once, and nothing else (D179)")?;
        }
        Template::WorkspaceUnsafe => {
            out.write_str("`unsafe` in a crate without `#![blaze::trust(unsafe, reason = \"..\")]` at its root")?;
        }
        Template::SeqCstUnexplained => {
            out.write_str("`Ordering::SeqCst` with no `// seqcst: <why>` comment saying why one total order is needed")?;
        }
        Template::RawSync => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` is a raw synchronization primitive: use ")?;
            out.write_str(instead())?;
        }
        Template::BlockingOnPool => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` blocks or spawns an OS thread on the pool: use ")?;
            out.write_str(instead())?;
        }
        Template::Transmute => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` reinterprets raw bits with only a size check: use ")?;
            out.write_str(instead())?;
        }
        Template::BoolParam => {
            out.write_str("`")?;
            out.write_str(span(0).unwrap_or(range))?;
            out.write_str(": bool` in a public signature: use a two-variant enum or a `#[blaze::args]` options struct so call sites name the choice")?;
        }
        Template::SwappableParameters => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` has adjacent `")?;
            out.write_str(span(0).unwrap_or("?"))?;
            out.write_str("` parameters that can be silently transposed: wrap them in distinct newtypes or use a `#[blaze::args]` options struct")?;
        }
        Template::PrimitiveMeaning => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` has bare `")?;
            out.write_str(span(0).unwrap_or("?"))?;
            out.write_str("` carrying a unit or entity identity in its name: wrap it in a zero-cost newtype")?;
        }
        Template::AnonTupleReturn => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` returns an anonymous tuple with unnamed state (`")?;
            out.write_str(span(0).unwrap_or("?"))?;
            out.write_str("`): define a named struct so each field carries its meaning")?;
        }
        Template::HandWrittenDiscriminant => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` hand-maps enum variants to integer tags: use `#[repr(u8)]`, `core::mem::discriminant`, `bstd::reflect::EnumMeta`, or `bstd::comptime` derive instead")?;
        }
        Template::ProcMacroDef => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` defines a proc macro: under Blaze, prefer `bstd::comptime` reflection (`#[cfg(blaze)] comptime fn`) to avoid proc-macro build overhead")?;
        }
        Template::DoubleIndirectionArc => {
            let replacement = if span(0) == Some("String") {
                "`bstd::cap::ThinStr`"
            } else if span(0) == Some("Vec") {
                "`bstd::cap::ThinArcSlice`"
            } else {
                "`bstd::cap::ThinArcSlice` / `bstd::cap::ThinStr`"
            };
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` causes double heap indirection: use ")?;
            out.write_str(replacement)?;
            out.write_str(" (single thin pointer + single allocation)")?;
        }
        Template::RawSandboxExec => {
            out.write_str("raw ")?;
            out.write_str(range)?;
            out.write_str(" process spawn outside `bstd::procs::hermetic`: use `bstd::procs::hermetic::Hermetic` for cross-platform macOS Seatbelt and Linux Landlock/seccomp from one sans-IO `Plan`")?;
        }
        Template::MutRef => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` is deprecated in Blaze: spell unique references `&uniq`")?;
        }
        Template::RefMut => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` is deprecated in Blaze: spell unique reference bindings `ref uniq`")?;
        }
        Template::MagicSlicePrefix => {
            let rhs = span(0).unwrap_or("..");
            out.write_str("magic slice range `")?;
            out.write_str(range)?;
            out.write_str("` hardcodes the length of `")?;
            out.write_str(rhs)?;
            out.write_str("`: derive it with `strip_prefix(")?;
            out.write_str(rhs)?;
            out.write_str(")` (to also advance past the prefix) or `starts_with(")?;
            out.write_str(rhs)?;
            out.write_str(")`")?;
        }
        Template::MagicSlicePrefixMismatch => {
            let rhs = span(0).unwrap_or("..");
            out.write_str("magic slice range `")?;
            out.write_str(range)?;
            out.write_str("` has a hardcoded length that does not match `")?;
            out.write_str(rhs)?;
            out.write_str("` (this comparison can never succeed): use `strip_prefix(")?;
            out.write_str(rhs)?;
            out.write_str(")` or `starts_with(")?;
            out.write_str(rhs)?;
            out.write_str(")` so the length is derived")?;
        }
        Template::MagicSliceAdvance => {
            let prefix = span(0).unwrap_or("..");
            out.write_str("hardcoded advance `")?;
            out.write_str(range)?;
            out.write_str("` after `starts_with(")?;
            out.write_str(prefix)?;
            out.write_str(")`: derive the remainder directly with `if let Some(rest) = ..strip_prefix(")?;
            out.write_str(prefix)?;
            out.write_str(")`")?;
        }
        Template::MagicSliceBytes => {
            out.write_str("magic byte-slice length in `")?;
            out.write_str(range)?;
            out.write_str("`: derive it from `core::mem::size_of::<T>()`, a named `const`, or use a typed reader")?;
        }
        Template::MagicSliceRange => {
            out.write_str("magic slice range `")?;
            out.write_str(range)?;
            out.write_str("`: derive the length from `strip_prefix`, `.len()`, or `size_of::<T>()`, or bind a named `const` instead of hardcoding a literal")?;
        }
        Template::BoolAsInt => {
            let ty = span(0).unwrap_or("usize");
            out.write_str("boolean-to-integer cast `")?;
            out.write_str(range)?;
            out.write_str("`: use infallible `")?;
            out.write_str(ty)?;
            out.write_str("::from(..)`")?;
        }
        Template::LenZeroCheck => {
            out.write_str("manual emptiness check `")?;
            out.write_str(range)?;
            out.write_str("`: use `.is_empty()`")?;
        }
        Template::IndexLoop => {
            let slice = span(0).unwrap_or("slice");
            out.write_str("index loop `")?;
            out.write_str(range)?;
            out.write_str("` indexes `")?;
            out.write_str(slice)?;
            out.write_str("[..]` directly (unchecked stop + bounds check): iterate with `for x in &")?;
            out.write_str(slice)?;
            out.write_str("` or `")?;
            out.write_str(slice)?;
            out.write_str(".iter().enumerate()`")?;
        }
        Template::ManualFindSplit => {
            let pat = span(0).unwrap_or("pat");
            out.write_str("manual slice split after `.find(")?;
            out.write_str(pat)?;
            out.write_str(")` at `")?;
            out.write_str(range)?;
            out.write_str("`: use `.split_once(")?;
            out.write_str(pat)?;
            out.write_str(")` to derive both halves without manual offsets")?;
        }
        Template::TestGlobalAlloc => {
            out.write_str("`Alloc::global()` inside test code trips `alloc_global_tests`: use `blaze_own::testing::heap().alloc()`")?;
        }
        Template::TestExternStd => {
            out.write_str("`extern crate std;` in test code trips `std-alloc-tests`: keep tests `#![no_std]` with `blaze_own::testing::heap().alloc()` and `core::fmt`")?;
        }
        Template::MutForUniqBorrow => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` is never rebound and only uniquely borrowed: under Blaze's edition `let` allows `&uniq` directly and `mut` is only for local rebinding")?;
        }
        Template::IoRef => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` borrows the general `Io` capability bundle: take only the narrow capability needed (`&Out`, `&Fs`, `&Clock`, `&Host`, `&Args`, `CxSpawn`, ...)")?;
        }
        Template::UnusedImport => {
            out.write_str("unused or non-minimal import `")?;
            out.write_str(span(0).unwrap_or(range))?;
            out.write_str("`: remove unused entries and redundant braces (`blaze check --fix`)")?;
        }
        Template::UnusedMut => {
            out.write_str("variable `")?;
            out.write_str(span(0).unwrap_or(range))?;
            out.write_str("` does not need to be mutable: remove `mut` (`blaze check --fix`)")?;
        }
        Template::HeapLeak => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` leaks allocations: use `DropWith<Alloc<'_>>` for capability containers or borrow arena data for the arena's lifetime")?;
        }
        Template::ParallelVecs => {
            out.write_str("3+ adjacent `Vec` columns in `")?;
            out.write_str(range)?;
            out.write_str("`: prefer `blaze_own::cap::Soa<Cols>` so all columns share one length, capacity and backing allocation")?;
        }
        Template::LinearShiftInLoop => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` performs an `O(N)` shift inside a loop (`O(N²)` total): prefer `push` + sort + dedup, `remove_swap`, a `VecDeque`, or a `Map`/`Set` or dense `Id`-indexed table")?;
        }
        Template::LinearScanInLoop => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` performs an `O(N)` linear scan inside a loop (`O(N²)` total): replace with a `Map`/`Set`, a dense `Id`-indexed table, or `push` + sort + dedup")?;
        }
        Template::ConstantTimeDiv => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` performs variable-latency division/remainder in a `constant_time` scope (KyberSlash timing hazard): replace with constant-time Barrett/Montgomery multiplication")?;
        }
        Template::UnprovenUnsafe => match args.first() {
            Some(Arg::Int(1)) => {
                out.write_str("`unsafe fn` has no machine-checked safety contract: add a `requires(<precondition>)` contract (verified at call sites by `blaze prove`) or `#[blaze::trust(unsafe, reason = \"..\")]` for an irreducible FFI/hardware boundary")?;
            }
            Some(Arg::Int(2)) => {
                out.write_str("`unsafe impl` has no machine-checked proof obligation: add `#[blaze::proof(<invariant>)]` (verified by `blaze prove`) or `#[blaze::trust(unsafe, reason = \"..\")]` for an irreducible FFI/hardware boundary")?;
            }
            Some(Arg::Int(_) | Arg::Span(_) | Arg::Text(_)) | None => {
                out.write_str("`unsafe` block has no machine-checked proof obligation: add `#[blaze::proof(<invariant>)]` (verified by `blaze prove`), a refinement contract, or `#[blaze::trust(unsafe, reason = \"..\")]` for an irreducible FFI/hardware boundary")?;
            }
        },
        Template::InterleavedBumpVecPush => {
            out.write_str("loop `")?;
            out.write_str(range)?;
            out.write_str("` grows multiple collections. On a shared bump arena, interleaved growth can strand old buffers. Use `with_capacity` or `reserve` before the loop under `using alloc: Alloc<'_>`")?;
        }
        Template::QuadraticLoopOp => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` performs an `O(N)` collection shift or linear scan inside a loop (`O(N²)` total): replace with a `Map`/`Set`, dense `Id`-indexed table, `remove_swap`, or `push` + sort")?;
        }
        Template::MaxComplexityDepth => {
            out.write_str("loop `")?;
            out.write_str(range)?;
            out.write_str("` exceeds the function's `#[blaze::max_complexity(...)]` loop nesting bound: flatten the algorithm, bound the loop to a small constant, or add an explicit `// complexity-proof: <reason>` justification")?;
        }
        Template::MaxComplexityCall => {
            out.write_str("call `")?;
            out.write_str(range)?;
            out.write_str("` violates the enclosing function's `#[blaze::max_complexity(...)]` contract by invoking a higher-complexity callee (or an `O(N)` callee inside an unproved loop)")?;
        }
        Template::MaxComplexityMalformed => {
            out.write_str("malformed `#[blaze::max_complexity(...)]` attribute `")?;
            out.write_str(range)?;
            out.write_str("`: expected one of `O(1)`, `O(N)`, or `O(N log N)`")?;
        }
        Template::VariantCount | Template::VariantCountMany => {
            let names = || {
                args.iter().filter_map(|arg| match arg {
                    Arg::Text(run) => Some(findings.text_in(*run)),
                    Arg::Span(_) | Arg::Int(_) => None,
                })
            };
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("` is the number of variants of ")?;
            for (at, name) in names().enumerate() {
                out.write_str(if at == 0 { "`" } else { "`, `" })?;
                out.write_str(name)?;
            }
            out.write_str("`")?;
            if finding.template == Template::VariantCountMany {
                out.write_str(": if it counts one of them, write `core::mem::variant_count::<E>()` with that enum (feature ")?;
                out.write_str("`variant_count`) so a new variant cannot leave it stale")?;
                return Ok(());
            }
            let name = names().next().unwrap_or("?");
            out.write_str(": write `core::mem::variant_count::<")?;
            out.write_str(name)?;
            out.write_str(">()` (feature `variant_count`) so a new variant cannot leave it stale")?;
            match args.first() {
                Some(Arg::Int(crate::variants::ELSEWHERE)) => {
                    out.write_str(" (not fixed: `")?;
                    out.write_str(name)?;
                    out.write_str("` is in another module or a block, so name its path)")?;
                }
                Some(Arg::Int(crate::variants::GENERIC)) => {
                    out.write_str(" (not fixed: `")?;
                    out.write_str(name)?;
                    out.write_str("` is generic, so name its parameters)")?;
                }
                Some(Arg::Int(crate::variants::UNTYPED)) => {
                    out.write_str(" (not fixed: the type here is not known to be `usize`, which the call returns)")?;
                }
                Some(Arg::Int(_) | Arg::Span(_) | Arg::Text(_)) | None => {}
            }
        }
        Template::PreferBstdBattery => match args.first() {
            Some(Arg::Int(idx)) => {
                match blaze_lint_defs::batteries::BATTERY_REPLACEMENTS.get(crate::index(*idx)) {
                    Some(b) => {
                        out.write_str("third-party crate `")?;
                        out.write_str(b.external_crate)?;
                        out.write_str("` can be replaced with audited built-in `")?;
                        out.write_str(b.bstd_path)?;
                        out.write_str("` (leaf `")?;
                        out.write_str(b.leaf_crate)?;
                        out.write_str("`): ")?;
                        out.write_str(b.note)?;
                    }
                    None => {
                        out.write_str("third-party crate `")?;
                        out.write_str(range)?;
                        out.write_str("` can be replaced with an audited built-in `bstd` battery")?;
                    }
                }
            }
            Some(Arg::Span(_) | Arg::Text(_)) | None => {
                out.write_str("third-party crate `")?;
                out.write_str(range)?;
                out.write_str("` can be replaced with an audited built-in `bstd` battery")?;
            }
        },
        Template::UnsafeDisallowed => {
            out.write_str("`")?;
            out.write_str(range)?;
            out.write_str("`")?;
        }
        // A module rule's (rules.rs): its kind's words.
        Template::DiscardedError | Template::PathBySpelling | Template::HostTargetFact | Template::CapabilityShadowed
        | Template::CoreAssertEq | Template::QueryOption | Template::ThreadBoundCache | Template::FreestandingBound
        | Template::RawKeyBytes | Template::FmtIdiom | Template::StringDispatch | Template::ParallelSameKeyMaps
        | Template::ParallelBuckets | Template::NoExpectTooManyArgs | Template::SharedLock | Template::AllocInLoop
        | Template::PointerChasingCollection | Template::CloneInLoop | Template::IndexedSliceLoop | Template::ZipTruncating
        | Template::CompileInLoop | Template::CollectThenIter | Template::SequentialFloatAccum
        | Template::AssertInsteadOfRefinement | Template::RawThreadMath | Template::BranchDivergentInnerLoop
        | Template::DynDispatchInHotLoop | Template::AosHotTraversal | Template::VerifiedByConstruction
        | Template::ManualWireCodec | Template::ManualStateMachine | Template::ManualCapThreading
        | Template::NonLinearTransfer | Template::ManualAnyAllFind | Template::ManualMapFilterPush
        | Template::ManualFoldReduce | Template::TempVecBetweenLoops | Template::ImpureCombinatorCapture
        | Template::ManualOptionResultCombinator | Template::PreferExpectOverAllow | Template::SwallowedErrorCause
        | Template::DuplicateContainer | Template::ChainedStrMatch
        | Template::SilentStoreErrorDrop | Template::IncompleteKeyHashDestructure | Template::LossyMapErr
        | Template::FailOpenBudgetBreak | Template::BoolStateAcrossTry | Template::LossyIoInDigest
        | Template::NestedLinearScan
        | Template::UncheckedAlignRound | Template::BrandedAllocNew | Template::UncheckedSliceCopyCast
        | Template::UncheckedSymbolUnderscoreStrip | Template::TransmuteLifetimeExtend | Template::UncheckedNanPartialCmpSort
        | Template::UnboundedWithCapacity | Template::Stage0UnsupportedStd | Template::UnorderedMapIterInCodegen
        | Template::ProcMacroFnLike | Template::IgnoredFallibleResult => match crate::rules::by_template(finding.template) {
            Some(module) => {
                crate::rules::show(module, range, args, out)?;
            }
            None => {
                out.write_str("`")?;
                out.write_str(range)?;
                out.write_str("`")?;
            }
        },
    }
    Ok(())
}
