//! The macOS SDK, resolved once at the command's start (rule 75): the edge half of
//! blaze-apple-sdk's [`blaze_apple_sdk::resolve`], which decides. Here `SDKROOT` is the value
//! `main` read from the command's environment; only when it is unset is xcrun asked, with the
//! command's `PATH`, `DEVELOPER_DIR`, `HOME` and `TOOLCHAINS` ([`XcrunEnv::vars`]: its whole
//! environment), by [`XCRUN_DEADLINE`] (rule 18), killed past
//! it; and the one folder chosen has its `SDKSettings.json` read. What comes out is a value
//! the request carries (`FetchEnv::sdk`): the native build-script runner takes
//! its folder and the scripts' keys its identity (scripts.rs); nothing deeper reads the machine
//! for it. A refusal fails only what needs the SDK (a script placed native), by name.
//!
//! **xcrun's answer as a record with a read list** (SPEC E, 2026-11-21). Starting xcrun is a
//! process on every command (4.9 ms on tempo, the phase "open checkout: the macOS SDK (xcrun
//! started: SDKROOT is unset)"); its answer depends on what this module can stat instead:
//!
//! - its inputs: the program and its arguments, and every variable it is started with
//!   ([`XcrunEnv::vars`], the one list the spawn and the key both read): the record's key
//!   ([`key_of`]), computed before xcrun runs, and the record's file name, so another
//!   environment is another record and never overwrites this one (rule 21);
//! - the developer folder `xcode-select` chose: the link [`SELECT_LINK`] (its target and its
//!   own status), and, read when it is absent, whether [`XCODE_DEFAULT`] and
//!   [`COMMAND_LINE_TOOLS`] are there;
//! - which `xcrun` runs: the first `<PATH entry>/xcrun` that is an executable file, and its
//!   status (a `PATH` with a relative entry is not recorded: it names the working folder);
//! - the folder it printed: its own status and link target, and its parent's status, the SDKs
//!   folder it was chosen from (an SDK added, removed or renamed there moves it).
//!
//! Each command reads its record (the records' folder opened beneath the home, a stat, one
//! sized read) and the list again (a readlink and a few stats, about 0.1 ms; among them one
//! `lstat` of the SDK folder the record names, so a folder an Xcode upgrade removed reads
//! unequal and is refused by name, [`Read::Answer`], then asked again) and takes the
//! recorded answer when every read is equal ([`Read`] names the first that is not); else it
//! asks xcrun and records the new answer. `SDKSettings.json` and `SystemVersion.plist` are read
//! every command either way, so the identity is always today's.
//!
//! **Why a recorded answer is xcrun's.** A record is written only when (1) the reads that do
//! not depend on the answer were equal before xcrun started and after it ended, (2) every
//! status read has its times before the wall clock at xcrun's start (the racy rule: a change
//! during or after xcrun's run shows as a time at or after it), and (3) the answer folder is
//! there. So the read list holds the state xcrun answered from, and a later change to any of
//! it differs on the next command's reads. What xcrun reads beyond these (its own cache,
//! `xcrun_db`) answers as it would; an SDK changed in place moves the identity, which is read
//! every command. [`Kept`] says why an answer was not recorded.
//!
//! Two ways to one answer behind one seam (rule 78), [`SdkFrom`]: `Recorded` (shipped) and
//! `Xcrun` (ask every command); its plants drop the link from the list
//! ([`SdkPlant::SelectLinkUnread`]) and `TOOLCHAINS` from the key ([`SdkPlant::ToolchainsUnkeyed`]).
//!
//! The records are files of the home's folder `<HOME>/.blaze/sdk-answers` ([`ANSWERS`]), one
//! per key, named by its first 16 bytes in hex ([`record_name`]), form [`MAGIC`], holding the
//! whole key (a file of this name holding another key is refused as [`Ask::OtherInputs`]).
//! They are read and published through standard filesystem I/O (a stat, one bounded read; a publish by
//! rename: a reader sees the old record or the new whole). The form before 2026-11-21 was one
//! file `<HOME>/.blaze/sdk` for every environment; it is never read.

use core::fmt;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Component, Path, PathBuf};

use blaze_apple_sdk::{SETTINGS, SYSTEM_VERSION, Sdk, SdkRefused, Unread, XcrunFailed};
use blaze_ids::ContentId;
use elsa::sync::FrozenVec;

/// What the edge read of the command's environment for xcrun: `PATH` (where `xcrun` is
/// found), `DEVELOPER_DIR` (which developer folder xcrun asks), `HOME`, and `TOOLCHAINS` (the
/// toolchain xcrun selects). xcrun is started with these and nothing else of the command's
/// environment, so they are all of its environment, and the record's key covers them all.
#[derive(Clone, Copy)]
pub struct XcrunEnv<'e> {
    pub path: Option<&'e str>,
    pub developer_dir: Option<&'e str>,
    pub home: Option<&'e str>,
    pub toolchains: Option<&'e str>,
}

#[cfg(all(target_pointer_width = "64", not(mblaze)))]
const _: () = assert!(core::mem::size_of::<XcrunEnv<'_>>() == 64);

impl<'e> XcrunEnv<'e> {
    /// The variables xcrun is started with, by name: the one list the spawn ([`xcrun`]) passes
    /// and the key ([`key_of`]) digests, so neither can leave out what the other has.
    pub fn vars(&self) -> [(&'static str, Option<&'e str>); 4] {
        [
            ("PATH", self.path),
            ("DEVELOPER_DIR", self.developer_dir),
            ("HOME", self.home),
            ("TOOLCHAINS", self.toolchains),
        ]
    }
}

/// The link `xcode-select --switch` writes: the developer folder chosen.
pub const SELECT_LINK: &str = "/var/db/xcode_select_link";
/// The developer folder taken when no link is there and Xcode is installed.
pub const XCODE_DEFAULT: &str = "/Applications/Xcode.app/Contents/Developer";
/// The developer folder taken when no link is there and Xcode is not.
pub const COMMAND_LINE_TOOLS: &str = "/Library/Developer/CommandLineTools";
/// The records' folder, beneath the home: one file per key ([`record_name`]).
pub const ANSWERS: &str = blaze_paths::home::SDK_ANSWERS;
/// The records' folder relative to an already-opened `~/.blaze` directory (`Home::dir`).
const ANSWERS_IN_HOME: &str = blaze_paths::home::names::SDK_ANSWERS;
/// The record's form.
pub const MAGIC: &[u8; 4] = b"BSK2";
const KEY_DOMAIN: &str = "blaze-cli sdk: xcrun, its arguments and its environment 2";
/// The most bytes of a record read: a few paths and a few statuses.
const RECORD_MOST: u64 = 64 * 1024;

/// Which way the folder is found with `SDKROOT` unset (rule 78): two ways to one answer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SdkFrom {
    /// xcrun started every command.
    Xcrun,
    /// xcrun's answer recorded with its read list, taken while the list reads equal.
    Recorded,
}

/// A deliberate fault in the SDK cache's read list or key (D165).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SdkPlant {
    None,
    /// The read list leaves out [`SELECT_LINK`]: a developer folder switched is not seen.
    SelectLinkUnread,
    /// The key leaves out `TOOLCHAINS`: two environments that differ only there share one
    /// record, and the second overwrites the first.
    ToolchainsUnkeyed,
}

/// One read of the list, in its order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Read {
    SelectLink = 1,
    XcodeDefault = 2,
    CommandLineTools = 3,
    Xcrun = 4,
    Answer = 5,
    AnswerParent = 6,
}

impl Read {
    const fn wire_byte(self) -> u8 {
        match self {
            Self::SelectLink => 1,
            Self::XcodeDefault => 2,
            Self::CommandLineTools => 3,
            Self::Xcrun => 4,
            Self::Answer => 5,
            Self::AnswerParent => 6,
        }
    }

    fn of(byte: u8) -> Option<Read> {
        [
            Read::SelectLink,
            Read::XcodeDefault,
            Read::CommandLineTools,
            Read::Xcrun,
            Read::Answer,
            Read::AnswerParent,
        ]
        .into_iter()
        .find(|read| read.wire_byte() == byte)
    }
}

impl fmt::Display for Read {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Read::SelectLink => SELECT_LINK,
            Read::XcodeDefault => XCODE_DEFAULT,
            Read::CommandLineTools => COMMAND_LINE_TOOLS,
            Read::Xcrun => "the xcrun on PATH",
            Read::Answer => "the SDK folder xcrun printed",
            Read::AnswerParent => "the folder of SDKs it was chosen from",
        })
    }
}

/// A record's folder, read or publish that the filesystem refused: the folder, the file or the call, and
/// why (each names its path).
#[derive(Debug)]
pub enum RecordError {
    /// The records' folder beneath the home could not be opened.
    Home(io::Error),
    /// A stat or the publish failed.
    Fs(io::Error),
    /// The sized read failed, or the file moved under it.
    Read(io::Error),
    /// The file at the record's name is a folder, or longer than any record ([`RECORD_MOST`]).
    NotARecord { len: u64 },
}

impl Clone for RecordError {
    fn clone(&self) -> Self {
        let copy = |error: &io::Error| io::Error::new(error.kind(), error.to_string());
        match self {
            Self::Home(error) => Self::Home(copy(error)),
            Self::Fs(error) => Self::Fs(copy(error)),
            Self::Read(error) => Self::Read(copy(error)),
            Self::NotARecord { len } => Self::NotARecord { len: *len },
        }
    }
}

/// Why xcrun was asked.
#[derive(Clone, Debug)]
pub enum Ask {
    /// [`SdkFrom::Xcrun`].
    Always,
    /// `HOME` is unset or not absolute: no record has a place.
    NoHome,
    /// `PATH` is unset or has a relative entry: which xcrun runs depends on the working folder.
    PathNotAbsolute,
    /// No record of this key: the first command of this environment.
    NoRecord,
    /// The record could not be read (or its folder opened): why, naming it. Answered by xcrun,
    /// and recorded again when the folder can be written.
    RecordUnread(RecordError),
    /// A record of another form.
    OtherForm,
    /// The file of this key's name holds another key: a 128-bit prefix shared, or a file not
    /// written by this module.
    OtherInputs,
    /// A read of its list differs today.
    Stale(Read),
    /// A read of its list could not be made today: the system's error number.
    Unseen { read: Read, errno: u16 },
}

/// Whether xcrun's answer was recorded, and why not.
#[derive(Clone, Debug)]
pub enum Kept {
    Kept,
    /// Recorded never ([`SdkFrom::Xcrun`]).
    NotAsked,
    /// xcrun failed: nothing to record.
    XcrunFailed,
    /// No place for a record (no home), or a `PATH` with a relative entry.
    NoPlace,
    /// It printed what is not an absolute path (the resolve refuses it).
    NotAbsolute,
    /// A read could not be made: the system's error number.
    Unseen {
        read: Read,
        errno: u16,
    },
    /// A read that does not depend on the answer moved while xcrun ran.
    Moved(Read),
    /// A status read has a time at or after xcrun's start (the racy rule).
    Racy(Read),
    /// The folder it printed is not there.
    AnswerAbsent,
    /// Writing the record failed: why, naming the file.
    Unwritten(RecordError),
}

/// How the command's SDK folder was found: the profile's phase name ([`SdkHow::phase`]).
#[derive(Clone, Debug)]
pub enum SdkHow {
    /// `SDKROOT` named it (or nothing was asked: the resolve failed before).
    SdkRoot,
    /// The recorded answer, its read list equal: no process.
    Recorded,
    /// xcrun started.
    Asked { why: Ask, kept: Kept },
}

impl SdkHow {
    /// The profile's phase for this way (rule 17): which way, and why xcrun was asked.
    pub fn phase(&self) -> &'static str {
        match self {
            SdkHow::SdkRoot => "open checkout: the macOS SDK (SDKROOT's, its settings read)",
            SdkHow::Recorded => {
                "open checkout: the macOS SDK (xcrun's recorded answer, its read list equal: no process)"
            }
            SdkHow::Asked { kept: Kept::Kept, why } => match why {
                Ask::NoRecord => {
                    "open checkout: the macOS SDK (xcrun started: no record; recorded)"
                }
                Ask::Stale(Read::SelectLink) => {
                    "open checkout: the macOS SDK (xcrun started: xcode_select_link moved; recorded)"
                }
                Ask::Stale(Read::Xcrun) => {
                    "open checkout: the macOS SDK (xcrun started: another xcrun on PATH; recorded)"
                }
                Ask::Stale(Read::Answer | Read::AnswerParent) => {
                    "open checkout: the macOS SDK (xcrun started: the SDK folders moved; recorded)"
                }
                Ask::Stale(Read::XcodeDefault | Read::CommandLineTools) => {
                    "open checkout: the macOS SDK (xcrun started: a developer folder came or went; recorded)"
                }
                Ask::OtherInputs => {
                    "open checkout: the macOS SDK (xcrun started: the record of this key's name held another key; recorded)"
                }
                Ask::RecordUnread(_) => {
                    "open checkout: the macOS SDK (xcrun started: the record could not be read; recorded)"
                }
                Ask::OtherForm => {
                    "open checkout: the macOS SDK (xcrun started: a record of another form; recorded)"
                }
                Ask::Always | Ask::NoHome | Ask::PathNotAbsolute | Ask::Unseen { .. } => {
                    "open checkout: the macOS SDK (xcrun started; recorded)"
                }
            },
            SdkHow::Asked { why: Ask::Always, .. } => {
                "open checkout: the macOS SDK (xcrun started: asked every command)"
            }
            SdkHow::Asked { kept: Kept::XcrunFailed, .. } => {
                "open checkout: the macOS SDK (xcrun started, and failed)"
            }
            SdkHow::Asked { kept: Kept::NoPlace, .. } => {
                "open checkout: the macOS SDK (xcrun started: no HOME, or a PATH with a relative entry: not recorded)"
            }
            SdkHow::Asked { kept: Kept::Racy(_) | Kept::Moved(_), .. } => {
                "open checkout: the macOS SDK (xcrun started; not recorded: a read moved while it ran)"
            }
            SdkHow::Asked { kept: Kept::Unwritten(_), .. } => {
                "open checkout: the macOS SDK (xcrun started; not recorded: the write failed)"
            }
            SdkHow::Asked { .. } => {
                "open checkout: the macOS SDK (xcrun started; not recorded: a read could not be made, or the answer is no folder)"
            }
        }
    }
}

