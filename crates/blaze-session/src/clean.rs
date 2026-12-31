//! `blaze clean [dir] [--store]` (end-state.md D157: a user is never stuck on the store).
//!
//! With no flag it removes the checkout's own state, `<dir>/.blaze`, and the home's stores of
//! OTHER FORMS (D160: `<HOME>/.blaze/store/f<N>s<M>` of forms not this blaze's, and the
//! legacy layout's files directly in `store`: store/forms.rs), which this blaze never reads;
//! `--store` removes the home's whole store root, `<HOME>/.blaze/store`, every form in it.
//! `--all` is `--store` and every folder of layout.rs's `Scope::All` (the derived caches), and
//! says each folder of the home it keeps and why. Every folder it removes is a row of the one
//! layout table (layout.rs), found by that row's exact path ([`walk`]), and each is checked
//! before any is removed.
//! The cleanup after a command's answer removes a store of another form once it is unused for
//! forms.rs `EXPIRY_DAYS` ([`sweep_other_forms`]). Everything it removes is derived: the next
//! command makes it again. It removes only what it can show is blaze's, and refuses by name
//! otherwise (rule 3, rule 19):
//!
//! - the checkout's `.blaze` must be a folder, not a link, and must hold only names blaze writes
//!   there ([`CHECKOUT_ENTRIES`], or a legacy `v2/` folder holding only those): a folder that
//!   holds anything else (a checkout that is the home, whose `.blaze` holds the store and the
//!   toolchain shelf) is refused naming the entry, and nothing is removed;
//! - the store must be a folder, not a link, holding blaze's cache directory tag
//!   (blaze-cas `CACHEDIR_TAG`, its first two lines equal to `CACHEDIR_SIGNATURE`'s). Its
//!   siblings under the home's `.blaze` (the toolchain shelf, the sources, the old `own` and
//!   `shared`) are never looked at.
//!
//! Bounded (rule 18): a tree deeper than [`DEPTH_MOST`] is refused naming the folder, a listing
//! is blaze-core's (capped), the tag is read only when it is at most [`TAG_MOST`] bytes. No link
//! is followed: a link inside a removed folder is unlinked itself, never what it points at; a
//! FIFO, socket or device is refused by name.
//!
//! The store has no lock that says another command has it open: the plain store takes its `flip`
//! lock for the tens of microseconds of a commit only (blaze-cas plain.rs, "A commit, in
//! order"), and a reader maps segments without any lock. A command running while `--store`
//! removes keeps reading what it mapped; a commit of it that lands mid-removal leaves a file
//! the removal did not list, and the folder's removal then fails naming it.

use core::fmt;

use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// THE ONE LIST of what blaze writes under a checkout's `.blaze` ([`CHECKOUT_STATE`]). Each
/// writer names its file from here ([`CheckoutEntry::path`]: print.rs `PROFILE`, engine_start.rs
/// `START_PROFILE`, store.rs `OLD_CHECKOUT`), and `clean` accepts exactly these names
/// ([`CHECKOUT_ENTRIES`]), so a file a writer names is one `clean` knows: a new one is a new
/// variant, which the exhaustive `name` match makes the writer and `clean` agree on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CheckoutEntry {
    /// `profile.txt`: the check's profile (print.rs `PROFILE`).
    Profile,
    /// `start.txt`: the start's profile, written after every `run` and `test` (engine_start.rs
    /// `START_PROFILE`).
    Start,
    /// `at`: the old pointer folder (blaze-drive pointers.rs `FOLDER`; store.rs `OLD_CHECKOUT`).
    At,
    /// `answer`: checkout answer marker.
    Answer,
    /// `packs`: the checkout store before the one store (store.rs `OLD_CHECKOUT`).
    Packs,
    /// `fsevents`: the file watch's cookies, `<pid>-<n>` (blaze-core fsevents.rs `COOKIE_AREA`,
    /// journal_ask.rs `OWN_TRAFFIC`). Before it was listed, a clean of any checkout a watch had
    /// run in was refused by this name.
    Cookies,
    /// `.gitignore`: keeps blaze's folder out of the checkout's git status.
    Ignore,
    /// `last`, `leaves`, `records`: older forms a checkout may still hold.
    Last,
    Leaves,
    Records,
}

