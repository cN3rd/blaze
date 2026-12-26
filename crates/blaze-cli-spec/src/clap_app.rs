//! Clap's command tree, built from the command declarations while callers migrate.

use clap::{Arg, ArgAction, ArgMatches, Command, parser::ValueSource};

use crate::blaze_app::{BLAZE_APP, CommandSpec, OptSpec, PositionalSpec, ValueHint};

fn hint(hint: ValueHint) -> clap::ValueHint {
    match hint {
        ValueHint::Any => clap::ValueHint::Unknown,
        ValueHint::FilePath => clap::ValueHint::FilePath,
        ValueHint::DirPath => clap::ValueHint::DirPath,
        ValueHint::AnyPath => clap::ValueHint::AnyPath,
        ValueHint::ExecutablePath => clap::ValueHint::ExecutablePath,
        ValueHint::CommandName => clap::ValueHint::CommandName,
        ValueHint::Url => clap::ValueHint::Url,
        ValueHint::Email => clap::ValueHint::EmailAddress,
        ValueHint::Host => clap::ValueHint::Hostname,
        ValueHint::Username => clap::ValueHint::Username,
    }
}

fn option(spec: &'static OptSpec<'static>) -> Arg {
    let mut arg = Arg::new(spec.long)
        .long(spec.long)
        .value_name(spec.value_name)
        .help(spec.help)
        .hide(spec.hidden)
        .value_hint(hint(spec.value_hint))
        .required(spec.required);
    if let Some(short) = spec.short {
        arg = arg.short(short);
    }
    if spec.multiple {
        arg = arg.action(ArgAction::Append);
    }
    if let Some(delimiter) = spec.value_delimiter {
        arg = arg.value_delimiter(delimiter);
    }
    if let Some(default) = spec.default {
        arg = arg.default_value(default);
    }
    if let Some(default) = spec.default_missing_value {
        arg = arg.num_args(0..=1).require_equals(true).default_missing_value(default);
    }
    if spec.rest_until_flag {
        arg = arg.num_args(0..).action(ArgAction::Append);
    }
    if !spec.possible_values.is_empty() {
        arg = arg.value_parser(clap::builder::PossibleValuesParser::new(
            spec.possible_values.iter().map(|v| {
                clap::builder::PossibleValue::new(v.name).help(v.help).hide(v.hidden)
            }).collect::<std::vec::Vec<_>>(),
        ));
    }
    arg
}

fn positional(spec: &'static PositionalSpec<'static>, index: usize) -> Arg {
    let mut arg = Arg::new(spec.name)
        .index(index)
        .help(spec.help)
        .required(spec.required)
        .value_hint(hint(spec.value_hint));
    if spec.multiple {
        arg = arg.num_args(1..);
    }
    if !spec.possible_values.is_empty() {
        arg = arg.value_parser(clap::builder::PossibleValuesParser::new(
            spec.possible_values.iter().map(|v| {
                clap::builder::PossibleValue::new(v.name).help(v.help).hide(v.hidden)
            }).collect::<std::vec::Vec<_>>(),
        ));
    }
    arg
}

fn build(spec: &'static CommandSpec<'static>, path: &str) -> Command {
    let mut command = Command::new(spec.name).about(spec.about).bin_name(path.to_owned());
    if let Some(version) = spec.version {
        command = command.version(version);
    }
    if !spec.long_about.is_empty() {
        command = command.long_about(spec.long_about);
    }
    if !spec.after_help.is_empty() {
        command = command.after_help(spec.after_help);
    }
    for flag in spec.flags {
        let mut arg = Arg::new(flag.long)
            .long(flag.long)
            .help(flag.help)
            .hide(flag.hidden)
            .action(ArgAction::Count);
        if let Some(short) = flag.short {
            arg = arg.short(short);
        }
        command = command.arg(arg);
    }
    for opt in spec.opts {
        command = command.arg(option(opt));
    }
    for (index, pos) in spec.positionals.iter().enumerate() {
        command = command.arg(positional(pos, index + 1));
    }
    if matches!(spec.name, "run" | "test" | "jit-exec") {
        command = command.arg(Arg::new("_guest")
            .index(spec.positionals.len() + 1)
            .num_args(0..)
            .last(true)
            .allow_hyphen_values(true)
            .value_name("ARGS")
            .help("Arguments forwarded to the program or test harness"));
    }
    for sub in spec.subcommands {
        let mut child = build(sub.spec, &std::format!("{path} {}", sub.name))
            .about(sub.about).hide(sub.hidden);
        for alias in sub.aliases {
            child = child.alias(alias);
        }
        command = command.subcommand(child);
    }
    command
}

pub fn command() -> Command {
    build(&BLAZE_APP, "blaze")
}

pub fn help(sub: Option<&str>) -> std::string::String {
    match sub {
        Some(name) => help_path(&[name]),
        None => help_path(&[]),
    }
}

