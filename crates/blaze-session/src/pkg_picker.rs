//! Interactive TTY picker & non-TTY loud refusal for `blaze run ~<query>`, using the shared
//! `$HOME/.blaze/pkg-index.bzix` zero-copy `BZIX01` loader in `blaze_tool_rt`
//! used by `blaze run ~<query>`.
//!
//! - Paths starting with `~/` or `~\` (or bare `~`) are OS home-directory paths and are NEVER
//!   treated as tilde package queries.
//! - On a non-TTY, `blaze run ~<query>` NEVER
//!   guesses silently (Rule 3): it returns a clear error listing copy-paste-ready explicit
//!   `blaze run github:<owner>/<repo>` commands.
//! - On an interactive TTY, it renders a numbered menu with star counts and summaries, prompts
//!   `[1-N / Enter=1 / q]`, prints `→ blaze run <target>`, and hands the chosen explicit target
//!   (allocated in the command's frame) to `blaze run`.

use core::fmt::Write as _;

use blaze_fetch::pkg_index::{PkgMatch, search_with_overlay, write_completion_description, write_stars};
use blaze_own::Alloc;
use blaze_own::Erased;
use blaze_own::Heap;
use blaze_own::String as OwnString;
use blaze_mem::Frame;
use std::io::Write as _;

use crate::CliError;

pub(crate) use blaze_tool_rt::pkg_index::parse_tilde_query;
use blaze_tool_rt::pkg_index::{load_home_pkg_index_bytes, open_home_pkg_index};

/// Maximum ranked matches shown in the interactive picker and non-TTY refusal message.
const MAX_PICKER_MATCHES: usize = 8;

/// Maximum bytes read from stdin for one interactive picker selection line (Rule 18).
const MAX_PROMPT_INPUT_BYTES: usize = 128;

fn picker_err(msg: core::fmt::Arguments<'_>, heap: &'static Heap) -> CliError {
    CliError::PackagePicker(blaze_own::text::format(heap.alloc(), msg))
}

/// Production entry point called by `engine_start::command` for `blaze run`.
///
/// Returns `Ok(None)` immediately when `raw_dir` is not a `~<query>` package query (including
/// `~/path` home-directory paths). Otherwise resolves via TTY picker or refuses loudly on
/// non-TTY with copy-paste-ready explicit commands.
pub(crate) fn resolve_tilde_query<'f>(
    raw_dir: &str,
    is_tty: bool,
    err: &mut dyn std::io::Write,
    frame: &'f Frame,
    heap: &'static Heap,
) -> Result<Option<&'f str>, CliError> {
    if parse_tilde_query(raw_dir).is_none() {
        return Ok(None);
    }
    let overlay_bytes = load_home_pkg_index_bytes();
    resolve_tilde_query_with(
        overlay_bytes.as_deref(),
        err,
        is_tty,
        raw_dir,
        frame,
        heap,
        |alloc| read_stdin_selection_in(alloc, heap),
    )
}

