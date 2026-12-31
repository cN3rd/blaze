//! Fixed-size field sets and partial-borrow views.

/// Zero-based struct field index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FieldId(pub u32);

/// Permission requested for an individual field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FieldPerm {
    Shared,
    Unique,
}

/// Error accessing a field through a restricted view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewError {
    FieldOutsideView { field: FieldId, required: FieldPerm },
    MutatingSharedField { field: FieldId },
}

/// Fixed 256-bit field bitset (`[u64; 4]`) for zero-allocation partial-borrow view types
/// (`&mut S.{a, b}`, `&S.{c}`).
///
/// Represents any subset of up to 256 struct fields (`0..256`) with `Copy`, `const fn`
/// set-algebra operations and zero heap allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FieldSet(pub [u64; 4]);

impl FieldSet {
    /// Maximum number of fields directly tracked in a [`FieldSet`].
    pub const MAX_FIELDS: u16 = 256;

    /// Empty field set (`S.{}` — borrows no fields).
    pub const EMPTY: Self = Self([0, 0, 0, 0]);

    /// Full field set (`&S` / `&mut S` — borrows all fields of `S`).
    pub const ALL: Self = Self([u64::MAX, u64::MAX, u64::MAX, u64::MAX]);

    /// Constructs a singleton set containing only `field` (or [`Self::EMPTY`] if `field >= 256`).
    #[inline]
    pub const fn singleton(field: u16) -> Self {
        let word = field >> 6;
        let bit = (field & 63) as u32;
        let mask = 1u64 << bit;
        match word {
            0 => Self([mask, 0, 0, 0]),
            1 => Self([0, mask, 0, 0]),
            2 => Self([0, 0, mask, 0]),
            3 => Self([0, 0, 0, mask]),
            _ => Self::EMPTY,
        }
    }

    /// Returns `self` with `field` added (`const`-friendly builder).
    #[inline]
    pub const fn with(self, field: u16) -> Self {
        self.union(Self::singleton(field))
    }

    /// Constructs a [`FieldSet`] containing every field id in `fields`.
    #[inline]
    pub fn from_fields(fields: &[u16]) -> Self {
        let mut set = Self::EMPTY;
        for &f in fields {
            set = set.union(Self::singleton(f));
        }
        set
    }

    /// Set union (`self ∪ other`).
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        let Self([a0, a1, a2, a3]) = self;
        let Self([b0, b1, b2, b3]) = other;
        Self([a0 | b0, a1 | b1, a2 | b2, a3 | b3])
    }

    /// Set intersection (`self ∩ other`).
    #[inline]
    pub const fn intersect(self, other: Self) -> Self {
        let Self([a0, a1, a2, a3]) = self;
        let Self([b0, b1, b2, b3]) = other;
        Self([a0 & b0, a1 & b1, a2 & b2, a3 & b3])
    }

    /// Set difference (`self \ other`).
    #[inline]
    pub const fn difference(self, other: Self) -> Self {
        let Self([a0, a1, a2, a3]) = self;
        let Self([b0, b1, b2, b3]) = other;
        Self([a0 & !b0, a1 & !b1, a2 & !b2, a3 & !b3])
    }

    /// Returns `true` iff no fields are set.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        let Self([w0, w1, w2, w3]) = *self;
        (w0 | w1 | w2 | w3) == 0
    }

    /// Returns `true` iff every field in `self` is also present in `other` (`self ⊆ other`).
    #[inline]
    pub const fn is_subset_of(&self, other: &Self) -> bool {
        let Self([a0, a1, a2, a3]) = *self;
        let Self([b0, b1, b2, b3]) = *other;
        ((a0 & !b0) | (a1 & !b1) | (a2 & !b2) | (a3 & !b3)) == 0
    }

    /// Returns `true` iff `self` and `other` share no fields (`self ∩ other == ∅`).
    #[inline]
    pub const fn is_disjoint(&self, other: &Self) -> bool {
        let Self([a0, a1, a2, a3]) = *self;
        let Self([b0, b1, b2, b3]) = *other;
        ((a0 & b0) | (a1 & b1) | (a2 & b2) | (a3 & b3)) == 0
    }

    /// Returns `true` iff `field` is present in `self`.
    #[inline]
    pub const fn contains(&self, field: u16) -> bool {
        let Self([w0, w1, w2, w3]) = *self;
        let word = field >> 6;
        let bit = (field & 63) as u32;
        let mask = 1u64 << bit;
        match word {
            0 => (w0 & mask) != 0,
            1 => (w1 & mask) != 0,
            2 => (w2 & mask) != 0,
            3 => (w3 & mask) != 0,
            _ => false,
        }
    }

    /// Number of fields set in `self` (`0..=256`).
    #[inline]
    pub const fn count(&self) -> u32 {
        let Self([w0, w1, w2, w3]) = *self;
        w0.count_ones() + w1.count_ones() + w2.count_ones() + w3.count_ones()
    }

    /// Returns a [`FieldSet`] with bits `0..n_fields` set (saturated at 256).
    #[inline]
    pub const fn all_of(n_fields: u16) -> Self {
        if n_fields >= 256 {
            return Self::ALL;
        }
        let mut words = [0u64; 4];
        let full_words = (n_fields >> 6) as usize;
        let rem_bits = (n_fields & 63) as u32;
        let mut i = 0;
        while i < full_words {
            words[i] = u64::MAX;
            i += 1;
        }
        if rem_bits > 0 && full_words < 4 {
            words[full_words] = (1u64 << rem_bits) - 1;
        }
        Self(words)
    }

    /// Lowest set field index (`0..256`), or `None` if empty.
    #[inline]
    pub const fn first_set(&self) -> Option<u16> {
        let Self([w0, w1, w2, w3]) = *self;
        if w0 != 0 {
            return Some(w0.trailing_zeros() as u16);
        }
        if w1 != 0 {
            return Some(64 + (w1.trailing_zeros() as u16));
        }
        if w2 != 0 {
            return Some(128 + (w2.trailing_zeros() as u16));
        }
        if w3 != 0 {
            return Some(192 + (w3.trailing_zeros() as u16));
        }
        None
    }
}