pub fn help_path(path: &[&str]) -> std::string::String {
    let mut app = command();
    let mut active = &mut app;
    for &name in path {
        let Some(child) = active.find_subcommand_mut(name) else {
            return command().render_long_help().to_string();
        };
        active = child;
    }
    active.render_long_help().to_string()
}

/// The command-line values remain borrowed from the caller's argv because execution plans
/// keep selectors and paths alive after the clap match tree is dropped.
pub struct Parsed<'a> {
    matches: ArgMatches,
    words: std::vec::Vec<&'a str>,
    command: &'static CommandSpec<'static>,
    command_path: std::vec::Vec<&'static str>,
    positionals: std::vec::Vec<&'a str>,
    passthrough_start: usize,
}

impl<'a> Parsed<'a> {
    fn matched(&self) -> &ArgMatches {
        let mut matches = &self.matches;
        while let Some((_, child)) = matches.subcommand() {
            matches = child;
        }
        matches
    }

    pub fn active_command(&self) -> &'static CommandSpec<'static> {
        self.command
    }

    pub fn command_path(&self) -> &[&'static str] {
        &self.command_path
    }

    pub fn flag(&self, name: &str) -> bool {
        self.matched()
            .try_get_one::<u8>(name)
            .ok()
            .flatten()
            .copied()
            .unwrap_or(0) > 0
    }

    pub fn opt_present(&self, name: &str) -> bool {
        self.matched().try_contains_id(name).unwrap_or(false)
            && self.matched().value_source(name) == Some(ValueSource::CommandLine)
    }

    fn borrowed(&self, name: &str, value: &str, cursor: &mut usize) -> Option<&'a str> {
        for (index, token) in self.words.iter().enumerate().skip(*cursor) {
            if *token == value {
                *cursor = index + 1;
                return Some(*token);
            }
            if let Some(start) = token.rfind(value) {
                if token.starts_with('-') || token.contains(',') {
                    *cursor = index + usize::from(!token.contains(','));
                    if self.command.opts.iter().any(|opt| {
                        opt.long == name && opt.short.is_some_and(|short| {
                            token.strip_prefix('-').and_then(|rest| rest.strip_prefix(short))
                                .is_some_and(|tail| tail.starts_with('='))
                        })
                    }) {
                        return Some(&token[2..]);
                    }
                    return Some(&token[start..start + value.len()]);
                }
            }
        }
        None
    }

    pub fn opt(&self, name: &str) -> Option<&'a str> {
        let matches = self.matched();
        let values = matches.try_get_many::<std::string::String>(name).ok().flatten()?;
        let mut cursor = 0;
        values.filter_map(|value| self.borrowed(name, value, &mut cursor)).last()
            .or_else(|| self.missing_value(name))
            .or_else(|| self.command.opts.iter().find(|opt| opt.long == name).and_then(|opt| opt.default))
    }

    fn missing_value(&self, name: &str) -> Option<&'static str> {
        let option = self.command.opts.iter().find(|opt| opt.long == name)?;
        let missing = option.default_missing_value?;
        self.words.iter().any(|word| *word == std::format!("--{name}")).then_some(missing)
    }

    pub fn opt_all(&self, name: &str) -> std::vec::Vec<&'a str> {
        let mut out = std::vec::Vec::new();
        if let Ok(Some(values)) = self.matched().try_get_many::<std::string::String>(name) {
            let mut cursor = 0;
            for value in values {
                if let Some(value) = self.borrowed(name, value, &mut cursor) {
                    out.push(value);
                }
            }
        }
        if out.is_empty() {
            if let Some(default) = self.missing_value(name)
                .or_else(|| self.command.opts.iter().find(|opt| opt.long == name).and_then(|opt| opt.default))
            {
                out.push(default);
            }
        }
        out
    }

    pub fn opt_span(&self, name: &str) -> Option<(usize, usize)> {
        if !self.opt_present(name) {
            return None;
        }
        let option = std::format!("--{name}");
        let attached = std::format!("--{name}=");
        let start = self.words.iter().rposition(|word| *word == option || word.starts_with(&attached))?;
        if self.words[start].starts_with(&attached) {
            return Some((start, start + 1));
        }
        let end = self.words[start + 1..].iter().position(|word| word.starts_with('-'))
            .map_or(self.words.len(), |offset| start + 1 + offset);
        Some((start + 1, end))
    }

    pub fn positional(&self, index: usize) -> Option<&'a str> {
        self.positionals.get(index).copied()
    }

    pub fn positionals(&self) -> &[&'a str] {
        &self.positionals
    }

    pub fn pre_passthrough_positionals(&self) -> &[&'a str] {
        &self.positionals[..self.passthrough_start]
    }

    pub fn passthrough(&self) -> &[&'a str] {
        &self.positionals[self.passthrough_start..]
    }

}

