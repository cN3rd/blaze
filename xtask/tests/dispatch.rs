use std::process::Command;

#[test]
fn cli_lists_and_dispatches_retained_commands() -> Result<(), Box<dyn std::error::Error>> {
    let bin = env!("CARGO_BIN_EXE_xtask");
    let help = Command::new(bin).arg("--help").output()?;
    assert!(help.status.success());
    let text = String::from_utf8(help.stdout)?;
    for name in [
        "smoke",
        "layouts",
        "domains",
        "changed",
        "toolchain_pins",
        "clang_answers",
        "lint_ratchet",
        "lint_table",
        "corpus",
        "perfladder",
    ] {
        assert!(text.contains(name), "missing {name} subcommand");
    }

    let ran = Command::new(bin).args(["toolchain_pins", "selftest"]).output()?;
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    assert!(String::from_utf8(ran.stdout)?.contains("toolchain_pins selftest: ok"));
    Ok(())
}
