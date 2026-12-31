//! Offline workspace package selectors and git `changed()` detection.
//!
//! Zero-IO fast path: when every `-p` argument satisfies [`is_plain_package_name`] (e.g.
//! `-p blaze-cli`), [`expand_package_specs`] returns [`ExpandedPackages::Plain`] without reading
//! `Cargo.toml` or `.git`. When any `-p` argument uses glob or query syntax (`blaze-*`,
//! `deps(blaze-cli)`, `rdeps(changed()) - blaze-gui`), the workspace graph is loaded once via
//! the virtual source tree or native filesystem and git status is inspected via `blaze_build_script::git::answer` only when
//! the selector includes `changed()`.

use blaze_build_script::git::{self, FileKind, FileStat, GitFiles, LinkUnread, Question, Vcs};
use foldhash::fast::FixedState;
use glob::Pattern;
use hashbrown::HashMap as Map;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path};
use toml::Value;

use crate::CliError;
use crate::guarded::dedup_sorted;
use crate::source_tree::{Lookup, SourceTree};

/// Maximum workspace member manifests scanned when building the package graph.
pub(crate) const MAX_WORKSPACE_MEMBERS: usize = 512;

/// Maximum bytes read from any single `Cargo.toml` manifest.
pub(crate) const MAX_MANIFEST_BYTES: usize = 256 * 1024;

/// Result of expanding `-p <SPEC>` selector arguments.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExpandedPackages {
    /// Every `-p` spec is a plain literal package name (zero-IO fast path; caller keeps its raw
    /// `-p` names verbatim).
    Plain,
    /// At least one `-p` spec used glob or query syntax and was expanded against the workspace
    /// graph into a sorted, deduplicated slice of matching workspace package names.
    Query { packages: Vec<String>, total_members: usize },
}

fn invalid_manifest(path: &str, error: &toml::de::Error) -> CliError {
    CliError::UsageText(blaze_tool_rt::cli_util::format_usage_text(&format_args!(
        "could not read package selectors from {path}: {error}"
    )))
}

type Text = String;

fn workspace_patterns(workspace: Option<&Value>, key: &str) -> Result<Vec<Text>, CliError> {
    let mut patterns = Vec::new();
    if let Some(list) = workspace.and_then(|table| table.get(key)) {
        let invalid = || {
            CliError::UsageText(blaze_tool_rt::cli_util::format_usage_text(&format_args!(
                "package selector: workspace.{key} must be an array of strings"
            )))
        };
        let Some(entries) = list.as_array() else {
            return Err(invalid());
        };
        for entry in entries {
            let value = entry.as_str().ok_or_else(invalid)?;
            patterns.push(str::to_owned(value));
        }
    }
    Ok(patterns)
}

type WorkspacePaths = Vec<(Text, Text)>;

fn workspace_paths(workspace: Option<&Value>) -> WorkspacePaths {
    let mut paths = Vec::new();
    if let Some(deps) = workspace.and_then(|table| table.get("dependencies")) {
        for (key, dep) in deps.as_table().into_iter().flat_map(|table| table.iter()) {
            if let Some(path) = dep.get("path").and_then(|item| item.as_str()) {
                paths.push((str::to_owned(key), str::to_owned(path)));
            }
        }
    }
    paths.sort_unstable_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    paths
}

/// Resolves a manifest path relative to its directory and refuses paths outside the checkout.
fn resolve_dir(base: &str, path: &str) -> Option<Text> {
    if path.starts_with('/') || path.as_bytes().get(1) == Some(&b':') || path.contains(['\\', '\0'])
    {
        return None;
    }
    let mut dir = str::to_owned(base);
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if dir.is_empty() => return None,
            ".." => {
                let end = dir.rfind('/').unwrap_or(0);
                dir.truncate(end);
            }
            _ => {
                if !dir.is_empty() {
                    dir.push('/');
                }
                dir.push_str(part);
            }
        }
    }
    Some(dir)
}

struct WorkspacePackage {
    name: Text,
    dir: Text,
    // The dependency directories are normalized relative to the workspace root.
    deps: Vec<Text>,
}

struct WorkspaceGraph {
    // Sorted by name before selector evaluation.
    packages: Vec<WorkspacePackage>,
    // Use the same Hash implementation for owned keys and borrowed [u8] probes.
    // FixedState specializes only the latter to a raw byte hash.
    by_dir: Map<Vec<u8>, usize, FixedState>,
    dependents: Vec<Vec<usize>>,
}