/// A file's status as the read list compares it: equal statuses of one path at two reads say
/// it was not replaced, renamed, written or changed between them (every change moves `ctime`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stat {
    pub dev: u64,
    pub ino: u64,
    /// Ns since the Unix epoch, on the file system's clock (the wall clock's).
    pub mtime_ns: u64,
    pub ctime_ns: u64,
    pub mode: u32,
}

#[cfg(all(target_pointer_width = "64", not(mblaze)))]
const _: () = assert!(core::mem::size_of::<Stat>() == 40);

impl Stat {
    fn executable_file(&self) -> bool {
        self.mode & 0o170_000 == 0o100_000 && self.mode & 0o111 != 0
    }
}

/// A read the system refused: its error number.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Unseen {
    pub errno: u16,
}

/// Owns the paths, text, and record bytes borrowed during SDK resolution.
#[derive(Default)]
pub struct SdkStorage<'s> {
    text: FrozenVec<String>,
    bytes: FrozenVec<Vec<u8>>,
    paths: FrozenVec<Vec<&'s str>>,
}

impl<'s> SdkStorage<'s> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn text(&self, text: impl Into<String>) -> &str {
        self.text.push_get(text.into())
    }

    fn paths(&self, paths: Vec<&'s str>) -> &[&'s str] {
        self.paths.push_get(paths)
    }
}

/// The machine the SDK is found on: the host's ([`Host`]), or a test's model. Every read of
/// the system is handed in here (rule 75); [`recorded`] decides from what they return. The
/// records are not the machine's: they are files beneath the command's home ([`Answers`]).
pub trait Machine {
    /// `path`'s status (the link itself unless `follow`); `None` when it is not there.
    fn stat(
        &self,
        path: &str,
        follow: bool,
        frame: &SdkStorage<'_>,
    ) -> Result<Option<Stat>, Unseen>;
    /// What the link `path` names; `None` when it is no link or not there.
    fn readlink<'f>(
        &self,
        path: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<Option<&'f str>, Unseen>;
    /// What `xcrun --sdk macosx --show-sdk-path` printed, run by its deadline.
    fn xcrun<'f>(
        &self,
        env: &XcrunEnv<'_>,
        frame: &'f SdkStorage<'f>,
    ) -> Result<&'f str, XcrunFailed<'f>>;
    /// The text of `<folder>/SDKSettings.json`.
    fn settings<'f>(&self, folder: &str, frame: &'f SdkStorage<'f>) -> Result<&'f str, Unread<'f>>;
    /// The text of `<folder>/System/Library/CoreServices/SystemVersion.plist`.
    fn system_version<'f>(
        &self,
        folder: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<&'f str, Unread<'f>>;
    /// The wall clock now, ns since the Unix epoch.
    fn wall_ns(&self) -> u64;
}

/// Resolves the macOS SDK on `machine`, its records beneath `home`, with `plant`.
#[expect(
    clippy::too_many_arguments,
    reason = "the resolve's inputs, each one handle; the test's seam adds the machine and the plant"
)]
pub fn resolve_on<'f, M: Machine>(
    home: Option<&Path>,
    machine: &M,
    sdkroot: Option<&'f str>,
    env: &XcrunEnv<'_>,
    from: SdkFrom,
    plant: Option<SdkPlant>,
    frame: &'f SdkStorage<'f>,
) -> (Result<Sdk<'f>, SdkRefused<'f>>, SdkHow) {
    resolve_on_in_home(home, machine, sdkroot, env, from, plant, frame)
}

/// [`resolve_on`] optionally reusing an already-opened `~/.blaze` directory (`blaze_home`).
#[expect(
    clippy::too_many_arguments,
    reason = "the resolve's inputs, each one handle; the test's seam adds the machine and the plant"
)]
pub fn resolve_on_in_home<'f, M: Machine>(
    blaze_home: Option<&Path>,
    machine: &M,
    sdkroot: Option<&'f str>,
    env: &XcrunEnv<'_>,
    from: SdkFrom,
    plant: Option<SdkPlant>,
    frame: &'f SdkStorage<'f>,
) -> (Result<Sdk<'f>, SdkRefused<'f>>, SdkHow) {
    let mut how = SdkHow::SdkRoot;
    let sdk = blaze_apple_sdk::resolve(
        sdkroot,
        || {
            let (folder, asked) = match from {
                SdkFrom::Xcrun => (
                    machine.xcrun(env, frame),
                    SdkHow::Asked { why: Ask::Always, kept: Kept::NotAsked },
                ),
                SdkFrom::Recorded => recorded(blaze_home, machine, env, plant, frame),
            };
            how = asked;
            folder
        },
        |folder| machine.settings(folder, frame),
        |folder| machine.system_version(folder, frame),
    );
    (sdk, how)
}

/// The key of everything xcrun's answer is a function of besides the read list: the program,
/// its arguments, and each variable it is started with ([`XcrunEnv::vars`]), by name, presence
/// and bytes. Computed from text before xcrun runs (rule 65). `plant`
/// [`SdkPlant::ToolchainsUnkeyed`] leaves `TOOLCHAINS` out.
fn key_of(env: &XcrunEnv<'_>, plant: Option<SdkPlant>) -> ContentId {
    let mut bytes = Vec::new();
    let mut put = |text: &str| {
        bytes.extend_from_slice(&u32::try_from(text.len()).unwrap_or(u32::MAX).to_le_bytes());
        bytes.extend_from_slice(text.as_bytes());
    };
    put(blaze_apple_sdk::XCRUN);
    for arg in blaze_apple_sdk::XCRUN_ARGS {
        put(arg);
    }
    for (name, value) in env.vars() {
        if name == "TOOLCHAINS" && (plant == Some(SdkPlant::ToolchainsUnkeyed)) {
            continue;
        }
        put(name);
        match value {
            None => put("\u{0}unset"),
            Some(value) => {
                put("\u{0}set");
                put(value);
            }
        }
    }
    ContentId::of(KEY_DOMAIN, &bytes)
}

/// The record's file name of `key` in [`ANSWERS`]: its first 16 bytes in hex (the record holds
/// the whole key, checked on read).
pub fn record_name(key: ContentId) -> PathBuf {
    let mut first = [0; 16];
    first.copy_from_slice(&key.0[..16]);
    PathBuf::from(
        const_hex::encode_to_str(&first, &mut [0; 32]).expect("exact hex output buffer") as &str
    )
}

/// The folder of xcrun's recorded answers, `<HOME>/.blaze/sdk-answers`: a
/// record read by a stat and one bounded read, written by an atomic publish (a temporary name
/// renamed over: a reader sees the old record or the new, whole). Two commands writing one key
/// at once leave either's record; one torn by a crash is not a whole record, refused on read:
/// a reader takes a record only when its key and whole list equal today's, so neither is ever
/// a wrong answer, only a miss.
pub struct Answers {
    dir: PathBuf,
}

impl Answers {
    /// The folder beneath the absolute `home`, made by its first record.
    pub fn open(home: &Path) -> Result<Answers, RecordError> {
        let dir = home.join(ANSWERS_IN_HOME);
        fs::create_dir_all(&dir).map_err(RecordError::Home)?;
        Ok(Answers { dir })
    }

    /// The folder beneath an already-resolved `~/.blaze` directory (`Home::dir`).
    pub fn in_home(blaze_home: &Path) -> Result<Answers, RecordError> {
        let dir = blaze_home.join(ANSWERS_IN_HOME);
        fs::create_dir_all(&dir).map_err(RecordError::Home)?;
        Ok(Answers { dir })
    }

    /// The bytes of the record `name`, held in `frame`; `None` when there is none.
    pub fn read<'f>(
        &self,
        name: &Path,
        frame: &'f SdkStorage<'f>,
    ) -> Result<Option<&'f [u8]>, RecordError> {
        if name.components().count() != 1
            || !matches!(name.components().next(), Some(Component::Normal(_)))
        {
            return Err(RecordError::Fs(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid SDK record name",
            )));
        }
        read_sdk_record(&self.dir.join(name), frame)
    }

    /// `bytes` made the record `name`, published whole.
    pub fn write(&self, name: &Path, bytes: &[u8]) -> Result<(), RecordError> {
        if name.components().count() != 1
            || !matches!(name.components().next(), Some(Component::Normal(_)))
        {
            return Err(RecordError::Fs(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid SDK record name",
            )));
        }
        let mut temp = tempfile::NamedTempFile::new_in(&self.dir).map_err(RecordError::Fs)?;
        temp.write_all(bytes).map_err(RecordError::Fs)?;
        temp.persist(self.dir.join(name)).map_err(|error| RecordError::Fs(error.error))?;
        Ok(())
    }
}

fn read_sdk_record<'f>(
    path: &Path,
    frame: &'f SdkStorage<'f>,
) -> Result<Option<&'f [u8]>, RecordError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(RecordError::Fs(error)),
    };
    if !meta.file_type().is_file() || meta.len() > RECORD_MOST {
        return Err(RecordError::NotARecord { len: meta.len() });
    }
    let mut held = Vec::new();
    fs::File::open(path)
        .map_err(RecordError::Read)?
        .take(RECORD_MOST + 1)
        .read_to_end(&mut held)
        .map_err(RecordError::Read)?;
    if held.len() as u64 > RECORD_MOST || held.len() as u64 != meta.len() {
        return Err(RecordError::Read(io::Error::new(
            io::ErrorKind::InvalidData,
            "SDK record changed while reading",
        )));
    }
    Ok(Some(frame.bytes.push_get(held)))
}

/// Whether every entry of `path` is absolute (which xcrun runs does not depend on the
/// working folder).
fn path_absolute(path: Option<&str>) -> bool {
    path.map_or(false, |path| path.split(':').all(|entry| entry.starts_with('/')))
}

/// One read's bytes appended to `out`: its tag, its length, then `payload`'s.
fn segment(out: &mut Vec<u8>, read: Read, payload: impl FnOnce(&mut Vec<u8>)) {
    out.push(read.wire_byte());
    let at = out.len();
    out.extend_from_slice(&[0, 0]);
    payload(out);
    // A status and a path: under 64 KiB.
    let len = u16::try_from(out.len() - at - 2).unwrap_or(u16::MAX);
    out[at..at + 2].copy_from_slice(&len.to_le_bytes());
}

fn put_stat(out: &mut Vec<u8>, stat: Option<Stat>) {
    match stat {
        None => out.push(0),
        Some(stat) => {
            out.push(1);
            out.extend_from_slice(&stat.dev.to_le_bytes());
            out.extend_from_slice(&stat.ino.to_le_bytes());
            out.extend_from_slice(&stat.mode.to_le_bytes());
            out.extend_from_slice(&stat.mtime_ns.to_le_bytes());
            out.extend_from_slice(&stat.ctime_ns.to_le_bytes());
        }
    }
}

fn put_text(out: &mut Vec<u8>, text: Option<&str>) {
    match text {
        None => out.push(0),
        Some(text) => {
            out.push(1);
            out.extend_from_slice(&u16::try_from(text.len()).unwrap_or(u16::MAX).to_le_bytes());
            out.extend_from_slice(text.as_bytes());
        }
    }
}

/// What reading the list found beside its bytes: the newest time of any status read, and
/// whether the answer folder is there.
struct Listed {
    newest: Option<(u64, Read)>,
    answer_there: bool,
}

impl Listed {
    fn saw(&mut self, read: Read, stat: Option<Stat>) {
        if let Some(stat) = stat {
            let ns = stat.mtime_ns.max(stat.ctime_ns);
            if self.newest.map_or(true, |(newest, _)| ns > newest) {
                self.newest = Some((ns, read));
            }
        }
    }
}

