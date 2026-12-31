mod domains;
mod layouts;
mod lint_table;
mod toolchain_pins;
mod util;

use clap::{Arg, Command};
use std::process::ExitCode;

const COMMANDS: [&str; 4] = ["layouts", "domains", "lint_table", "toolchain_pins"];

fn main() -> ExitCode {
    let mut cli =
        Command::new("xtask").about("Repository maintenance commands").arg_required_else_help(true);
    for name in COMMANDS {
        cli =
            cli.subcommand(Command::new(name).disable_help_flag(true).arg(
                Arg::new("args").num_args(0..).trailing_var_arg(true).allow_hyphen_values(true),
            ));
    }
    let matches = cli.get_matches();
    let Some((name, sub)) = matches.subcommand() else {
        return ExitCode::SUCCESS;
    };
    let args: Vec<String> =
        sub.get_many::<String>("args").map(|items| items.cloned().collect()).unwrap_or_default();
    match name {
        "layouts" => layouts::run(&args),
        "domains" => domains::run(&args),
        "toolchain_pins" => toolchain_pins::run(&args),
        "lint_table" => lint_table::run(&args),
        _ => return ExitCode::FAILURE,
    }
}
