//! The local std shard image: one `BZEX01` file under `<home>/toolchain/` holding the toolchain
//! crates' checked shards, keyed by target and compiler, mapped by the global check (engine_check/global.rs).

use core::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use blaze_ids::ContentId;

#[derive(Debug)]
pub(crate) enum StdImageError {
    Invalid(&'static str),
    Io { action: &'static str, path: String, why: std::io::Error },
}

impl fmt::Display for StdImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(what) => write!(f, "std shard image: {what}"),
            Self::Io { action, path, why } => write!(f, "{action} `{path}`: {why}"),
        }
    }
}

impl core::error::Error for StdImageError {}

#[derive(Clone, Copy)]
enum StdImageIgnore {
    CleanupPartFile,
}

impl bstd::error::Why for StdImageIgnore {
    fn id(self) -> &'static str {
        match self {
            Self::CleanupPartFile => "best-effort removal of a failed std shard .part file; the publish error is returned",
        }
    }
}

pub(crate) struct StdPaths {
    local: Option<PathBuf>,
    scope: ContentId,
}

pub(crate) struct StdImage {
    pub(crate) mapping: blaze_core::Mapping,
    pub(crate) index: blaze_build::compiled_world::ToolchainShard,
}

impl StdPaths {
    pub(crate) fn discover(triple: &str, compiler: ContentId) -> Result<Self, StdImageError> {
        use blaze_paths::env_vars::{BLAZE_HOME, HOME};
        #[cfg(windows)]
        let roots = [HOME, blaze_paths::env_vars::USERPROFILE, blaze_paths::env_vars::LOCALAPPDATA];
        #[cfg(not(windows))]
        let roots = [HOME];
        let home = std::env::var_os(BLAZE_HOME).filter(|v| !v.is_empty()).map(PathBuf::from)
            .or_else(|| roots.into_iter().find_map(|key| std::env::var_os(key).filter(|v| !v.is_empty()))
                .map(|dir| PathBuf::from(dir).join(blaze_paths::ROOT)));
        Self::new(home.as_deref(), triple, compiler)
    }

    pub(crate) fn new(home: Option<&Path>, triple: &str, compiler: ContentId) -> Result<Self, StdImageError> {
        if triple.is_empty() || !triple.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
            return Err(StdImageError::Invalid("invalid std shard target"));
        }
        if home.map_or(false, |dir| !dir.is_absolute()) {
            return Err(StdImageError::Invalid("std shard home must be absolute"));
        }
        let pin = blaze_toolchain::PINNED;
        let target = ContentId::of(blaze_ids::TARGET_TRIPLE_DOMAIN, triple.as_bytes());
        let scope = blaze_world::ToolchainCrate::shard_scope(pin, target, compiler);
        let name = format!("std-{}-{triple}-{}.bzex01", const_hex::display(&compiler.0), pin.hex().as_str());
        Ok(Self { local: home.map(|dir| dir.join("toolchain").join(name)), scope })
    }

    fn read(&self, path: &Path) -> Result<Option<StdImage>, StdImageError> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Err(StdImageError::Invalid("std shard must be a regular file")),
            Err(why) if why.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(why) => return Err(io("checking std shard file", path, why)),
        }
        let mapping = blaze_core::Mapping::map_file(path).map_err(|why| io("mapping std shard", path, why))?;
        let index = blaze_build::compiled_world::ToolchainShard::open(mapping.bytes(), self.scope)
            .map_err(|_| StdImageError::Invalid("std shard manifest, scope or digest mismatch"))?;
        Ok(Some(StdImage { mapping, index }))
    }

    pub(crate) fn load(&self) -> Result<Option<StdImage>, StdImageError> {
        match &self.local {
            Some(path) => self.read(path),
            None => Ok(None),
        }
    }

    pub(crate) fn persist(&self, rows: &[(ContentId, ContentId, &[u8])]) -> Result<(), StdImageError> {
        let path = self.local.as_deref().ok_or(StdImageError::Invalid("missing home for std shard"))?;
        if self.read(path)?.is_some() {
            return Ok(());
        }
        let bytes = blaze_build::compiled_world::ToolchainShard::encode(self.scope, rows)
            .map_err(|_| StdImageError::Invalid("cannot encode std shard"))?;
        // Link the synced inode without replacing another publisher's winner.
        // A crash may leave a .part sibling, never a partial destination.
        let mut won = false;
        publish_file(path, &bytes, |part, dst| {
            match std::fs::hard_link(part, dst) {
                Ok(()) => won = true,
                Err(why) if why.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(why) => return Err(why),
            }
            std::fs::remove_file(part)
        })?;
        if !won && self.read(path)?.is_none() {
            return Err(StdImageError::Invalid("concurrent std shard publication vanished"));
        }
        Ok(())
    }
}