/// The read list appended to `out`, in [`Read`]'s order: the reads of the developer folder and
/// of xcrun, then, given `answer`, those of the folder it printed. `Err` names the read the
/// system refused.
fn reads<'f, M: Machine>(
    machine: &M,
    env: &XcrunEnv<'_>,
    answer: Option<&str>,
    plant: Option<SdkPlant>,
    out: &mut Vec<u8>,
    frame: &'f SdkStorage<'f>,
) -> Result<Listed, (Read, Unseen)> {
    let mut listed = Listed { newest: None, answer_there: false };
    let stat = |read: Read, path: &str, follow: bool| {
        machine.stat(path, follow, frame).map_err(|unseen| (read, unseen))
    };
    let link =
        |read: Read, path: &str| machine.readlink(path, frame).map_err(|unseen| (read, unseen));
    if !(plant == Some(SdkPlant::SelectLinkUnread)) {
        let (status, target) =
            (stat(Read::SelectLink, SELECT_LINK, false)?, link(Read::SelectLink, SELECT_LINK)?);
        listed.saw(Read::SelectLink, status);
        segment(out, Read::SelectLink, |out| {
            put_stat(out, status);
            put_text(out, target);
        });
    }
    for (read, path) in
        [(Read::XcodeDefault, XCODE_DEFAULT), (Read::CommandLineTools, COMMAND_LINE_TOOLS)]
    {
        let status = stat(read, path, false)?;
        listed.saw(read, status);
        segment(out, read, |out| put_stat(out, status));
    }
    // The xcrun a spawn by name runs: the first executable file of that name on PATH.
    let mut found = None;
    for (index, entry) in env.path.unwrap_or("").split(':').enumerate() {
        let candidate =
            std::fmt::format(core::format_args!("{}/xcrun", entry.trim_end_matches('/')));
        if let Some(status) =
            stat(Read::Xcrun, candidate.as_str(), true)?.filter(Stat::executable_file)
        {
            found = Some((index, status));
            break;
        }
    }
    listed.saw(Read::Xcrun, found.map(|(_, status)| status));
    segment(out, Read::Xcrun, |out| {
        out.extend_from_slice(
            &u16::try_from(found.map_or(u16::MAX.into(), |(index, _)| index))
                .unwrap_or(u16::MAX)
                .to_le_bytes(),
        );
        put_stat(out, found.map(|(_, status)| status));
    });
    if let Some(answer) = answer {
        let answer = answer.trim_end_matches('/');
        let (status, target) = (stat(Read::Answer, answer, false)?, link(Read::Answer, answer)?);
        listed.saw(Read::Answer, status);
        listed.answer_there = status.is_some();
        segment(out, Read::Answer, |out| {
            put_stat(out, status);
            put_text(out, target);
        });
        let parent = answer
            .rsplit_once('/')
            .map_or("/", |(parent, _)| if parent.is_empty() { "/" } else { parent });
        let status = stat(Read::AnswerParent, parent, false)?;
        listed.saw(Read::AnswerParent, status);
        segment(out, Read::AnswerParent, |out| put_stat(out, status));
    }
    Ok(listed)
}

/// The first read of a list: its tag, its bytes, and the list after it; `None` when the
/// bytes do not hold a whole read.
fn next_segment(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = bytes.split_first()?;
    let len = usize::from(u16::from_le_bytes([*rest.first()?, *rest.get(1)?]));
    let payload = rest.get(2..2 + len)?;
    Some((tag, payload, &rest[2 + len..]))
}

/// Whether `list` is whole reads to its end.
fn whole_list(mut list: &[u8]) -> bool {
    while !list.is_empty() {
        match next_segment(list) {
            Some((_, _, rest)) => list = rest,
            None => return false,
        }
    }
    true
}

/// The first read whose bytes differ between the recorded list and today's; `None` when the
/// two are equal to their ends. A read on one side only, or bytes that are not whole, differ.
fn first_difference(mut recorded: &[u8], mut today: &[u8]) -> Option<Read> {
    loop {
        if recorded.is_empty() && today.is_empty() {
            return None;
        }
        match (next_segment(recorded), next_segment(today)) {
            (Some((a, x, after_a)), Some((b, y, after_b))) if a == b && x == y => {
                recorded = after_a;
                today = after_b;
            }
            (Some((tag, _, _)), _) | (None, Some((tag, _, _))) => {
                return Some(Read::of(tag).unwrap_or(Read::SelectLink));
            }
            // Bytes that are not whole on both sides: the first read stands for them.
            (None, None) => return Some(Read::SelectLink),
        }
    }
}

/// A record's answer and read list, when it is this form and of `key`.
fn decode(bytes: &[u8], key: ContentId) -> Result<(&str, &[u8]), Ask> {
    let header = 4 + 32 + 2;
    if bytes.len() < header || !bytes.starts_with(MAGIC) {
        return Err(Ask::OtherForm);
    }
    if bytes[4..36] != key.0 {
        return Err(Ask::OtherInputs);
    }
    let len = usize::from(u16::from_le_bytes([bytes[36], bytes[37]]));
    let answer = bytes
        .get(header..header + len)
        .and_then(|it| core::str::from_utf8(it).ok())
        .ok_or(Ask::OtherForm)?;
    let list = &bytes[header + len..];
    if !whole_list(list) {
        return Err(Ask::OtherForm);
    }
    Ok((answer, list))
}

/// xcrun's answer from the record whose read list reads equal today, else asked and recorded.
fn recorded<'f, M: Machine>(
    blaze_home: Option<&Path>,
    machine: &M,
    env: &XcrunEnv<'_>,
    plant: Option<SdkPlant>,
    frame: &'f SdkStorage<'f>,
) -> (Result<&'f str, XcrunFailed<'f>>, SdkHow) {
    let Some(home) = env.home.filter(|home| home.starts_with('/')) else {
        return ask(machine, env, plant, None, Ask::NoHome, frame);
    };
    if !path_absolute(env.path) {
        return ask(machine, env, plant, None, Ask::PathNotAbsolute, frame);
    }
    // The key, from the environment's text before anything is read (rule 65): it names the
    // record's file, so each environment reads and writes its own.
    let key = key_of(env, plant);
    let (place, why) = {
        let answers = match blaze_home {
            Some(dir) => Answers::in_home(dir),
            None => Answers::open(Path::new(home).join(blaze_paths::home::ROOT).as_path()),
        };
        let opened = match answers {
            Ok(answers) => Ok((answers, record_name(key))),
            Err(error) => Err(error),
        };
        match opened {
            Err(error) => (None, Ask::RecordUnread(error)),
            Ok((answers, name)) => {
                let why = match answers.read(&name, frame) {
                    Err(error) => Ask::RecordUnread(error),
                    Ok(None) => Ask::NoRecord,
                    // The record is validated before its answer is used: its form, its whole
                    // key, its whole list; then every read of the list today, the SDK folder's
                    // own status among them (an Xcode upgrade that removed it reads unequal).
                    Ok(Some(bytes)) => match decode(bytes, key) {
                        Err(why) => why,
                        Ok((answer, list)) => {
                            let mut today = Vec::new();
                            match reads(machine, env, Some(answer), plant, &mut today, frame) {
                                Err((read, Unseen { errno })) => Ask::Unseen { read, errno },
                                Ok(_) => match first_difference(list, &today) {
                                    None => return (Ok(answer), SdkHow::Recorded),
                                    Some(read) => Ask::Stale(read),
                                },
                            }
                        }
                    },
                };
                (Some((answers, name)), why)
            }
        }
    };
    ask(
        machine,
        env,
        plant,
        place.as_ref().map(|(answers, name)| (answers, name.as_path(), key)),
        why,
        frame,
    )
}

/// xcrun asked, and its answer recorded at `place` when the module's three conditions hold.
fn ask<'f, M: Machine>(
    machine: &M,
    env: &XcrunEnv<'_>,
    plant: Option<SdkPlant>,
    place: Option<(&Answers, &Path, ContentId)>,
    why: Ask,
    frame: &'f SdkStorage<'f>,
) -> (Result<&'f str, XcrunFailed<'f>>, SdkHow) {
    let wall_before = machine.wall_ns();
    let mut before = Vec::new();
    let pre = reads(machine, env, None, plant, &mut before, frame);
    let printed = match machine.xcrun(env, frame) {
        Ok(printed) => printed,
        Err(failed) => return (Err(failed), SdkHow::Asked { why, kept: Kept::XcrunFailed }),
    };
    let kept = match place {
        None => Kept::NoPlace,
        Some(place) => keep(
            machine,
            env,
            plant,
            place,
            (wall_before, pre.map(|_| ()), &before[..]),
            printed.trim(),
            frame,
        ),
    };
    (Ok(printed), SdkHow::Asked { why, kept })
}

/// Builds the `BSK2` record bytes for `answer` when the module's three conditions hold (reads
/// unchanged while xcrun ran, racy rule, answer folder present); returns `Err(Kept)` explaining
/// why the answer is not recorded otherwise (Rule 30: shared by [`keep`] and [`AsyncSdk`]).
#[expect(
    clippy::too_many_arguments,
    reason = "the record's inputs, each one handle or one read of xcrun's run"
)]
fn build_record_bytes<'f, M: Machine>(
    machine: &M,
    env: &XcrunEnv<'_>,
    plant: Option<SdkPlant>,
    key: ContentId,
    (wall_before, pre, before): (u64, Result<(), (Read, Unseen)>, &[u8]),
    answer: &str,
    frame: &'f SdkStorage<'f>,
) -> Result<Vec<u8>, Kept> {
    if let Err((read, Unseen { errno })) = pre {
        return Err(Kept::Unseen { read, errno });
    }
    if !answer.starts_with('/') {
        return Err(Kept::NotAbsolute);
    }
    let mut after = Vec::new();
    let listed = match reads(machine, env, Some(answer), plant, &mut after, frame) {
        Ok(listed) => listed,
        Err((read, Unseen { errno })) => return Err(Kept::Unseen { read, errno }),
    };
    // (1) the reads that do not depend on the answer did not move while xcrun ran.
    if let Some(read) = first_difference(before, after.get(..before.len()).unwrap_or(&after[..])) {
        return Err(Kept::Moved(read));
    }
    // (2) the racy rule.
    if let Some((_, read)) = listed.newest.filter(|(ns, _)| *ns >= wall_before) {
        return Err(Kept::Racy(read));
    }
    // (3) the folder is there.
    if !listed.answer_there {
        return Err(Kept::AnswerAbsent);
    }
    let mut record = Vec::with_capacity(4 + 32 + 2 + answer.len() + after.len());
    record.extend_from_slice(MAGIC);
    record.extend_from_slice(&key.0);
    record.extend_from_slice(&u16::try_from(answer.len()).unwrap_or(u16::MAX).to_le_bytes());
    record.extend_from_slice(answer.as_bytes());
    record.extend_from_slice(&after);
    Ok(record)
}

/// The record of `answer` written, when the reads before xcrun (`before`, from `wall_before`)
/// and after it allow (the module's three conditions); why not, else.
#[expect(
    clippy::too_many_arguments,
    reason = "the keep's inputs, each one handle or one read of xcrun's run"
)]
fn keep<'f, M: Machine>(
    machine: &M,
    env: &XcrunEnv<'_>,
    plant: Option<SdkPlant>,
    (answers, name, key): (&Answers, &Path, ContentId),
    pre_state: (u64, Result<(), (Read, Unseen)>, &[u8]),
    answer: &str,
    frame: &'f SdkStorage<'f>,
) -> Kept {
    let record = match build_record_bytes(machine, env, plant, key, pre_state, answer, frame) {
        Ok(record) => record,
        Err(why_not) => return why_not,
    };
    match answers.write(name, &record) {
        Ok(()) => Kept::Kept,
        Err(error) => Kept::Unwritten(error),
    }
}

/// The host: its file system, its xcrun, its wall clock reading (handed in as `wall_ns`).
pub struct Host {
    wall_ns: u64,
}

/// Ns since the epoch of a status's seconds and nanoseconds; 0 before it.
#[cfg(unix)]
fn ns_of(secs: i64, nanos: i64) -> u64 {
    u64::try_from(secs).map_or(0, |secs| {
        secs.saturating_mul(1_000_000_000).saturating_add(u64::try_from(nanos).unwrap_or(0))
    })
}

/// A read the system refused, by its error number (0 when it gave none).
fn unseen(error: &std::io::Error) -> Unseen {
    Unseen { errno: error.raw_os_error().and_then(|it| u16::try_from(it).ok()).unwrap_or(0) }
}

/// Whether `error` says the path is not there (or a folder on it is not a folder).
fn not_there(error: &std::io::Error) -> bool {
    matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory)
}

