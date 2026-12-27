//! Cargo's resolved packages, targets, feature sets and unit dependencies.
//!
//! `cargo metadata` resolves packages, but its `resolve.nodes[].features` is a
//! package-wide union. Cargo's nightly unit graph distinguishes a package's
//! host and target builds (and their features), and supplies the actual unit
//! edges. Neither output includes dynamic `cargo::rustc-cfg` from build scripts;
//! those must be collected when the script runs. Target cfg atoms come from
//! `rustc --print cfg --target <triple>`, not from metadata.
//! Nightly `cargo check --all-targets --unit-graph` also omits the test-harness
//! flag: the lib and bin harness entries can be JSON-identical to their normal
//! compile entries. `cargo test --unit-graph` distinguishes harnesses by mode
//! but omits normal binary compilations. Neither graph alone specifies every
//! cfg of Blaze's combined check request.

use std::path::Path;
use std::process::Command;
use std::{
    boxed::Box,
    format,
    string::{String, ToString},
    vec,
    vec::Vec,
};

use cargo_metadata::{CargoOpt, Metadata, MetadataCommand};
use serde::Deserialize;

/// A resolved Cargo workspace. Packages and nodes are sorted by opaque
/// package ID. Path package IDs contain absolute paths: consumers must
/// normalize those before using this data in a shared cache key.
pub fn metadata(
    manifest: &Path,
    host: &str,
    features: &[String],
    all_features: bool,
    no_default_features: bool,
    offline: bool,
) -> cargo_metadata::Result<Metadata> {
    let mut command = MetadataCommand::new();
    command.manifest_path(manifest);
    if std::env::var_os("RUSTUP_TOOLCHAIN").is_none() {
        command.env("RUSTUP_TOOLCHAIN", "nightly");
    }
    let mut options = vec!["--filter-platform".into(), host.into()];
    if offline {
        options.push("--offline".into());
    }
    command.other_options(options);
    if !features.is_empty() {
        command.features(CargoOpt::SomeFeatures(features.to_vec()));
    }
    if all_features {
        command.features(CargoOpt::AllFeatures);
    }
    if no_default_features {
        command.features(CargoOpt::NoDefaultFeatures);
    }
    let mut data = command.exec()?;
    data.packages.sort_unstable_by(|a, b| a.id.repr.cmp(&b.id.repr));
    data.workspace_members.sort_unstable_by(|a, b| a.repr.cmp(&b.repr));
    if let Some(resolve) = data.resolve.as_mut() {
        resolve.nodes.sort_unstable_by(|a, b| a.id.repr.cmp(&b.id.repr));
        for node in &mut resolve.nodes {
            node.features.sort_unstable();
            node.deps.sort_unstable_by(|a, b| {
                (a.name.as_str(), a.pkg.repr.as_str()).cmp(&(b.name.as_str(), b.pkg.repr.as_str()))
            });
            for dep in &mut node.deps {
                dep.dep_kinds.sort_unstable_by_key(|kind| {
                    (kind.kind.to_string(), kind.target.as_ref().map(ToString::to_string))
                });
            }
        }
    }
    Ok(data)
}

/// Cargo's exact build units. `index` in an edge refers to this vector, even
/// after canonicalizing its order. Run this with the same feature and target
/// flags as `metadata` and the requested Cargo command (`check`, `build`,
/// `test`, etc.); metadata alone cannot distinguish host/target feature sets.
/// Pass `--target <triple>` when host and target must be distinguished:
/// without it Cargo reports `platform: null` for both.
#[derive(Debug, Deserialize)]
pub struct UnitGraph {
    pub units: Vec<Unit>,
}

#[derive(Debug, Deserialize)]
pub struct Unit {
    pub pkg_id: cargo_metadata::PackageId,
    pub target: UnitTarget,
    pub platform: Option<String>,
    pub mode: String,
    pub profile: UnitProfile,
    pub features: Vec<String>,
    pub dependencies: Vec<UnitDependency>,
}

