//! Shared process and operating-system helpers.

#![deny(unsafe_code)]
pub mod atomic;
pub mod boot;
pub mod busy;

// The records in flight: a per-key claim, its waiters, the cycle walk (parallel.md, end state).
pub mod claim_table;
pub mod create_process;
pub mod decimal;
pub mod fs;
pub mod handle;
pub mod home;
mod linked_types;
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "fcntl updates descriptor close-on-exec flags")]
mod net;
#[cfg(unix)]
mod process;
#[cfg(windows)]
#[path = "process/win_linked.rs"]
mod win_linked;
/// A process started linked to its parent: descriptors given, a group of its own, a wait by a
/// deadline and a kill of the whole group ([`linked::start_linked`]).
#[cfg(unix)]
pub use crate::process::linked;
/// Native Windows linked and detached child processes (`CreateProcessW` + `CreatePipe` +
/// `JobObject(KILL_ON_JOB_CLOSE)`), sharing the cross-platform value/error types from
/// `linked_types.rs`.
#[cfg(windows)]
pub mod linked {
    pub use crate::linked_types::{Exit, LinkError, LinkOp, OsError, Waited};
    pub use crate::win_linked::{LinkedChild, Started};
    pub mod channel {
        pub use crate::linked_types::{
            CHILD_FD, ChannelError, ChannelOp, ChannelReady, Message, PREFIX, PollReady, Read,
            WakePipe, Write, whole_messages,
        };
        pub use crate::win_linked::DeadlinePipe;
    }
    pub mod run {
        pub use crate::linked_types::{Input, Output, ParentDeath, Streams};
        pub use crate::win_linked::{RunLink, start_detached, start_run};
    }
}
/// Platform-independent linked-child and channel types on non-Unix, non-Windows targets (one home:
/// `linked_types.rs`).
#[cfg(not(any(unix, windows)))]
pub mod linked {
    pub use crate::linked_types::{Exit, LinkError, LinkOp, OsError, Waited};
    pub mod channel {
        pub use crate::linked_types::{
            CHILD_FD, ChannelError, ChannelOp, ChannelReady, Message, PREFIX, PollReady, Read,
            WakePipe, Write, whole_messages,
        };
    }
    pub mod run {
        pub use crate::linked_types::{Input, Output, ParentDeath, Streams};
    }
}
#[cfg_attr(unix, expect(unsafe_code, reason = "borrowed wake descriptor and signal handler state"))]
pub mod interrupt;
pub mod os;
#[cfg_attr(
    unix,
    expect(unsafe_code, reason = "Unix system calls, raw descriptors and aligned buffers")
)]
mod raw;
pub mod run_signals;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[expect(
    unsafe_code,
    reason = "a file mapped shared as atomic words; its waits are blaze_core::wait::wait_shared's"
)]
pub mod shared;
pub mod signal;
pub mod temp;
pub mod trust;
pub mod utf8;
pub mod wait;
use core::fmt;

pub use crate::boot::{Boot, NoBoot};
pub use crate::fs::Advice as MapAdvice;
pub use crate::handle::{Brand, with_brand};
/// `blaze_core::testing::os()`: a test's root of real-OS authority (the `testing` feature).
#[cfg(any(test, feature = "testing"))]
pub use crate::os::testing;
pub use crate::os::{Os, system_wall_ns_in};

/// A slash-separated relative file name, with no NUL or dot components.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct FileName(std::sync::Arc<str>);

const _: () = assert!(size_of::<FileName>() == 2 * size_of::<usize>());

impl FileName {
    /// `None` for a name that would leave the driver's root or names nothing.
    pub fn new(name: &str) -> Option<FileName> {
        // alloc: once per name made; its clones share it
        FileName::is_valid(name).then(|| FileName(name.into()))
    }

