//! `blaze completions` and `blaze man`: clap-generated shell scripts and manual pages.

#![feature(register_tool)]
#![register_tool(blaze)]
#![forbid(unsafe_code)]


use blaze_cli_spec::blaze_app::BLAZE_APP;
use blaze_own::cap::String as Text;
use blaze_own::{Alloc, Erased, Heap};
use blaze_tool_rt::cli_util::{env_var, format_usage_text};
use blaze_tool_rt::guarded::format_scratch;
use blaze_tool_rt::sibling::SiblingTool;
use blaze_tool_rt::checkout;
use bstd::Cx;
use bstd::args::Args;
use bstd::entry::Status;
use bstd::env::Env;
use bstd::fs::{Content, Dir, Fs, ReadWrite, Unsynced};
use bstd::mem::Frame;
use bstd::out::Out;
use bstd::path::Path;

#[global_allocator]
static HEAP: blaze_mem::counted::Counted = blaze_mem::counted::Counted;

type CliError = blaze_tool_rt::entry::CliError<Text>;

const MAX_PATH_BYTES: usize = 4096;
const MAX_PATH_DEPTH: usize = 128;

#[derive(Clone, Copy)]
enum Ignore {
    OptionalZshSiteDir,
}

impl bstd::error::Why for Ignore {
    fn id(self) -> &'static str {
        match self {
            Ignore::OptionalZshSiteDir => {
                "optional-zsh-site-dir: Homebrew/system zsh site-functions directory is absent or not writable; XDG zsh completion was still installed"
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shell {
    Fish,
    Nushell,
    Bash,
    Zsh,
}

impl Shell {
    fn as_str(self) -> &'static str {
        match self {
            Self::Fish => "fish",
            Self::Nushell => "nushell",
            Self::Bash => "bash",
            Self::Zsh => "zsh",
        }
    }
}

impl core::str::FromStr for Shell {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "fish" => Ok(Self::Fish),
            "nushell" | "nu" => Ok(Self::Nushell),
            "bash" => Ok(Self::Bash),
            "zsh" => Ok(Self::Zsh),
            _ => Err("unknown shell (expected fish, nushell, bash, or zsh)"),
        }
    }
}

fn shell_err(msg: core::fmt::Arguments<'_>, heap: &'static Heap) -> CliError {
    CliError::Tool(format_scratch(heap.alloc(), msg))
}

fn non_empty_env<'e>(env: Option<&'e Env>, name: &str) -> Result<Option<&'e str>, CliError> {
    Ok(env_var(env, name)?.filter(|v| !v.is_empty()))
}

fn require_home<'e>(env: Option<&'e Env>, what: &str, heap: &'static Heap) -> Result<&'e str, CliError> {
    let home = non_empty_env(env, "HOME")?.ok_or_else(|| {
        shell_err(format_args!("{what}: HOME environment variable is not set"), heap)
    })?;
    install_base(home)
}

// Confined walks can materialize every prefix of a path.
fn bounded_path(raw: &str) -> bool {
    raw.len() <= MAX_PATH_BYTES
        && !raw.chars().any(char::is_control)
        && raw.split('/').count() <= MAX_PATH_DEPTH
}

// Validate before appending suffixes. In particular "/" must never become an
// empty prefix, which would put user completions in a system directory.
fn install_base(raw: &str) -> Result<&str, CliError> {
    if !bounded_path(raw) {
        return Err(CliError::Usage("installation path too long, too deep or contains a control character"));
    }
    let base = raw.trim_end_matches('/');
    let Some(relative) = base.strip_prefix('/') else {
        return Err(CliError::Usage("HOME and XDG install paths must be absolute and below root"));
    };
    checkout::checked_path(relative)?;
    Ok(base)
}

fn xdg_home<'a>(
    env: Option<&Env>,
    home: &str,
    name: &str,
    suffix: &str,
    alloc: Alloc<'a>,
) -> Result<Text, CliError> {
    if let Some(dir) = non_empty_env(env, name)? {
        return Ok(format_scratch(alloc, format_args!("{}", install_base(dir)?)));
    }
    Ok(format_scratch(alloc, format_args!("{}{suffix}", home.trim_end_matches('/'))))
}