impl WorkspaceGraph {
    fn add_package(
        &mut self,
        dir: &str,
        root: &Value,
        inherited_paths: &WorkspacePaths,
    ) -> Result<(), CliError> {
        let Some(package) = root.get("package") else {
            return Ok(());
        };
        let Some(name) =
            package.get("name").and_then(|item| item.as_str()).filter(|name| !name.is_empty())
        else {
            return Err(CliError::Usage(
                "package selector: [package] requires a nonempty string name",
            ));
        };
        let mut deps = Vec::new();
        let mut collect = |parent: &Value| {
            for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(table) = parent.get(section) {
                    for (key, dep) in table.as_table().into_iter().flat_map(|table| table.iter()) {
                        let source = if dep.get("workspace").and_then(|item| item.as_bool())
                            == Some(true)
                        {
                            inherited_paths
                                .binary_search_by(|(alias, _)| alias.as_str().cmp(key))
                                .ok()
                                .map(|index| ("", inherited_paths[index].1.as_str()))
                        } else {
                            dep.get("path").and_then(|item| item.as_str()).map(|path| (dir, path))
                        };
                        // A registry or git dependency with the same name as a workspace
                        // member still belongs to a different source.
                        if let Some((base, path)) = source
                            && let Some(resolved) = resolve_dir(base, path)
                        {
                            deps.push(resolved);
                        }
                    }
                }
            }
        };
        collect(root);
        if let Some(targets) = root.get("target") {
            for target in targets.as_table().into_iter().flat_map(|table| table.values()) {
                collect(target);
            }
        }
        deps.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
        let mut kept = 0;
        for i in 0..deps.len() {
            if kept == 0 || deps[kept - 1] != deps[i] {
                deps.swap(kept, i);
                kept += 1;
            }
        }
        deps.truncate(kept);
        self.packages.push(WorkspacePackage {
            name: str::to_owned(name),
            dir: str::to_owned(dir),
            deps,
        });
        Ok(())
    }

    fn changed_packages(&self, paths: &[Text]) -> PackageSet {
        let mut changed = self.empty_set();
        for path in paths {
            let mut dir = path.as_str().trim_start_matches("./");
            loop {
                if let Some(&i) = self.by_dir.get(dir.as_bytes()) {
                    changed[i] = true;
                    break;
                }
                if dir.is_empty() {
                    break;
                }
                dir = dir.rsplit_once('/').map_or("", |(parent, _)| parent);
            }
        }
        changed
    }

    fn empty_set(&self) -> PackageSet {
        Vec::from_iter(core::iter::repeat_n(false, self.packages.len()))
    }

    fn traverse(&self, seeds: &[bool], reverse: bool) -> PackageSet {
        let mut pending = Vec::new();
        for (i, &selected) in seeds.iter().enumerate() {
            if selected {
                pending.push(i);
            }
        }
        let mut reached = self.empty_set();
        let mut cursor = 0;
        while let Some(&next) = pending.get(cursor) {
            cursor += 1;
            let mut visit = |i: usize| {
                if !core::mem::replace(&mut reached[i], true) && !seeds[i] {
                    pending.push(i);
                }
            };
            if reverse {
                for &i in self.dependents[next].iter() {
                    visit(i);
                }
            } else {
                for dep in self.packages[next].deps.iter() {
                    if let Some(&i) = self.by_dir.get(dep.as_bytes()) {
                        visit(i);
                    }
                }
            }
        }
        reached
    }
}

fn is_plain_package_name(spec: &str) -> bool {
    spec.as_bytes().first().is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        && !spec.ends_with('-')
        && spec.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Matches `*` (zero or more characters) and `?` (one character).
fn glob_match(mut pattern: &str, mut text: &str) -> bool {
    let mut star = None;
    while let Some(ch) = text.chars().next() {
        if let Some(after_star) = pattern.strip_prefix('*') {
            star = Some((after_star, text));
            pattern = after_star;
        } else if pattern.starts_with('?') || pattern.starts_with(ch) {
            let consumed = if pattern.starts_with('?') { 1 } else { ch.len_utf8() };
            pattern = &pattern[consumed..];
            text = &text[ch.len_utf8()..];
        } else if let Some((after_star, last_text)) = star {
            let Some(consumed) = last_text.chars().next() else {
                return false;
            };
            text = &last_text[consumed.len_utf8()..];
            star = Some((after_star, text));
            pattern = after_star;
        } else {
            return false;
        }
    }
    pattern.bytes().all(|b| b == b'*')
}

type PackageSet = Vec<bool>;

#[derive(Clone, Copy)]
enum SetOp {
    Union,
    Intersection,
    Difference,
}

enum Expr<'a> {
    Pattern(&'a str),
    Changed,
    Dependencies { reverse: bool, input: Box<Expr<'a>> },
    Set(SetOp, Box<Expr<'a>>, Box<Expr<'a>>),
}

impl Expr<'_> {
    fn evaluate(&self, graph: &WorkspaceGraph, changed: &[bool]) -> PackageSet {
        match self {
            Self::Pattern(pattern) => {
                let mut selected = graph.empty_set();
                for (i, pkg) in graph.packages.iter().enumerate() {
                    selected[i] = glob_match(pattern, pkg.name.as_str());
                }
                selected
            }
            Self::Changed => <[_]>::to_vec(changed),
            Self::Dependencies { reverse, input } => {
                let seeds = input.evaluate(graph, changed);
                graph.traverse(seeds.as_slice(), *reverse)
            }
            Self::Set(op, left, right) => {
                let mut selected = left.evaluate(graph, changed);
                let other = right.evaluate(graph, changed);
                for (a, &b) in selected.iter_mut().zip(other.iter()) {
                    *a = match op {
                        SetOp::Union => *a || b,
                        SetOp::Intersection => *a && b,
                        SetOp::Difference => *a && !b,
                    };
                }
                selected
            }
        }
    }
}

struct SelectorParser<'a> {
    rest: &'a str,
    input_len: usize,
    remaining_nodes: usize,
    uses_changed: bool,
}

impl<'a> SelectorParser<'a> {
    fn parse(spec: &'a str) -> Result<(Expr<'a>, bool), CliError> {
        let mut parser =
            Self { rest: spec, input_len: spec.len(), remaining_nodes: 256, uses_changed: false };
        let expr = parser.expression(0)?;
        if !parser.rest.trim().is_empty() {
            return Err(parser.error("unexpected trailing tokens"));
        }
        Ok((expr, parser.uses_changed))
    }

    fn error(&self, message: &str) -> CliError {
        let offset = self.input_len - self.rest.len();
        CliError::UsageText(blaze_tool_rt::cli_util::format_usage_text(&format_args!(
            "package selector at byte {offset}: {message}"
        )))
    }