/// Zero-allocation mixed-permission view over a struct's fields (`&S.{a, mut b}`, `&mut S.{a}`,
/// `&S.{.. - b}`, `&S.{}`).
///
/// Invariant: `writable ⊆ readable` (every mutable field is also readable).
/// - `&S` (whole shared): `readable = ALL, writable = EMPTY`
/// - `&mut S` (whole mutable): `readable = ALL, writable = ALL`
/// - `&S.{}` (empty): `readable = EMPTY, writable = EMPTY`
/// - `&S.{a, mut b}`: `readable = {a, b}, writable = {b}`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FieldView {
    /// Fields readable through this view (`Shared` or `Unique`).
    pub readable: FieldSet,
    /// Fields mutably accessible through this view (`Unique`; always a subset of `readable`).
    pub writable: FieldSet,
}

impl FieldView {
    /// Empty view (`&self.{}`): borrows no fields and conflicts with nothing.
    pub const EMPTY: Self = Self { readable: FieldSet::EMPTY, writable: FieldSet::EMPTY };

    /// Whole-struct shared borrow (`&S`).
    pub const WHOLE_SHARED: Self = Self { readable: FieldSet::ALL, writable: FieldSet::EMPTY };

    /// Whole-struct mutable borrow (`&mut S`).
    pub const WHOLE_MUT: Self = Self { readable: FieldSet::ALL, writable: FieldSet::ALL };

    /// Construct a canonical `FieldView` enforcing `writable ⊆ readable`.
    #[inline]
    pub const fn new(readable: FieldSet, writable: FieldSet) -> Self {
        Self { readable: readable.union(writable), writable }
    }

    /// Shared-only partial view `&S.{fields}`.
    #[inline]
    pub const fn shared(fields: FieldSet) -> Self {
        Self { readable: fields, writable: FieldSet::EMPTY }
    }

    /// All-mutable partial view `&mut S.{fields}`.
    #[inline]
    pub const fn unique(fields: FieldSet) -> Self {
        Self { readable: fields, writable: fields }
    }

    /// Complement view `&S.{.. - excluded}` or `&mut S.{.. - excluded}` over `n_fields` fields,
    /// with optional explicit mutable overrides `mut_overrides` (e.g. `&self.{.. - a, mut b}`).
    #[inline]
    pub const fn from_complement(
        n_fields: u16,
        excluded: FieldSet,
        outer_mut: bool,
        mut_overrides: FieldSet,
    ) -> Self {
        let base = FieldSet::all_of(n_fields).difference(excluded);
        let writable = if outer_mut { base } else { base.intersect(mut_overrides) };
        Self { readable: base, writable }
    }