fn io(action: &'static str, path: &Path, why: std::io::Error) -> StdImageError {
    StdImageError::Io { action, path: path.display().to_string(), why }
}

/// Writes `bytes` to a fresh `.part` sibling (`create_new`, so a planted symlink is never
/// followed), syncs it, then hands it to `publish` to move into `dst`.
fn publish_file(
    dst: &Path,
    bytes: &[u8],
    publish: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), StdImageError> {
    if let Some(parent) = dst.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|why| io("creating directory", parent, why))?;
    }
    let pid = std::process::id();
    let mut created: Option<(PathBuf, std::fs::File)> = None;
    for attempt in 0u32..32 {
        let mut part_os = dst.as_os_str().to_os_string();
        part_os.push(format!(".{pid}.{attempt}.part"));
        let candidate = PathBuf::from(part_os);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => {
                created = Some((candidate, file));
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(why) => return Err(io("creating temporary file", &candidate, why)),
        }
    }
    let Some((part_path, mut file)) = created else {
        return Err(io(
            "creating unique temporary file",
            dst,
            std::io::Error::new(std::io::ErrorKind::AlreadyExists, "exhausted temp attempts"),
        ));
    };
    let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let published = write_res.map_err(|why| io("writing temporary file", &part_path, why))
        .and_then(|()| publish(&part_path, dst).map_err(|why| io("publishing file", dst, why)));
    if published.is_err() {
        if let Err(rm_err) = std::fs::remove_file(&part_path) {
            bstd::error::ignored(rm_err, StdImageIgnore::CleanupPartFile);
        }
    }
    published
}

#[cfg(test)]
#[test]
fn std_publication_ignores_interrupted_writes_and_preserves_the_winner() {
    let dir = std::env::temp_dir().join(format!("blaze-std-race-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let paths = StdPaths::new(Some(&dir), "test-target", ContentId([7; 32])).unwrap();
    let path = paths.local.as_ref().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let part = path.with_extension(format!("bzex01.{}.0.part", std::process::id()));
    std::fs::write(&part, b"interrupted").unwrap();
    assert!(paths.load().unwrap().is_none());
    let id = ContentId([4; 32]);
    let barrier = std::sync::Barrier::new(2);
    let publish = |value: u8| {
        barrier.wait();
        paths.persist(&[(id, ContentId([value; 32]), &[value; 128])]).unwrap();
        let image = paths.load().unwrap().unwrap();
        let (generation, range) = image.index.lookup(id).unwrap();
        assert_eq!(&image.mapping.bytes()[range], &[generation.0[0]; 128]);
        generation
    };
    std::thread::scope(|scope| {
        let a = scope.spawn(|| publish(1));
        let b = scope.spawn(|| publish(2));
        assert_eq!(a.join().unwrap(), b.join().unwrap());
    });
    assert_eq!(std::fs::read(part).unwrap(), b"interrupted");
    let mut corrupt = std::fs::read(path).unwrap();
    *corrupt.last_mut().unwrap() ^= 1;
    publish_file(path, &corrupt, |part, dst| std::fs::rename(part, dst)).unwrap();
    let Err(error) = paths.load() else { panic!("loaded corrupt std shard") };
    bstd::error::ignored(error, crate::Ignore::AssertedFailure);
    let Err(error) = paths.persist(&[(id, id, b"replacement")]) else { panic!("replaced corrupt std shard") };
    bstd::error::ignored(error, crate::Ignore::AssertedFailure);
    std::fs::remove_dir_all(dir).unwrap();
}