    fn node(&mut self) -> Result<(), CliError> {
        self.remaining_nodes = self
            .remaining_nodes
            .checked_sub(1)
            .ok_or_else(|| self.error("expression is too complex"))?;
        Ok(())
    }

    fn eat(&mut self, token: char) -> bool {
        self.rest = self.rest.trim_start();
        if let Some(rest) = self.rest.strip_prefix(token) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    fn close(&mut self) -> Result<(), CliError> {
        if self.eat(')') { Ok(()) } else { Err(self.error("expected a closing parenthesis")) }
    }

    /// Intersection binds more tightly than union and difference. Hyphens inside bare names
    /// are literal, so use spaces or call boundaries to separate a difference.
    fn expression(&mut self, min_precedence: u8) -> Result<Expr<'a>, CliError> {
        let mut left = self.atom()?;
        loop {
            self.rest = self.rest.trim_start();
            let (op, precedence) = match self.rest.as_bytes().first() {
                Some(b'|') => (SetOp::Union, 1),
                Some(b'-') => (SetOp::Difference, 1),
                Some(b'&') => (SetOp::Intersection, 2),
                _ => break,
            };
            if precedence < min_precedence {
                break;
            }
            self.node()?;
            self.rest = &self.rest[1..];
            let right = self.expression(precedence + 1)?;
            left = Expr::Set(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn atom(&mut self) -> Result<Expr<'a>, CliError> {
        self.node()?;
        if self.eat('(') {
            let grouped = self.expression(0)?;
            self.close()?;
            return Ok(grouped);
        }

        let len = self
            .rest
            .bytes()
            .take_while(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'*' | b'?'))
            .count();
        let bare = self.rest[..len].trim_end_matches('-');
        if bare.is_empty() || bare.starts_with('-') {
            return Err(self.error("expected a package name, glob, or package function"));
        }
        self.rest = &self.rest[bare.len()..];
        if !self.eat('(') {
            return Ok(Expr::Pattern(bare));
        }
        match bare {
            "pkg" => {
                let Some((pattern, rest)) = self.rest.split_once(')') else {
                    return Err(self.error("expected a closing parenthesis after pkg"));
                };
                let pattern = pattern.trim();
                let pattern = pattern
                    .strip_prefix('"')
                    .and_then(|p| p.strip_suffix('"'))
                    .or_else(|| pattern.strip_prefix('\'').and_then(|p| p.strip_suffix('\'')))
                    .unwrap_or(pattern);
                if pattern.is_empty() || pattern.contains(['(', '"', '\'']) {
                    return Err(self.error("pkg requires a package name or glob"));
                }
                self.rest = rest;
                Ok(Expr::Pattern(pattern))
            }
            "deps" | "rdeps" => {
                let input = self.expression(0)?;
                self.close()?;
                Ok(Expr::Dependencies { reverse: bare == "rdeps", input: Box::new(input) })
            }
            "changed" => {
                if !self.eat(')') {
                    return Err(self.error("changed() takes no arguments"));
                }
                self.uses_changed = true;
                Ok(Expr::Changed)
            }
            "sigs" | "fields" | "item" | "callers" | "tests" | "search" | "context" | "entropy"
            | "drift" => Err(self.error(
                "source predicates are unavailable in -p; select with pkg, deps, rdeps, or changed",
            )),
            _ => Err(self.error("unknown package function; expected pkg, deps, rdeps, or changed")),
        }
    }
}

fn expand_member_patterns(
    root: &Path,
    tree: Option<&SourceTree>,
    raw_members: &[Text],
    excludes: &[MemberPattern],
    indices: &mut Map<Text, usize, foldhash::fast::FixedState>,
) -> Result<Vec<MemberDir>, CliError> {
    let is_excluded = |dir: &str| excludes.iter().any(|pattern| pattern.excludes(dir));
    let mut member_dirs = Vec::new();
    for raw in raw_members.iter() {
        let pattern = member_pattern(raw.as_str())?;
        let explicit = !pattern
            .parts
            .iter()
            .any(|part| part.as_str().bytes().any(|b| matches!(b, b'*' | b'?' | b'[')));
        for dir in pattern.expand(root, tree)? {
            if explicit || !is_excluded(dir.as_str()) {
                add_member_dir(&mut member_dirs, indices, dir, explicit)?;
            }
        }
    }
    Ok(member_dirs)
}

/// PACK files are already in memory. Check their length before copying into the task frame.
fn virtual_manifest<'a>(
    tree: &SourceTree,
    path: &str,
    buf: &'a mut std::vec::Vec<u8>,
) -> Result<Option<&'a str>, CliError> {
    let unreadable = || {
        CliError::UsageText(blaze_tool_rt::cli_util::format_usage_text(&format_args!(
            "package selector: no readable workspace manifest at {path}"
        )))
    };
    match tree.stat(path) {
        Lookup::Hit(None) => return Ok(None),
        Lookup::Hit(Some(meta)) if !meta.dir && meta.len <= MAX_MANIFEST_BYTES as u64 => {}
        _ => return Err(unreadable()),
    }
    let Lookup::Hit(Some(len)) = tree.read_file(path, buf).map_err(|why| {
        CliError::UsageText(blaze_tool_rt::cli_util::format_usage_text(&format_args!(
            "package selector: reading {path}: {why}"
        )))
    })?
    else {
        return Err(unreadable());
    };
    if len > MAX_MANIFEST_BYTES {
        return Err(unreadable());
    }
    core::str::from_utf8(buf.as_slice()).map(Some).map_err(|_| unreadable())
}

