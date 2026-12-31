//! A workspace's own files. Every path has a single answer for the checkout's lifetime,
//! including absence and failed reads. Directory listings also pin their first answer.

use std::{
    boxed::Box as StdBox,
    collections::BTreeMap,
    io::{Error, ErrorKind},
    ops::Bound::{Included, Unbounded},
    path::{Component, Path, PathBuf},
    string::String as StdString,
    sync::{Arc, OnceLock},
};

use blaze_scope::resolve::Unread;
use elsa::sync::FrozenVec;
use parking_lot::Mutex;

use crate::{ModuleFiles, Tree, WorldStorage};

type Slot = OnceLock<Result<Option<StdBox<[u8]>>, Failed>>;
type Listing = BTreeMap<StdString, EntryKind>;
type Directory = Arc<OnceLock<std::io::Result<Listing>>>;

enum EntryKind {
    Directory,
    File,
    Other,
}

/// The checkout at `root`: a path asked for is joined to it.
pub struct Checkout {
    root: PathBuf,
    /// Append-only. The lock protects the index, never a disk read.
    held: Mutex<BTreeMap<StdBox<str>, usize>>,
    slots: FrozenVec<StdBox<Slot>>,
    directories: Mutex<BTreeMap<StdString, Directory>>,
}

struct Failed {
    path: StdBox<str>,
    error: Error,
}

impl Checkout {
    pub fn new(root: PathBuf) -> Checkout {
        Checkout {
            root,
            held: Mutex::new(BTreeMap::new()),
            slots: FrozenVec::new(),
            directories: Mutex::new(BTreeMap::new()),
        }
    }

    /// How many files were read, and their bytes.
    pub fn read_so_far(&self) -> (usize, usize) {
        let mut count = 0;
        let mut total = 0;
        for slot in (0..self.slots.len()).filter_map(|at| self.slots.get(at)) {
            if let Some(Ok(Some(bytes))) = slot.get() {
                count += 1;
                total += bytes.len();
            }
        }
        (count, total)
    }

    // The ordered index serves directory listings; the retained slots let a
    // file read run without holding the index lock.
    fn slot(&self, path: &str) -> Result<&Slot, Unread<'_>> {
        let mut held = self.held.lock();
        let at = match held.get(path) {
            Some(&at) => at,
            None => {
                let at = self.slots.push_get_index(StdBox::new(OnceLock::new()));
                held.insert(StdBox::from(path), at);
                at
            }
        };
        self.slots.get(at).ok_or(Unread { path: "checkout index", why: &"unpublished file slot" })
    }

    // Every nonempty directory prefix includes its trailing slash.
    fn list(&self, prefix: &str) -> std::io::Result<Listing> {
        let mut entries = Listing::new();
        for item in std::fs::read_dir(self.root.join(prefix))? {
            let item = item?;
            let kind = item.file_type()?;
            let name = item
                .file_name()
                .into_string()
                .map_err(|_| Error::new(ErrorKind::InvalidData, "non-UTF-8 checkout entry"))?;
            entries.insert(
                name,
                if kind.is_dir() {
                    EntryKind::Directory
                } else if kind.is_file() {
                    EntryKind::File
                } else {
                    EntryKind::Other
                },
            );
        }

        // A source query may precede the first listing. Keep its answer even
        // if the file has since disappeared or appeared. Never follow links.
        let held = self.held.lock();
        for (path, &at) in held.range::<str, _>((Included(prefix), Unbounded)) {
            let Some(name) = path.strip_prefix(prefix) else { break };
            let slot = self.slots.get(at).ok_or_else(|| Error::other("unpublished file slot"))?;
            match slot.get() {
                Some(Ok(Some(_))) => {
                    // Only the child's frozen listing decides which descendants exist.
                    if let Some((child, _)) = name.split_once('/') {
                        entries.entry(StdString::from(child)).or_insert(EntryKind::Directory);
                    } else {
                        entries.insert(StdString::from(name), EntryKind::File);
                    }
                }
                Some(Ok(None)) => {
                    if matches!(entries.get(name), Some(EntryKind::File)) {
                        entries.remove(name);
                    }
                }
                Some(Err(_)) | None => {}
            }
        }
        Ok(entries)
    }
}

