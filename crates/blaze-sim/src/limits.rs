//! Small biased capacities and named reach points used in storage simulations.

use crate::tape::{Int, SIGN, Tape};
use core::fmt::Debug;

pub trait Limits: Copy + Debug {
    const SHIPPED: Self;
    fn draw(tape: &Tape) -> Self;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointId {
    path: &'static str,
}
impl PointId {
    pub const fn from_points_macro(path: &'static str) -> Self {
        Self { path }
    }
    pub const fn path(self) -> &'static str {
        self.path
    }
}
pub trait Point: Copy + Eq + Debug + 'static {
    const ALL: &'static [Self];
    const IDS: &'static [PointId];
    fn id(self) -> PointId;
}
#[macro_export]
macro_rules! points {
    ($(#[$meta:meta])* $vis:vis enum $name:ident {
        $($(#[$vmeta:meta])* $variant:ident),+ $(,)?
    }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        $vis enum $name { $($(#[$vmeta])* $variant,)+ }
        impl $name {
            $vis const fn id(self) -> $crate::PointId {
                match self {
                    $($name::$variant => $crate::PointId::from_points_macro(concat!(
                        module_path!(), "::", stringify!($name), "::", stringify!($variant)
                    )),)+
                }
            }
        }
        impl $crate::Point for $name {
            const ALL: &'static [$name] = &[$($name::$variant),+];
            const IDS: &'static [$crate::PointId] = &[$($name::$variant.id()),+];
            fn id(self) -> $crate::PointId { $name::id(self) }
        }
    };
}
pub(crate) const LIMIT_KINDS: u64 = 16;
pub(crate) fn limit_of_kind(kind: u64, min: u128, max: u128) -> Option<u128> {
    match kind {
        0..=6 => Some(min),
        7..=10 => Some(min.saturating_add(1).min(max)),
        11..=12 => Some(min.saturating_add(2).min(max)),
        13 => None,
        _ => Some(max),
    }
}
pub(crate) const TINY_CAP_KINDS: u64 = 16;
pub(crate) enum TinyCapChoice {
    Fixed(u128),
    LogScale,
    Uniform,
}
pub(crate) fn tiny_cap_of_kind<T: Int>(kind: u64, min: u128, max: u128) -> TinyCapChoice {
    match kind {
        0..=4 => TinyCapChoice::Fixed(min),
        5..=7 => TinyCapChoice::Fixed(min.saturating_add(1).min(max)),
        8..=11 => {
            let positive = min.saturating_sub(if T::SIGNED { SIGN } else { 0 });
            let step = if kind < 10 { positive.max(2) } else { positive.saturating_mul(3).max(3) };
            TinyCapChoice::Fixed(min.saturating_add(step).min(max))
        }
        12..=13 => TinyCapChoice::LogScale,
        14 => TinyCapChoice::Uniform,
        _ => TinyCapChoice::Fixed(max),
    }
}
pub fn tiny_cap<T: Int>(tape: &Tape, min: T, max: T, label: &'static str) -> T {
    tape.tiny_cap(min, max, label)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimLimits {
    pub segment_bytes: u64,
    pub max_segments: usize,
    pub batch_items: usize,
    pub cache_slots: usize,
}
impl SimLimits {
    pub const HOSTILE_MIN: Self =
        Self { segment_bytes: 64, max_segments: 1, batch_items: 1, cache_slots: 1 };
    pub const HOSTILE_MAX: Self =
        Self { segment_bytes: 4096, max_segments: 4, batch_items: 4, cache_slots: 4 };
    pub const SHIPPED: Self = Self {
        segment_bytes: 4 * 1024 * 1024 * 1024,
        max_segments: 64,
        batch_items: 1024,
        cache_slots: 4096,
    };
    pub fn draw_hostile(tape: &Tape) -> Self {
        Self::draw_between(tape, Self::HOSTILE_MIN, Self::HOSTILE_MAX)
    }
    pub fn draw_between(tape: &Tape, min: Self, max: Self) -> Self {
        Self {
            segment_bytes: tape.tiny_cap(min.segment_bytes, max.segment_bytes, "segment bytes"),
            max_segments: tape.tiny_cap(min.max_segments, max.max_segments, "max segments"),
            batch_items: tape.tiny_cap(min.batch_items, max.batch_items, "batch items"),
            cache_slots: tape.tiny_cap(min.cache_slots, max.cache_slots, "cache slots"),
        }
    }
}
impl Limits for SimLimits {
    const SHIPPED: Self = SimLimits::SHIPPED;
    fn draw(tape: &Tape) -> Self {
        Self {
            segment_bytes: tape
                .tiny_cap_or_shipped(Self::SHIPPED.segment_bytes, 64, 4096, "segment bytes")
                .unwrap(),
            max_segments: tape
                .tiny_cap_or_shipped(Self::SHIPPED.max_segments, 1, 4, "max segments")
                .unwrap(),
            batch_items: tape
                .tiny_cap_or_shipped(Self::SHIPPED.batch_items, 1, 4, "batch items")
                .unwrap(),
            cache_slots: tape
                .tiny_cap_or_shipped(Self::SHIPPED.cache_slots, 1, 4, "cache slots")
                .unwrap(),
        }
    }
}
pub(crate) struct CapRange<T> {
    shipped: T,
    min: T,
    max: T,
}
impl<T: Int> CapRange<T> {
    pub(crate) fn new(shipped: T, min: T, max: T) -> Option<Self> {
        (min.to_ordered() <= max.to_ordered() && max.to_ordered() <= shipped.to_ordered())
            .then_some(Self { shipped, min, max })
    }
    pub(crate) fn draw(self, tape: &Tape, label: &'static str) -> T {
        if self.min.to_ordered() == self.shipped.to_ordered() || tape.below(8, label) == 7 {
            self.shipped
        } else {
            tape.tiny_cap(self.min, self.max, label)
        }
    }
}