impl CheckoutEntry {
    pub(crate) const ALL: [CheckoutEntry; 10] = [
        CheckoutEntry::Answer,
        CheckoutEntry::At,
        CheckoutEntry::Cookies,
        CheckoutEntry::Ignore,
        CheckoutEntry::Last,
        CheckoutEntry::Leaves,
        CheckoutEntry::Packs,
        CheckoutEntry::Profile,
        CheckoutEntry::Records,
        CheckoutEntry::Start,
    ];

    /// Its name in `.blaze`.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            CheckoutEntry::Profile => blaze_paths::checkout::names::PROFILE,
            CheckoutEntry::Start => blaze_paths::checkout::names::START,
            CheckoutEntry::At => blaze_paths::checkout::names::AT,
            CheckoutEntry::Answer => blaze_paths::checkout::names::ANSWER,
            CheckoutEntry::Packs => blaze_paths::checkout::names::PACKS,
            CheckoutEntry::Cookies => blaze_paths::checkout::names::FSEVENTS,
            CheckoutEntry::Ignore => ".gitignore",
            CheckoutEntry::Last => blaze_paths::checkout::names::LAST,
            CheckoutEntry::Leaves => blaze_paths::checkout::names::LEAVES,
            CheckoutEntry::Records => blaze_paths::checkout::names::RECORDS,
        }
    }

    /// Its path beneath the checkout: [`CHECKOUT_STATE`], `/`, [`CheckoutEntry::name`] (a test
    /// holds every one so).
    pub(crate) const fn path(self) -> &'static str {
        match self {
            CheckoutEntry::Profile => blaze_paths::checkout::PROFILE,
            CheckoutEntry::Start => blaze_paths::checkout::START,
            CheckoutEntry::At => blaze_paths::checkout::AT,
            CheckoutEntry::Answer => blaze_paths::checkout::ANSWER,
            CheckoutEntry::Packs => blaze_paths::checkout::PACKS,
            CheckoutEntry::Cookies => blaze_paths::checkout::FSEVENTS,
            CheckoutEntry::Ignore => crate::sweep::HOME_IGNORE,
            CheckoutEntry::Last => blaze_paths::checkout::LAST,
            CheckoutEntry::Leaves => blaze_paths::checkout::LEAVES,
            CheckoutEntry::Records => blaze_paths::checkout::RECORDS,
        }
    }
}

/// The names [`CheckoutEntry::ALL`] gives: any other name under a checkout's `.blaze` is not
/// blaze's, and the clean is refused.
pub(crate) const CHECKOUT_ENTRIES: [&str; CheckoutEntry::ALL.len()] = {
    let mut names = [""; CheckoutEntry::ALL.len()];
    let mut i = 0;
    while i < names.len() {
        names[i] = CheckoutEntry::ALL[i].name();
        i += 1;
    }
    names
};

/// Legacy pre-flatten checkout state subdirectory (`.blaze/v2`) written by older `blaze`
/// binaries. Accepted by [`checkout_state`] only when it is a real folder (never a link) and
/// every entry inside it is in [`CHECKOUT_ENTRIES`].
const LEGACY_V2_DIR: &str = "v2";

/// The checkout's state, beneath the checkout.
pub(crate) const CHECKOUT_STATE: &str = blaze_paths::checkout::STATE;

/// The store root, beneath the home: `.blaze/` and plain_place.rs `STORE_ROOT` (a test holds
/// them equal); this blaze's store is the folder of its forms in it (`STORE_DIR`).
pub(crate) const HOME_STORE: &str = blaze_paths::home::STORE;

// The derived per-user cache folders `--all` removes besides [`HOME_STORE`] are layout.rs's
// `Scope::All` rows (one table, rule 30); `toolchain` and `sources`, fetched upstream, are kept.

/// How deep a removed tree may go below the folder removed.
pub(crate) const DEPTH_MOST: u32 = 8;

/// The most bytes a cache directory tag is read at: blaze's is under 200.
pub(crate) const TAG_MOST: u64 = 4096;

