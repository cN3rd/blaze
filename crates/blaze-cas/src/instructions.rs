//! Store instructions and their synchronous completion. These describe the pure CAS
//! state machine; file operations are executed by the storage boundary.
use blaze_core::Extent;
use blaze_core::{DirName, FileName, IoError, LockMode, Mapping, MappingWrite, Meta};
use core::{fmt, time::Duration};
struct EffectMeta {
    kind: EffectKind,
    tag: Tag,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Access;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Above;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AboveOp;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Address;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Ancestors;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Cache;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Conn;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Dgram;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Exit;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Priority;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ReadPart;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Stream;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Command;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Cursor;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Journaled;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Listing;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Names;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Span;
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Stamp;
pub mod dgram {
    #[derive(Clone, PartialEq, Eq, Debug)]
    pub struct Options;
    #[derive(Clone, PartialEq, Eq, Debug)]
    pub struct Batch;
    #[derive(Clone, PartialEq, Eq, Debug)]
    pub struct Slots;
    #[derive(Clone, PartialEq, Eq, Debug)]
    pub struct DgramError;
    #[derive(Clone, PartialEq, Eq, Debug)]
    pub struct Unresolved;
}
pub mod sockopt {
    #[derive(Clone, PartialEq, Eq, Debug)]
    pub struct Tcp;
    #[derive(Clone, PartialEq, Eq, Debug)]
    pub struct Buffers;
}
pub mod trust {
    pub struct Roots<A>(core::marker::PhantomData<A>);
    impl<A> Clone for Roots<A> {
        fn clone(&self) -> Self {
            Self(core::marker::PhantomData)
        }
    }
    impl<A> PartialEq for Roots<A> {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }
    impl<A> Eq for Roots<A> {}
    impl<A> core::fmt::Debug for Roots<A> {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str("Roots")
        }
    }
    #[derive(Clone, PartialEq, Eq, Debug)]
    pub struct TrustError;
}
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Tag(pub u64);

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Effect {
    /// The whole file. A file that is not there reads as empty: a journal not yet written is
    /// one with no records.
    ReadAll {
        file: FileName,
        tag: Tag,
    },
    /// `len` bytes at `at`, or fewer at the end of the file.
    Read {
        file: FileName,
        at: u64,
        len: usize,
        tag: Tag,
    },
    /// `into.len` bytes at `at` of `file` read into the registered span `into`
    /// ([`Spans::register`]), with no copy and nothing allocated: the store's pool loading its
    /// pages. Completes with [`Done::ReadInto`] of how many
    /// were read, fewer than the span only at the end of the file. The span's bytes past them hold
    /// anything: a read around the page cache writes whole blocks, and the simulation scribbles
    /// them; an asker that keeps the span zeroes what it needs zeroed. A `file` that is not there
    /// fails, naming it. So does a span whose region is
    /// not registered or that runs past its region's end, and, with [`Cache::Bypassed`], an
    /// offset, address or length that is not a whole number of [`DIRECT_ALIGN`].
    ///
    /// The asker's contract: while it is in flight, nothing reads, writes or gives back the
    /// span's bytes; once it fails, they hold anything (a part may have been read), and where
    /// its failure says [`ABANDONED_SPAN`] they are never to be used again.
    ReadInto {
        file: FileName,
        at: u64,
        into: Span,
        cache: Cache,
        priority: Priority,
        tag: Tag,
    },
    /// Every part of `parts` read as [`Effect::ReadInto`] reads one, all through `cache` at
    /// `priority`, asked as one submission and told as one completion: [`Done::ReadMany`], the
    /// asker's `parts` handed back with each part's [`ReadPart::got`] set. A part that fails
    /// fails alone, its error naming its file and offset; the others are read. The store's
    /// direct reader asks a page's records this way (blaze_cas::direct).
    ///
    /// How each driver serves it, against the floor of one system call a batch: io_uring puts
    /// every part on the ring in one submission (one `io_uring_enter`); the threads, kqueue and
    /// IOCP drivers read it on one file thread, a run of parts of one file each adjacent to the
    /// last (`at` where the last ended) as one `preadv` on Unix, on the file's kept descriptor
    /// (no open after its first). The simulation reads each part as it reads a `ReadInto`.
    ///
    /// The asker's contract is [`Effect::ReadInto`]'s for every part's span, and no two parts'
    /// spans overlap (the threads' `preadv` checks it, failing the run's parts, naming both
    /// spans). `parts` is not empty, and its parts' `got` are [`Got::Asked`].
    ReadMany {
        parts: Vec<ReadPart>,
        cache: Cache,
        priority: Priority,
        tag: Tag,
    },
    /// The registered span `from` written at `at` of `file`, which exists, past its end making
    /// it longer; durable once a later [`Effect::Sync`] of the file completes. Completes with
    /// [`Done::Written`]. What [`Effect::ReadInto`] refuses of a span, this refuses too.
    ///
    /// The asker's contract: while it is in flight, nothing writes or gives back the span's
    /// bytes, which the system may read at any time until it completes. One that fails, or is in
    /// flight at a crash, may have written any of its blocks.
    WriteFrom {
        file: FileName,
        at: u64,
        from: Span,
        cache: Cache,
        tag: Tag,
    },
    /// The target of the symbolic link `file`, never followed: completes with [`Done::Read`]
    /// of the target's bytes as the link holds them (on Windows UTF-8, `\` written `/`). A
    /// `file` that is not a symbolic link, or is not there, fails naming it.
    ReadLink {
        file: FileName,
        tag: Tag,
    },
    /// Bytes added at the end of the file, creating it. Not durable until a [`Effect::Sync`] of
    /// the file asked for after this one has completed.
    Append {
        file: FileName,
        bytes: Vec<u8>,
        tag: Tag,
    },
    /// Everything appended to the file before this was asked for is durable once it completes.
    Sync {
        file: FileName,
        tag: Tag,
    },
    /// Everything written to the file before this was asked for is ordered before every write
    /// (to any file of its file system) asked for after this completes: a crash never keeps
    /// one of those and loses any of these. It does not wait for the drive to keep them, so a
    /// power failure right after may lose both; they are durable once any sync of the file
    /// system that waits for the drive ([`Effect::Sync`], [`Effect::SyncDir`],
    /// [`Effect::Write`], [`Effect::Rename`]) asked for after this completes has completed.
    /// What a commit point needs of the bytes it names when losing the commit whole costs
    /// only work: the bytes ordered before the name, at a fraction of a sync's wait.
    ///
    /// Apple's systems: `fcntl(F_BARRIERFSYNC)`, the file written out and a barrier sent to
    /// the drive, with no flush of its cache (`F_FULLFSYNC`, which [`Effect::Sync`] is, waits
    /// for that flush). Linux has no barrier without the flush: `fdatasync` (the ring's
    /// `IORING_OP_FSYNC` with `IORING_FSYNC_DATASYNC`), the cheapest call that orders, which
    /// is also durable. Elsewhere the data sync the system has. The file is made where it is
    /// missing, as a sync makes it. Completes with [`Done::Ordered`].
    Barrier {
        file: FileName,
        tag: Tag,
    },
    /// The file's data that is still only in memory begun to be written to its device, and
    /// the completion told once it is there ([`Durable::Started`]): no metadata is committed
    /// and no device cache flushed, so nothing of it is durable, and the asker waits for
    /// nothing (what it goes on with needs no completion of this). What it buys: a file whose
    /// write-back has completed and that nothing wrote since is clean, so a clone of it
    /// ([`Effect::Clone`]) shares its blocks at once, where a clone of a file with data not
    /// written back makes the kernel write all of it first and waits for it (measured on xfs,
    /// 162 MB: 1.3 s against 1 ms). Linux: `sync_file_range` with
    /// `WAIT_BEFORE | WRITE | WAIT_AFTER` on a thread or the ring's own; Apple's systems:
    /// `fsync`, which writes the data out and leaves it in the drive's cache (never
    /// `F_FULLFSYNC`); elsewhere the data sync the system has. A file that is not there
    /// fails. Completes with [`Done::WrittenBack`].
    WriteBack {
        file: FileName,
        tag: Tag,
    },
    /// The names in the directory `dir` made durable: every create, rename and remove in it
    /// that completed before this was asked for survives a crash once it completes. What a
    /// `_synced` remove, create or `sync_names` of bstd waits for; a file's bytes are
    /// [`Effect::Sync`]'s. Unix: `fsync` of the directory (Apple's: `F_FULLFSYNC`, through
    /// `sync_all`). Windows has no such call yet and fails, naming that. A `dir` that is not
    /// there fails. The root ([`DirName::Root`]) is synced as any directory. Completes with
    /// [`Done::Synced`].
    SyncDir {
        dir: DirName,
        tag: Tag,
    },
    /// The file cut to its first `len` bytes (made if missing); durable once a later sync
    /// completes.
    Truncate {
        file: FileName,
        len: u64,
        tag: Tag,
    },
    /// The file's whole contents replaced by `bytes`, durably and all at once: a reader or a
    /// crash sees the old contents or the new, never a part. Its directories are made, each
    /// one's name synced into its parent (the folders rule, on [`Effect`]), so the new file
    /// survives a crash under its name however many it made (the conformance suite,
    /// `conform/fs.rs`). A name above it that is a file, or `file` a directory, fails.
    Write {
        file: FileName,
        bytes: Vec<u8>,
        tag: Tag,
    },
    /// As [`Effect::Write`], waiting for no sync: the file's whole contents replaced by `bytes`
    /// through a temporary file renamed over it, so a reader sees the old contents or the new,
    /// never a part. Nothing of it is durable: a crash leaves the old contents (or no file), the
    /// new, or a file holding any part of the new. For derived data whose reader checks it
    /// before it uses it after a crash (the store's whole files of outputs, checked against
    /// their names). Its directories are made, durably as every effect makes them (the folders
    /// rule, on [`Effect`]). Completes with [`Done::Written`].
    WriteUnsynced {
        file: FileName,
        bytes: Vec<u8>,
        tag: Tag,
    },
    /// Every file and directory under `dir`, at any depth, sorted by name, each with its
    /// [`Meta`]. A symbolic link is listed as a file of its own length and not followed.
    /// Completes with [`Done::Listed`]; a `dir` that is not there fails. Of the root
    /// ([`DirName::Root`]), everything under the driver's root, named as every name is.
    List {
        dir: DirName,
        tag: Tag,
    },
    /// `bytes` written at `at` of `file`, which exists, past its end making it longer; durable
    /// once a later [`Effect::Sync`] of the file completes. Completes with [`Done::Written`]
    /// once the system holds the bytes: through its page cache on every driver, whatever the
    /// write's size and alignment, so it waits for no device (bytes that are to go around the
    /// cache are an [`Effect::WriteFrom`] that says so, [`Cache::Bypassed`]).
    /// For a link writing the pages that changed into a clone of the last executable, and
    /// for an output written at its path from its maker's runs.
    WriteAt {
        file: FileName,
        at: u64,
        bytes: Vec<u8>,
        tag: Tag,
    },
    /// `from` renamed over `to`, atomically: a reader sees the old `to` or the new, and the
    /// new name survives a crash once it completes. `to`'s directories are made where `from`
    /// is there, each synced into its parent (the folders rule, on [`Effect`]); a `from` not there
    /// fails and makes nothing. Completes with [`Done::Renamed`].
    Rename {
        from: FileName,
        to: FileName,
        tag: Tag,
    },
    /// As [`Effect::Rename`], waiting for no sync of either directory: a reader sees the old
    /// `to` or the new, and a crash may leave the names as they were before it. For a file
    /// whose bytes are not durable either (an output placed from the store, which a build
    /// places again). `to`'s directories are made where `from` is there, durably as every
    /// effect makes them (the folders rule, on [`Effect`]); the new name itself is not synced.
    /// Completes with [`Done::Renamed`].
    RenameUnsynced {
        from: FileName,
        to: FileName,
        tag: Tag,
    },
    /// The file's permission bits set to `mode` (0o755 for an executable), through a symbolic
    /// link at `file` to the file it points to on Unix (`chmod`); Windows sets the link's own.
    /// Completes with [`Done::Moded`].
    Mode {
        file: FileName,
        mode: u32,
        tag: Tag,
    },
    /// As [`Effect::Mode`], of the file itself, for a store sealing what it placed: a symbolic
    /// link (on Windows any reparse point) or anything else that is no regular file at `file`
    /// is refused, naming it, never followed or changed. Set on the file opened `O_NOFOLLOW`
    /// (`fchmod`), never by `fchmodat(AT_SYMLINK_NOFOLLOW)`, which glibc makes `fchmodat2`, a
    /// call some seccomp filters refuse. Completes with [`Done::Moded`].
    Seal {
        file: FileName,
        mode: u32,
        tag: Tag,
    },
    /// `dir` made the user's alone, and checked to be with everything under it, for what keeps
    /// code it runs (the store: a value is checked against its own hash, never against what its
    /// key says made it, so whoever may write there can plant code under any key). A missing
    /// `dir` is made with its parents, on Unix with mode 0o700. Then `dir` and every file and
    /// directory under it, links followed, is checked to be the user's with no one else able
    /// to write it ([`Access`]); once `dir` is, on Unix the group's and others' bits are taken
    /// off it, so that no one else reads what was built either. What is refused is never
    /// mended. Completes with [`Done::Private`].
    Private {
        dir: FileName,
        tag: Tag,
    },
    /// The file's access and modification times both set to `modified_ns`, nanoseconds since
    /// the Unix epoch, as cargo gives a build script's `output` the time its run began. Of the
    /// file as it is when this runs, so asked once the write that made it has completed; a
    /// symbolic link's target. Durable once a later [`Effect::Sync`] of the file completes.
    /// Completes with [`Done::Timed`]. A file that is not there fails, and so does a time the
    /// system's call cannot say (past a 32-bit `time_t`), naming the file; what is kept is the
    /// file system's resolution of it (100 ns on NTFS, 1 s on HFS+).
    Times {
        file: FileName,
        modified_ns: u64,
        tag: Tag,
    },
    /// `to` made a file with `from`'s contents that shares its blocks (`FICLONE`,
    /// `fclonefileat`): a new file's mode (0o666 less the umask) and modified now, whatever
    /// `from`'s are (a store's copies are read-only). A symbolic link `from` is refused, never
    /// followed or cloned, with [`CLONE_THROUGH_A_LINK`]. Fails where the file system cannot
    /// share blocks, naming both files' volumes: nothing copies instead.
    Clone {
        from: FileName,
        to: FileName,
        tag: Tag,
    },
    /// `to` made a file with `from`'s contents by a copy the kernel makes of `from`'s data
    /// only: `to` is made new (it must not exist), given `from`'s length, and each extent of
    /// `from` that holds data (`lseek` with `SEEK_DATA` and `SEEK_HOLE`) is copied at its own
    /// offset (`copy_file_range` on Linux), so a hole of `from` stays a hole of `to` and no
    /// byte passes through this process. For a file system that cannot share blocks (tmpfs,
    /// ext4), where it stands in for [`Effect::Clone`] under a patched place: the new file
    /// costs the data `from` holds, never its length. A new file's mode (0o666 less the
    /// umask) and modified now, as a clone's. A symbolic link `from` is refused with
    /// [`CLONE_THROUGH_A_LINK`], and what is no regular file with [`CLONE_OF_NO_FILE`]. `from`
    /// is not to be written while this runs (the store's paths are replaced by rename, never
    /// written in place). Completes with [`Done::Copied`], the data bytes the kernel copied;
    /// a driver whose system has no such copy fails, naming that, and copies nothing through
    /// memory instead.
    CopyData {
        from: FileName,
        to: FileName,
        tag: Tag,
    },
    /// `to` made another name of `from`, for outputs nothing writes in place.
    Link {
        from: FileName,
        to: FileName,
        tag: Tag,
    },
    /// What the file is, or that it is not there; a symbolic link is followed to what it
    /// points to.
    Stat {
        file: FileName,
        tag: Tag,
    },
    /// As [`Effect::Stat`], a symbolic link at `file` not followed: it is a file of its own
    /// length (as [`Effect::List`] lists it; on Windows a reparse point's own), so a store's
    /// first look at a file it placed sees a link put there as the wrong length.
    Lstat {
        file: FileName,
        tag: Tag,
    },
    /// The file, or an empty directory, gone. Gone already is done.
    Remove {
        file: FileName,
        tag: Tag,
    },
    /// The advisory lock of `file`, taken without waiting: completes with [`Done::Locked`] once
    /// taken, or with [`Done::Contended`] when another holder has it in a way that excludes
    /// `mode` (another process, or another lock this driver took of the same file), and then
    /// nothing is held. The file is made if missing, with its directories, and opened to read
    /// and write, never truncated. A lock taken is held until an [`Effect::Unlock`] of its tag,
    /// or until the process ends: a crash lets every lock go. On Unix it is `flock`'s, on
    /// Windows `LockFileEx`'s. A lock asked under a tag that holds one already fails, naming the
    /// tag and the file. There is no lock that waits: a waiter retries on its own timer.
    Lock {
        file: FileName,
        mode: LockMode,
        tag: Tag,
    },
    /// The lock that [`Effect::Lock`] of tag `lock` took let go of, its file closed. Completes
    /// with [`Done::Unlocked`]; a `lock` that holds nothing fails, naming it.
    Unlock {
        lock: Tag,
        tag: Tag,
    },
    /// Completes with [`Done::Changed`] each time files under `dir` change, until an
    /// [`Effect::Unwatch`] of the same tag, which ends it with [`Done::Unwatched`], or a
    /// [`Done::Failed`], which ends it too. It is in flight until it ends; an unwatch has no
    /// completion of its own but the watch's end. A change that names `dir` itself says the
    /// directory may have been replaced or moved (inotify, which watches an inode, says so of
    /// an overflow too): a watcher that must hear of every later change watches again.
    ///
    /// The submit returns at once, whatever the tree's size: under inotify the start is a walk
    /// of every directory under `dir`, which the drivers run off the thread that submits. A
    /// watch is in place once a look under `dir` (a stat, a read, a listing, stamps), or an
    /// [`Effect::Flush`] of it, asked after it is answered: such a look is held until the start
    /// is done, so a change made after it is answered is heard. A change made before that may
    /// go unheard; a watcher confirms its watch with a look or a flush before it relies on it.
    Watch {
        dir: FileName,
        tag: Tag,
    },
    /// A watch of `dir` that starts where `since` left the system's journal of changes:
    /// it completes with [`Done::Journaled`] for the changes
    /// made since then, one with `caught_up` once they are all told, then for each change
    /// made after, until an [`Effect::Unwatch`] of the same tag ends it with
    /// [`Done::Unwatched`] or a [`Done::Failed`] does. [`Cursor::None`] starts now, its first
    /// batch naming where the journal is. Changes it cannot name are a
    /// [`Lost`] subtree, never left out: the cursor saved from a batch is never past a change
    /// not in it or an earlier one. `dir` may be the driver's root itself (a checkout run from
    /// its own folder): the directory's own changes and losses are [`Journaled::itself`] and
    /// [`Journaled::whole`], for a named one and the root alike. A driver that cannot journal
    /// the root fails it by name ([`Done::Failed`]), never with a narrower watch.
    Journal {
        dir: DirName,
        since: Cursor,
        tag: Tag,
    },
    Unwatch {
        tag: Tag,
    },
    /// Each file's [`Stamp`], in order, as one batch the driver runs as many at once as it
    /// can (io_uring: `IORING_OP_STATX`, thousands in flight). A symlink is stamped itself, not
    /// followed; a name that is not there is [`Stamp::GONE`]. Completes with
    /// [`Done::Stamped`]; it fails only as a whole, never for one name. `files` is shared, so
    /// an asker that compares the stamps against the names keeps them without a copy.
    ///
    /// One submission and one completion for the whole column: the batched stat. Every name
    /// is a [`FileName`]'s text by [`Names`]' construction, so none is checked again here; more
    /// than [`STAMP_MOST`] names are refused as a whole before any is stamped. The native
    /// drivers stamp by `fstatat` (io_uring: `statx`) relative to the root's descriptor.
    Stamp {
        files: std::sync::Arc<Names>,
        tag: Tag,
    },
    /// What is directly in `dir`, the driver's root ([`DirName::Root`]) or a directory named
    /// under it, each name with its [`Stamp`], sorted by name; completes with
    /// [`Done::Entries`]. A `dir` that is not there, or not a directory, fails.
    Entries {
        dir: DirName,
        tag: Tag,
    },
    /// Completes with [`Done::Flushed`] once every change the system had queued for the watch
    /// `watch` when this was asked has been told as that watch's [`Done::Changed`], before
    /// this completion: what a watcher reads after it has seen every change made before the
    /// flush. A change the system made after may be told before it or after. Fails for a
    /// watch not in flight, and where watches have no barrier (naming why); a watch that ends
    /// first fails it.
    Flush {
        watch: Tag,
        tag: Tag,
    },
    /// Completes once `after` has passed.
    Timer {
        after: Duration,
        tag: Tag,
    },
    /// `extent` of the file mapped read-only into memory, shared with every other mapping of it
    /// (a pack of the store, the daemon's image). Completes with [`Done::Mapped`], whose
    /// [`Mapping::bytes`] are exactly the extent's. A range is mapped from its offset rounded
    /// down to the system's mapping granularity (a page; 64 KiB on Windows), and
    /// [`Mapping::slack`] says how many bytes before it that took; nothing past its end is
    /// shown. A range that runs past the file's length fails, naming the file, the range and the
    /// length.
    ///
    /// The asker's contract: while any [`Mapping`] of the file lives, the file may be appended
    /// to, but the bytes below the length it had when mapped are never written again, and it is
    /// never truncated; it is replaced only by renaming another file over it, as the store and
    /// the image do. A write below that length would change bytes under a live `&[u8]`, and a
    /// truncate would fault on the next read of the pages cut. An append changes nothing a
    /// mapping shows: its bytes are past every mapping made before it.
    Map {
        file: FileName,
        extent: Extent,
        tag: Tag,
    },
    /// `file` made (or cut, or grown) to exactly `len` zero bytes and mapped read-write and
    /// shared: completes with [`Done::MappedWrite`], whose [`MappingWrite::bytes_mut`] are the
    /// file's bytes. How a task writes a large record once, straight into the file that will
    /// hold it (docs/plan/design/fetch.md, "Writing a record in place"; [`reserve`] is the
    /// protocol over it).
    ///
    /// What is written through it is the file's, but durable only once a [`Effect::Sync`] of
    /// the file asked after the mapping is dropped completes; at a crash before that, any of
    /// its blocks may or may not be in the file. The asker's contract: nothing else writes,
    /// cuts or maps the file while the mapping lives, and no other effect on the file is asked
    /// until it is dropped.
    MapWrite {
        file: FileName,
        len: u64,
        tag: Tag,
    },
    /// A process started as `command` says, in its sandbox; completes with [`Done::Exited`]
    /// once it has exited and its output is read, or with [`Done::Failed`] when it could not
    /// start (no sandbox can be made here is a failure, never a run outside one).
    Spawn {
        command: Box<Command>,
        tag: Tag,
    },
    /// The process of the spawn `tag` killed: its spawn completes, with the signal. No
    /// completion of its own; a spawn that ended already is left as it is.
    Kill {
        tag: Tag,
    },
    /// Completes with [`Done::Accepted`] for each connection made to `at`, until an
    /// [`Effect::Unlisten`] of the same tag, which ends it with [`Done::Unlistened`]. In
    /// flight until it ends, as a watch is.
    /// A TCP listen takes `options` ([`sockopt::TcpOptions`], set before its bind, and on each
    /// connection it accepts the ones that act per connection); a Unix one takes only
    /// [`sockopt::Tcp::DEFAULT`]. An option the system lacks, asked `Must`, fails it naming the
    /// option and the system.
    Listen {
        at: Address,
        options: sockopt::Tcp,
        tag: Tag,
    },
    Unlisten {
        tag: Tag,
    },
    /// A connection made to `at`; completes with [`Done::Connected`]. `options` are set on its
    /// socket before it connects, as [`Effect::Listen`] says.
    Connect {
        at: Address,
        options: sockopt::Tcp,
        tag: Tag,
    },
    /// The bytes the peer of `conn` sent since the last receive, at most `most` and at most
    /// [`RECV_MOST`], appended to `into` after what it holds: `into` may be empty or hold bytes
    /// its asker keeps (the start of a frame), which stay as they are. Its capacity never
    /// shrinks, and grows only to `into.len() + most.min(RECV_MOST)`, so an asker that hands
    /// each [`Done::Read`]'s buffer to its next receive allocates nothing once it has grown.
    /// Completes with [`Done::Read`] of `into`, nothing appended once the peer has hung up, or
    /// with [`Done::Broken`] of it as given.
    Recv {
        conn: Conn,
        most: usize,
        into: Vec<u8>,
        tag: Tag,
    },
    /// All of `bytes` sent on `conn`. Completes with [`Done::Sent`] of `bytes` cleared, its
    /// capacity kept for the next send, or with [`Done::Broken`] of it cleared.
    Send {
        conn: Conn,
        bytes: Vec<u8>,
        tag: Tag,
    },
    /// `conn` closed; a receive in flight on it completes with nothing appended.
    Hangup {
        conn: Conn,
        tag: Tag,
    },
    /// A UDP socket bound at `at` (port 0: one the system picks), v4 or v6 by `at`'s family,
    /// set up as `options` asks. Completes with [`Done::Bound`] of the socket and the address it
    /// is bound at; an address another socket has, or an option the system refuses, fails
    /// naming it.
    Bind {
        at: core::net::SocketAddr,
        options: dgram::Options,
        tag: Tag,
    },
    /// Every datagram of `batch` sent from `sock`, each to its head's peer, in order: on Linux
    /// one `sendmmsg` per [`dgram::BATCH_MOST`] runs, a run of several datagrams one
    /// `UDP_SEGMENT` message; on macOS one `sendmsg_x`. Completes with
    /// [`Done::SentDatagrams`] of `batch` cleared, its capacity kept, once the system took
    /// every datagram: not once they arrived, as a datagram may be lost, duplicated or
    /// reordered on its way. A batch [`dgram::Batch::refused`] refuses, a socket not bound, or
    /// a send the system fails completes with [`Done::DatagramsFailed`] of `batch` as given,
    /// naming the socket, the peer and the error number; what of it the system took before
    /// the failure is sent.
    SendTo {
        sock: Dgram,
        batch: dgram::Batch,
        tag: Tag,
    },
    /// The next datagrams `sock` receives, at least one and as many as are there at once up to
    /// `slots`: completes with [`Done::Datagrams`] of `into`, cleared first, its capacity kept
    /// (its bytes grown once to `slots.most * slots.size`), so an asker that hands each batch
    /// to its next receive allocates nothing once it has grown. On Linux one `recvmmsg`; on
    /// macOS one `recvmsg_x`. Waits for as long as nothing comes; an [`Effect::Unbind`] of the
    /// socket with it in flight ends it with [`Done::DatagramsFailed`] of `into`, naming the
    /// socket, as do slots [`dgram::Slots::refused`] refuses and a receive the system fails.
    RecvFrom {
        sock: Dgram,
        into: dgram::Batch,
        slots: dgram::Slots,
        tag: Tag,
    },
    /// `sock` closed: completes with [`Done::Unbound`], and each receive in flight on it ends
    /// as [`Effect::RecvFrom`] says. A socket not bound fails, naming it.
    Unbind {
        sock: Dgram,
        tag: Tag,
    },
    /// The addresses `name` resolves to, each with `port`: completes with [`Done::Resolved`],
    /// in the order the system gave them, or [`Done::Unresolved`] naming the name and why. A
    /// name that is an address resolves to itself. Native drivers call `getaddrinfo` on a
    /// thread of the host's, which fails the resolve once [`dgram::RESOLVE_WAIT`] passes; the
    /// simulation answers from the names its test gave ([`sim::Sim::name`]). A name longer
    /// than [`dgram::NAME_MOST`] or holding a NUL is refused naming it.
    Resolve {
        name: String,
        port: u16,
        tag: Tag,
    },
    /// What the process's standard input holds next, at most `most` bytes and at most
    /// [`RECV_MOST`], appended to `into` after what it holds, as [`Effect::Recv`] appends:
    /// completes with [`Done::Read`] of `into`, nothing appended once the input has ended, or
    /// with [`Done::Broken`] of it as given. Reads are answered in the order asked. Waits for as
    /// long as nothing comes.
    ReadStdin {
        most: usize,
        into: Vec<u8>,
        tag: Tag,
    },
    /// All of `bytes` written to the process's standard output or error, after every write
    /// asked of the same stream before: completes with [`Done::Sent`] of `bytes` cleared, its
    /// capacity kept, or with [`Done::Broken`] of it cleared, naming the stream. Written around
    /// std's buffer of the stream, so what `print!` holds unflushed may land after.
    WriteOut {
        stream: Stream,
        bytes: Vec<u8>,
        tag: Tag,
    },
    /// The wall clock: completes with [`Done::Wall`] of the time since the Unix epoch. A
    /// simulation's is virtual: its seed's start plus its clock.
    Now {
        tag: Tag,
    },
    /// `len` random bytes from the system's secure source (the simulation's: its seeded
    /// numbers): completes with [`Done::Random`]. More than [`RANDOM_MOST`] fails, naming
    /// both.
    Random {
        len: usize,
        tag: Tag,
    },
    /// The machine's TLS trust anchors, read now ([`trust`]): completes with [`Done::Roots`],
    /// or [`Done::Untrusted`] naming every place looked and what each gave. `cert_file` and
    /// `cert_dir` are the asker's `SSL_CERT_FILE` and `SSL_CERT_DIR` (rule 75: passed in, never
    /// read here; Linux reads them, macOS reads its keychains). Text, not `OsString`, so
    /// `#![no_std]` askers (bstd) can name it; an environment's values are text there already.
    /// Asked on a client's first connection, never at start. Windows and WASI refuse it by
    /// name. The simulation answers with the roots its world was given.
    Roots {
        cert_file: Option<String>,
        cert_dir: Option<String>,
        tag: Tag,
    },
    /// `dir` made, empty: completes with [`Done::MadeDir`]. Its parent must be there (the
    /// root always is); a `dir` that is there already, as a file or a directory, fails, naming
    /// it.
    MakeDir {
        dir: FileName,
        tag: Tag,
    },
    /// The empty directory `dir` removed: completes with [`Done::RemovedDir`]. A `dir` that is
    /// not there, is no directory or is not empty fails, naming it: nothing under it is
    /// removed.
    RemoveDir {
        dir: FileName,
        tag: Tag,
    },
    /// The folders above the driver's root, at most `most` of them, nearest first: completes
    /// with [`Done::Ancestors`], the one way an [`Above`] can be made. Read from the system
    /// (the root's own path) when asked, never at start.
    Ancestors {
        most: u8,
        tag: Tag,
    },
    /// A read of a folder above the driver's root, or of a file beneath one: `op` on `name`.
    /// Only reads: no other effect takes an [`Above`], so nothing writes, renames or removes
    /// above the root. Completes as its [`AboveOp`] says.
    Above {
        op: AboveOp,
        name: Above,
        tag: Tag,
    },
    /// Preallocate disk space for `file` to at least `len` bytes without zero-filling through
    /// user memory (`F_PREALLOCATE` + `ftruncate` on macOS, `fallocate(0)` on Linux). Creates
    /// `file` and missing parent directories (unsynced) if missing; never shrinks an existing
    /// file. Completes with [`Done::Allocated`].
    Allocate {
        file: FileName,
        len: u64,
        tag: Tag,
    },
    /// Punch a hole of `len` bytes starting at `offset` in `file` (`F_PUNCHHOLE` on macOS,
    /// `fallocate(FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE)` on Linux): frees the backing
    /// blocks so the range reads back as zeros without changing the file's length. Fails if
    /// `file` does not exist or the range is unaligned / unsupported by the file system.
    /// Completes with [`Done::Discarded`].
    Discard {
        file: FileName,
        offset: u64,
        len: u64,
        tag: Tag,
    },
    /// Advise the kernel to read ahead `len` bytes of `file` starting at `offset`
    /// (`F_RDADVISE` on macOS, `fadvise64(POSIX_FADV_WILLNEED)` on Linux): non-blocking async
    /// kernel read-ahead. Fails if `file` does not exist. Completes with [`Done::Advised`].
    ReadAdvise {
        file: FileName,
        offset: u64,
        len: u64,
        tag: Tag,
    },
    /// Atomically exchange the two names `a` and `b` (`renameatx_np(RENAME_SWAP)` on macOS,
    /// `renameat2(RENAME_EXCHANGE)` on Linux). Both must exist; fails if either is missing.
    /// Unsynced until a later [`Effect::SyncDir`]. Completes with [`Done::Swapped`].
    Swap {
        a: FileName,
        b: FileName,
        tag: Tag,
    },
    /// Gather-write `chunks` sequentially to `file` starting at `at` through the page cache
    /// (`pwritev` on Unix, using kept writable descriptors on macOS). `file` must exist;
    /// writing past its end extends it, as [`Effect::WriteAt`] does. Unsynced until a later
    /// [`Effect::Sync`]. Completes with [`Done::WrittenMany`].
    WriteMany {
        file: FileName,
        at: u64,
        chunks: Vec<Vec<u8>>,
        tag: Tag,
    },
    /// Set the length of the file currently at this name. A missing file fails.
    /// Completes with [`Done::Truncated`].
    TruncateExisting {
        file: FileName,
        len: u64,
        tag: Tag,
    },
    /// Sync the file currently at this name. A missing file fails.
    /// Completes with [`Done::Synced`].
    SyncExisting {
        file: FileName,
        tag: Tag,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum EffectKind {
    ReadAll,
    Read,
    ReadInto,
    ReadMany,
    WriteFrom,
    ReadLink,
    Append,
    Sync,
    Barrier,
    WriteBack,
    SyncDir,
    Truncate,
    Write,
    WriteUnsynced,
    List,
    WriteAt,
    Rename,
    RenameUnsynced,
    Mode,
    Seal,
    Private,
    Times,
    Clone,
    CopyData,
    Link,
    Stat,
    Lstat,
    Remove,
    Lock,
    Unlock,
    Watch,
    Journal,
    Unwatch,
    Stamp,
    Entries,
    Flush,
    Timer,
    Map,
    MapWrite,
    Spawn,
    Kill,
    Listen,
    Unlisten,
    Connect,
    Recv,
    Send,
    Hangup,
    Bind,
    SendTo,
    RecvFrom,
    Unbind,
    Resolve,
    ReadStdin,
    WriteOut,
    Now,
    Random,
    Roots,
    MakeDir,
    RemoveDir,
    Ancestors,
    Above,
    Allocate,
    Discard,
    ReadAdvise,
    Swap,
    WriteMany,
    TruncateExisting,
    SyncExisting,
}

impl Effect {
    #[inline]
    fn meta(&self) -> EffectMeta {
        let (kind, tag) = match self {
            Self::ReadAll { tag, .. } => (EffectKind::ReadAll, tag),
            Self::Read { tag, .. } => (EffectKind::Read, tag),
            Self::ReadInto { tag, .. } => (EffectKind::ReadInto, tag),
            Self::ReadMany { tag, .. } => (EffectKind::ReadMany, tag),
            Self::WriteFrom { tag, .. } => (EffectKind::WriteFrom, tag),
            Self::ReadLink { tag, .. } => (EffectKind::ReadLink, tag),
            Self::Append { tag, .. } => (EffectKind::Append, tag),
            Self::Sync { tag, .. } => (EffectKind::Sync, tag),
            Self::Barrier { tag, .. } => (EffectKind::Barrier, tag),
            Self::WriteBack { tag, .. } => (EffectKind::WriteBack, tag),
            Self::SyncDir { tag, .. } => (EffectKind::SyncDir, tag),
            Self::Truncate { tag, .. } => (EffectKind::Truncate, tag),
            Self::Write { tag, .. } => (EffectKind::Write, tag),
            Self::WriteUnsynced { tag, .. } => (EffectKind::WriteUnsynced, tag),
            Self::List { tag, .. } => (EffectKind::List, tag),
            Self::WriteAt { tag, .. } => (EffectKind::WriteAt, tag),
            Self::Rename { tag, .. } => (EffectKind::Rename, tag),
            Self::RenameUnsynced { tag, .. } => (EffectKind::RenameUnsynced, tag),
            Self::Mode { tag, .. } => (EffectKind::Mode, tag),
            Self::Seal { tag, .. } => (EffectKind::Seal, tag),
            Self::Private { tag, .. } => (EffectKind::Private, tag),
            Self::Times { tag, .. } => (EffectKind::Times, tag),
            Self::Clone { tag, .. } => (EffectKind::Clone, tag),
            Self::CopyData { tag, .. } => (EffectKind::CopyData, tag),
            Self::Link { tag, .. } => (EffectKind::Link, tag),
            Self::Stat { tag, .. } => (EffectKind::Stat, tag),
            Self::Lstat { tag, .. } => (EffectKind::Lstat, tag),
            Self::Remove { tag, .. } => (EffectKind::Remove, tag),
            Self::Lock { tag, .. } => (EffectKind::Lock, tag),
            Self::Unlock { tag, .. } => (EffectKind::Unlock, tag),
            Self::Watch { tag, .. } => (EffectKind::Watch, tag),
            Self::Journal { tag, .. } => (EffectKind::Journal, tag),
            Self::Unwatch { tag, .. } => (EffectKind::Unwatch, tag),
            Self::Stamp { tag, .. } => (EffectKind::Stamp, tag),
            Self::Entries { tag, .. } => (EffectKind::Entries, tag),
            Self::Flush { tag, .. } => (EffectKind::Flush, tag),
            Self::Timer { tag, .. } => (EffectKind::Timer, tag),
            Self::Map { tag, .. } => (EffectKind::Map, tag),
            Self::MapWrite { tag, .. } => (EffectKind::MapWrite, tag),
            Self::Spawn { tag, .. } => (EffectKind::Spawn, tag),
            Self::Kill { tag, .. } => (EffectKind::Kill, tag),
            Self::Listen { tag, .. } => (EffectKind::Listen, tag),
            Self::Unlisten { tag, .. } => (EffectKind::Unlisten, tag),
            Self::Connect { tag, .. } => (EffectKind::Connect, tag),
            Self::Recv { tag, .. } => (EffectKind::Recv, tag),
            Self::Send { tag, .. } => (EffectKind::Send, tag),
            Self::Hangup { tag, .. } => (EffectKind::Hangup, tag),
            Self::Bind { tag, .. } => (EffectKind::Bind, tag),
            Self::SendTo { tag, .. } => (EffectKind::SendTo, tag),
            Self::RecvFrom { tag, .. } => (EffectKind::RecvFrom, tag),
            Self::Unbind { tag, .. } => (EffectKind::Unbind, tag),
            Self::Resolve { tag, .. } => (EffectKind::Resolve, tag),
            Self::ReadStdin { tag, .. } => (EffectKind::ReadStdin, tag),
            Self::WriteOut { tag, .. } => (EffectKind::WriteOut, tag),
            Self::Now { tag, .. } => (EffectKind::Now, tag),
            Self::Random { tag, .. } => (EffectKind::Random, tag),
            Self::Roots { tag, .. } => (EffectKind::Roots, tag),
            Self::MakeDir { tag, .. } => (EffectKind::MakeDir, tag),
            Self::RemoveDir { tag, .. } => (EffectKind::RemoveDir, tag),
            Self::Ancestors { tag, .. } => (EffectKind::Ancestors, tag),
            Self::Above { tag, .. } => (EffectKind::Above, tag),
            Self::Allocate { tag, .. } => (EffectKind::Allocate, tag),
            Self::Discard { tag, .. } => (EffectKind::Discard, tag),
            Self::ReadAdvise { tag, .. } => (EffectKind::ReadAdvise, tag),
            Self::Swap { tag, .. } => (EffectKind::Swap, tag),
            Self::WriteMany { tag, .. } => (EffectKind::WriteMany, tag),
            Self::TruncateExisting { tag, .. } => (EffectKind::TruncateExisting, tag),
            Self::SyncExisting { tag, .. } => (EffectKind::SyncExisting, tag),
        };
        EffectMeta { kind, tag: *tag }
    }

    /// Which variant this is ([`EffectKind`]).
    pub fn kind(&self) -> EffectKind {
        self.meta().kind
    }

    pub fn tag(&self) -> Tag {
        self.meta().tag
    }
}

impl EffectKind {
    /// The variant's name, as `Effect`'s source spells it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::ReadAll => "ReadAll",
            Self::Read => "Read",
            Self::ReadInto => "ReadInto",
            Self::ReadMany => "ReadMany",
            Self::WriteFrom => "WriteFrom",
            Self::ReadLink => "ReadLink",
            Self::Append => "Append",
            Self::Sync => "Sync",
            Self::Barrier => "Barrier",
            Self::WriteBack => "WriteBack",
            Self::SyncDir => "SyncDir",
            Self::Truncate => "Truncate",
            Self::Write => "Write",
            Self::WriteUnsynced => "WriteUnsynced",
            Self::List => "List",
            Self::WriteAt => "WriteAt",
            Self::Rename => "Rename",
            Self::RenameUnsynced => "RenameUnsynced",
            Self::Mode => "Mode",
            Self::Seal => "Seal",
            Self::Private => "Private",
            Self::Times => "Times",
            Self::Clone => "Clone",
            Self::CopyData => "CopyData",
            Self::Link => "Link",
            Self::Stat => "Stat",
            Self::Lstat => "Lstat",
            Self::Remove => "Remove",
            Self::Lock => "Lock",
            Self::Unlock => "Unlock",
            Self::Watch => "Watch",
            Self::Journal => "Journal",
            Self::Unwatch => "Unwatch",
            Self::Stamp => "Stamp",
            Self::Entries => "Entries",
            Self::Flush => "Flush",
            Self::Timer => "Timer",
            Self::Map => "Map",
            Self::MapWrite => "MapWrite",
            Self::Spawn => "Spawn",
            Self::Kill => "Kill",
            Self::Listen => "Listen",
            Self::Unlisten => "Unlisten",
            Self::Connect => "Connect",
            Self::Recv => "Recv",
            Self::Send => "Send",
            Self::Hangup => "Hangup",
            Self::Bind => "Bind",
            Self::SendTo => "SendTo",
            Self::RecvFrom => "RecvFrom",
            Self::Unbind => "Unbind",
            Self::Resolve => "Resolve",
            Self::ReadStdin => "ReadStdin",
            Self::WriteOut => "WriteOut",
            Self::Now => "Now",
            Self::Random => "Random",
            Self::Roots => "Roots",
            Self::MakeDir => "MakeDir",
            Self::RemoveDir => "RemoveDir",
            Self::Ancestors => "Ancestors",
            Self::Above => "Above",
            Self::Allocate => "Allocate",
            Self::Discard => "Discard",
            Self::ReadAdvise => "ReadAdvise",
            Self::Swap => "Swap",
            Self::WriteMany => "WriteMany",
            Self::TruncateExisting => "TruncateExisting",
            Self::SyncExisting => "SyncExisting",
        }
    }
}