// The read list's reads go through std's `metadata`, `symlink_metadata` and `read_link`, as
// `settings` does: one `stat`/`lstat`/`readlink` each. bstd's `Meta` has no mode (xcrun's
// executable bit) and it reads no link's target, and its `Fs` reaches an absolute path only through a second driver
// (`Fs::home`); these are fixed absolute paths of the system, read at the command's edge.
// The records are bstd's ([`Answers`]).
impl Machine for Host {
    fn stat(
        &self,
        #[cfg_attr(not(unix), expect(unused_variables, reason = "macOS SDK stat is Unix-only"))]
        path: &str,
        #[cfg_attr(not(unix), expect(unused_variables, reason = "macOS SDK stat is Unix-only"))]
        follow: bool,
        _frame: &SdkStorage<'_>,
    ) -> Result<Option<Stat>, Unseen> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let read =
                if follow { std::fs::metadata(path) } else { std::fs::symlink_metadata(path) };
            match read {
                Ok(meta) => Ok(Some(Stat {
                    dev: meta.dev(),
                    ino: meta.ino(),
                    mode: meta.mode(),
                    mtime_ns: ns_of(meta.mtime(), meta.mtime_nsec()),
                    ctime_ns: ns_of(meta.ctime(), meta.ctime_nsec()),
                })),
                Err(error) if not_there(&error) => Ok(None),
                Err(error) => Err(unseen(&error)),
            }
        }
        #[cfg(not(unix))]
        {
            Err(Unseen { errno: rustix::io::Errno::NOSYS.raw_os_error() as u16 })
        }
    }

    fn readlink<'f>(
        &self,
        path: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<Option<&'f str>, Unseen> {
        match std::fs::read_link(path) {
            // A target that is not UTF-8 is held by its lossy form: equal targets give equal
            // text, and the link's own status is read beside it.
            Ok(target) => Ok(Some(held(frame, format_args!("{}", target.display())))),
            // Not there, or there and no link (EINVAL).
            Err(error) if not_there(&error) || error.kind() == std::io::ErrorKind::InvalidInput => {
                Ok(None)
            }
            Err(error) => Err(unseen(&error)),
        }
    }

    fn xcrun<'f>(
        &self,
        env: &XcrunEnv<'_>,
        frame: &'f SdkStorage<'f>,
    ) -> Result<&'f str, XcrunFailed<'f>> {
        xcrun(env, frame)
    }

    fn settings<'f>(&self, folder: &str, frame: &'f SdkStorage<'f>) -> Result<&'f str, Unread<'f>> {
        stamp(folder, SETTINGS, frame)
    }

    fn system_version<'f>(
        &self,
        folder: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<&'f str, Unread<'f>> {
        stamp(folder, SYSTEM_VERSION, frame)
    }

    fn wall_ns(&self) -> u64 {
        self.wall_ns
    }
}

/// `words` held in `frame`.
fn held<'f>(frame: &'f SdkStorage<'f>, words: core::fmt::Arguments<'_>) -> &'f str {
    frame.text(std::fmt::format(words))
}

/// Reads `<folder>/<file>` as UTF-8 text held in `frame`, distinguishing absence
/// (`ENOENT`/`ENOTDIR` -> `Ok(None)`) from real I/O or UTF-8 failures (`Err((path, why))`).
fn read_utf8_file<'f>(
    folder: &str,
    file: &str,
    frame: &'f SdkStorage<'f>,
) -> Result<Option<&'f str>, (&'f str, &'f str)> {
    let path = held(frame, format_args!("{folder}/{file}"));
    match std::fs::read(path) {
        Ok(bytes) => match core::str::from_utf8(&bytes) {
            Ok(text) => Ok(Some(frame.text(text))),
            Err(_) => Err((path, "it is not UTF-8")),
        },
        Err(error) if not_there(&error) => Ok(None),
        Err(error) => Err((path, held(frame, format_args!("{error}")))),
    }
}

/// The text of `<folder>/<file>` (an SDK's settings or build file), held in `frame`.
fn stamp<'f>(folder: &str, file: &str, frame: &'f SdkStorage<'f>) -> Result<&'f str, Unread<'f>> {
    match read_utf8_file(folder, file, frame) {
        Ok(Some(text)) => Ok(text),
        Ok(None) => Err(Unread { why: "No such file or directory (os error 2)" }),
        Err((_, why)) => Err(Unread { why }),
    }
}

/// What `xcrun --sdk macosx --show-sdk-path` printed, run by its deadline: started linked in a
/// group of its own, so a kill at the deadline ends all it started.
#[cfg(target_os = "macos")]
fn xcrun<'f>(env: &XcrunEnv<'_>, frame: &'f SdkStorage<'f>) -> Result<&'f str, XcrunFailed<'f>> {
    xcrun_process(env, frame)
}

/// Spawns `xcrun --sdk macosx --show-sdk-path` directly without requiring `&Cx` so both
/// [`xcrun`] and [`AsyncSdk`]'s background thread share one implementation (Rule 30).
#[cfg(target_os = "macos")]
fn xcrun_process<'f>(
    env: &XcrunEnv<'_>,
    frame: &'f SdkStorage<'f>,
) -> Result<&'f str, XcrunFailed<'f>> {
    use std::io::Read as _;

    use blaze_apple_sdk::{XCRUN, XCRUN_ARGS, XCRUN_DEADLINE};
    use blaze_core::linked::{Exit, Link, Piped, Waited, start_linked};
    use blaze_core::wait::Deadline;

    let failed = |words: core::fmt::Arguments<'_>| XcrunFailed::Failed { why: held(frame, words) };
    // Its whole environment, nothing else of this process's: the variables xcrun reads, the
    // list the record's key digests ([`XcrunEnv::vars`]).
    let mut vars = std::vec::Vec::new();
    for (name, value) in env.vars() {
        if let Some(value) = value {
            vars.push((std::ffi::OsString::from(name), std::ffi::OsString::from(value)));
        }
    }
    let command = blaze_core::Command {
        program: std::path::PathBuf::from(XCRUN),
        args: XCRUN_ARGS.iter().map(std::ffi::OsString::from).collect(),
        env: vars,
        dir: std::path::PathBuf::from("/"),
        stdin: std::vec::Vec::new(),
        sandbox: blaze_core::Sandbox::Off,
        memory: None,
    };
    let Piped { child, stdout: out, stderr: err } =
        start_linked(&command, &Link { inherit: &[], own_group: true })
            .map_err(|error| failed(format_args!("{error}")))?;
    let ended = child
        .wait_until(Deadline::at(XCRUN_DEADLINE))
        .map_err(|error| failed(format_args!("{error}")))?;
    let read = |fd: std::os::fd::OwnedFd| {
        let mut bytes = std::vec::Vec::new();
        std::fs::File::from(fd).read_to_end(&mut bytes).map(|_| bytes)
    };
    let exit = match ended {
        Waited::Running(child) => {
            child.kill_group().map_err(|error| failed(format_args!("{error}")))?;
            return Err(XcrunFailed::Expired { after: XCRUN_DEADLINE });
        }
        Waited::Ended(exit) => exit,
    };
    match exit {
        Exit::Signaled(signal) => Err(XcrunFailed::Signaled { signal }),
        Exit::Exited(0) => {
            let bytes =
                read(out).map_err(|error| failed(format_args!("reading its output: {error}")))?;
            core::str::from_utf8(&bytes)
                .map(|text| frame.text(text))
                .map_err(|_| XcrunFailed::NotText)
        }
        Exit::Exited(status) => {
            let bytes = read(err)
                .map_err(|error| failed(format_args!("reading its error stream: {error}")))?;
            Err(XcrunFailed::Exited {
                status,
                said: held(
                    frame,
                    format_args!("{}", std::string::String::from_utf8_lossy(&bytes).trim()),
                ),
            })
        }
    }
}

/// No xcrun off macOS: `SDKROOT` alone names an SDK there.
#[cfg(not(target_os = "macos"))]
fn xcrun<'f>(_env: &XcrunEnv<'_>, _frame: &'f SdkStorage<'f>) -> Result<&'f str, XcrunFailed<'f>> {
    Err(XcrunFailed::NotMacos)
}

#[cfg(not(target_os = "macos"))]
fn xcrun_process<'f>(
    _env: &XcrunEnv<'_>,
    _frame: &'f SdkStorage<'f>,
) -> Result<&'f str, XcrunFailed<'f>> {
    Err(XcrunFailed::NotMacos)
}

/// The xcrun record caches a location only. Recompute the native cache input even
/// on a recorded hit. Unlike a pinned archive, a local SDK may contain absolute
/// links into its installation. Refuse those rather than hash a host path.
pub fn darwin_tree_digest(folder: &str) -> std::io::Result<ContentId> {
    use std::fs;
    use std::io::{self, Read as _};
    use std::path::{Component, Path as HostPath};

    fn visit(
        root: &HostPath,
        dir: &HostPath,
        depth: u32,
        hash: &mut blaze_ids::Hasher,
        buffer: &mut [u8],
    ) -> io::Result<()> {
        // Match the directory and name limits of native_setting::hash_pinned_tree.
        if depth > 64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Darwin SDK directory depth exceeds 64",
            ));
        }
        let mut names = fs::read_dir(dir)?
            .map(|entry| entry.map(|item| item.file_name()))
            .collect::<io::Result<std::vec::Vec<_>>>()?;
        names.sort_unstable();
        for name in names {
            let path = dir.join(&name);
            let meta = fs::symlink_metadata(&path)?;
            let name = name.to_str().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("non-UTF-8 Darwin SDK entry {path:?}"),
                )
            })?;
            hash.part(name.as_bytes());
            if meta.is_dir() {
                hash.update(b"D");
                visit(root, &path, depth + 1, hash, buffer)?;
            } else if meta.is_symlink() {
                let target = fs::read_link(&path)?;
                if target.has_root()
                    || matches!(target.components().next(), Some(Component::Prefix(_)))
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("absolute Darwin SDK link {path:?}"),
                    ));
                }
                // A parent traversal can leave the SDK through an unkeyed redirect and
                // end inside again. Check each such step after resolving earlier aliases.
                let external = || {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("external Darwin SDK link {path:?}"),
                    )
                };
                let mut prefix = dir.to_path_buf();
                for step in target.components() {
                    prefix.push(step.as_os_str());
                    if step == Component::ParentDir && !fs::canonicalize(&prefix)?.starts_with(root)
                    {
                        return Err(external());
                    }
                }
                if !fs::canonicalize(&path)?.starts_with(root) {
                    return Err(external());
                }
                hash.update(b"L").part(target.as_os_str().as_encoded_bytes());
            } else if meta.is_file() {
                let mut file = fs::File::open(&path)?;
                let opened = file.metadata()?;
                let changed = || {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Darwin SDK file changed during hashing",
                    )
                };
                if !opened.is_file() || opened.len() != meta.len() {
                    return Err(changed());
                }
                let mut left = opened.len();
                hash.update(b"F").update(&left.to_le_bytes());
                loop {
                    let count = file.read(buffer)?;
                    if count == 0 {
                        break;
                    }
                    left = left
                        .checked_sub(u64::try_from(count).map_err(|_| changed())?)
                        .ok_or_else(changed)?;
                    hash.update(buffer.get(..count).ok_or_else(changed)?);
                }
                if left != 0 {
                    return Err(changed());
                }
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "special file in Darwin SDK",
                ));
            }
        }
        // A length-prefixed empty name ends a directory and cannot be an entry.
        hash.part(b"");
        Ok(())
    }

    let root = fs::canonicalize(folder)?;
    if root.to_str().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("non-UTF-8 Darwin SDK root {root:?}"),
        ));
    }
    for marker in [SETTINGS, SYSTEM_VERSION] {
        let path = fs::canonicalize(root.join(marker))?;
        if !path.starts_with(&root) || !fs::metadata(&path)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected regular Darwin SDK metadata inside SDK at {marker}"),
            ));
        }
    }
    let mut hash = blaze_ids::Hasher::new("blaze-cli Darwin SDK tree 1");
    visit(&root, &root, 0, &mut hash, &mut [0; 16384])?;
    Ok(hash.finish())
}

/// Resolves the macOS SDK for an `aarch64-apple-darwin` target:
/// 1. When `darwin_sysroot_env` (`BLAZE_SYSROOT_AARCH64_APPLE_DARWIN`) is set and non-empty, or
///    when running on a non-macOS host (cross-compiling to macOS from Linux!), resolves the pinned
///    Darwin sysroot via `BLAZE_SYSROOT_AARCH64_APPLE_DARWIN` / `~/.blaze/sysroots/aarch64-apple-darwin`
///    and `blaze_build_script::toolchain::cross_sysroot_pin` + `VerifiedPinnedSysroot` (verifying
///    SHA-256 when pinned in `pins/clang.json`). When `BLAZE_SYSROOT_AARCH64_APPLE_DARWIN` is unset
///    and `home` is set, invokes `ensure_sysroot` first to auto-fetch and SHA-256-verify Blaze's
///    public open-source Darwin sysroot if absent, then validates `SDKSettings.json` +
///    `SystemVersion.plist` so `.tbd` stubs and headers are ready with ZERO macOS syscalls or `xcrun`.
/// 2. Only when running natively on macOS (`host_is_macos`) with `BLAZE_SYSROOT_AARCH64_APPLE_DARWIN`
///    unset does this fall back to `SDKROOT` / `xcrun` (`native_fallback`).
pub fn resolve_darwin_sdk_on<'f, M: Machine>(
    host_is_macos: bool,
    darwin_sysroot_env: Option<&str>,
    home: Option<&str>,
    machine: &M,
    frame: &'f SdkStorage<'f>,
    ensure_sysroot: impl FnOnce(&str) -> Result<(), blaze_proc_macro::clang_shelf::ClangShelfError>,
    native_fallback: impl FnOnce() -> (Result<Sdk<'f>, SdkRefused<'f>>, Option<&'static str>),
) -> (Result<Sdk<'f>, SdkRefused<'f>>, Option<&'static str>) {
    const DARWIN_TRIPLE: &str = "aarch64-apple-darwin";
    let has_env_override =
        darwin_sysroot_env.map_or(false, |v| !v.trim_end_matches('/').is_empty());
    if host_is_macos && !has_env_override {
        return native_fallback();
    }
    if let Some(home_dir) =
        home.filter(|dir| !has_env_override && !dir.trim_end_matches('/').is_empty())
    {
        if let Err(err) = ensure_sysroot(home_dir) {
            let msg = frame.text(std::fmt::format(core::format_args!("{err}")).as_str());
            return (Err(SdkRefused::Neither { xcrun: XcrunFailed::Failed { why: msg } }), None);
        }
    }
    let (candidate_str, source) =
        match blaze_proc_macro::native_setting::resolve_verified_pinned_sysroot(
            DARWIN_TRIPLE,
            darwin_sysroot_env,
            home,
        ) {
            Ok((real_path, _digest, source)) => (frame.text(real_path.as_str()), source),
            Err(err) => {
                let msg = frame.text(std::fmt::format(core::format_args!("{err}")).as_str());
                return (
                    Err(SdkRefused::Neither { xcrun: XcrunFailed::Failed { why: msg } }),
                    None,
                );
            }
        };
    let sdk = blaze_apple_sdk::resolve(
        Some(candidate_str),
        || Err(XcrunFailed::NotMacos),
        |folder| machine.settings(folder, frame),
        |folder| machine.system_version(folder, frame),
    );
    let sdk = match sdk {
        Ok(sdk) => Ok(sdk),
        Err(SdkRefused::SdkRoot { value, why }) => {
            let detail = std::fmt::format(core::format_args!(
                "pinned Darwin sysroot for `{DARWIN_TRIPLE}` at `{value}` ({}) is invalid: {why}; set `BLAZE_SYSROOT_AARCH64_APPLE_DARWIN` or install a macOS SDK at `~/.blaze/sysroots/{DARWIN_TRIPLE}`",
                source.as_str(),
            ));
            Err(SdkRefused::Neither {
                xcrun: XcrunFailed::Failed { why: frame.text(detail.as_str()) },
            })
        }
        Err(other) => Err(other),
    };
    let phase = Some("open checkout: the macOS SDK (pinned Darwin sysroot, its settings read)");
    (sdk, phase)
}