/// Loads the workspace package graph from `Cargo.toml` and all member manifests under `root`.
fn load_workspace_graph(
    root: &Path,
    read_buf: &mut std::vec::Vec<u8>,
) -> Result<WorkspaceGraph, CliError> {
    let virtual_tree =
        crate::source_tree::active_source_tree().filter(|tree| !tree.has_disk_backing());
    let tree = virtual_tree.as_deref();
    let root_toml = if let Some(tree) = tree {
        match virtual_manifest(tree, "Cargo.toml", read_buf)? {
            Some(toml) => toml,
            None => return Err(CliError::Usage("package selector: missing root Cargo.toml")),
        }
    } else {
        read_buf.clear();
        fs::File::open(root.join("Cargo.toml"))
            .and_then(|file| file.take((MAX_MANIFEST_BYTES + 1) as u64).read_to_end(read_buf))
            .map_err(CliError::Fs)?;
        if read_buf.as_slice().len() > MAX_MANIFEST_BYTES {
            return Err(CliError::Usage(
                "package selector: root Cargo.toml exceeds the manifest size limit",
            ));
        }
        core::str::from_utf8(read_buf.as_slice()).map_err(|_| {
            CliError::Usage("package selector: root Cargo.toml must contain valid UTF-8")
        })?
    };

    let mut graph = WorkspaceGraph {
        packages: Vec::new(),
        by_dir: Map::with_hasher(FixedState::default()),
        dependents: Vec::new(),
    };
    let (has_workspace, raw_members, raw_excludes, inherited_paths) = {
        let doc: Value =
            toml::from_str(root_toml).map_err(|error| invalid_manifest("Cargo.toml", &error))?;
        let workspace = doc.get("workspace");
        let inherited_paths = workspace_paths(workspace);
        graph.add_package("", &doc, &inherited_paths)?;
        (
            workspace.is_some(),
            workspace_patterns(workspace, "members")?,
            workspace_patterns(workspace, "exclude")?,
            inherited_paths,
        )
    };
    if has_workspace {
        let mut excludes = Vec::with_capacity(raw_excludes.len());
        for raw in raw_excludes.iter() {
            excludes.push(member_pattern(raw.as_str())?);
        }
        let is_excluded = |dir: &str| excludes.iter().any(|pattern| pattern.excludes(dir));
        let mut indices = Map::with_hasher(foldhash::fast::FixedState::with_seed(0));
        let mut member_dirs = expand_member_patterns(
            root,
            tree,
            raw_members.as_slice(),
            excludes.as_slice(),
            &mut indices,
        )?;

        let mut total_manifest_bytes = 0usize;
        let max_total = MAX_MANIFEST_BYTES * MAX_WORKSPACE_MEMBERS;
        let mut scanned_dirs = 0;
        let mut scanned_packages = 0;
        loop {
            for package in &graph.packages[scanned_packages..] {
                for dir in package.deps.iter() {
                    if !is_excluded(dir.as_str()) {
                        add_member_dir(&mut member_dirs, &mut indices, dir.clone(), true)?;
                    }
                }
            }
            scanned_packages = graph.packages.len();
            let pending = &mut member_dirs[scanned_dirs..];
            if pending.is_empty() {
                break;
            }
            let mut manifest_paths = Vec::with_capacity(pending.len());
            for member in pending.iter() {
                let mut path = member.dir.clone();
                path.push_str("/Cargo.toml");
                manifest_paths.push(path);
            }
            let mut path_refs = Vec::with_capacity(pending.len());
            path_refs.extend(manifest_paths.iter().map(|path| path.as_str()));
            let mut read = Vec::from_iter(core::iter::repeat_n(false, pending.len()));
            let mut on_file = |idx: usize, toml: &str| {
                read[idx] = true;
                match toml::from_str::<Value>(toml) {
                    Ok(doc) => graph.add_package(pending[idx].dir.as_str(), &doc, &inherited_paths),
                    Err(error) => Err(invalid_manifest(path_refs[idx], &error)),
                }
            };
            let mut invalid = None;
            if let Some(tree) = tree {
                // Keep reading after a parse failure. A read failure takes precedence.
                for (idx, path) in path_refs.iter().enumerate() {
                    match virtual_manifest(tree, path, read_buf) {
                        Ok(Some(toml)) => {
                            if invalid.is_none()
                                && let Err(err) = on_file(idx, toml)
                            {
                                crate::engine_names::keep_first(&mut invalid, err);
                            }
                        }
                        Ok(None) => {}
                        Err(error) => {
                            if let Some(err) = invalid {
                                drop(err);
                            }
                            return Err(error);
                        }
                    }
                }
            } else {
                for (idx, path) in path_refs.iter().enumerate() {
                    read_buf.clear();
                    let file = match fs::File::open(root.join(path)) {
                        Ok(file) => file,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(error) => return Err(CliError::Fs(error)),
                    };
                    file.take((MAX_MANIFEST_BYTES + 1) as u64)
                        .read_to_end(read_buf)
                        .map_err(CliError::Fs)?;
                    total_manifest_bytes = total_manifest_bytes.saturating_add(read_buf.len());
                    if read_buf.len() > MAX_MANIFEST_BYTES || total_manifest_bytes > max_total {
                        return Err(CliError::Usage(
                            "package selector: workspace manifests exceed the size limit",
                        ));
                    }
                    let text = core::str::from_utf8(read_buf).map_err(|_| {
                        CliError::Usage(
                            "package selector: member manifest must contain valid UTF-8",
                        )
                    })?;
                    if invalid.is_none()
                        && let Err(error) = on_file(idx, text)
                    {
                        crate::engine_names::keep_first(&mut invalid, error);
                    }
                }
            }
            if let Some(error) = invalid {
                return Err(error);
            }
            // Only an absent manifest may be skipped for a broad glob. The lenient reader
            // also skips unreadable, oversized, and non-UTF-8 files; those are errors even
            // when the member directory was discovered through a glob.
            for (idx, member) in pending.iter_mut().enumerate() {
                if read[idx] {
                    continue;
                }
                if !member.required
                    && (tree.is_some()
                        || !root.join(path_refs[idx]).try_exists().map_err(CliError::Fs)?)
                {
                    member.missing_manifest = true;
                    continue;
                }
                return Err(CliError::UsageText(blaze_tool_rt::cli_util::format_usage_text(
                    &format_args!(
                        "package selector: no readable workspace manifest at {}",
                        path_refs[idx]
                    ),
                )));
            }
            scanned_dirs = member_dirs.len();
        }
    }
    graph.packages.sort_unstable_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
    // Build both lookup directions once, after indices are stable. Traversals then visit
    // each reachable edge at most once, including cyclic dependencies.
    for (i, pkg) in graph.packages.iter().enumerate() {
        if i != 0 && graph.packages[i - 1].name == pkg.name {
            return Err(CliError::UsageText(blaze_tool_rt::cli_util::format_usage_text(
                &format_args!(
                    "package selector: duplicate workspace package name {}",
                    pkg.name.as_str()
                ),
            )));
        }
        let previous = graph.by_dir.insert(<[_]>::to_vec(pkg.dir.as_bytes()), i);
        debug_assert!(previous.is_none());
        graph.dependents.push(Vec::new());
    }
    for (i, pkg) in graph.packages.iter().enumerate() {
        for dep in pkg.deps.iter() {
            if let Some(&owner) = graph.by_dir.get(dep.as_bytes()) {
                graph.dependents[owner].push(i);
            }
        }
    }
    Ok(graph)
}

