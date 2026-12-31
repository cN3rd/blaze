//! Validate inert parametric annotations without storing unconsumed proof state.

use blaze_surface::Range;
use blaze_typeck::parametric::{
    ParametricBitMask as ParametricHeadFlags, ParametricViolation, type_index,
};
use blaze_typeck::{ItemKey, Name, PTy};

use super::heads::{FnHead, Store, is_blaze_attr};
use super::types::Why;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParametricAttr<'a> {
    Unmarked,
    All(Range),
    Named(&'a str, Range),
}

impl<'a> ParametricAttr<'a> {
    pub(crate) fn recognizes(path: &str) -> bool {
        is_blaze_attr(path, "parametric") || path.trim() == "parametric"
    }

    pub(crate) fn read(&mut self, args: Option<&'a str>, site: Range) -> Result<(), Why> {
        if *self != Self::Unmarked {
            return Err(Why::Program("duplicate #[blaze::parametric]".into(), site));
        }
        let malformed = || {
            Why::Program("expected #[blaze::parametric] or #[blaze::parametric(T, U)]".into(), site)
        };
        *self = match args {
            None => Self::All(site),
            Some(text) => {
                let list = text
                    .trim()
                    .strip_prefix('(')
                    .and_then(|s| s.strip_suffix(')'))
                    .ok_or_else(malformed)?
                    .trim();
                let list = list.strip_suffix(',').unwrap_or(list);
                if list.split(',').any(|part| part.trim().is_empty()) {
                    return Err(malformed());
                }
                Self::Named(list, site)
            }
        };
        Ok(())
    }

    pub(crate) fn required(
        self,
        arity: usize,
        params: &[(Name, u32)],
        consts: &[(u32, PTy)],
    ) -> Result<ParametricHeadFlags, ParametricViolation> {
        let mut flags = ParametricHeadFlags::from_raw(0);
        match self {
            Self::Unmarked => {}
            Self::All(_) => {
                if arity > 64 {
                    return Err(ParametricViolation::ParamIndexOutOfRange { param_index: 64 });
                }
                flags = ParametricHeadFlags::all_for_arity(arity);
            }
            Self::Named(list, _) => {
                for part in list.split(',') {
                    let text = part.trim();
                    let name = Name::of(text.strip_prefix("r#").unwrap_or(text));
                    let index = params
                        .iter()
                        .find(|(n, _)| *n == name)
                        .and_then(|&(_, slot)| type_index(slot, consts))
                        .ok_or(ParametricViolation::UnknownParamName { name })?;
                    if index >= arity || !flags.set_parametric(index) {
                        return Err(ParametricViolation::ParamIndexOutOfRange {
                            param_index: index,
                        });
                    }
                }
            }
        }
        Ok(flags)
    }

    pub(super) fn file<'n>(
        self,
        store: &Store<'n>,
        key: ItemKey,
        head: FnHead<'n>,
    ) -> Result<(), Why> {
        let consts = head.consts.as_slice();
        let arity = head
            .parent
            .checked_add(head.own)
            .and_then(|n| usize::try_from(n).ok()?.checked_sub(consts.len()))
            .ok_or(Why::Unsupported(
                "inconsistent fn generic parameter counts",
                Range::new(0, 0),
            ))?;
        let _ = self.required(arity, &head.params, consts).map_err(|error| {
            let site = match self {
                Self::Unmarked => Range::new(0, 0),
                Self::All(r) | Self::Named(_, r) => r,
            };
            Why::Program(
                format!("invalid #[blaze::parametric] {self:?} ({error:?})").into_boxed_str(),
                site,
            )
        })?;
        store.fns.push_override(key, head)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Name, PTy, ParametricAttr, ParametricViolation, Range};

    #[test]
    fn parse_active_attributes_and_reject_bad_subsets() {
        let site = Range::new(0, 1);
        assert!(ParametricAttr::recognizes("blaze :: parametric"));
        assert!(ParametricAttr::recognizes("parametric"));
        assert!(!ParametricAttr::recognizes("other::parametric"));
        let mut attr = ParametricAttr::Unmarked;
        crate::must_ok(attr.read(Some("(T, U,)"), site), "parse parametric attribute");
        let params = [(Name::of("T"), 0), (Name::of("N"), 1), (Name::of("U"), 2)];
        let consts = [(1, PTy(0))];
        assert_eq!(
            crate::must_ok(attr.required(2, &params, &consts), "resolve type parameters").to_raw(),
            3
        );
        assert!(attr.read(None, site).is_err());
        for args in [Some("()"), Some("(T,,U)")] {
            let mut bad = ParametricAttr::Unmarked;
            assert!(bad.read(args, site).is_err());
        }
        for part in ["N", "Missing"] {
            assert_eq!(
                ParametricAttr::Named(part, site).required(2, &params, &consts),
                Err(ParametricViolation::UnknownParamName { name: Name::of(part) })
            );
        }
        assert_eq!(
            ParametricAttr::All(site).required(65, &[], &[]),
            Err(ParametricViolation::ParamIndexOutOfRange { param_index: 64 })
        );
    }
}