/// Host entry point for [`resolve_darwin_sdk_on`]: uses `cfg!(target_os = "macos")`,
/// [`blaze_proc_macro::clang_shelf::ensure_cross_sysroot`], and `Host`.
pub fn resolve_darwin_sdk_for_target<'f>(
    darwin_sysroot_env: Option<&str>,
    home: Option<&str>,
    shelf_mode: blaze_proc_macro::clang_shelf::ShelfMode,
    wall_ns: u64,
    frame: &'f SdkStorage<'f>,
    native_fallback: impl FnOnce() -> (Result<Sdk<'f>, SdkRefused<'f>>, Option<&'static str>),
) -> (Result<Sdk<'f>, SdkRefused<'f>>, Option<&'static str>) {
    resolve_darwin_sdk_on(
        cfg!(target_os = "macos"),
        darwin_sysroot_env,
        home,
        &Host { wall_ns },
        frame,
        |home_dir| {
            blaze_proc_macro::clang_shelf::ensure_cross_sysroot(
                blaze_proc_macro::clang_shelf::EnsureCrossSysrootOpts {
                    home: home_dir,
                    target: "aarch64-apple-darwin",
                    mode: shelf_mode,
                },
                None,
            )
            .map(|_| ())
        },
        native_fallback,
    )
}

/// What the edge read of the command's environment for Linux host sysroot resolution (`PATH`,
/// `NIX_CFLAGS_COMPILE`, and `NIX_LDFLAGS`). Never reads ambient process environment directly (rule 75).
#[derive(Clone, Copy, Default)]
pub struct LinuxSysrootEnv<'e> {
    pub path: Option<&'e str>,
    pub nix_cflags_compile: Option<&'e str>,
    pub nix_ldflags: Option<&'e str>,
}

#[cfg(all(target_pointer_width = "64", not(mblaze)))]
const _: () = assert!(core::mem::size_of::<LinuxSysrootEnv<'_>>() == 48);

/// Resolved Linux host C library sysroot: header root (`include/features.h`) plus optional
/// split libc runtime link inputs (e.g. NixOS `/nix/store/<hash>-glibc-<ver>/lib`, ELF dynamic
/// linker path, and preserved `-rpath` directories from `nix-support/libc-ldflags` / `NIX_LDFLAGS`)
/// needed when process-tree steps compile, link, and execute probes against glibc.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LinuxHostSysroot<'f> {
    pub dir: &'f str,
    pub lib_dir: Option<&'f str>,
    pub dynamic_linker: Option<&'f str>,
    pub rpaths: &'f [&'f str],
}

#[cfg(all(target_pointer_width = "64", not(mblaze)))]
const _: () = assert!(core::mem::size_of::<LinuxHostSysroot<'_>>() == 64);

/// Resolved Linux host sysroot together with its canonical roots and 32-byte content identity
/// (`sdk_version` SHA-256) computed once at the command's edge for `Script` task keying and native
/// execution, and revalidated via [`ResolvedLinuxHost::verify_unchanged`] immediately before
/// committing native outputs so mid-run mutations on live host paths can never persist stale bytes
/// under the earlier key (Rule 21, Rule 25, Rule 75).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ResolvedLinuxHost<'f> {
    pub sysroot: LinuxHostSysroot<'f>,
    pub canonical_sdk: &'f str,
    pub sdk_extra: Option<&'f str>,
    pub sdk_lib: Option<&'f str>,
    pub sdk_gcc_lib: Option<&'f str>,
    pub sdk_dynamic_linker: Option<&'f str>,
    pub sdk_rpaths: &'f [&'f str],
    pub sdk_extra_reads: &'f [&'f str],
    pub sdk_version: &'f str,
    pub id: [u8; 32],
}

#[cfg(all(target_pointer_width = "64", not(mblaze)))]
const _: () = assert!(core::mem::size_of::<ResolvedLinuxHost<'_>>() == 224);

impl<'f> ResolvedLinuxHost<'f> {
    /// Borrows this already-verified Linux host sysroot record for
    /// `native_setting::command_native_setting_from_resolved_linux`.
    pub fn as_setting(&self) -> blaze_proc_macro::native_setting::ResolvedLinuxSetting<'f> {
        blaze_proc_macro::native_setting::ResolvedLinuxSetting {
            sdk: self.canonical_sdk,
            sdk_extra: self.sdk_extra,
            sdk_lib: self.sdk_lib,
            sdk_gcc_lib: self.sdk_gcc_lib,
            sdk_dynamic_linker: self.sdk_dynamic_linker,
            sdk_rpaths: self.sdk_rpaths,
            sdk_extra_reads: self.sdk_extra_reads,
            sdk_version: self.sdk_version,
        }
    }

    /// Copies this resolved Linux host sysroot record into `frame` so shared worker state can
    /// revalidate it before committing native build-script outputs.
    pub fn within<'g>(&self, frame: &'g SdkStorage<'g>) -> ResolvedLinuxHost<'g> {
        let paths =
            |items: &[&str]| frame.paths(items.iter().map(|path| frame.text(*path)).collect());
        ResolvedLinuxHost {
            sysroot: LinuxHostSysroot {
                dir: frame.text(self.sysroot.dir),
                lib_dir: self.sysroot.lib_dir.map(|s| frame.text(s)),
                dynamic_linker: self.sysroot.dynamic_linker.map(|s| frame.text(s)),
                rpaths: paths(self.sysroot.rpaths),
            },
            canonical_sdk: frame.text(self.canonical_sdk),
            sdk_extra: self.sdk_extra.map(|s| frame.text(s)),
            sdk_lib: self.sdk_lib.map(|s| frame.text(s)),
            sdk_gcc_lib: self.sdk_gcc_lib.map(|s| frame.text(s)),
            sdk_dynamic_linker: self.sdk_dynamic_linker.map(|s| frame.text(s)),
            sdk_rpaths: paths(self.sdk_rpaths),
            sdk_extra_reads: paths(self.sdk_extra_reads),
            sdk_version: frame.text(self.sdk_version),
            id: self.id,
        }
    }

    /// Re-hashes the live Linux host sysroot immediately before committing outputs, failing if
    /// any hashed file, directory, or symlink changed since initial resolution.
    pub fn verify_unchanged<'a>(
        &self,
        host: &str,
    ) -> Result<(), blaze_proc_macro::native_setting::NativeSettingError<'a>> {
        let link = blaze_proc_macro::native_setting::LinuxLinkInputs {
            lib_dir: self.sysroot.lib_dir,
            dynamic_linker: self.sysroot.dynamic_linker,
            rpaths: self.sysroot.rpaths,
        };
        blaze_proc_macro::native_setting::verify_linux_sysroot_unchanged(
            self.sysroot.dir,
            link,
            host,
            self.id,
        )
    }
}

/// Computes the canonical roots and 32-byte content digest (`sdk_version` SHA-256) of a resolved
/// [`LinuxHostSysroot`] at the command's edge, retaining the inputs and digest in `frame` so
/// execution reuses the resolved paths and revalidates the digest before committing outputs.
pub fn linux_host_with_id<'f>(
    target_triple: &str,
    resolved: Result<Option<LinuxHostSysroot<'f>>, LinuxSysrootError<'f>>,
    frame: &'f SdkStorage<'f>,
) -> Result<Option<ResolvedLinuxHost<'f>>, &'f str> {
    let Some(sysroot) = resolved.map_err(|err| frame.text(err.to_string()))? else {
        return Ok(None);
    };
    let link = blaze_proc_macro::native_setting::LinuxLinkInputs {
        lib_dir: sysroot.lib_dir,
        dynamic_linker: sysroot.dynamic_linker,
        rpaths: sysroot.rpaths,
    };
    let keyed =
        blaze_proc_macro::native_setting::resolve_linux_sysroot(sysroot.dir, link, target_triple)
            .map_err(|err| frame.text(err.to_string()))?;
    let canonical_sdk = frame.text(keyed.sdk.as_str());
    let sdk_extra = keyed.sdk_extra.as_ref().map(|s| frame.text(s.as_str()));
    let sdk_lib = keyed.sdk_lib.as_ref().map(|s| frame.text(s.as_str()));
    let sdk_gcc_lib = keyed.sdk_gcc_lib.as_ref().map(|s| frame.text(s.as_str()));
    let sdk_dynamic_linker = keyed.sdk_dynamic_linker.as_ref().map(|s| frame.text(s.as_str()));
    let sdk_rpaths =
        frame.paths(keyed.sdk_rpaths.iter().map(|path| frame.text(path.as_str())).collect());
    let sdk_extra_reads =
        frame.paths(keyed.sdk_extra_reads.iter().map(|path| frame.text(path.as_str())).collect());
    let sdk_version = frame.text(keyed.sdk_version.as_str());
    Ok(Some(ResolvedLinuxHost {
        sysroot,
        canonical_sdk,
        sdk_extra,
        sdk_lib,
        sdk_gcc_lib,
        sdk_dynamic_linker,
        sdk_rpaths,
        sdk_extra_reads,
        sdk_version,
        id: keyed.sdk_digest,
    }))
}

/// Why Linux host sysroot discovery failed on a concrete host path (rule 3, rule 19):
/// clean absence (`ENOENT`/`ENOTDIR`) is represented as `Ok(None)`, whereas permission errors,
/// I/O errors, non-UTF-8 wrapper files, and symlink loops stop discovery immediately naming the
/// broken path instead of silently falling back to another compiler or `/usr`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LinuxSysrootError<'f> {
    /// `stat` failed on `path` with an error other than absence (`ENOENT`/`ENOTDIR`).
    Stat { path: &'f str, errno: u16 },
    /// `readlink` failed on `path` with an error other than absence or `EINVAL`.
    Readlink { path: &'f str, errno: u16 },
    /// Resolving symlinks along `path` exceeded the POSIX hop cap (symlink loop).
    SymlinkLoop { path: &'f str },
    /// Reading `path` (e.g. `nix-support/libc-cflags`) failed with a real I/O or UTF-8 error.
    ReadFile { path: &'f str, why: &'f str },
}

impl fmt::Display for LinuxSysrootError<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LinuxSysrootError::Stat { path, errno } => write!(
                f,
                "{path}: stat failed while resolving the Linux host sysroot (os error {errno})"
            ),
            LinuxSysrootError::Readlink { path, errno } => write!(
                f,
                "{path}: readlink failed while resolving the Linux host sysroot (os error {errno})"
            ),
            LinuxSysrootError::SymlinkLoop { path } => write!(
                f,
                "{path}: too many levels of symbolic links while resolving the Linux host sysroot"
            ),
            LinuxSysrootError::ReadFile { path, why } => {
                write!(f, "{path}: could not read Linux host sysroot metadata: {why}")
            }
        }
    }
}

/// Host filesystem seam for resolving the Linux host sysroot (rule 75, rule 78).
pub trait LinuxHostFs {
    /// Whether `path` exists as a regular file (following symlinks): `Ok(false)` when absent
    /// or not a regular file; `Err` on real `stat` failures (`EACCES`, `ELOOP`, `EIO`, ...).
    fn has_file<'f>(
        &self,
        path: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<bool, LinuxSysrootError<'f>>;
    /// Symlink target of `path`: `Ok(None)` when absent or not a symlink (`EINVAL`); `Err` on
    /// real `readlink` failures.
    fn readlink<'f>(
        &self,
        path: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<Option<&'f str>, LinuxSysrootError<'f>>;
    /// UTF-8 text of `<folder>/<file>`: `Ok(None)` when absent (`ENOENT`/`ENOTDIR`); `Err` on
    /// real I/O errors or non-UTF-8 bytes.
    fn read_text<'f>(
        &self,
        folder: &str,
        file: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<Option<&'f str>, LinuxSysrootError<'f>>;
}

