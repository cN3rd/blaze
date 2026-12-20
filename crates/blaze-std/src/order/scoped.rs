//! Native Blaze `using ord: &O` / `with ord = ...` surface over [`super::OrdStrategy`].
//!
//! The strategy type `O` appears only in the implicit parameter, so the tests specify it
//! before capability lookup. Blaze supplies the canonical witness or borrows a lexical one.
//!
//! - `sort::<&str, NaturalOrd>(&mut names)` uses the canonical default.
//! - `with ord = AsciiCaseInsensitiveOrd { sort::<&str, AsciiCaseInsensitiveOrd>(&mut names); }`
//! - `with ord = ReverseOrd { sort::<u32, ReverseOrd>(&mut nums); }`
//! - `with ord = WeightedOrd::new(&weights) { sort::<usize, WeightedOrd<'_>>(&mut ids); }`

use super::{OrdStrategy, binary_search_with, is_sorted_with, sort_with};

/// Sorts `slice` in place using the lexically active `ord` strategy (defaulting to
/// [`super::NaturalOrd`] when no `with ord = ...` scope is active).
#[inline]
pub fn sort<T, O: OrdStrategy<T>>(slice: &mut [T], ord: &O) {
    sort_with(slice, ord);
}

/// Returns `true` iff `slice` is sorted under the lexically active `ord` strategy.
#[inline]
pub fn is_sorted<T, O: OrdStrategy<T>>(slice: &[T], ord: &O) -> bool {
    is_sorted_with(slice, ord)
}

/// Binary-searches `slice` under the lexically active `ord` strategy.
#[inline]
pub fn binary_search<T, O: OrdStrategy<T>>(slice: &[T], target: &T, ord: &O) -> Result<usize, usize>
{
    binary_search_with(slice, target, ord)
}

#[cfg(test)]
mod tests {
    use super::{binary_search, is_sorted, sort};
    use crate::order::{AsciiCaseInsensitiveOrd, NaturalOrd, ReverseOrd, WeightedOrd};

    #[test]
    fn scoped_using_ord_canonical_default_and_explicit_with_overrides() {
        // 1. Canonical default fallback (no `with` block -> `NaturalOrd`).
        let mut names = ["beta", "Alpha", "gamma", "delta"];
        sort::<&str, NaturalOrd>(&mut names, &NaturalOrd);
        assert_eq!(names, ["Alpha", "beta", "delta", "gamma"]);
        assert!(is_sorted::<&str, NaturalOrd>(&names, &NaturalOrd));

        // 2. Explicit `with ord = AsciiCaseInsensitiveOrd { ... }` on foreign `&str`.
        let mut ci_names = ["charlie", "Bravo", "alpha"];
        { let ord = AsciiCaseInsensitiveOrd;
            sort::<&str, AsciiCaseInsensitiveOrd>(&mut ci_names, &ord);
            assert!(is_sorted::<&str, AsciiCaseInsensitiveOrd>(&ci_names, &ord));
            assert_eq!(binary_search::<&str, AsciiCaseInsensitiveOrd>(&ci_names, &"BRAVO", &ord), Ok(1));
        }
        assert_eq!(ci_names, ["alpha", "Bravo", "charlie"]);

        // 3. Explicit `with ord = ReverseOrd { ... }` — zero `Reverse<T>` wrapper newtypes.
        let mut nums = [10u32, 30, 20, 40];
        { let ord = ReverseOrd;
            sort::<u32, ReverseOrd>(&mut nums, &ord);
            assert!(is_sorted::<u32, ReverseOrd>(&nums, &ord));
        }
        assert_eq!(nums, [40, 30, 20, 10]);

        // 4. Stateful runtime comparator `with ord = WeightedOrd::new(&weights) { ... }`.
        let weights = [100, 5, 42, 5];
        let mut ids = [0usize, 1, 2, 3];
        { let ord = WeightedOrd::new(&weights);
            sort::<usize, WeightedOrd<'_>>(&mut ids, &ord);
            assert!(is_sorted::<usize, WeightedOrd<'_>>(&ids, &ord));
            assert_eq!(binary_search::<usize, WeightedOrd<'_>>(&ids, &2, &ord), Ok(2));
        }
        assert_eq!(ids, [1, 3, 2, 0]);
    }
}