pub fn parse<'a>(words: &[&'a str]) -> Result<Parsed<'a>, clap::Error> {
    let matches = command().try_get_matches_from(std::iter::once("blaze").chain(words.iter().copied()))?;
    let mut active = &BLAZE_APP;
    let mut leaf = &matches;
    let mut command_path = std::vec!["blaze"];
    while let Some((name, child)) = leaf.subcommand() {
        if let Some(sub) = active.subcommands.iter().find(|sub| sub.name == name) {
            active = sub.spec;
            command_path.push(sub.name);
        }
        leaf = child;
    }
    if !active.accepts_passthrough && words.contains(&"--") {
        return Err(clap::Error::raw(
            clap::error::ErrorKind::UnknownArgument,
            std::format!("`blaze {}` does not accept `--`", active.name),
        ));
    }
    let mut positionals = std::vec::Vec::new();
    let mut cursor = usize::from(matches.subcommand().is_some());
    for pos in active.positionals {
        if let Ok(Some(values)) = leaf.try_get_many::<std::string::String>(pos.name) {
            for value in values {
                while let Some(token) = words.get(cursor) {
                    cursor += 1;
                    if *token == "--" {
                        break;
                    }
                    if *token == value {
                        positionals.push(*token);
                        break;
                    }
                }
            }
        }
    }
    let passthrough_start = positionals.len();
    if let Some(separator) = words.iter().position(|word| *word == "--") {
        positionals.extend_from_slice(&words[separator + 1..]);
    }
    Ok(Parsed { matches, words: words.to_vec(), command: active, command_path, positionals, passthrough_start })
}

#[cfg(test)]
mod tests {
    use super::{command, help, parse};

    #[test]
    fn main_commands_accept_expected_options() {
        assert!(help(Some("run")).contains("Usage: blaze run"));
        for words in [
            &["blaze", "check", "-p", "foo", "--stats"][..],
            &["blaze", "build", "--package=foo", "--package", "bar", "--target", "x86_64-unknown-linux-gnu"][..],
            &["blaze", "run", "-p", "foo", "--", "--user-flag"][..],
            &["blaze", "test", "--", "--nocapture"][..],
        ] {
            let parsed = command().try_get_matches_from(words).unwrap_or_else(|error| panic!("{words:?}: {error}"));
            assert!(parsed.subcommand().is_some());
        }
    }

    #[test]
    fn borrowed_values_and_guest_separator() {
            let words = ["check", "-p", "foo", "--package=bar", "--target=x86_64-unknown-linux-gnu", "--stats"];
            let parsed = parse(&words).unwrap();
            assert!(parsed.flag("stats"));
            let all = parsed.opt_all("package");
            assert_eq!(all, ["foo", "bar"]);
            assert_eq!(parsed.opt("target"), Some("x86_64-unknown-linux-gnu"));
            let words = ["build", "--package=package"];
            let parsed = parse(&words).unwrap();
            let package = parsed.opt("package").unwrap();
            assert_eq!(package, "package");
            assert_eq!(package.as_ptr(), words[1].as_bytes()[10..].as_ptr());

            let words = ["run", "-p=foo", "--", "--user-flag", "value"];
            let parsed = parse(&words).unwrap();
            assert_eq!(parsed.opt("package"), Some("=foo"));
            assert_eq!(parsed.passthrough(), &["--user-flag", "value"]);
    }

    #[test]
    fn fix_span_and_repeated_targets() {
            let words = ["check", "--fix", "lint::a", "lint::b", "--stats"];
            let parsed = parse(&words).unwrap();
            assert_eq!(parsed.opt_span("fix"), Some((2, 4)));
            let words = ["check", "--fix=lint::a"];
            let parsed = parse(&words).unwrap();
            assert_eq!(parsed.opt_span("fix"), Some((1, 2)));
            let words = ["build", "--target=x86_64-unknown-linux-gnu,aarch64-unknown-linux-gnu"];
            let parsed = parse(&words).unwrap();
            let all = parsed.opt_all("target");
            assert_eq!(all, ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]);
            let words = ["build", "--bundle", "-p", "foo"];
            let parsed = parse(&words).unwrap();
            assert_eq!(parsed.opt("bundle"), Some("hot"));
            let words = ["run", "hello-crate"];
            let parsed = parse(&words).unwrap();
            assert_eq!(parsed.pre_passthrough_positionals(), &["hello-crate"]);
            let words = ["check", "-vv", "--stats", "--stats"];
            let parsed = parse(&words).unwrap();
            assert!(parsed.flag("verbose") && parsed.flag("stats"));
    }

    #[test]
    fn retired_product_commands_are_not_parsed() {
        for name in [
            "env", "home", "os", "self", "update", "ci", "rpc", "patch", "store",
            "completions", "man", "why",
        ] {
            assert!(parse(&[name]).is_err(), "{name} must not be a registered product command");
        }
        for name in ["check", "build", "run", "test", "clean", "gc", "doctor", "toolchain", "warm-toolchain", "explain"] {
            assert!(parse(&[name]).is_ok(), "{name} remains a product command");
        }
    }

    #[test]
    fn check_rejects_removed_verification_flags() {
        assert!(parse(&["prove"]).is_err());
        assert!(parse(&["check", "--verify"]).is_err());
        assert!(parse(&["check", "--no-verify"]).is_err());
        assert!(parse(&["check", "--"]).is_err());
    }
}