/// Sans-IO-friendly core of [`resolve_tilde_query`] with injectable TTY flag and line reader.
pub(crate) fn resolve_tilde_query_with<'f, FRead>(
    overlay_bytes: Option<&[u8]>,
    err: &mut dyn std::io::Write,
    is_tty: bool,
    raw_dir: &str,
    frame: &'f Frame,
    heap: &'static Heap,
    read_line: FRead,
) -> Result<Option<&'f str>, CliError>
where
    FRead: FnOnce(Alloc<'_>) -> Result<Option<OwnString<Alloc<'_>>>, CliError>,
{
    let Some(query) = parse_tilde_query(raw_dir) else {
        return Ok(None);
    };

    let overlay = overlay_bytes.and_then(open_home_pkg_index);

    let mut matches = [PkgMatch::EMPTY; MAX_PICKER_MATCHES];
    let count = search_with_overlay(overlay, query, &mut matches);

    if count == 0 {
        return Err(picker_err(
            format_args!(
                "no package matches `~{query}` in the Blaze package index.\n\
                 Pass an explicit reproducible target instead, e.g.:\n  \
                 blaze run github:<owner>/<repo>"
            ),
            heap,
        ));
    }

    let found = matches.get(..count).unwrap_or(&[]);
    let format_error = |why: core::fmt::Error| picker_err(format_args!("formatting package choices: {why}"), heap);

    // Non-TTY: NEVER guess silently (Rule 3). Print copy-paste-ready explicit commands.
    if !is_tty {
        let mut msg = OwnString::new_in(heap.alloc());
        writeln!(
            msg,
            "`blaze run ~{query}` requires an interactive TTY (Blaze never guesses a remote package silently in non-TTY)."
        ).map_err(format_error)?;
        msg.push_str("Run one of these explicit targets directly:\n");
        for m in found {
            write!(msg, "  blaze run {}  # ", m.entry.target).map_err(format_error)?;
            write_completion_description(m.entry, &mut msg).map_err(format_error)?;
            msg.push('\n');
        }
        return Err(CliError::PackagePicker(msg));
    }

    // Interactive TTY menu rendered to stderr (stdout remains reserved for the child program).
    let erased = Erased::new(frame);
    let alloc = erased.handle();

    writeln!(err, "Select a package for `~{query}`:").map_err(CliError::Out)?;
    for (idx, m) in found.iter().enumerate() {
        let mut stars_buf = OwnString::new_in(alloc);
        write_stars(m.entry.stars, &mut stars_buf).map_err(format_error)?;
        let (_, repo) = m.entry.owner_repo();
        let show_alias = !m.entry.alias.is_empty() && !m.entry.alias.eq_ignore_ascii_case(repo);
        if show_alias {
            writeln!(
                err,
                    "  {}) {}  {}  {} ({})",
                    idx + 1,
                    m.entry.target,
                    stars_buf.as_str(),
                    m.entry.summary,
                    m.entry.alias
            ).map_err(CliError::Out)?;
        } else {
            writeln!(
                err,
                    "  {}) {}  {}  {}",
                    idx + 1,
                    m.entry.target,
                    stars_buf.as_str(),
                    m.entry.summary
            ).map_err(CliError::Out)?;
        }
    }

    let prompt = blaze_own::text::format(frame, core::format_args!("Choose [1-{count} / Enter=1 / q]: "));
    err.write_all(prompt.as_bytes()).map_err(CliError::Out)?;

    let raw_choice = read_line(alloc)?;
    let Some(line) = raw_choice else {
        return Err(picker_err(
            format_args!("cancelled package selection for `~{query}`"),
            heap,
        ));
    };

    let trimmed = line.as_str().trim();
    if trimmed.eq_ignore_ascii_case("q") || trimmed.eq_ignore_ascii_case("quit") {
        return Err(picker_err(
            format_args!("cancelled package selection for `~{query}`"),
            heap,
        ));
    }

    let chosen_idx = if trimmed.is_empty() {
        0usize
    } else {
        match trimmed.parse::<usize>() {
            Ok(n) if (1..=count).contains(&n) => n - 1,
            Ok(_) | Err(_) => {
                return Err(picker_err(
                    format_args!(
                        "invalid selection `{trimmed}` for `~{query}` (expected 1-{count}, Enter for 1, or q)"
                    ),
                    heap,
                ));
            }
        }
    };

    let Some(chosen) = found.get(chosen_idx) else {
        return Err(picker_err(
            format_args!("selection out of bounds for `~{query}`"),
            heap,
        ));
    };

    let target = chosen.entry.target;
    writeln!(err, "→ blaze run {target}").map_err(CliError::Out)?;
    Ok(Some(crate::work::held_str(target, frame.arena())))
}

/// Thin OS-edge stdin reader for interactive TTY selection (bounded to [`MAX_PROMPT_INPUT_BYTES`]).
fn read_stdin_selection_in<'a>(
    alloc: Alloc<'a>,
    heap: &'static Heap,
) -> Result<Option<OwnString<Alloc<'a>>>, CliError> {
    use std::io::BufRead as _;

    let stdin = std::io::stdin();
    let mut locked = stdin.lock();
    let mut buf = [0u8; MAX_PROMPT_INPUT_BYTES];
    let mut total = 0usize;
    loop {
        let available = locked
            .fill_buf()
            .map_err(|err| picker_err(format_args!("failed reading selection from stdin: {err}"), heap))?;
        if available.is_empty() {
            if total == 0 {
                return Ok(None);
            }
            break;
        }
        let mut consumed = 0usize;
        let mut saw_newline = false;
        for &b in available {
            consumed += 1;
            if b == b'\n' {
                saw_newline = true;
                break;
            }
            let slot = buf.get_mut(total).ok_or_else(|| {
                picker_err(format_args!("selection exceeds {MAX_PROMPT_INPUT_BYTES} bytes"), heap)
            })?;
            *slot = b;
            total += 1;
        }
        locked.consume(consumed);
        if saw_newline {
            break;
        }
    }
    let bytes = buf.get(..total).ok_or_else(|| picker_err(format_args!("selection exceeds the input buffer"), heap))?;
    let text = core::str::from_utf8(bytes)
        .map_err(|why| picker_err(format_args!("selection on stdin is not valid UTF-8: {why}"), heap))?;
    Ok(Some(OwnString::from_str_in(text, alloc)))
}