struct MemberDir {
    dir: Text,
    required: bool,
    missing_manifest: bool,
}

fn member_limit() -> CliError {
    CliError::Usage("package selector: workspace member discovery exceeded 512 directories")
}

fn add_member_dir(
    members: &mut Vec<MemberDir>,
    indices: &mut Map<Text, usize, foldhash::fast::FixedState>,
    dir: Text,
    required: bool,
) -> Result<(), CliError> {
    if dir.is_empty() {
        return Ok(());
    }
    if let Some(&index) = indices.get(&dir) {
        let member = &mut members[index];
        if required && member.missing_manifest {
            return Err(CliError::UsageText(blaze_tool_rt::cli_util::format_usage_text(
                &format_args!(
                    "package selector: no readable workspace manifest at {}/Cargo.toml",
                    dir.as_str()
                ),
            )));
        }
        member.required |= required;
        return Ok(());
    }
    if members.len() >= MAX_WORKSPACE_MEMBERS {
        return Err(member_limit());
    }
    let previous = indices.insert(dir.clone(), members.len());
    debug_assert!(previous.is_none());
    members.push(MemberDir { dir, required, missing_manifest: false });
    Ok(())
}

struct MemberPattern {
    parts: Vec<Pattern>,
}

fn member_pattern(raw: &str) -> Result<MemberPattern, CliError> {
    let mut parts = Vec::new();
    if raw.starts_with('/') || raw.as_bytes().get(1) == Some(&b':') || raw.contains(['\\', '\0']) {
        return Err(CliError::Usage(
            "package selector: workspace member patterns must be checkout-relative",
        ));
    }
    for part in raw.split('/').filter(|part| !matches!(*part, "" | ".")) {
        if matches!(part, ".." | "**") {
            return Err(CliError::Usage(
                "package selector: workspace member patterns cannot contain .. or ** components",
            ));
        }
        parts.push(Pattern::new(part).map_err(|error| {
            CliError::UsageText(blaze_tool_rt::cli_util::format_usage_text(&format_args!(
                "package selector: invalid workspace member pattern {raw:?}: {error}"
            )))
        })?);
    }
    Ok(MemberPattern { parts })
}

impl MemberPattern {
    fn excludes(&self, dir: &str) -> bool {
        let mut names = dir.split('/');
        !self.parts.is_empty()
            && self
                .parts
                .iter()
                .all(|pattern| names.next().is_some_and(|name| pattern.matches(name)))
    }

    fn expand(&self, root: &Path, tree: Option<&SourceTree>) -> Result<Vec<Text>, CliError> {
        let mut dirs = Vec::new();
        dirs.push(String::new());
        for part in self.parts.iter() {
            let mut next = Vec::new();
            for dir in dirs {
                if !part.as_str().bytes().any(|b| matches!(b, b'*' | b'?' | b'[')) {
                    next.push(join_dir(dir, part.as_str()));
                    continue;
                }
                let mut add_dir = |name: &str| -> Result<(), CliError> {
                    if part.matches(name) {
                        if next.len() >= MAX_WORKSPACE_MEMBERS {
                            return Err(member_limit());
                        }
                        next.push(join_dir(dir.clone(), name));
                    }
                    Ok(())
                };
                if let Some(tree) = tree {
                    let Lookup::Hit(entries) = tree.list_dir(dir.as_str()) else {
                        return Err(CliError::Usage(
                            "package selector: virtual workspace listing unavailable",
                        ));
                    };
                    for (name, is_dir) in entries.into_iter().flatten() {
                        if is_dir {
                            add_dir(&name)?;
                        }
                    }
                    continue;
                }
                let entries = match fs::read_dir(root.join(dir.as_str())) {
                    Ok(entries) => entries,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(CliError::Fs(error)),
                };
                for entry in entries {
                    let entry = entry.map_err(CliError::Fs)?;
                    if entry.file_type().map_err(CliError::Fs)?.is_dir() {
                        if let Some(name) = entry.file_name().to_str() {
                            add_dir(name)?;
                        }
                    }
                }
            }
            dirs = next;
        }
        Ok(dirs)
    }
}