/// Why `blaze clean` refused, naming the path (rule 19). Paths are the checkout's (beneath
/// it) or the home's (beneath its `.blaze`), as [`Place`] says.
#[derive(Debug)]
pub enum CleanError {
    /// `--store` with no `HOME`: the store is beneath it.
    NoHome,
    /// The home could not be opened.
    Home(io::Error),
    /// A folder the clean would enter or remove is a link: never followed.
    Link { place: Place, path: PathBuf },
    /// Something other than a folder where blaze keeps one.
    NotAFolder { place: Place, path: PathBuf },
    /// A name under the checkout's `.blaze` that blaze does not write there.
    Unknown { path: PathBuf },
    /// The store's folder does not hold blaze's cache directory tag (`why`).
    NotTheStore { path: PathBuf, why: &'static str },
    /// A FIFO, socket, device or an entry the system says nothing of, inside a removed folder.
    Special { place: Place, path: PathBuf },
    /// A folder past [`DEPTH_MOST`] below the one removed.
    TooDeep { place: Place, path: PathBuf },
    /// A path could not be made (a name with a `\`).
    Fs(io::Error),
}

/// Which tree a path is beneath.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Place {
    /// The checkout (the folder `blaze clean` was given, or the one it started in).
    Checkout,
    /// blaze's folder in the home, `<HOME>/.blaze`.
    Home,
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Place::Checkout => f.write_str("the checkout's "),
            Place::Home => f.write_str("the home's "),
        }
    }
}

impl fmt::Display for CleanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CleanError::NoHome => write!(
                f,
                "blaze clean --store: HOME is not set, and the store is under the home's {HOME_STORE}"
            ),
            CleanError::Home(error) => write!(f, "blaze clean --store: the home: {error}"),
            CleanError::Link { place, path } => write!(
                f,
                "blaze clean: {place}{} is a link; blaze never follows one out of its folder, so nothing was removed",
                path.display()
            ),
            CleanError::NotAFolder { place, path } => write!(
                f,
                "blaze clean: {place}{} is not a folder, so it is not blaze's; nothing was removed",
                path.display()
            ),
            CleanError::Unknown { path } => {
                write!(
                    f,
                    "blaze clean: the checkout's {} is not a name blaze writes under {CHECKOUT_STATE} (it writes",
                    path.display()
                )?;
                for (i, name) in CHECKOUT_ENTRIES.iter().enumerate() {
                    f.write_str(if i == 0 { " " } else { ", " })?;
                    f.write_str(name)?;
                }
                f.write_str(", or a legacy v2/ folder holding only those), so the folder is not blaze's alone; nothing was removed")
            }
            CleanError::NotTheStore { path, why } => write!(
                f,
                "blaze clean --store: the home's {} {why}, so it is not blaze's store; nothing was removed",
                path.display()
            ),
            CleanError::Special { place, path } => write!(
                f,
                "blaze clean: {place}{} is a FIFO, socket, device or unknown entry, never one of blaze's files; removal stopped there",
                path.display()
            ),
            CleanError::TooDeep { place, path } => write!(
                f,
                "blaze clean: {place}{} is more than {DEPTH_MOST} folders deep, deeper than blaze writes; removal stopped there",
                path.display()
            ),
            CleanError::Fs(error) => write!(f, "blaze clean: {error}"),
        }
    }
}

impl From<io::Error> for CleanError {
    fn from(error: io::Error) -> CleanError {
        CleanError::Fs(error)
    }
}

/// A folder shown to be blaze's ([`checkout_state`], [`store`]): the one value [`remove`]
/// takes (rule 76), so nothing is removed that was not checked first.
#[derive(Debug)]
pub(crate) struct Found {
    pub(crate) place: Place,
    pub(crate) path: PathBuf,
}

/// One folder removed: its path beneath its [`Place`], and what it held.
#[derive(Debug)]
pub(crate) struct Removed {
    pub(crate) place: Place,
    pub(crate) path: PathBuf,
    /// Files and links unlinked.
    pub(crate) files: u64,
    /// Their lengths together.
    pub(crate) bytes: u64,
}

/// The line `blaze clean` prints for a folder removed: `lead` is what comes before the path
/// (the checkout as given and a `/`, or the home and `/.blaze/`).
pub(crate) struct Said<'a> {
    pub(crate) lead: &'a str,
    pub(crate) removed: &'a Removed,
}

impl fmt::Display for Said<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Removed { path, files, bytes, .. } = self.removed;
        let noun = if *files == 1 { "file" } else { "files" };
        write!(f, "removed {}{}: {files} {noun}, {bytes} bytes freed", self.lead, path.display())
    }
}

/// The line `blaze clean` prints for a store of another form removed (D160): a folder's
/// "removed <lead>v2/store/f4s2, a store of another blaze's forms: <n> files, <bytes> bytes
/// freed"; the legacy layout's "removed the format 4 store's files directly in <lead>v2/store:
/// ...".
pub(crate) struct SaidOther<'a> {
    pub(crate) lead: &'a str,
    pub(crate) legacy: bool,
    pub(crate) removed: &'a Removed,
}