/// Anchor the confined walk at / so a link in HOME itself cannot redirect installation.
fn open_abs_dir(
    cx: &Cx,
    fs: &Fs,
    abs_dir: &str,
    heap: &'static Heap,
) -> Result<Dir<ReadWrite>, CliError> {
    let rel = install_base(abs_dir)?.trim_start_matches('/');
    let path = Path::new(rel)?;
    let dir = fs.home(cx, "/", &path).map_err(|err| {
        shell_err(format_args!("cannot open directory `{abs_dir}`: {err}"), heap)
    })?;
    // Check the directory itself, independent of which man pages exist.
    drop(dir.world().need_fs()?.root().entries_confined(cx, &path)?);
    Ok(dir)
}

/// Opens an absolute OR checkout-relative output directory via `bstd::fs::Fs`.
fn open_target_dir(
    cx: &Cx,
    fs: &Fs,
    raw_dir: &str,
    frame: &Frame,
    heap: &'static Heap,
) -> Result<Dir<ReadWrite>, CliError> {
    if raw_dir.starts_with('/') {
        return open_abs_dir(cx, fs, raw_dir, heap);
    }
    if !bounded_path(raw_dir) {
        return Err(CliError::Usage("invalid or oversized man output path"));
    }
    match checkout::checkout(Some(raw_dir), frame)? {
        checkout::Checkout::Here => Ok(fs.root()),
        checkout::Checkout::Under(rel) => {
            // Reject an existing symlink in any checkout-relative component.
            drop(fs.root().entries_confined(cx, &rel)?);
            Ok(fs.open_dir(cx, &rel)?)
        }
    }
}

/// Atomically publishes `bytes` to `abs_dir/filename` via `bstd::fs::Dir::publish_unsynced`.
fn publish_in_abs_dir(
    cx: &Cx,
    fs: &Fs,
    abs_dir: &str,
    filename: &str,
    bytes: &[u8],
    heap: &'static Heap,
) -> Result<(), CliError> {
    let dir = open_abs_dir(cx, fs, abs_dir, heap)?;
    let leaf = Path::new(filename)?;
    dir.publish_unsynced(cx, &leaf, Content::bytes(bytes), Unsynced::No)
        .map_err(|err| {
            shell_err(format_args!("cannot write `{abs_dir}/{filename}`: {err}"), heap)
        })?;
    Ok(())
}

// The renderers quote prose, but emit these tokens directly into shell case
// patterns, function definitions, compgen word lists and man page filenames.
fn validate_tokens(cmd: &blaze_cli_spec::blaze_app::CommandSpec<'_>) -> Result<(), CliError> {
    fn token(s: &str) -> Result<(), CliError> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')) {
            return Err(CliError::Text { what: "invalid shell token in Blaze CLI specification" });
        }
        Ok(())
    }
    token(cmd.name)?;
    for (long, short) in cmd.flags.iter().map(|f| (f.long, f.short))
        .chain(cmd.opts.iter().map(|o| (o.long, o.short)))
    {
        token(long)?;
        if short.is_some_and(|ch| !ch.is_ascii_alphanumeric()) {
            return Err(CliError::Text { what: "invalid short flag in Blaze CLI specification" });
        }
    }
    for values in cmd.opts.iter().map(|o| o.possible_values)
        .chain(cmd.positionals.iter().map(|p| p.possible_values))
    {
        for value in values {
            token(value.name)?;
        }
    }
    for sub in cmd.subcommands {
        token(sub.name)?;
        for alias in sub.aliases {
            token(alias)?;
        }
        validate_tokens(sub.spec)?;
    }
    Ok(())
}