impl LinuxHostFs for Host {
    fn has_file<'f>(
        &self,
        path: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<bool, LinuxSysrootError<'f>> {
        match <Self as Machine>::stat(self, path, true, frame) {
            Ok(Some(st)) => Ok(st.mode & 0o170_000 == 0o100_000),
            Ok(None) => Ok(false),
            Err(Unseen { errno }) => Err(LinuxSysrootError::Stat { path: frame.text(path), errno }),
        }
    }

    fn readlink<'f>(
        &self,
        path: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<Option<&'f str>, LinuxSysrootError<'f>> {
        match <Self as Machine>::readlink(self, path, frame) {
            Ok(target) => Ok(target),
            Err(Unseen { errno }) => {
                Err(LinuxSysrootError::Readlink { path: frame.text(path), errno })
            }
        }
    }

    fn read_text<'f>(
        &self,
        folder: &str,
        file: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<Option<&'f str>, LinuxSysrootError<'f>> {
        read_utf8_file(folder, file, frame)
            .map_err(|(path, why)| LinuxSysrootError::ReadFile { path, why })
    }
}

/// Resolves the Linux host C library sysroot root directory (holding `include/features.h`) on
/// this machine using only injected edge environment values (`PATH`, `NIX_CFLAGS_COMPILE`):
/// 1. Fast FHS check: `/usr/include/features.h` -> `Ok(Some("/usr"))`.
/// 2. Nix `NIX_CFLAGS_COMPILE`: first `-isystem`/`-idirafter <root>/include` whose
///    `<root>/include/features.h` exists -> `Ok(Some("<root>"))`.
/// 3. NixOS `cc`/`clang`/`gcc` on `PATH`: resolve symlink chain (`realpath`) and read
///    `<cc_parent>/../nix-support/libc-cflags`, taking the first `-idirafter`/`-isystem`
///    `<root>/include` whose `<root>/include/features.h` exists -> `Ok(Some("<root>"))`.
/// 4. Clean absence -> `Ok(None)` (callers fall back to `LINUX_HOST_SYSROOT_DIR` so
///    `NativeSettingError::NoSdk` reports the missing sysroot cleanly). Real I/O, permission,
///    symlink-loop, or non-UTF-8 errors stop discovery immediately and return `Err(...)`.
pub fn resolve_linux_host_sysroot<'f>(
    env: &LinuxSysrootEnv<'_>,
    frame: &'f SdkStorage<'f>,
) -> Result<Option<LinuxHostSysroot<'f>>, LinuxSysrootError<'f>> {
    resolve_linux_host_sysroot_on(&Host { wall_ns: 0 }, env, frame)
}

/// Resolved split NixOS libc runtime link inputs discovered beside a Nix wrapper or in
/// `NIX_LDFLAGS` / `propagated-build-inputs`.
struct NixLinkMeta<'f> {
    lib_dir: Option<&'f str>,
    dynamic_linker: Option<&'f str>,
    rpaths: &'f [&'f str],
}

#[cfg(all(target_pointer_width = "64", not(mblaze)))]
const _: () = assert!(core::mem::size_of::<NixLinkMeta<'_>>() == 48);

/// Resolves split NixOS glibc runtime link inputs (`lib_dir` holding `crt1.o`/`libc.so`, ELF
/// `dynamic_linker` from `nix-support/dynamic-linker` or `libc-ldflags`/`NIX_LDFLAGS`, and
/// preserved `-rpath` directories from `nix-support/libc-ldflags`/`NIX_LDFLAGS`). Clean absence
/// returns empty optional fields; real I/O, UTF-8, or `stat` failures stop discovery immediately.
fn resolve_nix_link_meta<'f, H: LinuxHostFs>(
    host: &H,
    wrapper_root: Option<&str>,
    sdk_dir: &str,
    nix_ldflags: Option<&str>,
    frame: &'f SdkStorage<'f>,
) -> Result<NixLinkMeta<'f>, LinuxSysrootError<'f>> {
    use blaze_build_script::toolchain::{
        for_each_nix_lib_candidate, for_each_nix_rpath_in_flags, nix_dynamic_linker_in_flags,
    };

    let has_libc_link_inputs = |lib_dir: &str| -> Result<bool, LinuxSysrootError<'f>> {
        let crt1 = std::fmt::format(core::format_args!("{lib_dir}/crt1.o"));
        if host.has_file(crt1.as_str(), frame)? {
            return Ok(true);
        }
        let libc_so = std::fmt::format(core::format_args!("{lib_dir}/libc.so"));
        host.has_file(libc_so.as_str(), frame)
    };

    let first_lib_in_flags = |flags: &str| -> Result<Option<&'f str>, LinuxSysrootError<'f>> {
        let mut found: Option<&'f str> = None;
        let mut failed: Option<LinuxSysrootError<'f>> = None;
        for_each_nix_lib_candidate(flags, |dir| {
            if found.is_some() || failed.is_some() {
                return;
            }
            match has_libc_link_inputs(dir) {
                Ok(true) => found = Some(frame.text(dir)),
                Ok(false) => {}
                Err(error) => failed = Some(error),
            }
        });
        if let Some(error) = failed {
            return Err(error);
        }
        Ok(found)
    };

    let mut lib_dir: Option<&'f str> = None;
    let mut dynamic_linker: Option<&'f str> = None;
    let mut rpaths: Vec<&'f str> = Vec::new();
    let mut collect_rpaths = |flags: &str| {
        for_each_nix_rpath_in_flags(flags, |dir| {
            if !rpaths.iter().any(|seen| *seen == dir) {
                rpaths.push(frame.text(dir));
            }
        });
    };

    if let Some(wrapper) = wrapper_root {
        if let Some(crt_flags) = host.read_text(wrapper, "nix-support/libc-crt1-cflags", frame)? {
            lib_dir = first_lib_in_flags(crt_flags)?;
        }
        if let Some(libc_ld) = host.read_text(wrapper, "nix-support/libc-ldflags", frame)? {
            if lib_dir.is_none() {
                lib_dir = first_lib_in_flags(libc_ld)?;
            }
            if let Some(dyn_path) = nix_dynamic_linker_in_flags(libc_ld) {
                if host.has_file(dyn_path, frame)? {
                    dynamic_linker = Some(frame.text(dyn_path));
                }
            }
            collect_rpaths(libc_ld);
        }
        if dynamic_linker.is_none() {
            if let Some(dyn_text) = host.read_text(wrapper, "nix-support/dynamic-linker", frame)? {
                let trimmed = dyn_text.trim();
                if trimmed.starts_with('/') && host.has_file(trimmed, frame)? {
                    dynamic_linker = Some(frame.text(trimmed));
                }
            }
        }
        if lib_dir.is_none() {
            if let Some(orig) = host.read_text(wrapper, "nix-support/orig-libc", frame)? {
                let trimmed = orig.trim().trim_end_matches('/');
                if trimmed.starts_with('/') && trimmed.len() > 1 {
                    let candidate = std::fmt::format(core::format_args!("{trimmed}/lib"));
                    if has_libc_link_inputs(candidate.as_str())? {
                        lib_dir = Some(frame.text(candidate.as_str()));
                    }
                }
            }
        }
    }

    if let Some(ldflags) = nix_ldflags {
        if lib_dir.is_none() {
            lib_dir = first_lib_in_flags(ldflags)?;
        }
        if dynamic_linker.is_none() {
            if let Some(dyn_path) = nix_dynamic_linker_in_flags(ldflags) {
                if host.has_file(dyn_path, frame)? {
                    dynamic_linker = Some(frame.text(dyn_path));
                }
            }
        }
        collect_rpaths(ldflags);
    }

    if lib_dir.is_none() {
        if let Some(propagated) =
            host.read_text(sdk_dir, "nix-support/propagated-build-inputs", frame)?
        {
            for token in propagated.split_ascii_whitespace() {
                let trimmed = token.trim_end_matches('/');
                if !trimmed.starts_with('/') || trimmed.len() <= 1 {
                    continue;
                }
                let candidate = std::fmt::format(core::format_args!("{trimmed}/lib"));
                if has_libc_link_inputs(candidate.as_str())? {
                    lib_dir = Some(frame.text(candidate.as_str()));
                    break;
                }
            }
        }
    }

    Ok(NixLinkMeta { lib_dir, dynamic_linker, rpaths: frame.paths(rpaths) })
}

/// [`resolve_linux_host_sysroot`] over an injectable [`LinuxHostFs`] seam (rule 78).
pub fn resolve_linux_host_sysroot_on<'f, H: LinuxHostFs>(
    host: &H,
    env: &LinuxSysrootEnv<'_>,
    frame: &'f SdkStorage<'f>,
) -> Result<Option<LinuxHostSysroot<'f>>, LinuxSysrootError<'f>> {
    use blaze_build_script::toolchain::{
        LINUX_HOST_SYSROOT_DIR, LINUX_HOST_SYSROOT_MARKER, for_each_nix_sysroot_candidate,
    };

    let has_marker = |root: &str| -> Result<bool, LinuxSysrootError<'f>> {
        let path = std::fmt::format(core::format_args!("{root}/{LINUX_HOST_SYSROOT_MARKER}"));
        host.has_file(path.as_str(), frame)
    };

    // 1. Standard FHS Linux (`/usr/include/features.h`).
    if has_marker(LINUX_HOST_SYSROOT_DIR)? {
        return Ok(Some(LinuxHostSysroot {
            dir: LINUX_HOST_SYSROOT_DIR,
            lib_dir: None,
            dynamic_linker: None,
            rpaths: &[],
        }));
    }

    let first_candidate = |flags: &str| -> Result<Option<&'f str>, LinuxSysrootError<'f>> {
        let mut found: Option<&'f str> = None;
        let mut failed: Option<LinuxSysrootError<'f>> = None;
        for_each_nix_sysroot_candidate(flags, |root| {
            if found.is_some() || failed.is_some() {
                return;
            }
            match has_marker(root) {
                Ok(true) => found = Some(frame.text(root)),
                Ok(false) => {}
                Err(error) => failed = Some(error),
            }
        });
        if let Some(error) = failed {
            return Err(error);
        }
        Ok(found)
    };

    // 2. `NIX_CFLAGS_COMPILE` (e.g. `nix develop` / Nix build shells).
    if let Some(cflags) = env.nix_cflags_compile {
        if let Some(dir) = first_candidate(cflags)? {
            let meta = resolve_nix_link_meta(host, None, dir, env.nix_ldflags, frame)?;
            return Ok(Some(LinuxHostSysroot {
                dir,
                lib_dir: meta.lib_dir,
                dynamic_linker: meta.dynamic_linker,
                rpaths: meta.rpaths,
            }));
        }
    }

    // 3. NixOS wrapped C compiler on `PATH` (`<realpath(cc)>/../../nix-support/libc-cflags`).
    if let Some(path_env) = env.path {
        for tool in ["cc", "clang", "gcc"] {
            for entry in path_env.split(':') {
                if !entry.starts_with('/') {
                    continue;
                }
                let trimmed = entry.trim_end_matches('/');
                let bin = std::fmt::format(core::format_args!("{trimmed}/{tool}"));
                if !host.has_file(bin.as_str(), frame)? {
                    continue;
                }
                let real = realpath_on(host, bin.as_str(), frame)?;
                let Some((bin_dir, _)) = real.rsplit_once('/') else {
                    continue;
                };
                let Some((wrapper_root, _)) = bin_dir.rsplit_once('/') else {
                    continue;
                };
                if wrapper_root.is_empty() {
                    continue;
                }
                let Some(libc_cflags) =
                    host.read_text(wrapper_root, "nix-support/libc-cflags", frame)?
                else {
                    continue;
                };
                if let Some(dir) = first_candidate(libc_cflags)? {
                    let meta = resolve_nix_link_meta(
                        host,
                        Some(wrapper_root),
                        dir,
                        env.nix_ldflags,
                        frame,
                    )?;
                    return Ok(Some(LinuxHostSysroot {
                        dir,
                        lib_dir: meta.lib_dir,
                        dynamic_linker: meta.dynamic_linker,
                        rpaths: meta.rpaths,
                    }));
                }
            }
        }
    }

    Ok(None)
}

