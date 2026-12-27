//! Read-only toolchain shelf under the user's Blaze home.

mod cut;
mod ensure;
pub mod library;

use std::fs;
use std::path::{Component, Path, PathBuf};

use blaze_core::Mapping;
use blaze_mem::Frame;
use blaze_proc_macro::clang_shelf::ShelfMode;
use blaze_tool_rt::home::HomeRoot;
use blaze_toolchain::ToolchainId;
use blaze_toolchain::shelf::Shelf;

pub trait ToolchainEnsureEnv {
    type ExeDirError: core::fmt::Display;
    fn shelf_mode(&self) -> ShelfMode;
    fn start(&self) -> Option<&str>;
    fn checkout(&self) -> &str;
    fn exe_dir(&self) -> Result<&str, Self::ExeDirError>;
    fn toolchain(&self) -> ToolchainId;
    fn target_triple(&self) -> &str;
    fn cargo_home(&self) -> Option<&str>;
}

pub const SHELF: &str = blaze_toolchain::shelf::HOME_SHELF;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ShelfError {
    pub place: String,
    pub said: String,
}

impl core::fmt::Display for ShelfError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "the toolchain's shelf {}: {}", self.place, self.said)
    }
}
impl core::error::Error for ShelfError {}

const MAP_FROM: u64 = 64 * 1024;

pub struct HomeShelf<'f> {
    dir: PathBuf,
    frame: &'f Frame,
}

pub struct Held<'f>(Kept<'f>);

enum Kept<'f> {
    Mapped(Mapping),
    Read(&'f [u8]),
}

impl Held<'_> {
    #[cfg(test)]
    fn mapped(&self) -> bool { matches!(self.0, Kept::Mapped(_)) }
}

impl core::fmt::Debug for Held<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{} bytes from the shelf", self.as_ref().len())
    }
}

impl AsRef<[u8]> for Held<'_> {
    fn as_ref(&self) -> &[u8] {
        match &self.0 {
            Kept::Mapped(map) => map.bytes(),
            Kept::Read(bytes) => bytes,
        }
    }
}

impl<'f> HomeShelf<'f> {
    pub fn open_root(home_root: HomeRoot<'_>, frame: &'f Frame) -> Result<Self, ShelfError> {
        let place = home_root.format_subpath(blaze_paths::home::names::TOOLCHAIN).map_err(|error| ShelfError {
            place: home_root.store_dir().display().to_string(), said: error.to_string(),
        })?;
        let dir = home_root.open_subpath(blaze_paths::home::names::TOOLCHAIN).map_err(|error| ShelfError {
            place: place.display().to_string(), said: error.to_string(),
        })?;
        Ok(Self { dir, frame })
    }

    pub fn open(home: &str, frame: &'f Frame) -> Result<Self, ShelfError> {
        Self::open_root(HomeRoot::UserHome(home), frame)
    }

    pub fn open_ensured<E: ToolchainEnsureEnv>(env: &E, home_root: HomeRoot<'_>, frame: &'f Frame) -> Result<Self, ShelfError> {
        let place = home_root.format_subpath(blaze_paths::home::names::TOOLCHAIN).map_err(|error| ShelfError {
            place: home_root.store_dir().display().to_string(), said: error.to_string(),
        })?.display().to_string();
        let erased = blaze_own::Erased::new(frame);
        let outcome = ensure::ensure_toolchain_with_env(env, home_root, erased.handle())
            .map_err(|error| ShelfError { place: place.clone(), said: error.to_string() })?;
        if outcome.manifest_path().as_os_str().is_empty() {
            return Err(ShelfError { place, said: format!("verified toolchain manifest path was empty ({outcome})") });
        }
        Self::open_root(home_root, frame)
    }

    fn path(&self, name: &str) -> Result<PathBuf, String> {
        let rel = Path::new(name);
        if rel.as_os_str().is_empty() || rel.components().any(|part| !matches!(part, Component::Normal(_))) {
            return Err(format!("invalid shelf file name: {name}"));
        }
        Ok(self.dir.join(rel))
    }
}

impl<'f> Shelf for HomeShelf<'f> {
    type Error = String;
    type Bytes = Held<'f>;

    fn at(&self) -> blaze_toolchain::shelf::ShelfAt { blaze_toolchain::shelf::ShelfAt::Home }

    fn size(&mut self, name: &str) -> Result<Option<u64>, String> {
        let path = self.path(name)?;
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_file() => Ok(Some(meta.len())),
            Ok(_) => Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    fn read(&mut self, name: &str, size: u64) -> Result<Held<'f>, String> {
        let path = self.path(name)?;
        if size >= MAP_FROM {
            return Mapping::map_file(&path).map(|mapping| Held(Kept::Mapped(mapping))).map_err(|error| error.to_string());
        }
        let bytes = fs::read(path).map_err(|error| error.to_string())?;
        if bytes.len() as u64 != size {
            return Err("shelf file changed during read".into());
        }
        Ok(Held(Kept::Read(self.frame.alloc_slice_copy(&bytes))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shelf_reads_small_files_and_maps_large_ones() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().to_str().unwrap();
        let shelf = temp.path().join(".blaze/toolchain");
        fs::create_dir_all(&shelf).unwrap();
        fs::write(shelf.join("small"), [7u8; 16]).unwrap();
        fs::write(shelf.join("large"), vec![8u8; MAP_FROM as usize]).unwrap();
        let frame = Frame::new(blaze_mem::Tag::Other).unwrap();
        let mut home = HomeShelf::open(home, &frame).unwrap();
        let small = home.read("small", 16).unwrap();
        assert_eq!(small.as_ref(), &[7; 16]);
        assert!(!small.mapped());
        let large = home.read("large", MAP_FROM).unwrap();
        assert_eq!(large.as_ref().len(), MAP_FROM as usize);
        assert!(large.mapped());
        assert!(home.read("../escape", 1).is_err());
    }
}