impl fmt::Display for SaidOther<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Removed { path, files, bytes, .. } = self.removed;
        let noun = if *files == 1 { "file" } else { "files" };
        match self.legacy {
            true => write!(
                f,
                "removed the format 4 store's files directly in {}{}: {files} {noun}, {bytes} bytes freed",
                self.lead,
                path.display()
            ),
            false => write!(
                f,
                "removed {}{}, a store of another blaze's forms: {files} {noun}, {bytes} bytes freed",
                self.lead,
                path.display()
            ),
        }
    }
}

/// The line `blaze clean` (no `--store`) prints when the home's store root is not shown
/// blaze's: the checkout was cleaned, the root was not looked into.
pub(crate) struct NotLooked<'a> {
    pub(crate) path: &'a Path,
    pub(crate) why: &'static str,
}

impl fmt::Display for NotLooked<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the home's {} {}, so it is not shown to be blaze's store: no store in it was looked at or removed",
            self.path.display(),
            self.why
        )
    }
}

/// What `blaze clean` prints when no folder was there to remove.
pub(crate) const NOTHING: &str = "nothing to remove";

#[derive(Clone, Copy, Debug, Default)]
pub struct CleanOpts<'a> {
    pub checkout: Option<&'a str>,
    pub store: bool,
    pub all: bool,
}

/// Check every selected folder before removing any of them.
pub(crate) fn run_options(
    opts: CleanOpts<'_>,
    home: Option<crate::store::HomeRoot<'_>>,
    out: &mut dyn Write,
) -> Result<u8, crate::CliError> {
    let checkout = match opts.checkout {
        Some(raw) => std::fs::canonicalize(raw).map_err(crate::CliError::Fs)?,
        None => std::env::current_dir().map_err(crate::CliError::Fs)?,
    };
    let state = checkout_state(&checkout).map_err(crate::CliError::Clean)?;
    let with_store = opts.store || opts.all;
    let mut held = None;
    let mut not_blazes = None;
    if with_store && home.is_none() {
        return Err(crate::CliError::Clean(CleanError::NoHome));
    }
    if let Some(home_root) = home {
        home_root.split_for_fs().map_err(crate::CliError::Fs)?;
        let home = home_root.store_dir();
        match store(&home) {
            Ok(found) => held = found,
            Err(refusal @ CleanError::NotTheStore { .. }) if !with_store => {
                not_blazes = Some(refusal)
            }
            Err(error) => return Err(crate::CliError::Clean(error)),
        }
        if opts.all {
            for row in crate::layout::of(crate::layout::Scope::All) {
                look(&home, Path::new(row.short()), row.place).map_err(crate::CliError::Clean)?;
            }
        }
    }
    let mut any = false;
    if let Some(found) = state {
        let removed = remove(&checkout, found).map_err(crate::CliError::Clean)?;
        writeln!(out, "{}", Said { lead: &format!("{}/", checkout.display()), removed: &removed })
            .map_err(crate::CliError::Out)?;
        any = true;
    }
    if !with_store && let Some(home_root) = home {
        let store_head =
            home_root.store_dir().join(crate::store::plain_place::STORE_DIR).join("head");
        if store_head.is_file() {
            let home = crate::store::Home::of(Some(home_root))?;
            let nonce = crate::store::nonce().map_err(crate::CliError::Fs)?;
            let boot = crate::store::boot_or_said(out)?;
            let opened_ns = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                .min(u128::from(u64::MAX)) as u64;
            home.acquire_session_lease(std::process::id(), nonce, opened_ns)?;
            let lent = home.open_store(
                &blaze_cas::plain::Settings {
                    trusted_writer: crate::store::TRUSTED_BUILDER,
                    ..Default::default()
                },
                crate::store::Facts { boot, nonce },
                std::alloc::Global,
            )?;
            lent.set_pid(std::process::id());
            lent.set_session_pinned(true);
            let removed = crate::engine_answer::unroot_checkout(
                &lent,
                checkout
                    .to_str()
                    .ok_or(crate::CliError::Text { what: "checkout path is not UTF-8" })?,
            )?;
            if removed > 0 {
                writeln!(out, "cleared {removed} cached answer roots for this checkout")
                    .map_err(crate::CliError::Out)?;
                any = true;
            }
        }
    }
    if let (Some(home_root), Some(found)) = (home, held) {
        let home = home_root.store_dir();
        if with_store {
            let removed = remove(&home, found).map_err(crate::CliError::Clean)?;
            writeln!(out, "{}", Said { lead: &format!("{}/", home.display()), removed: &removed })
                .map_err(crate::CliError::Out)?;
            any = true;
        } else {
            for form in crate::store::plain_place::forms::list(&home)?.iter() {
                let removed = remove_other(&home, form).map_err(crate::CliError::Clean)?;
                writeln!(
                    out,
                    "{}",
                    SaidOther {
                        lead: &format!("{}/", home.display()),
                        legacy: matches!(
                            form.kind,
                            crate::store::plain_place::forms::FormKind::Legacy
                        ),
                        removed: &removed,
                    }
                )
                .map_err(crate::CliError::Out)?;
                any = true;
            }
        }
    }
    if opts.all
        && let Some(home_root) = home
    {
        let home = home_root.store_dir();
        for row in crate::layout::of(crate::layout::Scope::All) {
            if let Some(found) =
                look(&home, Path::new(row.short()), row.place).map_err(crate::CliError::Clean)?
            {
                let removed = remove(&home, found).map_err(crate::CliError::Clean)?;
                writeln!(
                    out,
                    "{} ({})",
                    Said { lead: &format!("{}/", home.display()), removed: &removed },
                    row.holds
                )
                .map_err(crate::CliError::Out)?;
                any = true;
            }
        }
        for (row, why) in crate::layout::kept_at_home() {
            if std::fs::symlink_metadata(home.join(row.short())).is_ok() {
                writeln!(out, "kept: {}: {why}", row.short()).map_err(crate::CliError::Out)?;
            }
        }
    }
    if let Some(CleanError::NotTheStore { path, why }) = not_blazes {
        writeln!(out, "{}", NotLooked { path: &path, why }).map_err(crate::CliError::Out)?;
    }
    if !any {
        writeln!(out, "{NOTHING}").map_err(crate::CliError::Out)?;
    }
    Ok(0)
}