fn render_blaze_completions_in<'a>(
    shell: Shell,
    _alloc: Alloc<'a>,
) -> Result<Text, CliError> {
    let mut command = blaze_cli_spec::clap_app::command();
    let mut bytes = std::vec::Vec::new();
    match shell {
        Shell::Fish => clap_complete::generate(clap_complete::Shell::Fish, &mut command, "blaze", &mut bytes),
        Shell::Nushell => clap_complete::generate(clap_complete_nushell::Nushell, &mut command, "blaze", &mut bytes),
        Shell::Bash => clap_complete::generate(clap_complete::Shell::Bash, &mut command, "blaze", &mut bytes),
        Shell::Zsh => clap_complete::generate(clap_complete::Shell::Zsh, &mut command, "blaze", &mut bytes),
    }
    let script = std::str::from_utf8(&bytes)
        .map_err(|error| CliError::context("completion script is not UTF-8", error))?;
    Ok(Text::from(script))
}

fn render_man_page(command: clap::Command, path: &str) -> Result<Text, CliError> {
    let title = path.replace(' ', "-").to_ascii_uppercase();
    let mut bytes = std::vec::Vec::new();
    clap_mangen::Man::new(command.bin_name(path.to_owned())).title(title).section("1").render(&mut bytes)
        .map_err(|error| CliError::context("cannot render man page", error))?;
    std::string::String::from_utf8(bytes)
        .map_err(|error| CliError::context("man page is not UTF-8", error))
}

fn collect_man_pages(
    command: &clap::Command,
    path: &str,
    pages: &mut std::vec::Vec<(std::string::String, Text)>,
) -> Result<(), CliError> {
    pages.push((std::format!("{}.1", path.replace(' ', "-")), render_man_page(command.clone(), path)?));
    for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
        collect_man_pages(sub, &std::format!("{path} {}", sub.get_name()), pages)?;
    }
    Ok(())
}

fn parse_shell_args<'a, 'f>(
    _cx: &Cx,
    args: &'a Args,
    _out: &Out,
    alloc: Alloc<'f>,
) -> Result<Option<blaze_cli_spec::clap_app::Parsed<'a>>, CliError> {
    blaze_tool_rt::entry::parse(args, alloc).map(Some)
}

/// `blaze completions [fish|nushell|bash|zsh] [--install]`
fn completions(
    cx: &Cx,
    args: &Args,
    fs: &Fs,
    env: Option<&Env>,
    out: &Out,
    heap: &'static Heap,
) -> Result<Status, CliError> {
    let frame = cx.frame();
    let erased = Erased::new(frame);
    let Some(parsed) = parse_shell_args(cx, args, out, erased.handle())? else { return Ok(Status::OK) };

    let install = parsed.flag("install");
    let shell_arg = parsed.positional(0);
    validate_tokens(&BLAZE_APP)?;

    if !install {
        let Some(raw_shell) = shell_arg else {
            return Err(CliError::Usage(
                "`blaze completions` requires `<fish|nushell|bash|zsh>` or `--install`",
            ));
        };
        let shell = raw_shell
            .parse::<Shell>()
            .map_err(|err| CliError::UsageText(format_usage_text(&err)))?;
        let script = render_blaze_completions_in(shell, erased.handle())?;
        out.write_all(cx, script.as_bytes())?;
        return Ok(Status::OK);
    }

    let home = require_home(env, "`blaze completions --install`", heap)?;
    let xdg_config = xdg_home(env, home, "XDG_CONFIG_HOME", "/.config", erased.handle())?;
    let xdg_data = xdg_home(env, home, "XDG_DATA_HOME", "/.local/share", erased.handle())?;

    let all_shells = [Shell::Fish, Shell::Nushell, Shell::Bash, Shell::Zsh];
    let selected_single: [Shell; 1];
    let shells: &[Shell] = match shell_arg {
        Some(raw) => {
            let s = raw.parse::<Shell>().map_err(|err| CliError::UsageText(format_usage_text(&err)))?;
            selected_single = [s];
            &selected_single
        }
        None => &all_shells,
    };

    for &shell in shells {
        let script = render_blaze_completions_in(shell, erased.handle())?;
        let (base, suffix, filename) = match shell {
            Shell::Fish => (&xdg_config, "/fish/completions", "blaze.fish"),
            Shell::Nushell => (&xdg_config, "/nushell/autoload", "blaze.nu"),
            Shell::Bash => (&xdg_data, "/bash-completion/completions", "blaze"),
            Shell::Zsh => (&xdg_data, "/zsh/site-functions", "_blaze"),
        };
        let dir_abs = format_scratch(erased.handle(), format_args!("{}{suffix}", base.as_str()));
        publish_in_abs_dir(
            cx,
            fs,
            dir_abs.as_str(),
            filename,
            script.as_bytes(),
            heap,
        )?;
        out.line(
            cx,
            format_args!("installed {} completion: {}/{filename}", shell.as_str(), dir_abs.as_str()),
        )?;

        // On real hosts (e.g. default macOS zsh), also mirror `_blaze` into existing writable
        // Homebrew / `/usr/local` site-functions directories so zsh autoloads it immediately.
        if shell == Shell::Zsh && !cx.is_simulated() {
            install_optional_zsh_site_functions(cx, fs, script.as_bytes(), out)?;
        }
    }

    Ok(Status::OK)
}

