#[cfg(unix)]
#[test]
fn check_dir_private_reports_other_writers_without_changing_permissions() -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let root = crate::temp::TempDir::for_test("blaze-core-private-");
    let dir = root.join("store");
    std::fs::create_dir(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    assert_eq!(super::check_dir_private(&dir)?, crate::Access::Alone);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777))?;
    assert_eq!(super::check_dir_private(&dir)?, crate::Access::OthersWrite);
    assert_eq!(std::fs::metadata(&dir)?.permissions().mode() & 0o777, 0o777);
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn check_dir_private_rejects_extended_acl() -> std::io::Result<()> {
    let root = crate::temp::TempDir::for_test("blaze-core-private-acl-");
    let dir = root.join("store");
    std::fs::create_dir(&dir)?;
    assert_eq!(super::check_dir_private(&dir)?, crate::Access::Alone);

    let added = std::process::Command::new("/bin/chmod")
        .args(["+a", "everyone allow list"])
        .arg(&dir)
        .status()?;
    assert!(added.success(), "/bin/chmod +a failed: {added}");
    assert_eq!(super::check_dir_private(&dir)?, crate::Access::ExtendedAcl);

    let cleared = std::process::Command::new("/bin/chmod").arg("-N").arg(&dir).status()?;
    assert!(cleared.success(), "/bin/chmod -N failed: {cleared}");
    assert_eq!(super::check_dir_private(&dir)?, crate::Access::Alone);
    Ok(())
}