    /// Whether [`FileName::new`] takes `name`, without making one.
    pub(crate) fn is_valid(name: &str) -> bool {
        Self::validate(name).is_ok()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `self` is `dir` or under it.
    pub(crate) fn is_under(&self, dir: &FileName) -> bool {
        self.0 == dir.0 || self.0.strip_prefix(&*dir.0).is_some_and(|rest| rest.starts_with('/'))
    }

    /// The most bytes a joined name holds: Linux's `PATH_MAX`. A name relative to a driver's
    /// root past it can't be opened on any system blaze runs on, so [`FileName::join`] refuses
    /// it by name rather than leaving the open to fail.
    pub(crate) const JOINED_MOST: usize = 4096;

    /// `rest` beneath `self`: `self/rest`. Both are names already (relative, no `.` or `..`),
    /// so only a result past [`FileName::JOINED_MOST`] is refused.
    pub(crate) fn join(&self, rest: &FileName) -> Result<FileName, JoinError> {
        self.join_text(rest.as_str())
    }

    /// `rest`, text a caller was given (bstd's `Path::join`, a `beneath()` of fs), beneath
    /// `self`. Refused by name: an absolute `rest`, a `..` in it (it would climb out of
    /// `self`), an empty part or `.`, a NUL, Windows path syntax on Windows, and a result
    /// past [`FileName::JOINED_MOST`].
    pub(crate) fn join_text(&self, rest: &str) -> Result<FileName, JoinError> {
        Self::validate(rest)?;
        let len = self.0.len() + 1 + rest.len();
        if len > FileName::JOINED_MOST {
            return Err(JoinError::TooLong { len, most: FileName::JOINED_MOST });
        }
        // alloc: once per name made, as `FileName::new`.
        let joined = format!("{}/{rest}", self.0);
        Ok(FileName(joined.into()))
    }

    fn validate(rest: &str) -> Result<(), JoinError> {
        if rest.starts_with('/') {
            return Err(JoinError::Absolute);
        }
        if rest.contains('\0') {
            return Err(JoinError::Nul);
        }
        #[cfg(windows)]
        if rest.contains(['\\', ':']) {
            return Err(JoinError::WindowsSyntax);
        }
        for part in rest.split('/') {
            match part {
                ".." => return Err(JoinError::Parent),
                "" | "." => return Err(JoinError::EmptyPart),
                _ => {}
            }
        }
        Ok(())
    }
}

/// Why [`FileName::join`] or [`FileName::join_text`] made no name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum JoinError {
    /// The rest starts with `/`: a name is relative to the driver's root.
    Absolute,
    /// A part of the rest is `..`, which would leave the name it is joined to.
    Parent,
    /// A part of the rest is empty (`a//b`, a trailing `/`) or `.`.
    EmptyPart,
    /// The rest holds a NUL, which no system call takes in a name.
    Nul,
    /// A backslash or colon can change how Windows interprets the path.
    #[cfg(windows)]
    WindowsSyntax,
    /// The joined name is `len` bytes, past `most` ([`FileName::JOINED_MOST`]).
    TooLong { len: usize, most: usize },
}

impl fmt::Display for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JoinError::Absolute => f.write_str("FileName::join: the rest is absolute (starts with `/`); a name is relative to the driver's root"),
            JoinError::Parent => f.write_str("FileName::join: a part of the rest is `..`, which would climb out of the name it is joined to"),
            JoinError::EmptyPart => f.write_str("FileName::join: a part of the rest is empty or `.`"),
            JoinError::Nul => f.write_str("FileName::join: the rest holds a NUL"),
            #[cfg(windows)]
            JoinError::WindowsSyntax => f.write_str("FileName::join: a Windows name contains a backslash or colon"),
            JoinError::TooLong { len, most } => {
                write!(f, "FileName::join: the joined name is {len} bytes, past the {most} a name may hold")
            }
        }
    }
}

impl core::error::Error for JoinError {}

impl fmt::Display for FileName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FileName {
    /// The name as a path under `root`, the root of the driver that carries out its effects:
    /// how a driver writes a name for a person. A core prints its names as they are, relative
    /// to that root, which it does not know; where a core's message becomes one a person
    /// reads, the driver writes each name through this.
    pub(crate) fn under<'a>(&'a self, root: &'a std::path::Path) -> Under<'a> {
        Under { name: self, root }
    }
}

/// A directory an effect names as a whole ([`Effect::List`], [`Effect::SyncDir`]): the driver's
/// root itself, or a directory beneath it. A [`FileName`] is never empty, so the root has a
/// value of its own here: the folder a program was started in (bstd's driver root) is listed
/// and synced as any other, and nothing of its path is in the value, so none enters a key.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)] // clone: a refcount at most
pub enum DirName {
    /// The driver's root.
    Root,
    /// The directory of that name beneath it.
    Named(FileName),
}

impl DirName {
    /// The directory's name beneath the root; `None` for the root.
    pub fn name(&self) -> Option<&FileName> {
        match self {
            DirName::Root => None,
            DirName::Named(name) => Some(name),
        }
    }

    /// Whether `file` is beneath this directory, or is it.
    pub(crate) fn holds(&self, file: &FileName) -> bool {
        match self {
            DirName::Root => true,
            DirName::Named(dir) => file.is_under(dir),
        }
    }

    /// Where, in the name of a file beneath it, the part relative to it starts: past the
    /// directory's name and its `/`, or 0 for the root.
    pub(crate) fn start(&self) -> usize {
        match self {
            DirName::Root => 0,
            DirName::Named(dir) => dir.as_str().len() + 1,
        }
    }

