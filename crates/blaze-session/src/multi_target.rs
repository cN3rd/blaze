//! Invocation-owned inputs shared by sequential target requests on the same runtime.

use core::cell::RefCell;
use core::fmt;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use blaze_ids::ContentId;
use blaze_own::Alloc;
use blaze_own::Heap;
use blaze_scope::resolve::SharedOutline;
use blaze_zir::file_items::Outline;
use std::path::{Component, Path};
use std::time::SystemTime;

use crate::{CliError, phases::Phases};

#[derive(Clone, Copy, Debug)]
pub(crate) struct MultiTargetStats {
    pub(crate) multi_target_count: usize,
    pub(crate) multi_target_source_reads: usize,
    pub(crate) multi_target_shared_zir_hits: usize,
}

impl fmt::Display for MultiTargetStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "multi_target_count={} multi_target_shared_zir_hits={} multi_target_source_reads={}",
            self.multi_target_count,
            self.multi_target_shared_zir_hits,
            self.multi_target_source_reads
        )
    }
}

pub(crate) struct Session {
    pub(crate) store: Option<crate::store::Opened>,
    inputs: Arc<Inputs>,
}

impl Session {
    pub(crate) fn new(count: usize, heap: &'static Heap) -> Self {
        Self {
            store: None,
            inputs: Arc::new(Inputs {
                count,
                heap,
                index: AtomicUsize::new(0),
                reads: AtomicUsize::new(0),
                hits: AtomicUsize::new(0),
                sources: Mutex::new(Sources::default()),
                outlines: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub(crate) fn enter_target(&self, index: usize) -> Binding {
        self.inputs.index.store(index, Ordering::Relaxed);
        Binding::enter(Some(Arc::clone(&self.inputs)))
    }

    pub(crate) fn finish(
        self,
        phases: &mut Phases,
        err: &mut dyn std::io::Write,
    ) -> Result<(), CliError> {
        phases.multi_target = Some(self.inputs.stats());
        if let Some(opened) = self.store {
            crate::store::after_answer_printed(opened.lent, &opened.home, false, err)?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Sources {
    files: HashMap<String, (u64, SystemTime, Vec<u8>)>,
}

struct Parsed {
    outline: SharedOutline,
    first_target: usize,
    last_target: usize,
}

type OutlineSlot = Arc<Mutex<Option<Parsed>>>;

pub(crate) struct Inputs {
    count: usize,
    heap: &'static Heap,
    index: AtomicUsize,
    reads: AtomicUsize,
    hits: AtomicUsize,
    sources: Mutex<Sources>,
    outlines: Mutex<HashMap<(ContentId, u8), OutlineSlot>>,
}

impl Inputs {
    fn stats(&self) -> MultiTargetStats {
        MultiTargetStats {
            multi_target_count: self.count,
            multi_target_source_reads: self.reads.load(Ordering::Relaxed),
            multi_target_shared_zir_hits: self.hits.load(Ordering::Relaxed),
        }
    }

    /// Validate the filesystem stamp on every lookup. Generated files may change between
    /// requests, even when a build script produces them at the same path.
    pub(crate) fn read_source(
        &self,
        root: &Path,
        path: &Path,
        into: &mut Vec<u8>,
    ) -> std::io::Result<usize> {
        if path.components().any(|part| !matches!(part, Component::Normal(_) | Component::CurDir)) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "source path escapes checkout",
            ));
        }
        let absolute = root.join(path).canonicalize()?;
        if !absolute.starts_with(root.canonicalize()?) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "source path escapes checkout",
            ));
        }
        let source = std::fs::metadata(&absolute)?;
        if !source.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "source path is not a file",
            ));
        }
        let modified = source.modified()?;
        let mut guard = self.sources.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let files = &mut guard.files;
        let settled =
            SystemTime::now().duration_since(modified).is_ok_and(|elapsed| elapsed.as_secs() >= 2);
        let key = path.to_string_lossy().into_owned();
        if let Some((_, _, bytes)) = files
            .get(&key)
            .filter(|(len, time, _)| settled && *len == source.len() && *time == modified)
        {
            into.extend_from_slice(bytes);
            return Ok(bytes.len());
        }
        let bytes = std::fs::read(&absolute)?;
        let updated = std::fs::metadata(&absolute)?;
        if bytes.len() as u64 != source.len()
            || updated.len() != source.len()
            || updated.modified()? != modified
        {
            return Err(std::io::Error::other("source changed while read"));
        }
        if settled {
            files.insert(key, (source.len(), modified, bytes.clone()));
        }
        let n = bytes.len();
        into.extend_from_slice(&bytes);
        self.reads.fetch_add(1, Ordering::Relaxed);
        Ok(n)
    }

    fn outline<'a>(
        &self,
        text: &str,
        edition: crate::work::FileEdition,
        alloc: Alloc<'a>,
    ) -> Outline {
        let key = (ContentId::of(crate::sweep::FILE_DOMAIN, text.as_bytes()), edition.byte());
        let slot = Arc::clone(
            self.outlines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(key)
                .or_default(),
        );
        let mut slot = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let index = self.index.load(Ordering::Relaxed);
        let parsed = slot.get_or_insert_with(|| Parsed {
            outline: SharedOutline::parse_with_extensions(
                text,
                edition.syntax,
                edition::Extensions::NONE,
                self.heap.shared(),
            ),
            first_target: index,
            last_target: index,
        });
        if parsed.first_target != index && parsed.last_target != index {
            self.hits.fetch_add(1, Ordering::Relaxed);
            parsed.last_target = index;
        }
        parsed.outline.copy_into(alloc)
    }
}

std::thread_local! {
    static ACTIVE: RefCell<Option<Arc<Inputs>>> = const { RefCell::new(None) };
}

/// Bind inputs on the command thread and explicitly pass the binding to scoped workers.
pub(crate) struct Binding(Option<Arc<Inputs>>);

impl Binding {
    pub(crate) fn enter(inputs: Option<Arc<Inputs>>) -> Self {
        Self(ACTIVE.with(|active| active.replace(inputs)))
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        ACTIVE.with(|active| {
            active.replace(self.0.take());
        });
    }
}

pub(crate) fn active() -> Option<Arc<Inputs>> {
    ACTIVE.with(|active| active.borrow().clone())
}

pub(crate) fn active_stats() -> Option<MultiTargetStats> {
    active().map(|inputs| inputs.stats())
}

pub(crate) fn outline<'a>(
    text: &str,
    edition: crate::work::FileEdition,
    alloc: Alloc<'a>,
) -> Outline {
    match active() {
        Some(inputs) => inputs.outline(text, edition, alloc),
        None => blaze_zir::file_items::outline_with_extensions(
            text,
            edition.syntax,
            blaze_zir::Bodies::Skipped,
            edition::Extensions::NONE,
            alloc,
        ),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn source_change_between_targets_is_not_hidden_by_cache() {
        let dir = tempfile::tempdir_in(".").expect("workspace");
        let path = std::path::Path::new("src.rs");
        let inputs = super::Session::new(2, blaze_own::testing::heap()).inputs;
        std::fs::write(dir.path().join(path), b"first").expect("first source");
        let mut bytes = Vec::new();
        inputs.read_source(dir.path(), path, &mut bytes).expect("first read");
        assert_eq!(bytes, b"first");
        std::fs::write(dir.path().join(path), b"second").expect("edited source");
        bytes.clear();
        inputs.read_source(dir.path(), path, &mut bytes).expect("second read");
        assert_eq!(bytes, b"second");
    }
}