#[cfg(test)]
mod tests {
    use blaze_fetch::pkg_index::{PkgEntry, encode_pkg_index_in};
    use blaze_own::String as OwnString;

    use super::{parse_tilde_query, resolve_tilde_query_with};
    use crate::CliError;

    #[test]
    fn tilde_home_paths_are_never_treated_as_package_queries() {
        assert_eq!(parse_tilde_query("~/foo"), None);
        assert_eq!(parse_tilde_query("~/projects/my-crate"), None);
        assert_eq!(parse_tilde_query("~"), None);
        assert_eq!(parse_tilde_query("~\\windows\\path"), None);
        assert_eq!(parse_tilde_query("./local"), None);
        assert_eq!(parse_tilde_query("github:BurntSushi/ripgrep"), None);

        assert_eq!(parse_tilde_query("~rg"), Some("rg"));
        assert_eq!(parse_tilde_query("~ripgrep"), Some("ripgrep"));
        assert_eq!(parse_tilde_query("~fd"), Some("fd"));

        let heap = blaze_own::testing::heap();
        let frame = blaze_mem::Frame::new(blaze_mem::Tag::Other).expect("frame");
        let mut err = std::vec::Vec::new();

        let res = match resolve_tilde_query_with(
            None,
            &mut err,
            false,
            "~/foo",
            &frame,
            heap,
            |_| panic!("stdin reader must not be called for ~/foo"),
        ) {
            Ok(v) => v,
            Err(e) => panic!("home path passes through: {e}"),
        };
        assert_eq!(res, None);
    }

    #[test]
    fn non_tty_refuses_loudly_with_copy_paste_commands() {
        let heap = blaze_own::testing::heap();
        let frame = blaze_mem::Frame::new(blaze_mem::Tag::Other).expect("frame");
        let mut err = std::vec::Vec::new();

        let msg = match resolve_tilde_query_with(
            None,
            &mut err,
            false,
            "~rg",
            &frame,
            heap,
            |_| panic!("non-TTY must never read stdin"),
        ) {
            Err(CliError::PackagePicker(s)) => format!("{}", s.as_str()),
            Err(other) => panic!("expected picker refusal error, got {other}"),
            Ok(v) => panic!("non-TTY must refuse ~rg loudly, got Ok({v:?})"),
        };

        assert!(msg.contains("interactive TTY"), "missing TTY guidance: {msg}");
        assert!(
            msg.contains("blaze run github:BurntSushi/ripgrep"),
            "missing copy-paste command: {msg}"
        );
        assert!(msg.contains("52k★ fast regex search (rg)"), "missing metadata: {msg}");
    }