#[derive(PartialEq, Eq, Debug)]
pub enum Done {
    /// Of an [`Effect::ReadAll`] or [`Effect::Read`], the bytes read; of an [`Effect::Recv`],
    /// its buffer with the bytes received appended.
    Read(Vec<u8>),
    /// Of an [`Effect::ReadInto`]: how many bytes of its span were read, from its first.
    ReadInto {
        len: u32,
    },
    /// Of an [`Effect::ReadMany`]: its parts, each with how it went.
    ReadMany(Vec<ReadPart>),
    Appended,
    Synced,
    /// Of an [`Effect::Barrier`]: what was written to the file is ordered before what is
    /// written after (not durably).
    Ordered,
    /// Of an [`Effect::WriteBack`]: the file's data was written to its device (not durably).
    WrittenBack,
    Truncated,
    Written,
    Listed(Vec<(FileName, Meta)>),
    Renamed,
    Moded,
    /// Of an [`Effect::Private`]: `None` when the directory and everything under it is the
    /// user's alone, else the first that is not and why.
    Private(Option<(FileName, Access)>),
    /// Of an [`Effect::Times`].
    Timed,
    Cloned,
    /// Of an [`Effect::CopyData`]: the bytes of data the kernel copied, which is the source's
    /// length less its holes.
    Copied {
        bytes: u64,
    },
    Linked,
    Stat(Option<Meta>),
    Removed,
    /// Of an [`Effect::Lock`]: the lock is held.
    Locked,
    /// Of an [`Effect::Lock`]: another holder has the lock in a way that excludes the mode
    /// asked, and nothing is held.
    Contended,
    /// Of an [`Effect::Unlock`]: the lock is let go of.
    Unlocked,
    /// Files under a watched directory changed: each is named once, in no order. `lost` says
    /// the system dropped changes (its queue overflowed), so whoever watches must look at the
    /// whole directory again: the names are not all of them.
    Changed {
        files: Vec<FileName>,
        lost: bool,
    },
    /// What an [`Effect::Journal`] heard.
    Journaled(Box<Journaled>),
    /// Of an [`Effect::Stamp`]: one per name, in its order.
    Stamped(Vec<Stamp>),
    /// Of an [`Effect::Entries`]: what is directly in the directory, as columns sorted by the
    /// names' bytes ([`Listing`]). Boxed: a completion stays the size of a [`Done::Broken`].
    Entries(Box<Listing>),
    Unwatched,
    /// Of an [`Effect::Flush`]: the watch's changes queued when it was asked are all told.
    Flushed,
    Fired,
    Mapped(Mapping),
    /// Of an [`Effect::MapWrite`]: the file's bytes, to write.
    MappedWrite(MappingWrite),
    Exited(Box<Exit>),
    Accepted {
        conn: Conn,
    },
    Connected {
        conn: Conn,
    },
    Unlistened,
    /// Of an [`Effect::Send`]: its bytes, cleared, their capacity kept.
    Sent(Vec<u8>),
    HungUp,
    /// An [`Effect::Send`] or [`Effect::Recv`] that failed, and its buffer back: a send's
    /// cleared, a receive's as it was given. The one buffer not handed back is a send's that
    /// io_uring's ring still held when the ring itself failed: the kernel may yet read it, so
    /// it stays where it is, abandoned, and `buffer` is empty and new.
    Broken {
        buffer: Vec<u8>,
        error: IoError,
    },
    /// Of an [`Effect::Bind`]: the socket, and the address it is bound at (the port the system
    /// picked, where it was asked for port 0).
    Bound {
        sock: Dgram,
        local: core::net::SocketAddr,
        /// Its buffers as the kernel said them once every option was set: what a buffer asked
        /// became (the simulation's: [`sockopt::Buffers::simulated`]).
        buffers: sockopt::Buffers,
    },
    /// Of an [`Effect::RecvFrom`]: at least one datagram, each head saying who sent it.
    Datagrams(dgram::Batch),
    /// Of an [`Effect::SendTo`]: its batch, cleared, its capacity kept.
    SentDatagrams(dgram::Batch),
    /// An [`Effect::SendTo`] or [`Effect::RecvFrom`] that failed, and its batch back: a send's
    /// as given, a receive's cleared. The error is boxed so that a completion stays the size
    /// of a [`Done::Broken`].
    DatagramsFailed {
        batch: dgram::Batch,
        error: Box<dgram::DgramError>,
    },
    /// Of an [`Effect::Unbind`].
    Unbound,
    /// Of an [`Effect::Resolve`]: at least one address.
    Resolved(Vec<core::net::SocketAddr>),
    /// Of an [`Effect::Resolve`]: the name has no address, or the system could not say.
    Unresolved(dgram::Unresolved),
    /// Of an [`Effect::Now`]: the time since the Unix epoch.
    Wall(Duration),
    /// Of an [`Effect::Random`]: its bytes.
    Random(Vec<u8>),
    /// Of an [`Effect::Roots`]: at least one root. Boxed, as the next, so a completion stays
    /// the size it was.
    Roots(Box<trust::Roots<std::alloc::Global>>),
    /// Of an [`Effect::Roots`]: no root, or a store that would not read: every place looked.
    Untrusted(Box<trust::TrustError>),
    MadeDir,
    RemovedDir,
    /// Of an [`Effect::Ancestors`]: the folders above the root it may read.
    Ancestors(Ancestors),
    /// Of an [`Effect::Allocate`]: space preallocated to at least the requested length.
    Allocated,
    /// Of an [`Effect::Discard`]: the requested hole was punched.
    Discarded,
    /// Of an [`Effect::ReadAdvise`]: the kernel read-ahead was initiated.
    Advised,
    /// Of an [`Effect::Swap`]: the two names were atomically exchanged.
    Swapped,
    /// Of an [`Effect::WriteMany`]: total bytes written across all chunks.
    WrittenMany {
        bytes: u64,
    },
    /// It did not happen. For an append, none of its bytes are durable unless a later sync
    /// says so; for a sync, nothing appended since the last successful one is known durable;
    /// for a write, the file is as it was.
    Failed(IoError),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum DoneKind {
    Read,
    ReadInto,
    ReadMany,
    Appended,
    Synced,
    Ordered,
    WrittenBack,
    Truncated,
    Written,
    Listed,
    Renamed,
    Moded,
    Private,
    Timed,
    Cloned,
    Copied,
    Linked,
    Stat,
    Removed,
    Locked,
    Contended,
    Unlocked,
    Changed,
    Journaled,
    Stamped,
    Entries,
    Unwatched,
    Flushed,
    Fired,
    Mapped,
    MappedWrite,
    Exited,
    Accepted,
    Connected,
    Unlistened,
    Sent,
    HungUp,
    Broken,
    Bound,
    Datagrams,
    SentDatagrams,
    DatagramsFailed,
    Unbound,
    Resolved,
    Unresolved,
    Wall,
    Random,
    Roots,
    Untrusted,
    MadeDir,
    RemovedDir,
    Ancestors,
    Allocated,
    Discarded,
    Advised,
    Swapped,
    WrittenMany,
    Failed,
}

impl Done {
    /// Which variant this is ([`DoneKind`]).
    pub fn kind(&self) -> DoneKind {
        match self {
            Self::Read { .. } => DoneKind::Read,
            Self::ReadInto { .. } => DoneKind::ReadInto,
            Self::ReadMany { .. } => DoneKind::ReadMany,
            Self::Appended { .. } => DoneKind::Appended,
            Self::Synced { .. } => DoneKind::Synced,
            Self::Ordered { .. } => DoneKind::Ordered,
            Self::WrittenBack { .. } => DoneKind::WrittenBack,
            Self::Truncated { .. } => DoneKind::Truncated,
            Self::Written { .. } => DoneKind::Written,
            Self::Listed { .. } => DoneKind::Listed,
            Self::Renamed { .. } => DoneKind::Renamed,
            Self::Moded { .. } => DoneKind::Moded,
            Self::Private { .. } => DoneKind::Private,
            Self::Timed { .. } => DoneKind::Timed,
            Self::Cloned { .. } => DoneKind::Cloned,
            Self::Copied { .. } => DoneKind::Copied,
            Self::Linked { .. } => DoneKind::Linked,
            Self::Stat { .. } => DoneKind::Stat,
            Self::Removed { .. } => DoneKind::Removed,
            Self::Locked { .. } => DoneKind::Locked,
            Self::Contended { .. } => DoneKind::Contended,
            Self::Unlocked { .. } => DoneKind::Unlocked,
            Self::Changed { .. } => DoneKind::Changed,
            Self::Journaled { .. } => DoneKind::Journaled,
            Self::Stamped { .. } => DoneKind::Stamped,
            Self::Entries { .. } => DoneKind::Entries,
            Self::Unwatched { .. } => DoneKind::Unwatched,
            Self::Flushed { .. } => DoneKind::Flushed,
            Self::Fired { .. } => DoneKind::Fired,
            Self::Mapped { .. } => DoneKind::Mapped,
            Self::MappedWrite { .. } => DoneKind::MappedWrite,
            Self::Exited { .. } => DoneKind::Exited,
            Self::Accepted { .. } => DoneKind::Accepted,
            Self::Connected { .. } => DoneKind::Connected,
            Self::Unlistened { .. } => DoneKind::Unlistened,
            Self::Sent { .. } => DoneKind::Sent,
            Self::HungUp { .. } => DoneKind::HungUp,
            Self::Broken { .. } => DoneKind::Broken,
            Self::Bound { .. } => DoneKind::Bound,
            Self::Datagrams { .. } => DoneKind::Datagrams,
            Self::SentDatagrams { .. } => DoneKind::SentDatagrams,
            Self::DatagramsFailed { .. } => DoneKind::DatagramsFailed,
            Self::Unbound { .. } => DoneKind::Unbound,
            Self::Resolved { .. } => DoneKind::Resolved,
            Self::Unresolved { .. } => DoneKind::Unresolved,
            Self::Wall { .. } => DoneKind::Wall,
            Self::Random { .. } => DoneKind::Random,
            Self::Roots { .. } => DoneKind::Roots,
            Self::Untrusted { .. } => DoneKind::Untrusted,
            Self::MadeDir { .. } => DoneKind::MadeDir,
            Self::RemovedDir { .. } => DoneKind::RemovedDir,
            Self::Ancestors { .. } => DoneKind::Ancestors,
            Self::Allocated { .. } => DoneKind::Allocated,
            Self::Discarded { .. } => DoneKind::Discarded,
            Self::Advised { .. } => DoneKind::Advised,
            Self::Swapped { .. } => DoneKind::Swapped,
            Self::WrittenMany { .. } => DoneKind::WrittenMany,
            Self::Failed { .. } => DoneKind::Failed,
        }
    }
}

impl DoneKind {
    /// The variant's name, as `Done`'s source spells it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Read => "Read",
            Self::ReadInto => "ReadInto",
            Self::ReadMany => "ReadMany",
            Self::Appended => "Appended",
            Self::Synced => "Synced",
            Self::Ordered => "Ordered",
            Self::WrittenBack => "WrittenBack",
            Self::Truncated => "Truncated",
            Self::Written => "Written",
            Self::Listed => "Listed",
            Self::Renamed => "Renamed",
            Self::Moded => "Moded",
            Self::Private => "Private",
            Self::Timed => "Timed",
            Self::Cloned => "Cloned",
            Self::Copied => "Copied",
            Self::Linked => "Linked",
            Self::Stat => "Stat",
            Self::Removed => "Removed",
            Self::Locked => "Locked",
            Self::Contended => "Contended",
            Self::Unlocked => "Unlocked",
            Self::Changed => "Changed",
            Self::Journaled => "Journaled",
            Self::Stamped => "Stamped",
            Self::Entries => "Entries",
            Self::Unwatched => "Unwatched",
            Self::Flushed => "Flushed",
            Self::Fired => "Fired",
            Self::Mapped => "Mapped",
            Self::MappedWrite => "MappedWrite",
            Self::Exited => "Exited",
            Self::Accepted => "Accepted",
            Self::Connected => "Connected",
            Self::Unlistened => "Unlistened",
            Self::Sent => "Sent",
            Self::HungUp => "HungUp",
            Self::Broken => "Broken",
            Self::Bound => "Bound",
            Self::Datagrams => "Datagrams",
            Self::SentDatagrams => "SentDatagrams",
            Self::DatagramsFailed => "DatagramsFailed",
            Self::Unbound => "Unbound",
            Self::Resolved => "Resolved",
            Self::Unresolved => "Unresolved",
            Self::Wall => "Wall",
            Self::Random => "Random",
            Self::Roots => "Roots",
            Self::Untrusted => "Untrusted",
            Self::MadeDir => "MadeDir",
            Self::RemovedDir => "RemovedDir",
            Self::Ancestors => "Ancestors",
            Self::Allocated => "Allocated",
            Self::Discarded => "Discarded",
            Self::Advised => "Advised",
            Self::Swapped => "Swapped",
            Self::WrittenMany => "WrittenMany",
            Self::Failed => "Failed",
        }
    }
}