fn join_dir(mut base: Text, name: &str) -> Text {
    if !base.is_empty() {
        base.push('/');
    }
    base.push_str(name);
    base
}

/// [`GitFiles`] adapter over a checkout root.
struct CheckoutGitFiles<'a> {
    root: &'a Path,
    io_error: Option<std::io::Error>,
}

impl<'a> CheckoutGitFiles<'a> {
    fn new(root: &'a Path) -> Self {
        Self { root, io_error: None }
    }

    fn record_error(&mut self, err: std::io::Error) {
        if self.io_error.is_none() {
            self.io_error = Some(err);
        }
    }

    fn plain_path(rel: &str) -> Option<&Path> {
        let trimmed = rel.trim_start_matches("./");
        if trimmed.is_empty() || trimmed == "." {
            return None;
        }
        let path = Path::new(trimmed);
        path.components().all(|part| matches!(part, Component::Normal(_))).then_some(path)
    }
}

impl GitFiles for CheckoutGitFiles<'_> {
    fn read(&mut self, rel: &str, into: &mut Vec<u8>) -> bool {
        let Some(path) = Self::plain_path(rel) else {
            return false;
        };
        let meta = match fs::symlink_metadata(self.root.join(path)) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return false,
            Err(err) => {
                self.record_error(err);
                return false;
            }
        };
        if !meta.is_file() {
            return false;
        }
        match fs::read(self.root.join(path)) {
            Ok(bytes) => {
                into.extend_from_slice(&bytes);
                true
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
            Err(err) => {
                self.record_error(err);
                false
            }
        }
    }

    fn read_range(&mut self, rel: &str, at: u64, len: u64, into: &mut Vec<u8>) -> bool {
        let Ok(count) = usize::try_from(len) else {
            return false;
        };
        let Some(path) = Self::plain_path(rel) else {
            return false;
        };
        let meta = match fs::symlink_metadata(self.root.join(path)) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return false,
            Err(err) => {
                self.record_error(err);
                return false;
            }
        };
        if !meta.is_file() || at.checked_add(len).is_none_or(|end| end > meta.len()) {
            return false;
        }
        let mut bytes = vec![0u8; count];
        let read = fs::File::open(self.root.join(path)).and_then(|mut file| {
            file.seek(SeekFrom::Start(at))?;
            file.read_exact(&mut bytes)
        });
        match read {
            Ok(()) => {
                into.extend_from_slice(&bytes);
                true
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
            Err(err) => {
                self.record_error(err);
                false
            }
        }
    }

    fn read_link(&mut self, rel: &str, into: &mut Vec<u8>) -> Result<(), LinkUnread> {
        let Some(path) = Self::plain_path(rel) else {
            return Err(LinkUnread::NotALink);
        };
        match fs::read_link(self.root.join(path)) {
            Ok(link) => {
                use std::os::unix::ffi::OsStrExt;
                into.extend_from_slice(link.as_os_str().as_bytes());
                Ok(())
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput
                ) =>
            {
                Err(LinkUnread::NotALink)
            }
            Err(err) => {
                self.record_error(err);
                Err(LinkUnread::Unreadable)
            }
        }
    }

    fn stat(&mut self, rel: &str) -> Option<FileStat> {
        let trimmed = rel.trim_start_matches("./");
        if trimmed.is_empty() || trimmed == "." {
            return Some(FileStat {
                kind: FileKind::Dir,
                size: 0,
                mtime: (0, 0),
                ctime: (0, 0),
                ino: 0,
                uid: 0,
                gid: 0,
                executable: true,
            });
        }
        let path = Self::plain_path(trimmed)?;
        let meta = match fs::symlink_metadata(self.root.join(path)) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
            Err(err) => {
                self.record_error(err);
                return None;
            }
        };
        let kind = if meta.is_file() {
            FileKind::File
        } else if meta.is_dir() {
            FileKind::Dir
        } else if meta.is_symlink() {
            FileKind::Symlink
        } else {
            FileKind::Other
        };
        use std::os::unix::fs::MetadataExt;
        Some(FileStat {
            kind,
            size: meta.len(),
            mtime: (meta.mtime(), meta.mtime_nsec() as u32),
            ctime: (meta.ctime(), meta.ctime_nsec() as u32),
            ino: meta.ino(),
            uid: meta.uid(),
            gid: meta.gid(),
            executable: (meta.mode() & 0o111) != 0,
        })
    }

    fn list(&mut self, rel: &str, into: &mut Vec<String>) {
        let trimmed = rel.trim_start_matches("./").trim_end_matches('/');
        let Some(path) = (trimmed.is_empty() || trimmed == ".")
            .then_some(Path::new(""))
            .or_else(|| Self::plain_path(trimmed))
        else {
            return;
        };
        let listed = match fs::read_dir(self.root.join(path)) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => {
                self.record_error(err);
                return;
            }
        };
        let start = into.len();
        for entry in listed {
            match entry {
                Ok(entry) => {
                    if let Some(name) = entry.file_name().to_str() {
                        into.push(std::string::String::from(name));
                    }
                }
                Err(err) => {
                    self.record_error(err);
                    return;
                }
            }
        }
        into[start..].sort_unstable_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    }

    fn within<'p>(&self, _path: &'p str) -> Option<&'p str> {
        None
    }
}