    /// Fields that are borrowed ONLY as shared (`readable \ writable`).
    #[inline]
    pub const fn shared_only(&self) -> FieldSet {
        self.readable.difference(self.writable)
    }

    /// True if no fields are borrowed (`&self.{}`).
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.readable.is_empty() && self.writable.is_empty()
    }

    /// True if this is an un-narrowed whole-struct borrow (`&S` or `&mut S`).
    #[inline]
    pub const fn is_whole(&self) -> bool {
        let Self { readable: FieldSet([r0, r1, r2, r3]), writable: FieldSet([w0, w1, w2, w3]) } =
            *self;
        let all_r = (r0 & r1 & r2 & r3) == u64::MAX;
        let all_w = (w0 & w1 & w2 & w3) == u64::MAX;
        let no_w = (w0 | w1 | w2 | w3) == 0;
        all_r && (all_w || no_w)
    }

    /// True if any field has mutable/unique access (determines ABI pointer mutability).
    #[inline]
    pub const fn has_writable(&self) -> bool {
        !self.writable.is_empty()
    }

    /// True iff `self` (available view) can soundly narrow/coerce to `want` (required view):
    /// every readable field required by `want` is readable in `self`, and every writable field
    /// required by `want` is writable in `self`.
    #[inline]
    pub const fn can_narrow_to(&self, want: &Self) -> bool {
        self.writable.is_subset_of(&self.readable)
            && want.writable.is_subset_of(&want.readable)
            && want.readable.is_subset_of(&self.readable)
            && want.writable.is_subset_of(&self.writable)
    }

    /// Exact set of fields where simultaneous views `self` and `other` on the same place conflict
    /// under XOR mutability (`Empty` iff the two views can coexist).
    #[inline]
    pub const fn conflict_fields(&self, other: &Self) -> FieldSet {
        // Public struct literals can omit readable bits. Two writers still alias.
        self.writable
            .intersect(other.readable.union(other.writable))
            .union(other.writable.intersect(self.readable))
    }

    /// True iff `self` and `other` conflict on at least one field.
    #[inline]
    pub const fn conflicts_with(&self, other: &Self) -> bool {
        !self.conflict_fields(other).is_empty()
    }

    /// Least upper bound (`self ∪ other`) for private-method view inference.
    #[inline]
    pub const fn union(&self, other: &Self) -> Self {
        Self {
            readable: self.readable.union(other.readable),
            writable: self.writable.union(other.writable),
        }
    }

    /// Check whether a single direct field access (`field`, `is_mut`) is legal inside `self`.
    #[inline]
    pub const fn check_field_access(&self, field: u16, is_mut: bool) -> Result<(), ViewError> {
        if !self.readable.contains(field) {
            return Err(ViewError::FieldOutsideView {
                field: FieldId(field as u32),
                required: if is_mut { FieldPerm::Unique } else { FieldPerm::Shared },
            });
        }
        if is_mut && !self.writable.contains(field) {
            return Err(ViewError::MutatingSharedField { field: FieldId(field as u32) });
        }
        Ok(())
    }

    /// Encode into 64 deterministic little-endian bytes for head-record persistence.
    #[inline]
    pub const fn to_bytes(&self) -> [u8; 64] {
        let mut out = [0u8; 64];
        let words = [
            self.readable.0[0],
            self.readable.0[1],
            self.readable.0[2],
            self.readable.0[3],
            self.writable.0[0],
            self.writable.0[1],
            self.writable.0[2],
            self.writable.0[3],
        ];
        let mut i = 0;
        while i < 8 {
            let b = words[i].to_le_bytes();
            let base = i * 8;
            out[base] = b[0];
            out[base + 1] = b[1];
            out[base + 2] = b[2];
            out[base + 3] = b[3];
            out[base + 4] = b[4];
            out[base + 5] = b[5];
            out[base + 6] = b[6];
            out[base + 7] = b[7];
            i += 1;
        }
        out
    }

    /// Decode from 64 little-endian bytes, restoring the `writable ⊆ readable` invariant.
    #[inline]
    pub const fn from_bytes(bytes: [u8; 64]) -> Self {
        let mut w = [0u64; 8];
        let mut i = 0;
        while i < 8 {
            let base = i * 8;
            w[i] = u64::from_le_bytes([
                bytes[base],
                bytes[base + 1],
                bytes[base + 2],
                bytes[base + 3],
                bytes[base + 4],
                bytes[base + 5],
                bytes[base + 6],
                bytes[base + 7],
            ]);
            i += 1;
        }
        Self::new(FieldSet([w[0], w[1], w[2], w[3]]), FieldSet([w[4], w[5], w[6], w[7]]))
    }
}