    #[test]
    fn tty_picker_selects_enter_explicit_number_and_handles_quit() {
        let heap = blaze_own::testing::heap();

        // 1. Pressing Enter selects #1 (`github:BurntSushi/ripgrep`).
        let frame = blaze_mem::Frame::new(blaze_mem::Tag::Other).expect("frame");
        let mut err = std::vec::Vec::new();

        let picked = match resolve_tilde_query_with(
            None,
            &mut err,
            true,
            "~ripg",
            &frame,
            heap,
            |alloc| Ok(Some(OwnString::from_str_in("", alloc))),
        ) {
            Ok(v) => v,
            Err(e) => panic!("TTY enter selection failed: {e}"),
        };
        assert_eq!(picked, Some("github:BurntSushi/ripgrep"));
        let tty_out = std::string::String::from_utf8(err).expect("utf8");
        assert!(
            tty_out.contains("1) github:BurntSushi/ripgrep  52k★  fast regex search (rg)"),
            "missing numbered menu row: {tty_out}"
        );
        assert!(tty_out.contains("Choose [1-"), "missing prompt: {tty_out}");
        assert!(
            tty_out.contains("→ blaze run github:BurntSushi/ripgrep"),
            "missing chosen command echo: {tty_out}"
        );

        // 2. Selecting explicit index "2" for `~sharkdp/` picks #2 (`github:sharkdp/fd`).
        let mut err2 = std::vec::Vec::new();
        let picked2 = match resolve_tilde_query_with(
            None,
            &mut err2,
            true,
            "~sharkdp/",
            &frame,
            heap,
            |alloc| Ok(Some(OwnString::from_str_in("2", alloc))),
        ) {
            Ok(v) => v,
            Err(e) => panic!("TTY #2 selection failed: {e}"),
        };
        assert_eq!(picked2, Some("github:sharkdp/fd"));

        // 3. Typing "q" cancels cleanly.
        let mut err3 = std::vec::Vec::new();
        let cancelled_msg = match resolve_tilde_query_with(
            None,
            &mut err3,
            true,
            "~rg",
            &frame,
            heap,
            |alloc| Ok(Some(OwnString::from_str_in("q", alloc))),
        ) {
            Err(CliError::PackagePicker(s)) => format!("{}", s.as_str()),
            Err(other) => panic!("expected cancelled error, got {other}"),
            Ok(v) => panic!("q must cancel, got Ok({v:?})"),
        };
        assert!(cancelled_msg.contains("cancelled"), "unexpected cancel message: {cancelled_msg}");
    }

    #[test]
    fn home_bzix01_overlay_is_loaded_and_served_by_picker() {
        let heap = blaze_own::testing::heap();
        let frame = blaze_mem::Frame::new(blaze_mem::Tag::Other).expect("frame");
        let mut err = std::vec::Vec::new();

        let encoded = encode_pkg_index_in(
            &[PkgEntry::new("customtool", "github:acme/customtool", 9_100, "live cdn cli")],
            heap.alloc(),
        )
        .expect("encode BZIX01");
        let picked = match resolve_tilde_query_with(
            Some(encoded.as_slice()),
            &mut err,
            true,
            "~customtool",
            &frame,
            heap,
            |alloc| Ok(Some(OwnString::from_str_in("1", alloc))),
        ) {
            Ok(v) => v,
            Err(e) => panic!("overlay picker match failed: {e}"),
        };
        assert_eq!(picked, Some("github:acme/customtool"));
    }

    #[test]
    fn engine_run_options_refuses_tilde_query_in_non_tty() {
        use std::io::IsTerminal as _;

        if std::io::stderr().is_terminal() {
            return;
        }
        let heap = blaze_own::testing::heap();
        let opts = crate::RunOpts {
            check: crate::CheckOpts { checkout: Some("~rg"), ..crate::CheckOpts::default() },
            ..crate::RunOpts::default()
        };
        let mut out = std::vec::Vec::new();
        let mut err = std::vec::Vec::new();
        let mut phases = crate::phases::Phases::new();
        match crate::engine_start::run_options(&opts, &mut out, &mut err, &mut phases, heap) {
            Err(CliError::PackagePicker(message)) => {
                assert!(message.as_str().contains("blaze run github:BurntSushi/ripgrep"));
            }
            Err(other) => panic!("expected picker refusal from run entry, got {other:?}"),
            Ok(_) => panic!("expected picker refusal from run entry"),
        }
    }
}
