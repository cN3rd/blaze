#[cfg(unix)]
#[test]
fn darwin_tree_requires_complete_metadata_and_internal_relative_links() {
    use std::fs;
    use std::os::unix::{fs::symlink, net::UnixListener};

    let base = tempfile::Builder::new().prefix("sdk-tree-").tempdir_in(".").unwrap();
    let root = base.path().join("sdk");
    let digest = || super::darwin_tree_digest(root.to_str().expect("SDK path"));
    assert!(digest().is_err());
    fs::create_dir_all(root.join("System/Library/CoreServices")).expect("SDK metadata folder");
    fs::write(root.join(blaze_apple_sdk::SETTINGS), br#"{"Version":"27.2"}"#).expect("settings");
    assert!(digest().is_err());
    fs::write(
        root.join(blaze_apple_sdk::SYSTEM_VERSION),
        b"<plist><dict><key>ProductBuildVersion</key><string>26B118</string></dict></plist>",
    )
    .expect("build");
    let original = digest().expect("complete SDK");
    let link = root.join("alias");
    symlink(blaze_apple_sdk::SETTINGS, &link).expect("relative link");
    assert_ne!(original, digest().expect("internal relative link"));
    fs::remove_file(&link).expect("unlink");
    fs::write(base.path().join("outside"), b"outside").expect("external file");
    for target in [
        root.join(blaze_apple_sdk::SETTINGS),
        std::path::PathBuf::from("../outside"),
        std::path::PathBuf::from("missing"),
    ] {
        symlink(target, &link).expect("link");
        assert!(digest().is_err());
        fs::remove_file(&link).expect("unlink");
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let invalid = root.join(std::ffi::OsStr::from_bytes(b"bad-\xff"));
        fs::write(&invalid, b"header").expect("non-UTF-8 filename");
        assert_eq!(digest().expect_err("invalid SDK name").kind(), std::io::ErrorKind::InvalidData);
        fs::remove_file(invalid).expect("remove invalid name");
    }
    let redirect = base.path().join("redirect");
    symlink("../redirect", &link).expect("alias through parent");
    symlink(root.join(blaze_apple_sdk::SETTINGS), &redirect).expect("redirect to settings");
    assert!(digest().is_err());
    fs::remove_file(&link).expect("unlink alias");
    assert_eq!(original, digest().expect("restored tree"));
    let _socket = UnixListener::bind(root.join("special")).expect("socket");
    assert!(digest().is_err());
}