#[derive(Debug, Deserialize)]
pub struct UnitProfile {
    pub debug_assertions: bool,
}

#[derive(Debug, Deserialize)]
pub struct UnitTarget {
    pub name: String,
    pub kind: Vec<String>,
    pub src_path: String,
    pub edition: String,
}

#[derive(Debug, Deserialize)]
pub struct UnitDependency {
    pub index: usize,
    pub extern_crate_name: String,
}

/// Execute the unstable nightly command; fail instead of silently falling
/// back to package-wide metadata features if Cargo changes the schema.
pub fn unit_graph(
    manifest: &Path,
    cargo_command: &str,
    flags: &[&str],
) -> Result<UnitGraph, Box<dyn std::error::Error + Send + Sync>> {
    let mut cargo = Command::new("cargo");
    if std::env::var_os("RUSTUP_TOOLCHAIN").is_none() {
        cargo.arg("+nightly");
    }
    let output = cargo
        .arg(cargo_command)
        .args(["--unit-graph", "-Z", "unstable-options", "--manifest-path"])
        .arg(manifest)
        .args(flags)
        .output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(format!(
            "cargo {cargo_command} --unit-graph failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ))
        .into());
    }
    let mut graph: UnitGraph = serde_json::from_slice(&output.stdout)?;
    graph.canonicalize()?;
    Ok(graph)
}

impl UnitGraph {
    fn canonicalize(&mut self) -> Result<(), std::io::Error> {
        for unit in &mut self.units {
            unit.features.sort_unstable();
        }
        let mut order: Vec<_> = (0..self.units.len()).collect();
        order.sort_unstable_by(|&a, &b| {
            let key = |i: usize| {
                let u = &self.units[i];
                (
                    u.pkg_id.repr.as_str(),
                    u.target.name.as_str(),
                    u.target.kind.as_slice(),
                    u.mode.as_str(),
                    u.platform.as_deref(),
                    u.features.as_slice(),
                )
            };
            key(a).cmp(&key(b))
        });
        let mut new_index = vec![0; order.len()];
        for (new, &old) in order.iter().enumerate() {
            new_index[old] = new;
        }
        let mut old: Vec<Option<Unit>> =
            std::mem::take(&mut self.units).into_iter().map(Some).collect();
        self.units =
            order.into_iter().map(|i| old[i].take().expect("each old unit visited once")).collect();
        for unit in &mut self.units {
            for dep in &mut unit.dependencies {
                dep.index = *new_index.get(dep.index).ok_or_else(|| {
                    std::io::Error::other("Cargo unit graph references a missing unit")
                })?;
            }
            unit.dependencies.sort_unstable_by(|a, b| {
                (a.extern_crate_name.as_str(), a.index)
                    .cmp(&(b.extern_crate_name.as_str(), b.index))
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::UnitGraph;

    #[test]
    fn canonical_units_preserve_cargo_edges() {
        let text = r#"{"units":[
            {"pkg_id":"path+file:///z#0.1.0","target":{"name":"z","kind":["bin"],"src_path":"/z/main.rs","edition":"2021"},"platform":null,"mode":"build","profile":{"debug_assertions":true},"features":[],"dependencies":[{"index":1,"extern_crate_name":"renamed"}]},
            {"pkg_id":"path+file:///a#0.1.0","target":{"name":"a","kind":["lib"],"src_path":"/a/lib.rs","edition":"2021"},"platform":null,"mode":"build","profile":{"debug_assertions":true},"features":["second","first"],"dependencies":[]}
        ]}"#;
        let mut graph: UnitGraph = serde_json::from_str(text).expect("unit graph shape");
        graph.canonicalize().expect("valid unit edges");
        assert_eq!(graph.units[0].pkg_id.repr, "path+file:///a#0.1.0");
        assert_eq!(graph.units[0].features, ["first", "second"]);
        assert_eq!(graph.units[1].dependencies[0].index, 0);
        assert_eq!(graph.units[1].dependencies[0].extern_crate_name, "renamed");
    }
}