    /// The name of `child`, one part, directly in this directory; `None` where it is no part
    /// of a name (an invalid [`FileName`] or a name containing a slash).
    pub(crate) fn child(&self, child: &str) -> Option<FileName> {
        if child.contains('/') {
            return None;
        }
        match self {
            DirName::Root => FileName::new(child),
            DirName::Named(dir) => {
                // alloc: once per name made, as `FileName::new`.
                let joined = format!("{dir}/{child}");
                FileName::new(&joined)
            }
        }
    }
}

impl From<FileName> for DirName {
    fn from(name: FileName) -> DirName {
        DirName::Named(name)
    }
}

/// The root is written `.`, as a person names the folder they are in.
impl fmt::Display for DirName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DirName::Root => f.write_str("."),
            DirName::Named(dir) => f.write_str(dir.as_str()),
        }
    }
}

/// A [`FileName`] written as a path under a root ([`FileName::under`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Under<'a> {
    name: &'a FileName,
    root: &'a std::path::Path,
}

impl fmt::Display for Under<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.root.join(self.name.as_str()).display())
    }
}

/// Chunks needed to hold `len`, including a final partial chunk. Zero width yields zero for empty
/// input and saturates for nonempty input, which no finite number of chunks can hold.
#[inline]
pub(crate) const fn chunks_for(len: usize, chunk: usize) -> usize {
    if len == 0 {
        0
    } else if chunk == 0 {
        usize::MAX
    } else {
        1 + (len - 1) / chunk
    }
}

/// Widen a native byte count or address into a driver word.
#[inline]
const fn wide_len(n: usize) -> u64 {
    n as u64
}

/// What of a file an [`Effect::Map`] maps.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Extent {
    /// All of it, at the length it has as it is mapped.
    Whole,
    /// `len` bytes at `at`, which lie inside the file.
    Range { at: u64, len: u64 },
}

/// How [`Effect::Lock`] takes a file's lock.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum LockMode {
    /// Held with any number of other shared locks, and with no exclusive one.
    Shared,
    /// Held alone.
    Exclusive,
}

/// A process to run. Paths outside the driver's root (a toolchain's, the C compiler's) are
/// absolute; everything the process may touch is in its [`Sandbox`].
#[derive(Clone, PartialEq, Eq, Debug)] // clone: in blaze-usercode's run `Spec`, once per spawn
pub struct Command {
    pub program: std::path::PathBuf,
    pub args: Vec<std::ffi::OsString>,
    /// The whole environment: nothing of the daemon's is inherited.
    pub env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    pub dir: std::path::PathBuf,
    pub stdin: Vec<u8>,
    pub sandbox: Sandbox,
    /// The most memory it may use, held by the system (a cgroup on Linux, a resource limit
    /// on macOS): the backstop behind admission's estimates.
    pub memory: Option<u64>,
}

/// What a spawned process may see and do. User code (build scripts, proc macros, tests) runs
/// in one always; [`Sandbox::Off`] is only for what `BLAZE_SANDBOX=off` or a documented
/// manifest opt-out says.
#[derive(Clone, PartialEq, Eq, Debug)] // clone: in a `Command` and blaze-usercode's confine `Spec`, once per spawn
pub enum Sandbox {
    Off,
    On {
        /// Read-only, with what is under them.
        read: Vec<std::path::PathBuf>,
        /// Writable, with what is under them: an `OUT_DIR`, a temporary directory.
        write: Vec<std::path::PathBuf>,
        network: bool,
        /// Whether to record what it read ([`Traced`]).
        trace: bool,
        /// Mach global names it may look up beyond the few every sandboxed process may (a
        /// rendezvous the daemon serves, `dev.blaze.inproc.<pid>`): on macOS each is an
        /// `(allow mach-lookup (global-name ..))` of its profile, and a name the profile can't
        /// say fails the spawn. Ignored on Linux and Windows, which have no Mach names.
        services: Vec<String>,
    },
}

/// A file, or a range of one, mapped read-only by [`Effect::Map`]: its bytes, which stay as
/// they are for as long as any clone of it lives (the store and the image only append to a file
/// or replace it by renaming another over it, never write its bytes in place or cut it).
#[derive(Clone)]
pub struct Mapping(std::sync::Arc<Held>);

/// Who keeps a [`Mapping`]'s bytes, dropped with its last clone.
enum Held {
    /// A file mapped by [`Effect::Map`].
    File(fs::Mapped),
    Owned(std::sync::Arc<dyn AsRef<[u8]> + Send + Sync>),
    /// Bytes copied into blocks of sixteen-byte alignment: an image's records need their buffer
    /// that aligned (`blaze_format::ALIGN`), as a mapped file's page is.
    Copied(raw::Aligned),
}

