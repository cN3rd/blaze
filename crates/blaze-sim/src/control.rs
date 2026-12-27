//! A planted bug passes its control only when the clean seeds pass and its oracle catches it.

use core::fmt::{self, Debug, Display};
use core::panic::Location;
use crate::check::{report_here, search_observing};
use crate::search::{Broke, Broken, Config, Origin, Verdict};
use crate::tape::Tape;

pub use blaze_own::planted::{NoPlant, Planted, Plants};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal { Blocked, Missed, OtherInvariant, Unjudged }
impl Refusal {
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::Missed => "missed",
            Self::OtherInvariant => "other-invariant",
            Self::Unjudged => "unjudged",
        }
    }
}
pub const MOST_PLANTS: usize = 64;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlsFailed {
    pub message: String,
    refusals: [Option<Refusal>; MOST_PLANTS],
    plants: usize,
}
impl ControlsFailed {
    fn new(plants: usize) -> Self {
        Self { message: String::new(), refusals: [None; MOST_PLANTS], plants }
    }
    pub fn plants(&self) -> usize { self.plants }
    pub fn refusal(&self, at: usize) -> Option<Refusal> {
        self.refusals.get(at).copied().flatten().filter(|_| at < self.plants)
    }
    pub fn blocked(&self) -> bool {
        self.plants > 0 && self.refusals[..self.plants].iter().all(|r| *r == Some(Refusal::Blocked))
    }
    fn refuse(&mut self, index: usize, plant: &str, refusal: Refusal, why: &str) {
        self.refusals[index] = Some(refusal);
        self.message.push_str(&format!("blaze-sim control {}: control {plant}: {why}\n", refusal.tag()));
    }
    fn finish(self) {
        if self.refusals[..self.plants].iter().any(Option::is_some) {
            eprint!("{}", self.message);
            std::panic::panic_any(self);
        }
    }
}
impl Display for ControlsFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.message) }
}