/// Detects modified, deleted, and untracked checkout-relative file paths using blaze's
/// pure sans-IO git status implementation (`blaze_build_script::git::answer`).
///
/// Fails with a typed [`CliError`] if `root` is not inside a readable git repository or if git
/// status cannot be evaluated, including staged changes the status reader cannot prove.
pub(crate) fn detect_changed_files(root: &Path) -> Result<Vec<String>, CliError> {
    let mut files = CheckoutGitFiles::new(root);
    let answer = {
        git::answer(Question::Status { untracked: true, all: true }, "", Vcs::Served, &mut files)
    };
    if let Some(io_err) = files.io_error {
        return Err(CliError::Fs(io_err));
    }
    let answer = answer.map_err(|refused| {
        CliError::UsageText(blaze_tool_rt::cli_util::format_usage_text(&format_args!(
            "`changed()` could not read git status: {refused:?}"
        )))
    })?;
    if answer.code != 0 {
        return Err(CliError::Usage(
            "`changed()` requires a git repository (no readable `.git` found in workspace root)",
        ));
    }

    // The served status emits one plain path after a three-byte status prefix. A literal
    // " -> " is valid inside that path. The reader refuses paths that need quoting.
    {
        let mut paths = Vec::new();
        paths.extend(answer.stdout.lines().filter_map(|line| line.get(3..)));
        paths.sort_unstable();
        dedup_sorted(&mut paths);
        let mut out = Vec::with_capacity(paths.len());
        for &path in paths.iter() {
            out.push(str::to_owned(path));
        }
        Ok(out)
    }
}

/// Expands `-p <SPEC>` package selectors into either [`ExpandedPackages::Plain`] (zero-IO fast
/// path when every spec is a plain package name) or [`ExpandedPackages::Query`] (evaluated
/// against the workspace package graph and, if `changed()` is referenced, git status).
///
/// Multiple `-p` specs are combined via set union (`|`). Source predicates are rejected
/// during parsing, before reading any manifests or git metadata.
pub(crate) fn expand_package_specs(
    root: &Path,
    specs: &[&str],
) -> Result<ExpandedPackages, CliError> {
    if specs.is_empty() || specs.iter().all(|spec| is_plain_package_name(spec)) {
        return Ok(ExpandedPackages::Plain);
    }

    {
        let mut expressions = Vec::with_capacity(specs.len());
        let mut uses_changed = false;
        for &spec in specs {
            let (expr, needs_changed) = SelectorParser::parse(spec)?;
            expressions.push(expr);
            uses_changed |= needs_changed;
        }

        let mut read_buf = std::vec::Vec::new();
        let graph = load_workspace_graph(root, &mut read_buf)?;
        let changed = if uses_changed {
            let paths = detect_changed_files(root)?;
            graph.changed_packages(paths.as_slice())
        } else {
            graph.empty_set()
        };

        let mut selected = graph.empty_set();
        for expr in expressions.iter() {
            let result = expr.evaluate(&graph, changed.as_slice());
            for (a, &b) in selected.iter_mut().zip(result.iter()) {
                *a |= b;
            }
        }
        let total_members = graph.packages.len();
        let packages = graph
            .packages
            .into_iter()
            .zip(selected)
            .filter_map(|(pkg, keep)| keep.then_some(pkg.name))
            .collect();
        Ok(ExpandedPackages::Query { packages, total_members })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{ExpandedPackages, detect_changed_files, expand_package_specs};

    fn write_file(root: &Path, rel: &str, bytes: &[u8]) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("file parent")).expect("mkdir");
        std::fs::write(path, bytes).expect("write");
    }

    const SAMPLE_ROOT_CARGO: &[u8] = br#"
[workspace]
members = ["crates/*"]
exclude = ["crates/excluded"]

[workspace.dependencies]
core-alias = { path = "crates/core", package = "blaze-core-pkg" }
"#;
    const SAMPLE_CORE_CARGO: &[u8] = br#"
[package]
name = "blaze-core-pkg"
version = "0.1.0"
"#;
    const SAMPLE_CLI_CARGO: &[u8] = br#"
[package]
name = "blaze-cli-pkg"
version = "0.1.0"

[target.'cfg(unix)'.dev-dependencies]
core-alias.workspace = true
"#;
    const SAMPLE_GUI_CARGO: &[u8] = br#"
[package]
name = "blaze-gui-pkg"
version = "0.1.0"

