use super::*;
use std::fs;
use std::path::{Path, PathBuf};

struct Entry {
    path: PathBuf,
    name: String,
    len: u64,
    modified_ns: u64,
    directory: bool,
}

struct Sweep<'a> {
    root: &'a Path,
    now_ns: u64,
    limits: AuxLimits,
    pin: Option<u64>,
    dry_run: bool,
    plant: AuxSweepPlant,
    ops: usize,
    summary: AuxSummary,
}

impl Sweep<'_> {
    fn pinned(&self, stamp: u64) -> bool {
        #[cfg(test)]
        if self.plant == AuxSweepPlant::IgnoreSessionLease {
            return false;
        }
        self.pin.is_some_and(|pin| stamp >= pin)
    }

    fn entries(&mut self, dir: &Path, limit: usize) -> Vec<Entry> {
        let meta = match fs::symlink_metadata(dir) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(_) => {
                self.summary.unread_one();
                return Vec::new();
            }
        };
        if !meta.file_type().is_dir() {
            self.summary.unread_one();
            return Vec::new();
        }
        let listed = match fs::read_dir(dir) {
            Ok(listed) => listed,
            Err(_) => {
                self.summary.unread_one();
                return Vec::new();
            }
        };
        let mut entries = Vec::new();
        for (index, item) in listed.enumerate() {
            if index == limit {
                self.summary.unread_one();
                break;
            }
            let Ok(item) = item else {
                self.summary.unread_one();
                continue;
            };
            let Some(name) = item.file_name().to_str().map(str::to_owned) else {
                self.summary.unread_one();
                continue;
            };
            let path = item.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                self.summary.unread_one();
                continue;
            };
            let Ok(modified) = meta.modified() else {
                self.summary.unread_one();
                continue;
            };
            let modified_ns = modified
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                .min(u128::from(u64::MAX)) as u64;
            entries.push(Entry {
                path,
                name,
                len: meta.len(),
                modified_ns,
                directory: meta.file_type().is_dir(),
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        entries
    }

    fn file(&mut self, entry: &Entry) {
        if self.ops == 0 {
            return;
        }
        self.ops -= 1;
        if self.dry_run || fs::remove_file(&entry.path).is_ok() {
            self.summary.files = self.summary.files.saturating_add(1);
            self.summary.bytes = self.summary.bytes.saturating_add(entry.len);
        } else {
            self.summary.unread_one();
        }
    }

    fn tree(&mut self, path: &Path) {
        let mut stack = vec![(path.to_owned(), false, 0)];
        while let Some((dir, expanded, depth)) = stack.pop() {
            if self.ops == 0 {
                break;
            }
            if expanded {
                if !self.dry_run && fs::remove_dir(&dir).is_err() {
                    self.summary.unread_one();
                }
                continue;
            }
            self.ops -= 1;
            stack.push((dir.clone(), true, depth));
            for entry in self.entries(&dir, AUX_SWEEP_MOST) {
                if self.ops == 0 {
                    break;
                }
                if entry.directory {
                    if depth < TREE_DEPTH_MOST {
                        stack.push((entry.path, false, depth + 1));
                    } else {
                        self.summary.unread_one();
                    }
                } else {
                    self.file(&entry);
                }
            }
        }
    }

    fn measure(&mut self, path: &Path, visits: &mut usize) -> Option<u64> {
        let mut total = 0u64;
        let mut stack = vec![(path.to_owned(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            if *visits == 0 {
                return None;
            }
            *visits -= 1;
            let unread_before = self.summary.unread;
            let entries = self.entries(&dir, *visits);
            if self.summary.unread != unread_before {
                return None;
            }
            for entry in entries {
                if *visits == 0 {
                    return None;
                }
                *visits -= 1;
                if entry.directory {
                    if depth < TREE_DEPTH_MOST {
                        stack.push((entry.path, depth + 1));
                    }
                } else {
                    total = total.saturating_add(entry.len);
                }
            }
        }
        Some(total)
    }

    fn expire(&mut self, dirs: &[&str], age: u64, cap: u64) {
        let mut retained = Vec::new();
        let mut total = 0u64;
        let mut visits = self.limits.max_visits;
        let unread_before = self.summary.unread;
        for rel in dirs {
            let dir = self.root.join(rel);
            let limit = if cap == 0 { AUX_SWEEP_MOST } else { self.limits.max_visits };
            for entry in self.entries(&dir, limit) {
                if self.ops == 0 {
                    return;
                }
                if entry.name.ends_with(".bstd-new") {
                    continue;
                }
                if self.now_ns.saturating_sub(entry.modified_ns) >= age
                    && !self.pinned(entry.modified_ns)
                {
                    if entry.directory {
                        self.tree(&entry.path);
                    } else {
                        self.file(&entry);
                    }
                } else if cap > 0 {
                    let size = if entry.directory {
                        let Some(size) = self.measure(&entry.path, &mut visits) else {
                            self.summary.unread_one();
                            continue;
                        };
                        size
                    } else {
                        entry.len
                    };
                    total = total.saturating_add(size);
                    retained.push((entry, size));
                }
            }
        }
        if cap == 0 || total <= cap || self.summary.unread != unread_before {
            return;
        }
        retained
            .sort_by(|(a, _), (b, _)| a.modified_ns.cmp(&b.modified_ns).then(a.path.cmp(&b.path)));
        for (entry, size) in retained {
            if total <= aux_low_watermark(cap) || self.ops == 0 {
                break;
            }
            if self.pinned(entry.modified_ns) {
                continue;
            }
            if entry.directory {
                self.tree(&entry.path);
            } else {
                self.file(&entry);
            }
            total = total.saturating_sub(size);
        }
    }

    fn runs(&mut self, probe: &impl PidProbe) {
        let entries = self.entries(&self.root.join(RUNS_DIR), AUX_SWEEP_MOST);
        let viewer = viewer_lock_is_held(self.root);
        let mut builds = Vec::new();
        for entry in &entries {
            if self.ops == 0 {
                break;
            }
            if entry.directory || entry.name == blaze_launch::telemetry::VIEWER_LOCK_LEAF {
                continue;
            }
            let Some(stem) = entry.name.strip_suffix(".telem") else {
                if entry.name.ends_with(".build.json") {
                    builds.push(entry);
                }
                continue;
            };
            let meta = entries.iter().find(|other| other.name == format!("{stem}.meta"));
            let pid = match meta.map(|m| self.read_pid(m)) {
                Some(Err(())) => continue,
                Some(Ok(pid)) => pid,
                None => None,
            };
            let stamp = meta.map_or(entry.modified_ns, |m| entry.modified_ns.max(m.modified_ns));
            if should_sweep_run(
                pid.map(|pid| probe.probe(pid)),
                viewer,
                stamp,
                self.now_ns,
                self.plant,
            ) {
                self.file(entry);
                if let Some(meta) = meta {
                    self.file(meta);
                }
            }
        }
        for entry in &entries {
            if self.ops == 0 {
                break;
            }
            let Some(stem) = entry.name.strip_suffix(".meta") else { continue };
            if entries.iter().any(|other| other.name == format!("{stem}.telem")) {
                continue;
            }
            let Ok(pid) = self.read_pid(entry) else { continue };
            if should_sweep_run(
                pid.map(|pid| probe.probe(pid)),
                viewer,
                entry.modified_ns,
                self.now_ns,
                self.plant,
            ) {
                self.file(entry);
            }
        }
        builds.sort_by(|a, b| b.modified_ns.cmp(&a.modified_ns));
        for (index, entry) in builds.into_iter().enumerate() {
            if index >= BUILDS_KEEP_MOST
                || self.now_ns.saturating_sub(entry.modified_ns) >= AUX_EXPIRY_NS
            {
                self.file(entry);
            }
        }
    }

    fn read_pid(&mut self, entry: &Entry) -> Result<Option<u32>, ()> {
        if entry.len > META_READ_MOST {
            return Ok(None);
        }
        match fs::read(&entry.path) {
            Ok(bytes) => Ok(parse_meta_pid(&bytes)),
            Err(_) => {
                self.summary.unread_one();
                Err(())
            }
        }
    }

    fn pid_dirs(&mut self, dir: &str, probe: &impl PidProbe, scratch: bool) {
        for entry in self.entries(&self.root.join(dir), AUX_SWEEP_MOST) {
            if self.ops == 0 {
                break;
            }
            let pid = if scratch {
                parse_scratch_pid(&entry.name)
            } else {
                parse_pid_prefix(&entry.name)
            };
            if scratch && pid.is_none() && !entry.name.starts_with("bd-") {
                continue;
            }
            let state = effective_pid_state(pid.map(|pid| probe.probe(pid)), self.plant);
            let remove = if scratch {
                state == Some(PidState::Dead)
                    || (state != Some(PidState::Alive)
                        && self.now_ns.saturating_sub(entry.modified_ns) >= SCRATCH_STALE_NS)
            } else {
                should_sweep_run(state, false, entry.modified_ns, self.now_ns, self.plant)
            };
            if remove {
                if entry.directory {
                    self.tree(&entry.path);
                } else if scratch {
                    self.file(&entry);
                }
            }
        }
    }

    fn native_work(&mut self, probe: &impl PidProbe) {
        let work = self.root.join(NATIVE_WORK_DIR);
        let mut retained = Vec::new();
        let mut total = 0u64;
        let mut visits = self.limits.max_visits;
        let unread_before = self.summary.unread;
        for cmd in self.entries(&work, 64) {
            if !cmd.directory || self.ops == 0 {
                continue;
            }
            if let Some(pid) = parse_pid_prefix(&cmd.name) {
                if effective_pid_state(Some(probe.probe(pid)), self.plant) == Some(PidState::Dead) {
                    self.tree(&cmd.path);
                }
                continue;
            }
            for bucket in self.entries(&cmd.path, 64) {
                if !bucket.directory || self.ops == 0 {
                    continue;
                }
                if bucket.name == "fact-shim" {
                    self.expire_path(&bucket.path, CACHE_EXPIRY_NS);
                } else if bucket.name == "jobs" {
                    for entry in self.entries(&bucket.path, AUX_SWEEP_MOST) {
                        let state = entry.name.parse::<u32>().ok().map(|pid| probe.probe(pid));
                        if should_sweep_run(
                            state,
                            false,
                            entry.modified_ns,
                            self.now_ns,
                            self.plant,
                        ) && !entry.directory
                        {
                            self.file(&entry);
                        }
                    }
                } else {
                    let mut entries = self.entries(&bucket.path, AUX_SWEEP_MOST);
                    entries.retain(|entry| !entry.name.ends_with(".bstd-new"));
                    for entry in entries {
                        let state = effective_pid_state(
                            parse_native_work_pid(&entry.name).map(|pid| probe.probe(pid)),
                            self.plant,
                        );
                        if state == Some(PidState::Alive) {
                            continue;
                        }
                        if state == Some(PidState::Dead)
                            || (self.now_ns.saturating_sub(entry.modified_ns) >= AUX_EXPIRY_NS
                                && !self.pinned(entry.modified_ns))
                        {
                            if entry.directory {
                                self.tree(&entry.path);
                            } else {
                                self.file(&entry);
                            }
                        } else if self.limits.caps.native_work > 0 {
                            let size = if entry.directory {
                                let Some(size) = self.measure(&entry.path, &mut visits) else {
                                    self.summary.unread_one();
                                    continue;
                                };
                                size
                            } else {
                                entry.len
                            };
                            total = total.saturating_add(size);
                            retained.push((entry, size));
                        }
                    }
                }
            }
        }
        let cap = self.limits.caps.native_work;
        if cap > 0 && total > cap && self.summary.unread == unread_before {
            retained.sort_by(|(a, _), (b, _)| {
                a.modified_ns.cmp(&b.modified_ns).then(a.path.cmp(&b.path))
            });
            for (entry, size) in retained {
                if self.ops == 0 || total <= aux_low_watermark(cap) {
                    break;
                }
                if self.pinned(entry.modified_ns) {
                    continue;
                }
                if entry.directory {
                    self.tree(&entry.path);
                } else {
                    self.file(&entry);
                }
                total = total.saturating_sub(size);
            }
        }
    }

    fn expire_path(&mut self, path: &Path, age: u64) {
        for entry in self.entries(path, AUX_SWEEP_MOST) {
            if self.now_ns.saturating_sub(entry.modified_ns) >= age
                && !self.pinned(entry.modified_ns)
            {
                if entry.directory {
                    self.tree(&entry.path);
                } else {
                    self.file(&entry);
                }
            }
        }
    }

    fn toolchain(&mut self, pinned: blaze_toolchain::ToolchainId) {
        let hex = crate::fetch::key_hex(&blaze_ids::ContentId(pinned.0));
        let Ok(hex) = std::str::from_utf8(&hex) else { return };
        let path = self.root.join(TOOLCHAIN_DIR).join(hex);
        let manifest = match fs::read(&path) {
            Ok(bytes) if bytes.len() as u64 <= TOOLCHAIN_MANIFEST_MOST => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            _ => {
                self.summary.unread_one();
                return;
            }
        };
        let Ok(view) = blaze_toolchain::ToolchainView::open(&manifest, pinned) else {
            self.summary.unread_one();
            return;
        };
        let mut keep = vec![pinned.0];
        for krate in view.crates() {
            keep.push(krate.pack);
        }
        for entry in self.entries(&self.root.join(TOOLCHAIN_DIR), AUX_SWEEP_MOST) {
            if entry.directory || self.now_ns.saturating_sub(entry.modified_ns) < CACHE_EXPIRY_NS {
                continue;
            }
            if let Some(hash) = blaze_toolchain::parse_hex(entry.name.as_bytes()) {
                if !keep.contains(&hash) {
                    self.file(&entry);
                }
            }
        }
    }

    fn bins(&mut self, home: Option<crate::store::HomeRoot<'_>>) {
        let entries = self.entries(&self.root.join(BINS_DIR), AUX_SWEEP_MOST);
        if entries.is_empty() {
            return;
        }
        let Some(home) = home else {
            self.summary.unread_one();
            return;
        };
        let Ok(frame) = blaze_mem::Frame::new(blaze_mem::Tag::Other) else {
            self.summary.unread_one();
            return;
        };
        let gc = match crate::bin_shelf::ShelfGc::for_home(
            home,
            self.dry_run,
            blaze_own::Alloc::of(&frame),
        ) {
            Ok(gc) => gc,
            Err(_) => {
                self.summary.unread_one();
                return;
            }
        };
        for entry in entries {
            if entry.directory
                && crate::bin_shelf::is_snapshot_hash_name(&entry.name)
                && !gc.retains(&entry.name)
            {
                self.tree(&entry.path);
            }
        }
    }
}

pub(crate) fn sweep_aux_for_budget_in_home(
    root: &Path,
    now_ns: u64,
    cap_bytes: u64,
    probe: &impl PidProbe,
    dry_run: bool,
    plant: AuxSweepPlant,
) -> AuxSummary {
    let home = root.to_str().map(crate::store::HomeRoot::BlazeHome);
    let bounded = cap_bytes != u64::MAX;
    let limits = AuxLimits {
        caps: if bounded { AuxCaps::DEFAULT } else { AuxCaps::UNBOUNDED },
        ..AuxLimits::DEFAULT
    };
    let pin = scan_session_leases(root, None, probe, dry_run).pin_cutoff_ns(now_ns);
    let mut sweep = Sweep {
        root,
        now_ns,
        limits,
        pin,
        dry_run,
        plant,
        ops: limits.max_ops,
        summary: AuxSummary::default(),
    };
    sweep.runs(probe);
    sweep.pid_dirs(TEST_TMP_DIR, probe, false);
    sweep.pid_dirs(SCRATCH_TMP_DIR, probe, true);
    for dir in LEGACY_RETIRED_DIRS {
        let path = root.join(dir);
        if fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_dir()) {
            sweep.tree(&path);
        }
    }
    sweep.expire(&[RUN_RECORDS_DIR, "store/extents"], AUX_EXPIRY_NS, limits.caps.run_records);
    sweep.native_work(probe);
    sweep.expire(
        &[PROC_MACRO_COMPILED_DIR, PROC_MACRO_EXPANSIONS_DIR],
        CACHE_EXPIRY_NS,
        if bounded { PROC_MACRO_MAX_BYTES } else { 0 },
    );
    sweep.expire(&[SOURCES_DIR], CACHE_EXPIRY_NS, if bounded { SOURCES_MAX_BYTES } else { 0 });
    sweep.expire(&[ELF_INODE_RECORDS_DIR], CACHE_EXPIRY_NS, ELF_INODE_RECORDS_MAX_BYTES);
    for dir in CACHE_EXPIRY_DIRS {
        sweep.expire(
            &[dir],
            CACHE_EXPIRY_NS,
            if dir == BUILD_SCRIPT_FILES_DIR { limits.caps.build_script_files } else { 0 },
        );
    }
    sweep.toolchain(blaze_toolchain::PINNED);
    sweep.bins(home);
    sweep.summary
}

#[cfg(test)]
pub(super) fn sweep_aux_with_limits_for_test(
    root: &Path,
    now_ns: u64,
    limits: AuxLimits,
    dirs: &[&str],
) -> AuxSummary {
    let mut sweep = Sweep {
        root,
        now_ns,
        limits,
        pin: None,
        dry_run: false,
        plant: AuxSweepPlant::None,
        ops: limits.max_ops,
        summary: AuxSummary::default(),
    };
    for &dir in dirs {
        let cap = if dir == BUILD_SCRIPT_FILES_DIR { limits.caps.build_script_files } else { limits.caps.run_records };
        sweep.expire(&[dir], u64::MAX, cap);
    }
    sweep.summary
}

#[cfg(test)]
pub(super) fn sweep_toolchain_for_test(
    root: &Path,
    now_ns: u64,
    pinned: blaze_toolchain::ToolchainId,
) -> AuxSummary {
    let mut sweep = Sweep {
        root,
        now_ns,
        limits: AuxLimits::DEFAULT,
        pin: None,
        dry_run: false,
        plant: AuxSweepPlant::None,
        ops: AuxLimits::DEFAULT.max_ops,
        summary: AuxSummary::default(),
    };
    sweep.toolchain(pinned);
    sweep.summary
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoProcesses;

    impl PidProbe for NoProcesses {
        fn probe(&self, _: u32) -> PidState {
            PidState::Unknown
        }
    }

    #[test]
    fn incomplete_cap_scan_does_not_evict_a_partial_lru() {
        let root = tempfile::tempdir_in(".").expect("home");
        let sources = root.path().join("sources");
        fs::create_dir(&sources).expect("sources");
        fs::write(sources.join("first"), b"first").expect("first");
        fs::write(sources.join("second"), b"second").expect("second");
        let mut sweep = Sweep {
            root: root.path(),
            now_ns: 0,
            limits: AuxLimits { max_visits: 1, ..AuxLimits::DEFAULT },
            pin: None,
            dry_run: false,
            plant: AuxSweepPlant::None,
            ops: 100,
            summary: AuxSummary::default(),
        };
        sweep.expire(&["sources"], u64::MAX, 1);
        assert!(sources.join("first").exists());
        assert!(sources.join("second").exists());
        assert!(sweep.summary.unread > 0);
    }

    #[test]
    fn incomplete_native_work_measure_does_not_evict_a_partial_lru() {
        let root = tempfile::tempdir_in(".").expect("home");
        let bucket = root.path().join(NATIVE_WORK_DIR).join("command").join("objects");
        fs::create_dir_all(bucket.join("c-dir")).expect("native work");
        fs::write(bucket.join("a"), b"one").expect("first");
        fs::write(bucket.join("b"), b"two").expect("second");
        fs::write(bucket.join("c-dir").join("inner"), b"other").expect("nested");
        let mut sweep = Sweep {
            root: root.path(),
            now_ns: 0,
            limits: AuxLimits {
                max_visits: 1,
                caps: AuxCaps { native_work: 1, ..AuxCaps::DEFAULT },
                ..AuxLimits::DEFAULT
            },
            pin: None,
            dry_run: false,
            plant: AuxSweepPlant::None,
            ops: 100,
            summary: AuxSummary::default(),
        };
        sweep.native_work(&NoProcesses);
        assert!(bucket.join("a").exists());
        assert!(bucket.join("b").exists());
        assert!(sweep.summary.unread > 0);
    }
}
