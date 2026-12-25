//! Global interning in sharded, append-only arenas (docs/plan/design/bottom.md section 3, "Identity and
//! keys"): an interned value is stored once, never moves and is never freed while the process
//! runs. An [`Interned`]'s handle is a `Copy` pointer compared by address. A [`Symbol`]'s is a
//! `u32` ID into the process's symbol table.
//!
//! Unsafe code lives in three modules with safe APIs: `space` owns the raw region and ID
//! column, `arena` certifies that stored pointers remain valid across threads for the process
//! lifetime, and `typed` initializes and reads typed records. The symbol table's text view is
//! `symbol`'s `text` module.

#![deny(unsafe_code)]
#![feature(allocator_api)]

#[expect(unsafe_code, reason = "the arena index holds initialized process-lifetime value pointers across threads")]
mod arena;
mod concat;
mod intern;
mod intern_slice;
#[expect(unsafe_code, reason = "space owns raw region accesses and published pointer reads")]
mod space;
mod symbol;
mod sync;
mod table;
#[expect(unsafe_code, reason = "typed initializes and reads the arena's typed records")]
mod typed;

/// Counts allocations so the read paths' tests hold them to a budget.
#[cfg(all(test, not(blaze_check)))]
#[global_allocator]
static ALLOC: blaze_alloc_count::Counting = blaze_alloc_count::Counting;


pub use self::intern::{InternStorage, Internable, Interned, InternedRef, impl_internable};
pub use self::intern_slice::{
    HeaderSlice, HeaderWithLength, InternSliceStorage, InternedSlice, InternedSliceRef,
    SliceInternable, impl_slice_internable,
};
pub use self::symbol::{KnownNames, Symbol, order_key, symbols as sym};