fn install_optional_zsh_site_functions(
    cx: &Cx,
    fs: &Fs,
    script_bytes: &[u8],
    out: &Out,
) -> Result<(), CliError> {
    let leaf = Path::new("_blaze")?;
    for site in ["opt/homebrew/share/zsh/site-functions", "usr/local/share/zsh/site-functions"] {
        let site_rel = Path::new(site)?;
        let site_dir = match fs.home(cx, "/", &site_rel) {
            Ok(d) => d,
            Err(err) => {
                bstd::error::ignored(err, Ignore::OptionalZshSiteDir);
                continue;
            }
        };
        let exists_as_dir = match site_dir.world().need_fs()?.root().entries_confined(cx, &site_rel) {
            Ok(Some(_)) => true,
            Ok(None) => false,
            Err(err) => {
                bstd::error::ignored(err, Ignore::OptionalZshSiteDir);
                false
            }
        };
        if !exists_as_dir {
            continue;
        }
        match site_dir.publish_unsynced(cx, &leaf, Content::bytes(script_bytes), Unsynced::No) {
            Ok(_) => {
                out.line(cx, format_args!("installed zsh completion: /{site}/_blaze"))?;
            }
            Err(err) => {
                bstd::error::ignored(err, Ignore::OptionalZshSiteDir);
            }
        }
    }
    Ok(())
}

/// `blaze man [command] [--out-dir <dir>] [--install]`
fn man(
    cx: &Cx,
    args: &Args,
    fs: &Fs,
    env: Option<&Env>,
    out: &Out,
    heap: &'static Heap,
) -> Result<Status, CliError> {
    let frame = cx.frame();
    let erased = Erased::new(frame);
    let Some(parsed) = parse_shell_args(cx, args, out, erased.handle())? else { return Ok(Status::OK) };

    let install = parsed.flag("install");
    let out_dir = parsed.opt("out-dir");
    let cmd_arg = parsed.positional(0);
    validate_tokens(&BLAZE_APP)?;

    if install && out_dir.is_some() {
        return Err(CliError::Usage(
            "`blaze man`: pass either `--install` or `--out-dir <dir>`, not both",
        ));
    }

    let app = blaze_cli_spec::clap_app::command();

    if install || out_dir.is_some() {
        if cmd_arg.is_some() {
            return Err(CliError::Usage(
                "`blaze man`: `--install` and `--out-dir` write all man pages; omit `[command]`",
            ));
        }
        let target_label = if install {
            let home = require_home(env, "`blaze man --install`", heap)?;
            let mut dir = xdg_home(env, home, "XDG_DATA_HOME", "/.local/share", erased.handle())?;
            {  dir.push_str("/man/man1"); }
            dir
        } else {
            format_scratch(erased.handle(), format_args!("{}", out_dir.unwrap_or(".")))
        };

        let dir = open_target_dir(cx, fs, target_label.as_str(), frame, heap)?;
        let mut pages = std::vec::Vec::new();
        collect_man_pages(&app, "blaze", &mut pages)?;
        for (filename, content) in &pages {
            let leaf = Path::new(filename)?;
            dir.publish_unsynced(cx, &leaf, Content::bytes(content.as_bytes()), Unsynced::No)
                .map_err(|err| {
                    shell_err(
                        format_args!(
                            "cannot write man page `{}/{}`: {err}",
                            target_label.as_str(),
                            filename
                        ),
                        heap,
                    )
                })?;
        }
        out.line(
            cx,
            format_args!(
                "installed {} man pages in {}",
                pages.len(),
                target_label.as_str()
            ),
        )?;
        return Ok(Status::OK);
    }

    let page = if let Some(name) = cmd_arg {
        let Some(sub) = app.get_subcommands().find(|sub| sub.get_name() == name) else {
            return Err(CliError::UsageText(format_usage_text(&format_args!(
                "`blaze man`: unknown command `{name}`"
            ))));
        };
        render_man_page(sub.clone(), &std::format!("blaze {}", sub.get_name()))?
    } else {
        render_man_page(app, "blaze")?
    };

    out.write_all(cx, page.as_bytes())?;
    Ok(Status::OK)
}