fn look(base: &Path, rel: &Path, place: Place) -> Result<Option<Found>, CleanError> {
    let mut path = PathBuf::new();
    for part in rel.components() {
        match part {
            std::path::Component::Normal(word) => path.push(word),
            _ => {
                return Err(CleanError::Fs(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid cache path",
                )));
            }
        }
        match std::fs::symlink_metadata(base.join(&path)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(CleanError::Fs(error)),
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(CleanError::Link { place, path });
            }
            Ok(meta) if !meta.is_dir() => return Err(CleanError::NotAFolder { place, path }),
            Ok(_) => {}
        }
    }
    Ok(Some(Found { place, path }))
}

fn walk(base: &Path, row: &crate::layout::Row) -> Result<Option<Found>, CleanError> {
    look(base, Path::new(row.path), row.place)
}

pub(crate) fn checkout_state(root: &Path) -> Result<Option<Found>, CleanError> {
    let Some(found) = walk(root, &crate::layout::CHECKOUT)? else { return Ok(None) };
    for entry in std::fs::read_dir(root.join(&found.path))? {
        let entry = entry?;
        let name = entry.file_name();
        if name == LEGACY_V2_DIR {
            let path = found.path.join(&name);
            let v2 = look(root, &path, Place::Checkout)?;
            if v2.is_none() {
                continue;
            }
            for nested in std::fs::read_dir(root.join(&path))? {
                let nested = nested?;
                if !CHECKOUT_ENTRIES.iter().any(|allowed| nested.file_name() == *allowed) {
                    return Err(CleanError::Unknown { path: path.join(nested.file_name()) });
                }
            }
        } else if !CHECKOUT_ENTRIES.iter().any(|allowed| name == *allowed) {
            return Err(CleanError::Unknown { path: found.path.join(name) });
        }
    }
    Ok(Some(found))
}