// PathBuf::join replaces the root on absolute paths and Windows prefixes.
fn checkout_path(path: &str) -> bool {
    #[cfg(windows)]
    if path.contains('\\') {
        return false;
    }
    path.split('/').all(|part| !matches!(part, "" | ".." | "."))
        && Path::new(path).components().all(|part| matches!(part, Component::Normal(_)))
}

impl Tree for Checkout {
    fn dir_modules<'w>(
        &'w self,
        root: &str,
        storage: &'w WorldStorage,
    ) -> Result<Option<&'w [&'w str]>, Unread<'w>> {
        if !checkout_path(root) {
            return Err(Unread { path: storage.text(root), why: &"invalid checkout root" });
        }
        let (parent, entry) = root.split_at(root.rfind('/').map_or(0, |i| i + 1));
        let mut files = ModuleFiles::new(storage);
        let mut pending = std::vec![StdString::new()];
        while let Some(relative) = pending.pop() {
            let dir = std::format!("{parent}{relative}");
            // Release the index before waiting for another reader or doing IO.
            let slot = self.directories.lock().entry(dir.clone()).or_default().clone();
            let entries = slot.get_or_init(|| self.list(&dir)).as_ref().map_err(|error| {
                storage.unread(root, std::format!("{}: {error}", self.root.join(&dir).display()))
            })?;
            for (name, kind) in entries {
                match kind {
                    EntryKind::Directory => pending.push(std::format!("{relative}{name}/")),
                    EntryKind::File => files.add(entry, &std::format!("{relative}{name}")),
                    EntryKind::Other => {}
                }
            }
        }
        files.files.as_mut_slice().sort_unstable();
        files.files.dedup();
        Ok(Some(files.finish()))
    }

    fn source(&self, path: &str) -> Result<Option<&[u8]>, Unread<'_>> {
        if !checkout_path(path) {
            return Ok(None);
        }
        let slot = match self.slot(path) {
            Ok(slot) => slot,
            Err(why) => return Err(why),
        };
        let answer = slot.get_or_init(|| {
            let full = self.root.join(path);
            match std::fs::read(&full) {
                Ok(bytes) => Ok(Some(bytes.into_boxed_slice())),
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::NotFound | ErrorKind::IsADirectory | ErrorKind::NotADirectory
                    ) =>
                {
                    Ok(None)
                }
                #[cfg(windows)]
                Err(error) if error.kind() == ErrorKind::PermissionDenied && full.is_dir() => {
                    Ok(None)
                }
                Err(error) => Err(Failed { path: StdBox::from(path), error }),
            }
        });
        match answer {
            Ok(Some(bytes)) => Ok(Some(bytes.as_ref())),
            Ok(None) => Ok(None),
            Err(failed) => Err(Unread { path: &failed.path, why: &failed.error }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Checkout;
    use crate::Tree;
    use blaze_scope::resolve::Unread;

    #[test]
    fn checkout_inventory_is_relative_to_the_entry_directory() -> std::io::Result<()> {
        let root =
            std::env::temp_dir().join(std::format!("blaze-world-modules-{}", std::process::id()));
        std::fs::create_dir(&root)?;
        std::fs::create_dir_all(root.join("pkg/src/src"))?;
        for file in [
            "other.rs",
            "pkg/src/root.rs",
            "pkg/src/src/leaf.rs",
            "pkg/src/readme",
            "pkg/src/child.rs",
        ] {
            std::fs::write(root.join(file), b"")?;
        }
        let checkout = Checkout::new(root.clone());
        let bump = &crate::WorldStorage::new();
        assert!(matches!(checkout.source("pkg/src/child.rs"), Ok(Some(_))));
        assert!(matches!(checkout.source("pkg/src/new.rs"), Ok(None)));
        std::fs::remove_file(root.join("pkg/src/child.rs"))?;
        std::fs::write(root.join("pkg/src/new.rs"), b"")?;
        let paths = crate::must_some(crate::must_ok(checkout.dir_modules("pkg/src/root.rs", bump)));
        assert_eq!(paths, &["src/child.rs", "src/src/leaf.rs"]);
        std::fs::remove_file(root.join("pkg/src/src/leaf.rs"))?;
        std::fs::write(root.join("pkg/src/late.rs"), b"")?;
        assert!(matches!(checkout.source("pkg/src/late.rs"), Ok(Some(_))));
        assert_eq!(crate::must_ok(checkout.dir_modules("pkg/src/root.rs", bump)), Some(paths));
        let alternate =
            crate::must_some(crate::must_ok(checkout.dir_modules("pkg/src/child.rs", bump)));
        assert_eq!(alternate, &["src/root.rs", "src/src/leaf.rs"]);
        assert!(checkout.dir_modules("../escape.rs", bump).is_err());
        assert!(checkout.dir_modules("missing/lib.rs", bump).is_err());
        std::fs::create_dir(root.join("missing"))?;
        assert!(checkout.dir_modules("missing/main.rs", bump).is_err());
        std::fs::remove_dir_all(root)
    }

    #[test]
    fn checkout_pins_first_answer_and_rejects_absolute_paths() {
        let root =
            std::env::temp_dir().join(std::format!("blaze-world-pinned-{}", std::process::id()));
        if let Err(err) = std::fs::create_dir_all(&root) {
            panic!("{}: {err:?}", "a temp folder");
        }
        let file = root.join("lib.rs");
        if let Err(err) = std::fs::write(&file, b"first") {
            panic!("{}: {err:?}", "initial file");
        }
        let checkout = Checkout::new(root.clone());
        let Some(path) = file.to_str() else { panic!("temp path") };
        assert!(matches!(checkout.source(path), Ok(None)));
        let Ok(Some(first)) = checkout.source("lib.rs") else { panic!("expected initial file") };
        if let Err(err) = std::fs::write(&file, b"changed") {
            panic!("{}: {err:?}", "replace file");
        }
        // Keep the borrowed bytes alive across both map splits and slot growth.
        for i in 0..64 {
            assert!(matches!(checkout.source(&std::format!("missing-{i}")), Ok(None)));
        }
        let Ok(Some(pinned)) = checkout.source("lib.rs") else { panic!("expected pinned file") };
        assert_eq!(pinned, first);
        assert_eq!(first, b"first");
        assert_eq!(checkout.read_so_far(), (1, 5));
        if let Err(err) = std::fs::remove_dir_all(&root) {
            panic!("{}: {err:?}", "remove temp folder");
        }
    }

    /// A file the OS refuses to read is `Unknown`, never `Absent` (the `.ok()?` this replaced
    /// read it as "not in the tree"); a missing file and a directory stay `Absent`. Removing the
    /// final `Err` arm's `Unknown` (reading every error as `Absent`) fails the first assertion.
    #[test]
    fn a_refused_read_is_unknown_not_absent() {
        let root =
            std::env::temp_dir().join(std::format!("blaze-world-checkout-{}", std::process::id()));
        if let Err(err) = std::fs::create_dir_all(root.join("dir")) {
            panic!("{}: {err:?}", "a temp folder");
        }
        // The planted refusal is a name too long for the file system (ENAMETOOLONG): a
        // permission bit would not refuse a run as root. A real file system, because the
        // error's kind is the kernel's fact.
        let long: alloc::string::String = "x".repeat(4096);
        let checkout = Checkout::new(root.clone());
        assert!(matches!(checkout.source(&long), Err(Unread { .. })), "a refused read is unknown");
        assert!(matches!(checkout.source("missing.rs"), Ok(None)));
        assert!(matches!(checkout.source("dir"), Ok(None)));
        assert!(matches!(checkout.source("../escape"), Ok(None)));
        if let Err(err) = std::fs::remove_dir_all(&root) {
            panic!("{}: {err:?}", "the temp folder removed");
        }
    }
}
