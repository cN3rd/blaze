//! Resolve the shared Blaze home directory on the host filesystem.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use blaze_paths::ROOT as HOME_FOLDER;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HomeRoot<'a> {
    BlazeHome(&'a str),
    UserHome(&'a str),
}

impl<'a> HomeRoot<'a> {
    pub fn resolve(blaze_home: Option<&'a str>, user_home: Option<&'a str>) -> Option<Self> {
        if let Some(home) = blaze_home.filter(|home| !home.is_empty()) {
            return Some(Self::BlazeHome(home));
        }
        user_home.filter(|home| !home.is_empty()).map(Self::UserHome)
    }

    pub fn split_for_fs(self) -> io::Result<(&'a str, &'a str)> {
        let raw = self.anchor_for_fs();
        if !Path::new(raw).is_absolute()
            || Path::new(raw)
                .components()
                .any(|part| matches!(part, Component::CurDir | Component::ParentDir))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "home must be absolute and canonical",
            ));
        }
        match self {
            Self::UserHome(home) => Ok((home, HOME_FOLDER)),
            Self::BlazeHome(path) => {
                let trimmed = path.trim_end_matches(std::path::MAIN_SEPARATOR);
                let (parent, leaf) = blaze_paths::split_parent(trimmed).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "home must name a directory")
                })?;
                Ok((parent, leaf))
            }
        }
    }

    pub fn store_dir(self) -> PathBuf {
        match self {
            Self::BlazeHome(home) => PathBuf::from(home),
            Self::UserHome(home) => Path::new(home).join(HOME_FOLDER),
        }
    }

    pub fn anchor_for_fs(self) -> &'a str {
        match self {
            Self::BlazeHome(home) | Self::UserHome(home) => home,
        }
    }

    pub fn open_private(self) -> io::Result<PathBuf> {
        let dir = self.open_dir()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(dir)
    }

    pub fn open_dir(self) -> io::Result<PathBuf> {
        self.split_for_fs()?;
        let dir = self.store_dir();
        check_components(&dir)?;
        fs::create_dir_all(&dir)?;
        check_components(&dir)?;
        Ok(dir)
    }

    fn strip_root_prefix(rel: &str) -> &str {
        let trimmed = rel.trim_start_matches(['/', '\\']);
        if trimmed == HOME_FOLDER {
            ""
        } else if let Some(rest) = trimmed
            .strip_prefix(HOME_FOLDER)
            .filter(|rest| rest.starts_with('/') || rest.starts_with('\\'))
        {
            rest.trim_start_matches(['/', '\\'])
        } else {
            trimmed
        }
    }

    pub fn open_subpath(self, rel: &str) -> io::Result<PathBuf> {
        validate_relative(rel)?;
        let rel = Self::strip_root_prefix(rel);
        let dir = self.open_dir()?.join(rel);
        check_components(&dir)?;
        fs::create_dir_all(&dir)?;
        check_components(&dir)?;
        Ok(dir)
    }

    pub fn format_subpath(self, rel: &str) -> io::Result<PathBuf> {
        validate_relative(rel)?;
        let rel = Self::strip_root_prefix(rel);
        Ok(self.store_dir().join(rel))
    }

    pub fn user_home_dir(self) -> Option<&'a str> {
        match self {
            Self::UserHome(home) => Some(home),
            Self::BlazeHome(_) => None,
        }
    }
}

fn validate_relative(rel: &str) -> io::Result<()> {
    if rel.contains('\\')
        || rel.contains(':')
        || Path::new(rel).is_absolute()
        || Path::new(rel).components().any(|part| {
            matches!(
                part,
                Component::CurDir
                    | Component::ParentDir
                    | Component::RootDir
                    | Component::Prefix(_)
            )
        })
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid home subpath"));
    }
    Ok(())
}

fn check_components(path: &Path) -> io::Result<()> {
    let mut prefix = PathBuf::new();
    for part in path.components() {
        prefix.push(part);
        match fs::symlink_metadata(&prefix) {
            Ok(meta) if !meta.file_type().is_dir() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "home path contains non-directory",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::HomeRoot;

    #[test]
    fn reject_parent_and_absolute_home_subpaths() {
        let home = HomeRoot::BlazeHome("/home/blaze");
        for rel in ["/outside", "../outside", r"\outside", "C:/outside", "run/../outside"] {
            assert!(home.format_subpath(rel).is_err(), "{rel}");
        }
        assert!(HomeRoot::UserHome("relative").split_for_fs().is_err());
        assert!(HomeRoot::BlazeHome("/a/../b").split_for_fs().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn linked_component_is_not_a_home() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, root.path().join("linked")).unwrap();
        let home = root.path().join("linked").join(".blaze");
        assert!(HomeRoot::BlazeHome(home.to_str().unwrap()).open_dir().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn private_home_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join(".blaze");
        let home = HomeRoot::BlazeHome(dir.to_str().unwrap());
        let opened = home.open_private().unwrap();
        assert_eq!(std::fs::metadata(opened).unwrap().permissions().mode() & 0o777, 0o700);
    }
}
