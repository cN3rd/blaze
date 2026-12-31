#[cfg(any(target_os = "linux", target_os = "macos"))]
mod path {
    use std::{
        ffi::{CStr, OsString},
        io,
        os::unix::{ffi::OsStringExt as _, fs::PermissionsExt as _},
        path::{Path, PathBuf},
    };

    /// The test's directory, and the guard that removes it when the test ends.
    struct Dir {
        path: PathBuf,
        _guard: crate::temp::TempDir,
    }

    impl Dir {
        fn new(name: &str) -> Dir {
            let held = crate::temp::TempDir::for_test(&format!("blaze-spawn-path-{name}-"));
            Dir { path: held.path().to_path_buf(), _guard: held }
        }

        fn tool(&self, name: &str, says: &str) -> PathBuf {
            let path = self.path.join(name);
            crate::ok(std::fs::create_dir_all(crate::some(path.parent())));
            crate::ok(std::fs::write(&path, format!("#!/bin/sh\nprintf '%s' '{says}'\n")));
            crate::ok(std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)));
            path
        }
    }

    fn resolved(program: &str, env: &[(OsString, OsString)], dir: &Path) -> io::Result<PathBuf> {
        let plan = super::super::Plan::new(&super::super::Program {
            program: Path::new(program),
            args: &[],
            env,
            dir,
        })?;
        // SAFETY: the plan owns the NUL-terminated program its pointer names.
        let path = unsafe { CStr::from_ptr(plan.program) };
        Ok(OsString::from_vec(path.to_bytes().to_vec()).into())
    }

    #[test]
    fn relative_and_empty_path_entries_use_the_commands_directory() {
        let dir = Dir::new("relative");
        let nested = dir.tool("tools/blaze-path-tool", "nested");
        let local = dir.tool("blaze-path-tool", "local");
        for path in ["tools", "missing:tools", "tools:missing"] {
            let env = [("PATH".into(), path.into())];
            assert_eq!(
                crate::ok(resolved("blaze-path-tool", &env, &dir.path)),
                nested,
                "PATH={path}"
            );
        }
        for path in ["", ":missing", "missing:", "missing::other"] {
            let env = [("PATH".into(), path.into())];
            assert_eq!(
                crate::ok(resolved("blaze-path-tool", &env, &dir.path)),
                local,
                "PATH={path}"
            );
        }
    }

    #[test]
    fn an_unset_path_never_uses_the_daemons_environment() {
        let error = resolved("sh", &[], Path::new("/")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(
            error.to_string().contains("PATH is not set in the command's environment"),
            "{error}"
        );
        assert_eq!(crate::ok(resolved("/bin/sh", &[], Path::new("/"))), Path::new("/bin/sh"));
    }
}