impl Mapping {
    pub fn owned(bytes: impl AsRef<[u8]> + Send + Sync + 'static) -> Self {
        Self(std::sync::Arc::new(Held::Owned(std::sync::Arc::new(bytes))))
    }

    pub(crate) fn file(mapped: fs::Mapped) -> Mapping {
        Mapping(std::sync::Arc::new(Held::File(mapped))) // alloc: one per file mapped, at open
    }

    /// `bytes` copied, starting on a sixteen-byte boundary: a file's contents read into memory,
    /// for the simulator, a file too small to map, or a test.
    pub fn copy(bytes: &[u8]) -> Mapping {
        // alloc: the shared owner, once per mapping made from bytes
        Mapping(std::sync::Arc::new(Held::Copied(raw::Aligned::copy(bytes))))
    }

    /// The file at `path` mapped read-only and shared, as [`Effect::Map`] maps one, for a
    /// driver that maps outside a state machine (a shipped tree's texts, mapped once at a
    /// daemon's first use of the tree). The contract is [`Effect::Map`]'s: while the mapping
    /// lives the file may be appended to, but the bytes below the length it had when mapped are
    /// never written again and it is never truncated; it is otherwise only ever replaced by
    /// renaming another over it.
    pub fn map_file(path: &std::path::Path) -> std::io::Result<Mapping> {
        fs::map(path)
    }

    /// The bytes of the extent mapped, exactly: nothing before its offset, nothing past its
    /// length.
    pub fn bytes(&self) -> &[u8] {
        match &*self.0 {
            Held::File(mapped) => mapped.bytes(),
            Held::Copied(copied) => copied.bytes(),
            Held::Owned(bytes) => bytes.as_ref().as_ref(),
        }
    }

    /// The bytes mapped before the first of [`Mapping::bytes`]: a range's offset past the
    /// system's mapping granularity (`blaze_core::fs::granularity`), which the mapping holds in
    /// memory too. 0 for a whole file and for bytes copied.
    pub(crate) fn slack(&self) -> usize {
        match &*self.0 {
            Held::File(mapped) => mapped.slack(),
            Held::Copied(_) | Held::Owned(_) => 0,
        }
    }

    /// Whether `other` is a clone of this mapping, not just the same bytes.
    pub(crate) fn same(&self, other: &Mapping) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }

    /// Advise the kernel about how this mapping will be accessed (`madvise` on Unix).
    /// On in-memory / simulated mappings, returns `Ok(())`.
    pub(crate) fn advise(&self, advice: MapAdvice) -> std::io::Result<()> {
        match &*self.0 {
            Held::File(mapped) => mapped.advise(advice),
            Held::Copied(_) | Held::Owned(_) => Ok(()),
        }
    }
}

/// A file mapped read-write by [`Effect::MapWrite`]: its bytes, written in place, the file's
/// once the mapping is dropped. Not `Clone`: one writer. Dropping it unmaps (a driver) or hands
/// the bytes back (the simulation, which folds them into the file as unsynced writes at its
/// next effect, so a crash before a sync tears them as any other write).
pub struct MappingWrite(Writable);

enum Writable {
    File(fs::MappedWrite),
    Owned(Box<dyn MappingBytes>),
}

pub trait MappingBytes: AsRef<[u8]> + AsMut<[u8]> + Send + Sync {}
impl<T: AsRef<[u8]> + AsMut<[u8]> + Send + Sync> MappingBytes for T {}

impl MappingWrite {
    pub fn owned(bytes: impl MappingBytes + 'static) -> Self {
        Self(Writable::Owned(Box::new(bytes)))
    }

    pub(crate) fn file(mapped: fs::MappedWrite) -> MappingWrite {
        MappingWrite(Writable::File(mapped))
    }