impl fmt::Display for DoneKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl fmt::Display for EffectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(PartialEq, Eq, Debug)]
pub struct Completion {
    pub tag: Tag,
    pub done: Done,
}

/// The internal execution boundary for pure CAS instructions. Production executes each
/// instruction synchronously through `Storage`; test doubles can intercept individual steps.
pub trait Executor {
    fn execute(&mut self, effect: Effect) -> Completion {
        let tag = effect.tag();
        let mut effects = vec![effect];
        let mut out = Vec::new();
        self.submit(&mut effects);
        let since = self.now();
        while self.in_flight() != 0 {
            if self
                .poll(&mut out, blaze_core::wait::Deadline::after(since, Duration::from_secs(120)))
                != 0
            {
                if let Some(done) = out.pop() {
                    return done;
                }
            } else if blaze_core::wait::Deadline::after(since, Duration::from_secs(120))
                .passed(self.now())
            {
                break;
            }
        }
        Completion { tag, done: Done::Failed(IoError("storage instruction stalled".into())) }
    }
    fn submit(&mut self, effects: &mut Vec<Effect>);
    fn poll(&mut self, out: &mut Vec<Completion>, until: blaze_core::wait::Deadline) -> usize;
    fn in_flight(&self) -> usize;
    fn now(&self) -> Duration;
    fn wall_ns(&self) -> u64;
    fn boot(&self) -> Result<blaze_core::Boot, blaze_core::NoBoot>;
    fn direct_mmap_root(&self) -> Option<String> {
        None
    }
    fn storage_head(
        &self,
        _file: &FileName,
        _len: usize,
    ) -> Option<std::io::Result<Option<(Meta, Vec<u8>)>>> {
        None
    }
    fn storage_backed(&self) -> bool {
        false
    }
}