pub(crate) fn store(home: &Path) -> Result<Option<Found>, CleanError> {
    let Some(found) = look(home, Path::new(crate::layout::STORE.short()), Place::Home)? else {
        return Ok(None);
    };
    let tag = home.join(&found.path).join(blaze_cas::plain::CACHEDIR_TAG);
    let refused = |why| CleanError::NotTheStore { path: found.path.clone(), why };
    let meta = match std::fs::symlink_metadata(&tag) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(refused("holds no CACHEDIR.TAG"));
        }
        Err(error) => return Err(CleanError::Fs(error)),
    };
    if !meta.is_file() {
        return Err(refused("holds a CACHEDIR.TAG that is not a file"));
    }
    if meta.len() > TAG_MOST {
        return Err(refused("holds a CACHEDIR.TAG longer than blaze's"));
    }
    if !blazes_tag(&std::fs::read(tag)?) {
        return Err(refused("holds a CACHEDIR.TAG that blaze did not write"));
    }
    Ok(Some(found))
}

pub(crate) fn remove(base: &Path, found: Found) -> Result<Removed, CleanError> {
    let mut removed = Removed { place: found.place, path: found.path, files: 0, bytes: 0 };
    let path = removed.path.clone();
    tree(base, &path, 0, &mut removed)?;
    Ok(removed)
}

pub(crate) fn blazes_tag(tag: &[u8]) -> bool {
    let theirs = blaze_cas::plain::CACHEDIR_SIGNATURE;
    let two_lines = |bytes: &[u8]| {
        bytes.iter().enumerate().filter(|(_, b)| **b == b'\n').nth(1).map(|(at, _)| at + 1)
    };
    match two_lines(theirs) {
        Some(end) => tag.get(..end) == Some(&theirs[..end]),
        None => false,
    }
}

fn tree(base: &Path, path: &Path, depth: u32, removed: &mut Removed) -> Result<(), CleanError> {
    if depth > DEPTH_MOST {
        return Err(CleanError::TooDeep { place: removed.place, path: path.to_path_buf() });
    }
    for entry in std::fs::read_dir(base.join(path))? {
        let entry = entry?;
        let child = path.join(entry.file_name());
        let meta = std::fs::symlink_metadata(base.join(&child))?;
        if meta.is_dir() {
            tree(base, &child, depth + 1, removed)?;
        } else if meta.file_type().is_file() || meta.file_type().is_symlink() {
            std::fs::remove_file(base.join(child))?;
            removed.files += 1;
            removed.bytes += meta.len();
        } else {
            return Err(CleanError::Special { place: removed.place, path: child });
        }
    }
    std::fs::remove_dir(base.join(path))?;
    Ok(())
}

pub(crate) fn remove_other(
    home: &Path,
    form: &crate::store::plain_place::forms::OtherForm,
) -> Result<Removed, CleanError> {
    use crate::store::plain_place::forms::{self, FormKind};
    let root = Path::new(crate::store::plain_place::STORE_ROOT);
    match form.kind {
        FormKind::Folder(name) => {
            remove(home, Found { place: Place::Home, path: root.join(name.as_str()) })
        }
        FormKind::Legacy => {
            let mut removed =
                Removed { place: Place::Home, path: root.to_path_buf(), files: 0, bytes: 0 };
            for entry in std::fs::read_dir(forms::root(home))? {
                let entry = entry?;
                let name = entry.file_name();
                let meta = entry.metadata()?;
                if meta.is_file() && name.to_str().is_some_and(blaze_cas::plain::store_leaf) {
                    std::fs::remove_file(entry.path())?;
                    removed.files += 1;
                    removed.bytes += meta.len();
                }
            }
            Ok(removed)
        }
    }
}

pub(crate) fn sweep_other_forms(
    home: &Path,
    now_ns: u64,
    err: &mut dyn Write,
) -> Result<u32, crate::CliError> {
    use crate::store::plain_place::forms::{self, FormKind};
    let mut removed = 0;
    for form in forms::list(home)?.iter() {
        if !forms::expired(form, now_ns) {
            continue;
        }
        let gone = remove_other(home, form).map_err(crate::CliError::Clean)?;
        writeln!(err, "blaze: removed a store of another blaze's forms, unused for {} days: the home's .blaze/{}{}: {} files, {} bytes freed",
            forms::EXPIRY_DAYS, gone.path.display(),
            if matches!(form.kind, FormKind::Legacy) { " (its format 4 files)" } else { "" }, gone.files, gone.bytes,
        ).map_err(crate::CliError::Out)?;
        removed += 1;
    }
    Ok(removed)
}

#[cfg(test)]
#[path = "clean_tests.rs"]
mod tests;

#[cfg(test)]
mod store_root_tests {
    #[test]
    fn clean_store_from_subdirectory_checkout_removes_home_store() {
        super::tests::clean_store_from_subdirectory_checkout_removes_home_store();
    }
}