[dependencies]
blaze-core-pkg = { path = "../core" }
"#;

    fn setup_sample_workspace(root: &Path) {
        write_file(root, "Cargo.toml", SAMPLE_ROOT_CARGO);
        write_file(root, "crates/core/Cargo.toml", SAMPLE_CORE_CARGO);
        write_file(root, "crates/cli/Cargo.toml", SAMPLE_CLI_CARGO);
        write_file(root, "crates/gui/Cargo.toml", SAMPLE_GUI_CARGO);
    }

    fn init_git_repo(root: &Path) {
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(root)
                .status()
                .expect("git available");
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=Blaze Test",
            "-c",
            "user.email=blaze@example.invalid",
            "commit",
            "-qm",
            "initial",
        ]);
    }

    #[test]
    fn plain_fast_path_skips_manifest_io() {
        let temp = tempfile::Builder::new().tempdir_in(".").expect("checkout");
        let root = temp.path();

        // No Cargo.toml exists at all; plain package names must return `Plain` with ZERO IO.
        let res =
            expand_package_specs(root, &["blaze-cli", "blaze_core"]).expect("plain fast path");
        assert_eq!(res, ExpandedPackages::Plain);

        for predicate in [
            "sigs(Dir)",
            "fields(Dir)",
            "item(read)",
            "callers(read)",
            "tests()",
            "search(read)",
            "context(fs)",
            "entropy()",
            "drift()",
        ] {
            let err = expand_package_specs(root, &[predicate])
                .expect_err("source predicate must fail before reading manifests");
            let crate::CliError::UsageText(text) = err else {
                panic!("expected a selector usage error");
            };
            assert!(text.as_str().contains("select with pkg, deps, rdeps, or changed"));
        }
    }

    #[test]
    fn remote_github_pack_package_queries_use_virtual_manifests_and_globs() {
        let temp = tempfile::Builder::new().tempdir_in(".").expect("checkout");
        let root = temp.path();
        let tree = std::sync::Arc::new(crate::source_tree::SourceTree::new_virtual());
        for (path, bytes) in [
            ("Cargo.toml", SAMPLE_ROOT_CARGO),
            ("crates/core/Cargo.toml", SAMPLE_CORE_CARGO),
            ("crates/cli/Cargo.toml", SAMPLE_CLI_CARGO),
            ("crates/extra/README", b"no manifest".as_slice()),
        ] {
            tree.apply_workspace_edit(path, bytes, None).expect("virtual file");
        }
        let _guard = crate::source_tree::ActiveSourceTreeGuard::enter(Some(tree.clone()));
        let query = || expand_package_specs(root, &["deps(blaze-cli-pkg)"]);
        assert_eq!(
            query().expect("virtual deps"),
            ExpandedPackages::Query {
                packages: vec!["blaze-core-pkg".to_owned()],
                total_members: 2,
            }
        );
        tree.apply_workspace_edit("crates/extra/Cargo.toml", &[0xff], None).expect("invalid UTF-8");
        assert!((query()).is_err());
        assert_eq!(tree.stats_snapshot().disk_fallbacks, 0);
    }

    #[test]
    fn expands_globs_deps_rdeps_diff_and_rejects_source_queries() {
        let temp = tempfile::Builder::new().tempdir_in(".").expect("checkout");
        let root = temp.path();

        setup_sample_workspace(root);
        write_file(root, "crates/excluded/Cargo.toml", b"[package]\nname = \"blaze-excluded\"\n");

        let ExpandedPackages::Query { packages, total_members } =
            expand_package_specs(root, &["blaze-* - blaze-gui-pkg"]).expect("glob diff")
        else {
            panic!("expected Query");
        };
        assert_eq!(total_members, 3);
        assert_eq!(packages, &["blaze-cli-pkg", "blaze-core-pkg"]);

        let ExpandedPackages::Query { packages: rdeps, .. } =
            expand_package_specs(root, &["rdeps(blaze-core-pkg)"]).expect("rdeps")
        else {
            panic!("expected Query");
        };
        assert_eq!(rdeps, &["blaze-cli-pkg", "blaze-gui-pkg"]);

        let ExpandedPackages::Query { packages: deps, .. } =
            expand_package_specs(root, &["deps(blaze-cli-pkg)"]).expect("deps")
        else {
            panic!("expected Query");
        };
        assert_eq!(deps, &["blaze-core-pkg"]);

        let ExpandedPackages::Query { packages: composed, .. } = expand_package_specs(
            root,
            &["(pkg('blaze-???-pkg') & rdeps(blaze-core-pkg)) - blaze-gui-pkg", "blaze-core-pkg"],
        )
        .expect("composed query") else {
            panic!("expected Query");
        };
        assert_eq!(composed, &["blaze-cli-pkg", "blaze-core-pkg"]);

        // Empty query match returns empty slice (caller turns into `PickError::EmptySelector`).
        let ExpandedPackages::Query { packages: empty, .. } =
            expand_package_specs(root, &["nonexistent-*"]).expect("empty glob")
        else {
            panic!("expected Query");
        };
        assert!(empty.is_empty());

        // Source-only query must be rejected in `-p`.
        assert!(expand_package_specs(root, &["sigs(Dir)"]).is_err());
        assert!(expand_package_specs(root, &["tests(pure)"]).is_err());
    }

    #[test]
    fn changed_errors_outside_git_repo_and_detects_untracked_files_in_sim_git_repo() {
        let temp = tempfile::Builder::new().tempdir_in(".").expect("checkout");
        let root = temp.path();

        setup_sample_workspace(root);

        // No `.git`: `detect_changed_files` and `changed()` MUST return a typed error (Rule 3).
        assert!((detect_changed_files(root)).is_err());
        assert!(expand_package_specs(root, &["changed()"]).is_err());

        // Initialize minimal `.git` repo and add an untracked file under `crates/cli/src/main.rs`.
        init_git_repo(root);
        write_file(root, "crates/cli/src/main.rs", b"fn main() {}\n");

        let changed = detect_changed_files(root).expect("git status");
        assert!(
            changed.as_slice().iter().any(|p| p.as_str().starts_with("crates/")),
            "expected untracked workspace files in git status, got {:?}",
            changed.as_slice().iter().map(|s| s.as_str()).collect::<std::vec::Vec<_>>(),
        );

        let ExpandedPackages::Query { packages, .. } =
            expand_package_specs(root, &["changed()"]).expect("changed()")
        else {
            panic!("expected Query");
        };
        assert_eq!(
            packages,
            &["blaze-cli-pkg"],
            "changed() must resolve untracked/modified files under crates/cli to blaze-cli-pkg",
        );

        assert!(changed.iter().any(|path| path.as_str() == "crates/cli/src/main.rs"));
    }
}