/// Process entry for `blaze man`.
pub fn man_main() -> bstd::entry::Exit {
    blaze_tool_rt::entry::main(SiblingTool::Man, |cx, args, io, heap| {
        man(cx, args, &io.need_fs()?, io.env().as_ref(), &io.need_out()?, heap)
    })
}

/// Process entry for `blaze completions`.
pub fn completions_main() -> bstd::entry::Exit {
    blaze_tool_rt::entry::main(SiblingTool::Completions, |cx, args, io, heap| {
        completions(cx, args, &io.need_fs()?, io.env().as_ref(), &io.need_out()?, heap)
    })
}

#[cfg(test)]
mod tests {
    use bstd::io::{Io, Limits, SimWorld};
    use bstd::mem::{Bytes, TASK_FRAME};
    use bstd::path::Path;
    use bstd::test::BUDGET;

    use super::{completions, man};

    fn sim_with(args: &[&str], envs: &[(&str, &str)]) -> Io {
        let mut world = SimWorld::new(42, Limits::USUAL);
        world.args = args.iter().map(|&s| s.into()).collect();
        for &(k, v) in envs {
            world.env.push((k.into(), v.into()));
        }
        Io::simulated(world)
    }

    fn check_stdout(io: &Io, check: impl FnOnce(&str)) {
        let Some(()) = io.script(|host| {
            let Ok(text) = core::str::from_utf8(&host.out) else { panic!("invalid stdout UTF-8") };
            check(text);
        }) else { panic!("expected a simulated host") };
    }

    #[test]
    fn reject_ambiguous_install_roots_and_shell_syntax_in_tokens() {
        for raw in ["", "/", "///", "relative", "/home/../etc", "/h/./x", "/h\n"] {
            assert!(super::install_base(raw).is_err(), "{raw:?}");
        }
        assert!(matches!(super::install_base("/h/"), Ok("/h")));
        let mut spec = super::BLAZE_APP;
        assert!(super::validate_tokens(&spec).is_ok());
        spec.name = "bad;command";
        assert!(super::validate_tokens(&spec).is_err());
    }

