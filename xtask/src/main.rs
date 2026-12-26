mod changed;
mod clang_answers;
mod corpus;
mod domains;
mod layouts;
mod lint_ratchet;
mod lint_table;
mod perfladder;
mod retire_attrs;
mod smoke;
mod sys_imports;
mod toolchain_pins;
mod util;
mod ratchet;

use clap::{Arg, Command};
use std::process::ExitCode;

const COMMANDS: [&str; 12] = [
    "smoke", "layouts", "domains", "sys_imports", "changed", "toolchain_pins",
    "clang_answers", "lint_ratchet", "lint_table", "corpus", "perfladder", "retire_attrs",
];

fn main() -> ExitCode {
    let mut cli = Command::new("xtask").about("Repository maintenance commands").arg_required_else_help(true);
    for name in COMMANDS {
        cli = cli.subcommand(
            Command::new(name).disable_help_flag(true).arg(
                Arg::new("args").num_args(0..).trailing_var_arg(true).allow_hyphen_values(true),
            ),
        );
    }
    let matches = cli.get_matches();
    let Some((name, sub)) = matches.subcommand() else {
        return ExitCode::SUCCESS;
    };
    let args: Vec<String> = sub.get_many::<String>("args")
        .map(|items| items.cloned().collect())
        .unwrap_or_default();
    match name {
        "smoke" => smoke::run(&args),
        "layouts" => layouts::run(&args),
        "domains" => domains::run(&args),
        "sys_imports" => sys_imports::run(&args),
        "changed" => changed::run(&args),
        "toolchain_pins" => toolchain_pins::run(&args),
        "clang_answers" => clang_answers::run(&args),
        "lint_ratchet" => lint_ratchet::run(&args),
        "lint_table" => lint_table::run(&args),
        "corpus" => corpus::run(&args),
        "perfladder" => perfladder::run(&args),
        "retire_attrs" => retire_attrs::run(&args),
        _ => return ExitCode::FAILURE,
    }
}