/// Resolves symlinks along an absolute path using `host.readlink`, capped at 40 hops
/// (POSIX `SYMLOOP_MAX`) to guard against symlink cycles.
fn realpath_on<'f, H: LinuxHostFs>(
    host: &H,
    raw: &str,
    frame: &'f SdkStorage<'f>,
) -> Result<&'f str, LinuxSysrootError<'f>> {
    const MAX_HOPS: usize = 40;
    let raw_held = frame.text(raw);
    if !raw_held.starts_with('/') {
        return Ok(raw_held);
    }
    let components = raw_held.split('/').count();
    let mut resolved: Vec<&'f str> = Vec::with_capacity(components);
    let mut pending: Vec<&'f str> = Vec::with_capacity(components);
    for seg in raw_held.split('/').rev() {
        if !seg.is_empty() {
            pending.push(seg);
        }
    }
    let mut hops = 0usize;
    while let Some(seg) = pending.pop() {
        if seg == "." {
            continue;
        }
        if seg == ".." {
            let _ = resolved.pop();
            continue;
        }
        resolved.push(seg);
        let mut candidate = String::new();
        for part in resolved.iter() {
            candidate.push('/');
            candidate.push_str(part);
        }
        if let Some(target) = host.readlink(candidate.as_str(), frame)? {
            hops += 1;
            if hops > MAX_HOPS {
                return Err(LinuxSysrootError::SymlinkLoop { path: raw_held });
            }
            let _ = resolved.pop();
            if target.starts_with('/') {
                resolved.clear();
            }
            for next in target.split('/').rev() {
                if !next.is_empty() {
                    pending.push(next);
                }
            }
        }
    }
    if resolved.is_empty() {
        return Ok("/");
    }
    let mut out = String::new();
    for part in resolved.iter() {
        out.push('/');
        out.push_str(part);
    }
    Ok(frame.text(out.as_str()))
}

/// The way the host finds the SDK with `SDKROOT` unset: recorded on macOS; elsewhere xcrun's
/// refusal at once (there is none to record).
pub const SHIPPED: SdkFrom =
    if cfg!(target_os = "macos") { SdkFrom::Recorded } else { SdkFrom::Xcrun };

// ---- async background `xcrun` resolution (`AsyncSdk`) --------------------------------------

/// Bounded wall-clock wait when joining a background `xcrun` thread (`XCRUN_DEADLINE` = 20 s plus
/// headroom for reading `SDKSettings.json` / `SystemVersion.plist` and waking `Parker`; Rule 18).
const ASYNC_SDK_WAIT_BUDGET: core::time::Duration = core::time::Duration::from_secs(25);

/// Background-thread machine seam (no `&Cx`, `Send + 'static` so the worker thread can run
/// overlapped with `locate`/`Units`/`Outlines`/`fetch` and tests can inject deterministic fakes).
trait BgMachine: Send + 'static {
    fn stat(
        &self,
        path: &str,
        follow: bool,
        frame: &SdkStorage<'_>,
    ) -> Result<Option<Stat>, Unseen>;
    fn readlink<'f>(
        &self,
        path: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<Option<&'f str>, Unseen>;
    fn xcrun_bg<'f>(
        &self,
        env: &XcrunEnv<'_>,
        frame: &'f SdkStorage<'f>,
    ) -> Result<&'f str, XcrunFailed<'f>>;
    fn settings<'f>(&self, folder: &str, frame: &'f SdkStorage<'f>) -> Result<&'f str, Unread<'f>>;
    fn system_version<'f>(
        &self,
        folder: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<&'f str, Unread<'f>>;
    fn wall_ns(&self) -> u64;
}

impl BgMachine for Host {
    fn stat(
        &self,
        path: &str,
        follow: bool,
        frame: &SdkStorage<'_>,
    ) -> Result<Option<Stat>, Unseen> {
        <Host as Machine>::stat(self, path, follow, frame)
    }

    fn readlink<'f>(
        &self,
        path: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<Option<&'f str>, Unseen> {
        <Host as Machine>::readlink(self, path, frame)
    }

    fn xcrun_bg<'f>(
        &self,
        env: &XcrunEnv<'_>,
        frame: &'f SdkStorage<'f>,
    ) -> Result<&'f str, XcrunFailed<'f>> {
        xcrun_process(env, frame)
    }

    fn settings<'f>(&self, folder: &str, frame: &'f SdkStorage<'f>) -> Result<&'f str, Unread<'f>> {
        <Host as Machine>::settings(self, folder, frame)
    }

    fn system_version<'f>(
        &self,
        folder: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<&'f str, Unread<'f>> {
        <Host as Machine>::system_version(self, folder, frame)
    }

    fn wall_ns(&self) -> u64 {
        <Host as Machine>::wall_ns(self)
    }
}

/// Adapts any `&M` where `M: BgMachine` to [`Machine`] for reusing [`reads`] and
/// [`build_record_bytes`] without duplicating logic (Rule 30).
struct BgAsMachine<'m, M: BgMachine>(&'m M);

impl<M: BgMachine> Machine for BgAsMachine<'_, M> {
    fn stat(
        &self,
        path: &str,
        follow: bool,
        frame: &SdkStorage<'_>,
    ) -> Result<Option<Stat>, Unseen> {
        self.0.stat(path, follow, frame)
    }

    fn readlink<'f>(
        &self,
        path: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<Option<&'f str>, Unseen> {
        self.0.readlink(path, frame)
    }

    fn xcrun<'f>(
        &self,
        env: &XcrunEnv<'_>,
        frame: &'f SdkStorage<'f>,
    ) -> Result<&'f str, XcrunFailed<'f>> {
        self.0.xcrun_bg(env, frame)
    }

    fn settings<'f>(&self, folder: &str, frame: &'f SdkStorage<'f>) -> Result<&'f str, Unread<'f>> {
        self.0.settings(folder, frame)
    }

    fn system_version<'f>(
        &self,
        folder: &str,
        frame: &'f SdkStorage<'f>,
    ) -> Result<&'f str, Unread<'f>> {
        self.0.system_version(folder, frame)
    }

    fn wall_ns(&self) -> u64 {
        self.0.wall_ns()
    }
}

/// Owned copy of [`XcrunEnv`] that can move to the background `xcrun` thread.
struct OwnedXcrunEnv {
    path: Option<String>,
    developer_dir: Option<String>,
    home: Option<String>,
    toolchains: Option<String>,
}

impl OwnedXcrunEnv {
    fn from_env(env: XcrunEnv<'_>) -> Self {
        let copy = |v: Option<&str>| v.map(|s| String::from(s));
        Self {
            path: copy(env.path),
            developer_dir: copy(env.developer_dir),
            home: copy(env.home),
            toolchains: copy(env.toolchains),
        }
    }

    fn as_ref(&self) -> XcrunEnv<'_> {
        XcrunEnv {
            path: self.path.as_ref().map(|s| s.as_str()),
            developer_dir: self.developer_dir.as_ref().map(|s| s.as_str()),
            home: self.home.as_ref().map(|s| s.as_str()),
            toolchains: self.toolchains.as_ref().map(|s| s.as_str()),
        }
    }
}

/// Owned counterpart of [`XcrunFailed`] stored across threads until [`AsyncSdk::wait`] copies its
/// words into the caller's request [`SdkStorage`].
enum OwnedXcrunFailed {
    Failed(String),
    Exited { status: i32, said: String },
    Signaled { signal: i32 },
    Expired { after: core::time::Duration },
    NotText,
    NotMacos,
}

impl OwnedXcrunFailed {
    fn from_borrowed(failed: XcrunFailed<'_>) -> Self {
        match failed {
            XcrunFailed::Failed { why } => Self::Failed(String::from(why)),
            XcrunFailed::Exited { status, said } => {
                Self::Exited { status, said: String::from(said) }
            }
            XcrunFailed::Signaled { signal } => Self::Signaled { signal },
            XcrunFailed::Expired { after } => Self::Expired { after },
            XcrunFailed::NotText => Self::NotText,
            XcrunFailed::NotMacos => Self::NotMacos,
        }
    }

    fn into_frame<'f>(&self, frame: &'f SdkStorage<'f>) -> XcrunFailed<'f> {
        match self {
            Self::Failed(why) => XcrunFailed::Failed { why: frame.text(why.as_str()) },
            Self::Exited { status, said } => {
                XcrunFailed::Exited { status: *status, said: frame.text(said.as_str()) }
            }
            Self::Signaled { signal } => XcrunFailed::Signaled { signal: *signal },
            Self::Expired { after } => XcrunFailed::Expired { after: *after },
            Self::NotText => XcrunFailed::NotText,
            Self::NotMacos => XcrunFailed::NotMacos,
        }
    }
}

/// Completed background `xcrun` result stored inside [`AsyncSdkState::Ready`].
struct AsyncSdkDone {
    xcrun: Result<String, OwnedXcrunFailed>,
    settings: Option<Result<String, String>>,
    system_version: Option<Result<String, String>>,
    why: Ask,
    kept: Kept,
    pending_record: Option<(ContentId, Vec<u8>)>,
}

/// State machine guarded by [`parking_lot::Mutex`] inside [`AsyncSdkShared`].
enum AsyncSdkState {
    Pending,
    Ready(AsyncSdkDone),
}

/// Shared synchronization cell between the coordinator and the background `xcrun` thread.
struct AsyncSdkShared {
    state: parking_lot::Mutex<AsyncSdkState>,
    parker: blaze_core::wait::Parker,
}

enum AsyncSdkInner {
    /// Warm `sdk-answers` cache hit validated inline (`< 0.1 ms`, zero thread spawn).
    WarmRecorded { folder: String },
    /// No background `xcrun` started (`SDKROOT` set, non-macOS, simulated world, or `SdkFrom::Xcrun`).
    Inline,
    /// Background thread spawned on cold miss, overlapped with `locate`/`Units`/`Outlines`/`fetch`.
    Background { shared: std::sync::Arc<AsyncSdkShared>, wait_budget: core::time::Duration },
}

/// Non-blocking macOS SDK resolver: validates the warm `sdk-answers` record inline (`< 0.1 ms`,
/// zero thread spawn on warm cache) and on cold miss spawns a single background thread running
/// `xcrun` + reading `SDKSettings.json` & `SystemVersion.plist` overlapped with `locate`, `Units`,
/// `Outlines`, and `fetch`, joining cleanly via [`blaze_core::wait::Parker`] with a bounded
/// deadline (Rule 18) when [`AsyncSdk::wait`] is called (`0 ms` critical-path stall).
pub struct AsyncSdk {
    inner: AsyncSdkInner,
}

enum WarmProbe<'f> {
    Hit(&'f str),
    Miss {
        why: Ask,
        record_key: Option<ContentId>,
    },
    /// Unexpected host I/O error reading the record directly; delegate to `resolve_how` so
    /// `bstd`'s exact `RecordError` is reported (Rule 3).
    DeferToInline,
}

/// Checks whether a valid warm `sdk-answers` record already exists on disk (`< 0.1 ms`, zero
/// `xcrun` and zero thread spawn).
fn probe_warm_recorded<'f, M: Machine>(
    blaze_home: Option<&Path>,
    machine: &M,
    env: &XcrunEnv<'_>,
    frame: &'f SdkStorage<'f>,
) -> WarmProbe<'f> {
    let Some(home) = env.home.filter(|h| h.starts_with('/')) else {
        return WarmProbe::Miss { why: Ask::NoHome, record_key: None };
    };
    if !path_absolute(env.path) {
        return WarmProbe::Miss { why: Ask::PathNotAbsolute, record_key: None };
    }
    let key = key_of(env, None);
    let name = record_name(key);
    let bytes: Option<&'f [u8]> = match blaze_home {
        Some(dir) => match Answers::in_home(dir).and_then(|answers| answers.read(&name, frame)) {
            Ok(bytes) => bytes,
            Err(_) => return WarmProbe::DeferToInline,
        },
        None => {
            let full = Path::new(home).join(ANSWERS).join(&name);
            match read_sdk_record(&full, frame) {
                Ok(bytes) => bytes,
                Err(RecordError::NotARecord { len }) => {
                    return WarmProbe::Miss {
                        why: Ask::RecordUnread(RecordError::NotARecord { len }),
                        record_key: Some(key),
                    };
                }
                Err(_) => return WarmProbe::DeferToInline,
            }
        }
    };
    let Some(bytes) = bytes else {
        return WarmProbe::Miss { why: Ask::NoRecord, record_key: Some(key) };
    };
    let (answer, list) = match decode(bytes, key) {
        Ok(decoded) => decoded,
        Err(why) => return WarmProbe::Miss { why, record_key: Some(key) },
    };
    let mut today = Vec::new();
    match reads(machine, env, Some(answer), None, &mut today, frame) {
        Err((read, Unseen { errno })) => {
            WarmProbe::Miss { why: Ask::Unseen { read, errno }, record_key: Some(key) }
        }
        Ok(_) => match first_difference(list, &today) {
            None => WarmProbe::Hit(answer),
            Some(read) => WarmProbe::Miss { why: Ask::Stale(read), record_key: Some(key) },
        },
    }
}