/// Borrow mutability of a homogeneous partial-borrow [`PlaceViewTy`] (`&S.{...}` vs `&mut S.{...}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ViewMut {
    /// Shared borrow (`&S.{...}`): read-only, compatible with concurrent shared borrows.
    Shared,
    /// Exclusive mutable borrow (`&mut S.{...}`): read/write, conflicts with any overlapping borrow.
    Mut,
}

impl ViewMut {
    /// Converts into [`FieldPerm`].
    #[inline]
    pub const fn to_field_perm(self) -> FieldPerm {
        match self {
            Self::Shared => FieldPerm::Shared,
            Self::Mut => FieldPerm::Unique,
        }
    }

    /// Converts from [`FieldPerm`].
    #[inline]
    pub const fn from_field_perm(perm: FieldPerm) -> Self {
        match perm {
            FieldPerm::Shared => Self::Shared,
            FieldPerm::Unique => Self::Mut,
        }
    }
}

/// Partial-borrow view type on a struct place (`&mut S.{a, b}` or `&S.{c}`), carrying zero heap
/// allocations and identical single-pointer machine ABI to `&S` / `&mut S`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PlaceViewTy {
    /// Nominal struct type identifier (`Def.0` / ADT id).
    pub struct_id: u32,
    /// Shared (`&`) or exclusive (`&mut`) view permission.
    pub mutability: ViewMut,
    /// Exact subset of fields accessible through this view (`FieldSet::ALL` for whole `&S`/`&mut S`).
    pub fields: FieldSet,
}

impl PlaceViewTy {
    /// Constructs a partial-borrow view type on `struct_id`.
    #[inline]
    pub const fn new(struct_id: u32, mutability: ViewMut, fields: FieldSet) -> Self {
        Self { struct_id, mutability, fields }
    }

    /// Constructs a shared partial view `&S.{fields}`.
    #[inline]
    pub const fn shared(struct_id: u32, fields: FieldSet) -> Self {
        Self { struct_id, mutability: ViewMut::Shared, fields }
    }

    /// Constructs a mutable partial view `&mut S.{fields}`.
    #[inline]
    pub const fn unique(struct_id: u32, fields: FieldSet) -> Self {
        Self { struct_id, mutability: ViewMut::Mut, fields }
    }

    /// Whole-struct shared borrow `&S` (`FieldSet::ALL`).
    #[inline]
    pub const fn whole_shared(struct_id: u32) -> Self {
        Self { struct_id, mutability: ViewMut::Shared, fields: FieldSet::ALL }
    }

    /// Whole-struct mutable borrow `&mut S` (`FieldSet::ALL`).
    #[inline]
    pub const fn whole_mut(struct_id: u32) -> Self {
        Self { struct_id, mutability: ViewMut::Mut, fields: FieldSet::ALL }
    }

    /// Returns `true` iff two simultaneous views of the same struct conflict under XOR mutability:
    /// `(self.mutability == Mut || other.mutability == Mut) && !self.fields.is_disjoint(&other.fields)`.
    #[inline]
    pub const fn conflicts_with(&self, other: &Self) -> bool {
        self.struct_id == other.struct_id
            && (matches!(self.mutability, ViewMut::Mut) || matches!(other.mutability, ViewMut::Mut))
            && !self.fields.is_disjoint(&other.fields)
    }

    /// Returns `true` iff `self` can soundly narrow/reborrow to `target`:
    /// same struct, `target.fields ⊆ self.fields`, and `Mut -> Mut|Shared` / `Shared -> Shared`.
    #[inline]
    pub const fn can_narrow_to(&self, target: &Self) -> bool {
        let mut_ok = match (self.mutability, target.mutability) {
            (ViewMut::Mut, ViewMut::Mut | ViewMut::Shared) => true,
            (ViewMut::Shared, ViewMut::Shared) => true,
            (ViewMut::Shared, ViewMut::Mut) => false,
        };
        self.struct_id == target.struct_id && mut_ok && target.fields.is_subset_of(&self.fields)
    }