    #[test]
    fn completions_renders_and_installs_all_four_shells() -> Result<(), super::CliError> {
        let heap = blaze_own::testing::heap();

        // Direct stdout rendering for fish.
        let io = sim_with(&["blaze", "completions", "fish"], &[]);
        let Ok(cx) = io.cx(BUDGET, TASK_FRAME) else { panic!("create test context") };
        let status = completions(
            &cx,
            &io.need_args()?,
            &io.need_fs()?,
            io.env().as_ref(),
            &io.need_out()?,
            heap,
        )?;
        assert_eq!(status.0, 0);
        check_stdout(&io, |fish_out| {
            assert!(fish_out.contains("complete -c blaze"));
            assert!(fish_out.contains("run"));
            assert!(!fish_out.contains("__complete"));
        });

        // `--install` writes all 4 autoloaded shell completion files under HOME.
        let io = sim_with(&["blaze", "completions", "--install"], &[("HOME", "/h")]);
        let Ok(cx) = io.cx(BUDGET, TASK_FRAME) else { panic!("create test context") };
        let fs = io.need_fs()?;
        let status = completions(
            &cx,
            &io.need_args()?,
            &fs,
            io.env().as_ref(),
            &io.need_out()?,
            heap,
        )?;
        assert_eq!(status.0, 0);

        for rel in [
            "h/.config/fish/completions/blaze.fish",
            "h/.config/nushell/autoload/blaze.nu",
            "h/.local/share/bash-completion/completions/blaze",
            "h/.local/share/zsh/site-functions/_blaze",
        ] {
            let mut bytes = Bytes::new_in(cx.frame(), "check installed completion");
            fs.root()
                .read_all(&cx, &Path::new(rel)?, &mut bytes)?;
            assert!(!bytes.as_slice().is_empty(), "{rel} should be non-empty");
        }
        Ok(())
    }

    #[test]
    fn man_renders_single_page_and_installs_all_pages() -> Result<(), super::CliError> {
        let heap = blaze_own::testing::heap();

        // Single subcommand man page on stdout.
        let io = sim_with(&["blaze", "man", "build"], &[]);
        let Ok(cx) = io.cx(BUDGET, TASK_FRAME) else { panic!("create test context") };
        let status = man(
            &cx,
            &io.need_args()?,
            &io.need_fs()?,
            io.env().as_ref(),
            &io.need_out()?,
            heap,
        )?;
        assert_eq!(status.0, 0);
        check_stdout(&io, |page| {
            assert!(page.contains(".TH BLAZE-BUILD 1 "));
            assert!(page.contains("\\-\\-jit"));
        });

        // `--install` writes blaze.1 and subcommand pages into $HOME/.local/share/man/man1.
        let io = sim_with(&["blaze", "man", "--install"], &[("HOME", "/h")]);
        let Ok(cx) = io.cx(BUDGET, TASK_FRAME) else { panic!("create test context") };
        let fs = io.need_fs()?;
        let status = man(
            &cx,
            &io.need_args()?,
            &fs,
            io.env().as_ref(),
            &io.need_out()?,
            heap,
        )?;
        assert_eq!(status.0, 0);

        for rel in [
            "h/.local/share/man/man1/blaze.1",
            "h/.local/share/man/man1/blaze-build.1",
            "h/.local/share/man/man1/blaze-completions.1",
            "h/.local/share/man/man1/blaze-man.1",
        ] {
            let mut bytes = Bytes::new_in(cx.frame(), "check installed man page");
            fs.root()
                .read_all(&cx, &Path::new(rel)?, &mut bytes)?;
            assert!(
                core::str::from_utf8(bytes.as_slice()).is_ok_and(|text| text.contains(".TH ")),
                "{rel} should contain roff .TH header"
            );
        }
        Ok(())
    }

    #[test]
    fn completions_all_four_shells_include_core_commands() -> Result<(), super::CliError> {
        let heap = blaze_own::testing::heap();

        for shell_name in ["zsh", "bash", "fish", "nushell"] {
            let io = sim_with(&["blaze", "completions", shell_name], &[]);
            let Ok(cx) = io.cx(BUDGET, TASK_FRAME) else { panic!("create test context") };
            let status = completions(
                &cx,
                &io.need_args()?,
                &io.need_fs()?,
                io.env().as_ref(),
                &io.need_out()?,
                heap,
            )?;
            assert_eq!(status.0, 0);
            check_stdout(&io, |script| {
                assert!(
                    script.contains("run") && script.contains("check"),
                    "{shell_name} completion script must include run and check"
                );
                if shell_name == "nushell" {
                    assert!(script.contains("export extern \"blaze run\""));
                }
            });
        }
        Ok(())
    }

}
