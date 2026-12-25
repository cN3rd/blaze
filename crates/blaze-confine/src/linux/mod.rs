//! Linux confinement policy and its private OS boundary.

#[allow(unreachable_pub, reason = "shared private OS boundary; only Landlock policy types are reexported")]
mod os;
pub mod confine;

pub use os::{
    AccessFs, AccessNet, PathBeneath, RulesetAttr, SockFilter, landlock_abi,
    landlock_add_rule_path, landlock_create_ruleset,
};