pub struct Expect<E> { name: &'static str, holds: fn(&E) -> bool }
impl<E> Copy for Expect<E> {}
impl<E> Clone for Expect<E> { fn clone(&self) -> Self { *self } }
impl<E> Debug for Expect<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("Expect").field("name", &self.name).finish() }
}
impl<E> Expect<E> {
    pub const fn new(name: &'static str, holds: fn(&E) -> bool) -> Self { Self { name, holds } }
    pub const fn name(self) -> &'static str { self.name }
    pub fn holds(self, broken: &E) -> bool { (self.holds)(broken) }
}

pub trait Plant<E>: Plants + Debug {
    const NONE: Self;
    const ALL: &'static [Self];
    fn name(self) -> &'static str;
    fn breaks(self) -> Expect<E>;
}

#[macro_export]
macro_rules! plants {
    (
        $(#[$meta:meta])* impl $name:ident breaks $error:ty {
            $(#[$none_meta:meta])* None,
            $($(#[$vmeta:meta])* $variant:ident => $pattern:pat),+ $(,)?
        }
    ) => {
        impl $crate::Plant<$error> for $name {
            const NONE: $name = $name::None;
            const ALL: &'static [$name] = &[$($name::$variant),+];
            fn name(self) -> &'static str {
                match self { $name::None => "None", $($name::$variant => stringify!($variant),)+ }
            }
            fn breaks(self) -> $crate::Expect<$error> {
                match self {
                    $name::None => $crate::Expect::new("no invariant", |_: &$error| false),
                    $($name::$variant => $crate::Expect::new(stringify!($pattern),
                        |broken: &$error| matches!(broken, $pattern)),)+
                }
            }
        }
    };
    (
        $(#[$meta:meta])* $vis:vis enum $name:ident breaks $error:ty {
            $(#[$none_meta:meta])* None,
            $($(#[$vmeta:meta])* $variant:ident => $pattern:pat),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        $vis enum $name { $(#[$none_meta])* None, $($(#[$vmeta])* $variant,)+ }
        impl $crate::Plants for $name {}
        impl $crate::Plant<$error> for $name {
            const NONE: $name = $name::None;
            const ALL: &'static [$name] = &[$($name::$variant),+];
            fn name(self) -> &'static str {
                match self { $name::None => "None", $($name::$variant => stringify!($variant),)+ }
            }
            fn breaks(self) -> $crate::Expect<$error> {
                match self {
                    $name::None => $crate::Expect::new("no invariant", |_: &$error| false),
                    $($name::$variant => $crate::Expect::new(stringify!($pattern),
                        |broken: &$error| matches!(broken, $pattern)),)+
                }
            }
        }
    };
}

fn listed<E, P: Plant<E>>() -> &'static [P] {
    let all = P::ALL;
    assert!(!all.is_empty() && all.len() <= MOST_PLANTS, "blaze-sim: invalid plant count for {}", core::any::type_name::<P>());
    assert_eq!(core::mem::variant_count::<P>(), all.len() + 1, "blaze-sim: plant enum {} has an unlisted variant", core::any::type_name::<P>());
    for (at, plant) in all.iter().enumerate() {
        assert!(*plant != P::NONE && !all[..at].contains(plant), "blaze-sim: duplicate or clean plant in {}", core::any::type_name::<P>());
    }
    all
}

#[track_caller]
pub fn controls<E: Display, P: Plant<E>>(config: Config, run: impl Fn(&Tape, P) -> Result<(), Broken<E>>) {
    let at = Location::caller();
    let plants = listed::<E, P>();
    let mut failed = ControlsFailed::new(plants.len());
    let (clean, _) = search_observing(config.clone(), |tape| match run(tape, P::NONE) {
        Ok(()) => Ok(()),
        Err(Broken::Oracle(error)) => Err(Broke::oracle(error.to_string())),
        Err(Broken::Harness(why)) => Err(Broke::Harness(why)),
    });
    if !matches!(clean, Verdict::Passed(_)) {
        let report = report_here(&clean, at);
        for (index, plant) in plants.iter().enumerate() {
            failed.refuse(index, plant.name(), Refusal::Blocked, &format!("the clean run fails, so this control proves nothing: {report}"));
        }
        failed.finish();
        return;
    }
    for (index, &plant) in plants.iter().enumerate() {
        let expect = plant.breaks();
        let (caught, first_other) = planted(&config, |tape| match run(tape, plant) {
            Ok(()) => Ok(None),
            Err(Broken::Oracle(error)) if expect.holds(&error) => Err(Broke::oracle(error.to_string())),
            Err(Broken::Oracle(error)) => Ok(Some(error.to_string())),
            Err(Broken::Harness(why)) => Err(Broke::Harness(why)),
        });
        match caught {
            Verdict::Failed(ref case) if case.failure.origin == Origin::Oracle => {}
            Verdict::Passed(ref passed) if first_other.is_none() => failed.refuse(index, plant.name(), Refusal::Missed,
                &format!("the planted bug was not caught in {} cases", passed.cases)),
            Verdict::Passed(_) => failed.refuse(index, plant.name(), Refusal::OtherInvariant,
                &format!("caught, but by {}, not `{}`", first_other.unwrap_or_default(), expect.name())),
            Verdict::Failed(_) => failed.refuse(index, plant.name(), Refusal::OtherInvariant,
                &format!("caught, but by {}, not `{}`", report_here(&caught, at), expect.name())),
            _ => failed.refuse(index, plant.name(), Refusal::Unjudged, "the planted run judged nothing"),
        }
    }
    failed.finish();
}

fn planted(
    config: &Config, mut run: impl FnMut(&Tape) -> Result<Option<String>, Broke>,
) -> (Verdict, Option<String>) {
    let mut other = None;
    let (verdict, _) = search_observing(config.clone(), |tape| match run(tape) {
        Ok(Some(why)) => { if other.is_none() { other = Some(why); } Ok(()) },
        Ok(None) => Ok(()),
        Err(error) => Err(error),
    });
    (verdict, other)
}

#[track_caller]
pub fn control<P: Copy + Debug>(
    config: Config, clean: P, plant: P, says: &str,
    run: impl Fn(&Tape, P) -> Result<(), Broke>,
) {
    let at = Location::caller();
    let mut failed = ControlsFailed::new(1);
    let (normal, _) = search_observing(config.clone(), |tape| run(tape, clean));
    if !matches!(normal, Verdict::Passed(_)) {
        failed.refuse(0, &format!("{plant:?}"), Refusal::Blocked, &format!("the clean run fails, so this control proves nothing: {}", report_here(&normal, at)));
        failed.finish();
        return;
    }
    let (found, other) = planted(&config, |tape| match run(tape, plant) {
        Ok(()) => Ok(None),
        Err(Broke::Oracle(why)) if why.contains(says) => Err(Broke::Oracle(why)),
        Err(Broke::Oracle(why)) => Ok(Some(why)),
        Err(other) => Err(other),
    });
    match found {
        Verdict::Failed(ref case) if case.failure.origin == Origin::Oracle => {}
        Verdict::Passed(ref passed) if other.is_none() => failed.refuse(0, &format!("{plant:?}"), Refusal::Missed,
            &format!("the planted bug was not caught in {} cases", passed.cases)),
        Verdict::Passed(_) => failed.refuse(0, &format!("{plant:?}"), Refusal::OtherInvariant,
            &format!("caught, but by {}, not `{says}`", other.unwrap_or_default())),
        Verdict::Failed(_) => failed.refuse(0, &format!("{plant:?}"), Refusal::OtherInvariant,
            &format!("caught, but by {}, not `{says}`", report_here(&found, at))),
        _ => failed.refuse(0, &format!("{plant:?}"), Refusal::Unjudged, "the planted run judged nothing"),
    }
    failed.finish();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn planted_bug_is_caught_by_its_oracle() {
        control(Config::cases(64), false, true, "planted", |tape, planted| {
            let value = tape.index(4, "choice");
            if planted && value == 3 { Err(Broke::oracle("planted")) } else { Ok(()) }
        });
    }
}