    /// The file's bytes, exactly the length asked.
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        match &mut self.0 {
            Writable::File(mapped) => mapped.bytes_mut(),
            Writable::Owned(bytes) => bytes.as_mut().as_mut(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        match &self.0 {
            Writable::File(mapped) => mapped.len(),
            Writable::Owned(bytes) => bytes.as_ref().as_ref().len(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl fmt::Debug for MappingWrite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MappingWrite({} bytes)", self.len())
    }
}

impl PartialEq for MappingWrite {
    /// Two writable mappings are never one: each is its file's only writer.
    fn eq(&self, _other: &MappingWrite) -> bool {
        false
    }
}

impl Eq for MappingWrite {}

/// Tests keep the completions they saw ([`Done`] is `Clone` under test): a copy of the bytes
/// as they are, in a buffer no file holds.
#[cfg(test)]
impl Clone for MappingWrite {
    fn clone(&self) -> MappingWrite {
        let bytes = match &self.0 {
            Writable::File(mapped) => mapped.bytes().to_vec(),
            Writable::Owned(bytes) => bytes.as_ref().as_ref().to_vec(),
        };
        MappingWrite::owned(bytes)
    }
}

impl PartialEq for Mapping {
    fn eq(&self, other: &Mapping) -> bool {
        self.bytes() == other.bytes()
    }
}

impl Eq for Mapping {}

impl fmt::Debug for Mapping {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Mapping({} bytes)", self.bytes().len())
    }
}

/// What [`Effect::Stat`], [`Effect::Lstat`] or [`Effect::List`] found of one name: its length
/// and kind, and what identifies this version of it (the inode, the device, both times), from
/// the same call that found it (macOS's `getattrlistbulk` for a listing, a `stat` for a stat).
/// [`Stamp`] says the same device (`Stamp::dev`, since 2026-11-21), as this driver's `Meta`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Meta {
    pub len: u64,
    pub dir: bool,
    /// Nanoseconds since the epoch of its last change, where the file system keeps it. A
    /// simulation has no clock of the world: there it is the simulated disk's count of changes,
    /// or the time an [`Effect::Times`] gave the file.
    pub modified_ns: u64,
    /// The inode's change time as `modified_ns` counts (a chmod, a rename, a link move it too);
    /// 0 where the system keeps none.
    pub changed_ns: u64,
    /// The inode (NTFS: the file reference number; 0 where the system gives none): a file
    /// replaced by a rename has another.
    pub ino: u64,
    /// The device the inode is on (`st_dev`; 0 where the system gives none).
    pub dev: u64,
}

/// Who may change a file besides the user the process runs as, as [`Effect::Private`] finds.
/// On Windows the system and the administrators count as the user: they may change every file
/// of the user's whatever its access list says, and a file an elevated process made is theirs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    /// The user's, and no one else may write it.
    Alone,
    /// Another user's.
    OtherUser,
    /// The user's, and someone else may write it: a group or others write bit, or on Windows
    /// an entry of its access list that lets someone else write.
    OthersWrite,
    /// Has a macOS extended ACL (`ACL_TYPE_EXTENDED`) that can grant access beyond owner-only
    /// POSIX mode bits (`0700`).
    ExtendedAcl,
    /// Who owns it, or who may write it, could not be read: it is not known to be the user's
    /// alone.
    Unknown,
}

impl fmt::Display for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Access::Alone => "is the user's alone",
            Access::OtherUser => "belongs to another user",
            Access::OthersWrite => "can be written to by other users",
            Access::ExtendedAcl => {
                "has an extended ACL that may grant access beyond owner-only permissions"
            }
            Access::Unknown => "has an owner or access that could not be read",
        })
    }
}

#[derive(Clone, PartialEq, Eq, Debug)] // clone: an error
pub struct IoError(pub String);

impl fmt::Display for IoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The system's wall clock now, in nanoseconds since the Unix epoch: what every native
/// [`Driver::wall_ns`] reads, and what code that stamps the real disk outside a driver (a
/// start's look at its own executable, before any loop) compares those stamps with. A
/// question on a loop asks its driver instead, so a simulation answers it. A reading before
/// the epoch returns zero so no nonnegative file timestamp can precede it.
///
/// The clock from nowhere: it reaches the root itself. Its one home is
/// [`system_wall_ns_in`], which takes the root of real-OS authority ([`Os`]); this form goes
/// in batch B1 (port27/bstd-capabilities.md), its callers then taking `&Os` from their entry.
pub fn system_wall_ns() -> u64 {
    os::system_wall_ns_in(Os::process())
}

/// This process's footprint now and the most it has been, in bytes, as the system counts it
/// (macOS: its physical footprint, what Activity Monitor and memory pressure go by; Linux: its
/// resident set now and at most): what a command's status names. `None` where the system did
/// not answer, and off macOS and Linux.
pub fn own_footprint() -> Option<(u64, u64)> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        raw::own_footprint().ok()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

#[cfg(test)]
#[track_caller]
fn ok<T, E: core::fmt::Debug>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("expected Ok, got Err({error:?})"),
    }
}

#[cfg(test)]
#[track_caller]
fn some<T>(option: Option<T>) -> T {
    match option {
        Some(value) => value,
        None => panic!("expected Some, got None"),
    }
}

#[cfg(test)]
mod tests;