    /// Splits `&mut S.{a, b, c}` (or `&S.{a, b, c}`) into two disjoint views
    /// `(&mut S.{subset}, &mut S.{fields \ subset})`, returning `None` if `subset ⊈ self.fields`.
    #[inline]
    pub const fn split(&self, subset: FieldSet) -> Option<(Self, Self)> {
        if !subset.is_subset_of(&self.fields) {
            return None;
        }
        let left = Self { struct_id: self.struct_id, mutability: self.mutability, fields: subset };
        let right = Self {
            struct_id: self.struct_id,
            mutability: self.mutability,
            fields: self.fields.difference(subset),
        };
        Some((left, right))
    }
}

// =================================================================================================
// Tests (View Type Acceptance & Refusal Fixtures)
// =================================================================================================

#[cfg(test)]
mod tests {
    use super::{FieldId, FieldPerm, FieldSet, FieldView, ViewError};

    #[test]
    fn overrides_cannot_grant_excluded_or_nonexistent_fields() {
        let view = FieldView::from_complement(2, FieldSet::singleton(1), false, FieldSet::ALL);
        assert_eq!(view, FieldView::unique(FieldSet::singleton(0)));
    }

    #[test]
    fn missing_read_bits_do_not_hide_two_writers() {
        let bad = FieldView { readable: FieldSet::EMPTY, writable: FieldSet::singleton(0) };
        assert!(bad.conflicts_with(&bad));
        assert!(!FieldView::WHOLE_MUT.can_narrow_to(&bad));
        assert!(!bad.can_narrow_to(&bad));
    }

    #[test]
    fn field_view_mixed_complement_narrow_conflict_and_roundtrip() {
        // Mixed view `&S.{0, mut 1}` vs `&S.{0, mut 2}` -> compatible!
        let v_a_mut_b = FieldView::new(FieldSet::from_fields(&[0, 1]), FieldSet::singleton(1));
        let v_a_mut_c = FieldView::new(FieldSet::from_fields(&[0, 2]), FieldSet::singleton(2));
        let v_a_only = FieldView::shared(FieldSet::singleton(0));
        let v_mut_a = FieldView::unique(FieldSet::singleton(0));

        assert!(!v_a_mut_b.conflicts_with(&v_a_mut_c));
        assert_eq!(v_a_mut_b.conflict_fields(&v_a_mut_c), FieldSet::EMPTY);
        assert!(v_a_mut_b.conflicts_with(&v_mut_a));
        assert_eq!(v_a_mut_b.conflict_fields(&v_mut_a), FieldSet::singleton(0));

        // Subtyping / narrowing:
        assert!(FieldView::WHOLE_MUT.can_narrow_to(&v_a_mut_b));
        assert!(!FieldView::WHOLE_SHARED.can_narrow_to(&v_a_mut_b));
        assert!(FieldView::WHOLE_SHARED.can_narrow_to(&v_a_only));
        assert!(v_a_mut_b.can_narrow_to(&v_a_only));
        assert!(v_a_mut_b.can_narrow_to(&FieldView::unique(FieldSet::singleton(1))));
        assert!(!v_a_mut_b.can_narrow_to(&v_mut_a));
        assert!(v_a_mut_b.can_narrow_to(&FieldView::EMPTY));

        // Direct field access checks:
        assert_eq!(v_a_mut_b.check_field_access(0, false), Ok(()));
        assert_eq!(
            v_a_mut_b.check_field_access(0, true),
            Err(ViewError::MutatingSharedField { field: FieldId(0) })
        );
        assert_eq!(v_a_mut_b.check_field_access(1, true), Ok(()));
        assert_eq!(
            v_a_mut_b.check_field_access(2, false),
            Err(ViewError::FieldOutsideView { field: FieldId(2), required: FieldPerm::Shared })
        );

        // Complement view `&self.{.. - 1, mut 2}` over 4 fields -> readable {0, 2, 3}, writable {2}.
        let comp =
            FieldView::from_complement(4, FieldSet::singleton(1), false, FieldSet::singleton(2));
        assert_eq!(comp.readable, FieldSet::from_fields(&[0, 2, 3]));
        assert_eq!(comp.writable, FieldSet::singleton(2));
        assert_eq!(comp.shared_only(), FieldSet::from_fields(&[0, 3]));

        // Deterministic 64-byte roundtrip:
        assert_eq!(FieldView::from_bytes(v_a_mut_b.to_bytes()), v_a_mut_b);
        assert_eq!(FieldView::from_bytes(comp.to_bytes()), comp);
        assert!(FieldView::WHOLE_SHARED.is_whole());
        assert!(FieldView::WHOLE_MUT.is_whole());
        assert!(!v_a_mut_b.is_whole());
    }
}