/// Runs `xcrun`, prepares `BSK2` record bytes (if the 3 `keep` conditions hold), and reads
/// `SDKSettings.json` + `SystemVersion.plist` on the background worker thread.
fn run_background_probe<M: BgMachine>(
    machine: &M,
    env: &XcrunEnv<'_>,
    why: Ask,
    record_key: Option<ContentId>,
) -> AsyncSdkDone {
    let bg_frame = SdkStorage::new();
    let adapter = BgAsMachine(machine);
    let wall_before = machine.wall_ns();
    let mut before = Vec::new();
    let pre = reads(&adapter, env, None, None, &mut before, &bg_frame);
    let printed = match machine.xcrun_bg(env, &bg_frame) {
        Ok(printed) => printed,
        Err(failed) => {
            return AsyncSdkDone {
                xcrun: Err(OwnedXcrunFailed::from_borrowed(failed)),
                settings: None,
                system_version: None,
                why,
                kept: Kept::XcrunFailed,
                pending_record: None,
            };
        }
    };
    let trimmed = printed.trim();
    let (pending_record, kept) = match record_key {
        None => (None, Kept::NoPlace),
        Some(key) => match build_record_bytes(
            &adapter,
            env,
            None,
            key,
            (wall_before, pre.map(|_| ()), &before[..]),
            trimmed,
            &bg_frame,
        ) {
            Ok(rec) => (Some((key, rec)), Kept::Kept),
            Err(why_not) => (None, why_not),
        },
    };
    let (settings, system_version) = if trimmed.starts_with('/') {
        let s = match machine.settings(trimmed, &bg_frame) {
            Ok(text) => Ok(String::from(text)),
            Err(Unread { why }) => Err(String::from(why)),
        };
        let b = if s.is_ok() {
            Some(match machine.system_version(trimmed, &bg_frame) {
                Ok(text) => Ok(String::from(text)),
                Err(Unread { why }) => Err(String::from(why)),
            })
        } else {
            None
        };
        (Some(s), b)
    } else {
        (None, None)
    };
    AsyncSdkDone {
        xcrun: Ok(String::from(printed)),
        settings,
        system_version,
        why,
        kept,
        pending_record,
    }
}

impl AsyncSdk {
    /// Starts non-blocking macOS SDK resolution at checkout open (`edge_at`).
    ///
    /// - When `SDKROOT` is set, on non-macOS, under a simulated world, or with `SdkFrom::Xcrun`:
    ///   spawns 0 threads (`Inline`).
    /// - On macOS warm cache (`sdk-answers` hit): validates inline in `< 0.1 ms` with 0 thread spawns.
    /// - On macOS cold miss (`Ask::NoRecord` / `Ask::Stale` / etc.): spawns one background thread
    ///   (`"blaze-sdk-xcrun"`) overlapped with `locate`/`Units`/`Outlines`/`fetch`.
    pub fn start(
        blaze_home: Option<&Path>,
        sdkroot: Option<&str>,
        env: XcrunEnv<'_>,
        from: SdkFrom,
        wall_ns: u64,
    ) -> AsyncSdk {
        if !cfg!(target_os = "macos") || from != SdkFrom::Recorded {
            return AsyncSdk { inner: AsyncSdkInner::Inline };
        }
        Self::start_on(blaze_home, Host { wall_ns }, sdkroot, env, from, ASYNC_SDK_WAIT_BUDGET)
    }

    /// Injectable-machine core of [`AsyncSdk::start`], shared by production (`Host`) and tests.
    fn start_on<M: BgMachine>(
        blaze_home: Option<&Path>,
        machine: M,
        sdkroot: Option<&str>,
        env: XcrunEnv<'_>,
        from: SdkFrom,
        wait_budget: core::time::Duration,
    ) -> AsyncSdk {
        if sdkroot.map_or(false, |v| !v.is_empty()) || from != SdkFrom::Recorded {
            return AsyncSdk { inner: AsyncSdkInner::Inline };
        }
        let storage = SdkStorage::new();
        let (why, record_key) =
            match probe_warm_recorded(blaze_home, &BgAsMachine(&machine), &env, &storage) {
                WarmProbe::Hit(folder) => {
                    return AsyncSdk {
                        inner: AsyncSdkInner::WarmRecorded { folder: String::from(folder) },
                    };
                }
                WarmProbe::DeferToInline => return AsyncSdk { inner: AsyncSdkInner::Inline },
                WarmProbe::Miss { why, record_key } => (why, record_key),
            };

        let owned_env = OwnedXcrunEnv::from_env(env);
        let shared = std::sync::Arc::new(AsyncSdkShared {
            state: parking_lot::Mutex::new(AsyncSdkState::Pending),
            parker: blaze_core::wait::Parker::new(),
        });
        let worker_shared = std::sync::Arc::clone(&shared);
        let worker_why = why.clone();
        let spawned = std::thread::Builder::new()
            .name(std::string::String::from("blaze-sdk-xcrun"))
            .spawn(move || {
                let done = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let env_ref = owned_env.as_ref();
                    run_background_probe(&machine, &env_ref, worker_why.clone(), record_key)
                })) {
                    Ok(done) => done,
                    Err(payload) => {
                        let panic_text = if let Some(s) = payload.downcast_ref::<&'static str>() {
                            *s
                        } else if let Some(s) = payload.downcast_ref::<std::string::String>() {
                            s.as_str()
                        } else {
                            "background xcrun thread panicked"
                        };
                        let mut msg = String::new();
                        let _ = core::fmt::Write::write_fmt(
                            &mut msg,
                            format_args!("background xcrun worker panicked: {panic_text}"),
                        );
                        AsyncSdkDone {
                            xcrun: Err(OwnedXcrunFailed::Failed(msg)),
                            settings: None,
                            system_version: None,
                            why: worker_why,
                            kept: Kept::XcrunFailed,
                            pending_record: None,
                        }
                    }
                };
                {
                    let mut guard = worker_shared.state.lock();
                    *guard = AsyncSdkState::Ready(done);
                }
                worker_shared.parker.unpark();
            });
        if let Err(err) = spawned {
            let mut msg = String::new();
            let _ = core::fmt::Write::write_fmt(
                &mut msg,
                format_args!("failed to spawn background xcrun thread: {err}"),
            );
            let mut guard = shared.state.lock();
            *guard = AsyncSdkState::Ready(AsyncSdkDone {
                xcrun: Err(OwnedXcrunFailed::Failed(msg)),
                settings: None,
                system_version: None,
                why,
                kept: Kept::XcrunFailed,
                pending_record: None,
            });
        }
        AsyncSdk { inner: AsyncSdkInner::Background { shared, wait_budget } }
    }

    /// Returns `true` when a background `xcrun` thread was spawned (cold miss).
    #[cfg(test)]
    pub fn is_background(&self) -> bool {
        matches!(self.inner, AsyncSdkInner::Background { .. })
    }

    /// Joins the background `xcrun` resolution (if any) with a bounded deadline (Rule 18),
    /// publishes any newly built `BSK2` record via `bstd` (`Answers`), and returns the verified
    /// `Sdk<'f>` proof (Rule 74) plus [`SdkHow`].
    #[expect(
        clippy::too_many_arguments,
        reason = "matches resolve_how inputs for inline/publish paths"
    )]
    pub fn wait<'f>(
        &self,
        blaze_home: Option<&Path>,
        sdkroot: Option<&'f str>,
        env: &XcrunEnv<'_>,
        from: SdkFrom,
        wall_ns: u64,
        frame: &'f SdkStorage<'f>,
    ) -> (Result<Sdk<'f>, SdkRefused<'f>>, SdkHow) {
        self.wait_on(blaze_home, &Host { wall_ns }, sdkroot, env, from, frame)
    }

    /// Injectable-machine core of [`AsyncSdk::wait`], shared by production (`Host`) and tests.
    #[expect(
        clippy::too_many_arguments,
        reason = "matches resolve_how inputs plus injectable Machine"
    )]
    fn wait_on<'f, M: Machine>(
        &self,
        blaze_home: Option<&Path>,
        machine: &M,
        sdkroot: Option<&'f str>,
        env: &XcrunEnv<'_>,
        from: SdkFrom,
        frame: &'f SdkStorage<'f>,
    ) -> (Result<Sdk<'f>, SdkRefused<'f>>, SdkHow) {
        match &self.inner {
            AsyncSdkInner::Inline => {
                resolve_on_in_home(blaze_home, machine, sdkroot, env, from, None, frame)
            }
            AsyncSdkInner::WarmRecorded { folder } => {
                let folder_f = frame.text(folder.as_str());
                let sdk = blaze_apple_sdk::resolve(
                    None,
                    || Ok(folder_f),
                    |dir| machine.settings(dir, frame),
                    |dir| machine.system_version(dir, frame),
                );
                (sdk, SdkHow::Recorded)
            }
            AsyncSdkInner::Background { shared, wait_budget } => {
                use blaze_core::wait::{Clock as _, Deadline, Monotonic, Waited};

                let ready = matches!(*shared.state.lock(), AsyncSdkState::Ready(_));
                if !ready {
                    let clock = Monotonic::new();
                    let deadline = Deadline::after(clock.now(), *wait_budget);
                    loop {
                        if matches!(*shared.state.lock(), AsyncSdkState::Ready(_)) {
                            break;
                        }
                        match shared.parker.park("sdk: background xcrun", Some(deadline), &clock) {
                            Ok(Waited::Ready(())) => continue,
                            Ok(Waited::Deadline) => {
                                return (
                                    Err(SdkRefused::Neither {
                                        xcrun: XcrunFailed::Expired { after: *wait_budget },
                                    }),
                                    SdkHow::Asked { why: Ask::NoRecord, kept: Kept::XcrunFailed },
                                );
                            }
                            Err(err) => {
                                return (
                                    Err(SdkRefused::Neither {
                                        xcrun: XcrunFailed::Failed {
                                            why: held(frame, format_args!("{err}")),
                                        },
                                    }),
                                    SdkHow::Asked { why: Ask::NoRecord, kept: Kept::XcrunFailed },
                                );
                            }
                        }
                    }
                }

                // Copy prefetched strings into `frame` and take any pending record bytes under a
                // short lock (never held across `Answers::write` IO; Rule 12).
                let (xcrun_res, settings_res, sysver_res, why, mut kept, pending_record) = {
                    let mut guard = shared.state.lock();
                    let AsyncSdkState::Ready(done) = &mut *guard else {
                        return (
                            Err(SdkRefused::Neither {
                                xcrun: XcrunFailed::Failed {
                                    why: "background SDK result disappeared",
                                },
                            }),
                            SdkHow::Asked { why: Ask::NoRecord, kept: Kept::XcrunFailed },
                        );
                    };
                    let xcrun_res: Result<&'f str, XcrunFailed<'f>> = match &done.xcrun {
                        Ok(s) => Ok(frame.text(s.as_str())),
                        Err(err) => Err(err.into_frame(frame)),
                    };
                    let settings_res: Option<Result<&'f str, Unread<'f>>> =
                        done.settings.as_ref().map(|res| match res {
                            Ok(s) => Ok(frame.text(s.as_str())),
                            Err(w) => Err(Unread { why: frame.text(w.as_str()) }),
                        });
                    let sysver_res: Option<Result<&'f str, Unread<'f>>> =
                        done.system_version.as_ref().map(|res| match res {
                            Ok(s) => Ok(frame.text(s.as_str())),
                            Err(w) => Err(Unread { why: frame.text(w.as_str()) }),
                        });
                    (
                        xcrun_res,
                        settings_res,
                        sysver_res,
                        done.why.clone(),
                        done.kept.clone(),
                        done.pending_record.take(),
                    )
                };

                // Publish the `BSK2` record through `bstd` (`Answers`) outside the lock.
                if let Some((key, record_bytes)) = pending_record {
                    let opened = match blaze_home {
                        Some(dir) => Answers::in_home(dir),
                        None => match env.home.filter(|h| h.starts_with('/')) {
                            Some(home) => {
                                Answers::open(&Path::new(home).join(blaze_paths::home::ROOT))
                            }
                            None => {
                                kept = Kept::NoPlace;
                                Err(RecordError::NotARecord { len: 0 })
                            }
                        },
                    };
                    if !matches!(kept, Kept::NoPlace) {
                        kept = match opened.and_then(|answers| {
                            let name = record_name(key);
                            answers.write(&name, &record_bytes)
                        }) {
                            Ok(()) => Kept::Kept,
                            Err(err) => Kept::Unwritten(err),
                        };
                    }
                    let mut guard = shared.state.lock();
                    if let AsyncSdkState::Ready(done) = &mut *guard {
                        done.kept = kept.clone();
                    }
                }

                let sdk = blaze_apple_sdk::resolve(
                    None,
                    || xcrun_res,
                    |dir| match settings_res {
                        Some(res) => res,
                        None => machine.settings(dir, frame),
                    },
                    |dir| match sysver_res {
                        Some(res) => res,
                        None => machine.system_version(dir, frame),
                    },
                );
                (sdk, SdkHow::Asked { why, kept })
            }
        }
    }
}

#[cfg(test)]
mod record_tests {
    use super::{Answers, RECORD_MOST, RecordError, SdkStorage};
    use std::{fs, path::Path};

    #[test]
    fn records_are_bounded_and_names_stay_beneath_home() {
        let home = tempfile::tempdir().unwrap();
        let answers = Answers::open(home.path()).unwrap();
        let frame = SdkStorage::new();
        let name = Path::new("answer");
        assert!(answers.read(name, &frame).unwrap().is_none());
        answers.write(name, b"previous").unwrap();
        answers.write(name, b"current").unwrap();
        assert_eq!(answers.read(name, &frame).unwrap(), Some(b"current".as_slice()));
        assert!(matches!(answers.write(Path::new("../outside"), b"bad"), Err(RecordError::Fs(_))));
        assert!(matches!(answers.read(Path::new("../outside"), &frame), Err(RecordError::Fs(_))));
        fs::write(answers.dir.join(name), vec![0; RECORD_MOST as usize + 1]).unwrap();
        assert!(matches!(answers.read(name, &frame), Err(RecordError::NotARecord { .. })));
    }
}
