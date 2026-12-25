//! The system's readings of this thread and of the process, using rustix and libc:
//! what each system gives, and a typed [`Why`] for what it does not.
//!
//! | reading | macOS, a thread | Linux, a thread | macOS, the process | Linux, the process |
//! |---|---|---|---|---|
//! | instructions, cycles | `thread_selfcounts(THSC_TIME_CPI)` (private) | `perf_event_open` group, user mode | `proc_pid_rusage(V4)` `ri_instructions`, `ri_cycles` | not built: [`Why::NotOnThisSystem`] (one perf counter per thread is not a process total) |
//! | user, system time | the same call, Mach units | `getrusage(RUSAGE_THREAD)` | `getrusage(RUSAGE_SELF)` | `getrusage(RUSAGE_SELF)` |
//! | page faults | [`Why::NotPerThread`] | `getrusage(RUSAGE_THREAD)` | `getrusage(RUSAGE_SELF)` | `getrusage(RUSAGE_SELF)` |

use super::{Process, Reading, System, Why};

/// Both getrusage ABIs return seconds and microseconds. Clamp at the same
/// limit as Reading::plus so a large process total cannot roll backwards.
#[cfg(any(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")), target_os = "macos", test))]
fn timeval_ns(sec: i64, usec: i64) -> u64 {
    sec.max(0).unsigned_abs().saturating_mul(1_000_000_000).saturating_add(usec.max(0).unsigned_abs().saturating_mul(1_000))
}

#[cfg(any(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")), test))]
fn rss_bytes(kib: i64) -> u64 {
    kib.max(0).unsigned_abs().saturating_mul(1024)
}

#[cfg(target_os = "macos")]
mod mach {
    use core::sync::atomic::{AtomicU64, Ordering};

    /// The timebase, read once: `numer << 32 | denom`, 0 before the first read. Two first reads
    /// that race read and store the same value.
    static TIMEBASE: AtomicU64 = AtomicU64::new(0);

    /// `units` of Mach absolute time in nanoseconds.
    pub(super) fn ns(units: u64) -> u64 {
        let mut base = TIMEBASE.load(Ordering::Relaxed);
        if base == 0 {
            // SAFETY: Mach fills the two initialized timebase integers.
            let mut info: libc::mach_timebase_info = unsafe { core::mem::zeroed() };
            let status = unsafe { libc::mach_timebase_info(&raw mut info) };
            if status != 0 || info.numer == 0 || info.denom == 0 {
                // SAFETY: a missing timebase makes every Mach-unit duration invalid.
                unsafe { libc::abort() }
            }
            let (numer, denom) = (info.numer, info.denom);
            base = (u64::from(numer) << 32) | u64::from(denom.max(1));
            TIMEBASE.store(base, Ordering::Relaxed);
        }
        let (numer, denom) = (base >> 32, base & 0xffff_ffff);
        u64::try_from(u128::from(units) * u128::from(numer) / u128::from(denom)).map_or(u64::MAX, |ns| ns)
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use core::ffi::{c_int, c_void};

    #[repr(C)]
    #[derive(Default)]
    pub(super) struct ThreadCounts {
        pub instructions: u64,
        pub cycles: u64,
        pub user_mach: u64,
        pub system_mach: u64,
    }

    pub(super) fn thread_counts() -> Result<ThreadCounts, i32> {
        // The private symbol is looked up at runtime; it is absent from public SDKs.
        let address = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"thread_selfcounts".as_ptr()) };
        if address.is_null() { return Err(libc::ENOSYS) }
        type Call = unsafe extern "C" fn(c_int, *mut c_void, usize) -> c_int;
        // SAFETY: libSystem's private thread_selfcounts has this documented C ABI.
        let call: Call = unsafe { core::mem::transmute(address) };
        let mut counts = ThreadCounts::default();
        let result = unsafe { call(3, (&raw mut counts).cast(), core::mem::size_of::<ThreadCounts>()) };
        if result == 0 { Ok(counts) } else { Err(unsafe { *libc::__error() }) }
    }

    pub(super) fn process_usage() -> Result<(libc::rusage, libc::rusage_info_v4), i32> {
        // SAFETY: both C records have valid all-zero initial representations.
        let (mut usage, mut info): (libc::rusage, libc::rusage_info_v4) = unsafe { core::mem::zeroed() };
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) } != 0 {
            return Err(unsafe { *libc::__error() });
        }
        // SAFETY: flavor v4 fills this live rusage_info_v4 record.
        if unsafe { libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4,
            (&raw mut info).cast()) } != 0 {
            return Err(unsafe { *libc::__error() });
        }
        Ok((usage, info))
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn thread() -> System {
    match mac::thread_counts() {
        Err(errno) => System { minor_faults: Reading::Unavailable(Why::NotPerThread), major_faults: Reading::Unavailable(Why::NotPerThread), ..System::none(Why::RefusedOs(errno)) },
        Ok(counts) => {
            let ran = counts.user_mach != 0 || counts.system_mach != 0;
            let (instructions, cycles) = if ran && counts.instructions == 0 && counts.cycles == 0 {
                (Reading::Unavailable(Why::ZeroOnThisHardware), Reading::Unavailable(Why::ZeroOnThisHardware))
            } else {
                (Reading::Got(counts.instructions), Reading::Got(counts.cycles))
            };
            System {
                instructions,
                cycles,
                user_ns: Reading::Got(mach::ns(counts.user_mach)),
                system_ns: Reading::Got(mach::ns(counts.system_mach)),
                minor_faults: Reading::Unavailable(Why::NotPerThread),
                major_faults: Reading::Unavailable(Why::NotPerThread),
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn process() -> Process {
    match mac::process_usage() {
        Err(errno) => Process { system: System::none(Why::RefusedOs(errno)), most_resident: Reading::Unavailable(Why::RefusedOs(errno)) },
        Ok((usage, info)) => {
            let ns = |t: libc::timeval| timeval_ns(t.tv_sec, t.tv_usec as i64);
            Process {
                system: System {
                    instructions: Reading::Got(info.ri_instructions),
                    cycles: Reading::Got(info.ri_cycles),
                    user_ns: Reading::Got(ns(usage.ru_utime)),
                    system_ns: Reading::Got(ns(usage.ru_stime)),
                    minor_faults: Reading::Got(usage.ru_minflt.max(0).unsigned_abs()),
                    major_faults: Reading::Got(usage.ru_majflt.max(0).unsigned_abs()),
                },
                most_resident: Reading::Got(info.ri_lifetime_max_phys_footprint),
            }
        }
    }
}

#[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
mod perf {
    use core::cell::Cell;

    use rustix::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    use rustix::io::Errno;

    use super::super::{Reading, Why};

    #[repr(C)]
    struct PerfAttr {
        kind: u32,
        size: u32,
        config: u64,
        sample_period: u64,
        sample_type: u64,
        read_format: u64,
        flags: u64,
        wakeup_events: u32,
        bp_type: u32,
        bp_addr: u64,
    }
    const _: () = assert!(core::mem::size_of::<PerfAttr>() == 64);

    struct PerfCounters {
        instructions: OwnedFd,
        _cycles: OwnedFd,
    }

    fn open_one(config: u64, group: Option<&OwnedFd>) -> Result<OwnedFd, Errno> {
        let attr = PerfAttr {
            kind: 0, size: 64, config, sample_period: 0, sample_type: 0,
            read_format: (1 << 0) | (1 << 1) | (1 << 3), flags: (1 << 5) | (1 << 6),
            wakeup_events: 0, bp_type: 0, bp_addr: 0,
        };
        let group = group.map_or(-1, |fd| fd.as_raw_fd());
        // SAFETY: attr is a live 64-byte kernel ABI record; the kernel retains
        // no pointer, returns a fresh descriptor, and FD_CLOEXEC is requested.
        let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, &raw const attr, 0, -1, group, 1 << 3) };
        if fd < 0 {
            // SAFETY: syscall reported failure on this thread; errno is thread-local.
            return Err(Errno::from_raw_os_error(unsafe { *libc::__errno_location() }));
        }
        let fd = i32::try_from(fd).map_err(|_| Errno::INVAL)?;
        // SAFETY: successful perf_event_open transferred ownership of the new fd.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn perf_counters_open() -> Result<PerfCounters, Errno> {
        let instructions = open_one(1, None)?;
        let cycles = open_one(0, Some(&instructions))?;
        Ok(PerfCounters { instructions, _cycles: cycles })
    }

    fn perf_counters_read(leader: &OwnedFd) -> Result<(u64, u64), Errno> {
        let mut bytes = [0u8; 40];
        let read = rustix::io::read(leader, &mut bytes)?;
        if read != bytes.len() || u64::from_ne_bytes(bytes[..8].try_into().map_err(|_| Errno::INVAL)?) != 2 {
            return Err(Errno::INVAL);
        }
        let enabled = u64::from_ne_bytes(bytes[8..16].try_into().map_err(|_| Errno::INVAL)?);
        let running = u64::from_ne_bytes(bytes[16..24].try_into().map_err(|_| Errno::INVAL)?);
        if running == 0 { return Ok((0, 0)) }
        let scaled = |bytes: &[u8]| -> Result<u64, Errno> {
            let value = u64::from_ne_bytes(bytes.try_into().map_err(|_| Errno::INVAL)?);
            Ok(u64::try_from(u128::from(value) * u128::from(enabled) / u128::from(running)).unwrap_or(u64::MAX))
        };
        Ok((
            scaled(&bytes[24..32])?,
            scaled(&bytes[32..40])?,
        ))
    }

    // Both fds close at thread exit, including when a perf read fails.
    std::thread_local! {
        static GROUP: Cell<Option<Result<PerfCounters, Errno>>> = const { Cell::new(None) };
    }

    pub(super) fn read() -> (Reading, Reading) {
        GROUP.try_with(|slot| {
        let group = match slot.take() {
            Some(group) => group,
            None => loop {
                match perf_counters_open() {
                    Err(Errno::INTR) => {}
                    Err(errno) => break Err(errno),
                    Ok(counters) => break Ok(counters),
                }
            },
        };
        let counts = group.and_then(|counters| loop {
            match perf_counters_read(&counters.instructions) {
                Err(Errno::INTR) => {}
                Err(errno) => break Err(errno),
                Ok(pair) => break Ok((counters, pair)),
            }
        });
        match counts {
            Ok((counters, (instructions, cycles))) => {
                slot.set(Some(Ok(counters)));
                if instructions == 0 && cycles == 0 {
                    let unavailable = Reading::Unavailable(Why::ZeroOnThisHardware);
                    (unavailable, unavailable)
                } else {
                    (Reading::Got(instructions), Reading::Got(cycles))
                }
            }
            Err(errno) => {
                slot.set(Some(Err(errno)));
                let why = Reading::Unavailable(Why::RefusedOs(errno.raw_os_error()));
                (why, why)
            }
        }
        }).unwrap_or_else(|_| {
            let unavailable = Reading::Unavailable(Why::Refused("thread-local perf counters unavailable"));
            (unavailable, unavailable)
        })
    }
}

/// `getrusage(who)` as readings, and the most resident in bytes.
#[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
fn usage(who: libc::c_int) -> Result<(System, u64), Why> {
    // SAFETY: rusage is an all-integer record, fully initialized by getrusage.
    let mut usage: libc::rusage = unsafe { core::mem::zeroed() };
    // SAFETY: the kernel writes only to the live rusage record.
    if unsafe { libc::getrusage(who, &raw mut usage) } != 0 {
        return Err(Why::RefusedOs(unsafe { *libc::__errno_location() }));
    }
    let system = System {
        instructions: Reading::Unavailable(Why::NotOnThisSystem),
        cycles: Reading::Unavailable(Why::NotOnThisSystem),
        user_ns: Reading::Got(timeval_ns(usage.ru_utime.tv_sec, usage.ru_utime.tv_usec)),
        system_ns: Reading::Got(timeval_ns(usage.ru_stime.tv_sec, usage.ru_stime.tv_usec)),
        minor_faults: Reading::Got(usage.ru_minflt.max(0).unsigned_abs()),
        major_faults: Reading::Got(usage.ru_majflt.max(0).unsigned_abs()),
    };
    Ok((system, rss_bytes(usage.ru_maxrss)))
}

#[cfg(test)]
#[test]
fn rusage_units_and_limits() {
    assert_eq!(timeval_ns(2, 17), 2_000_017_000);
    assert_eq!(timeval_ns(-1, -1), 0);
    assert_eq!(timeval_ns(i64::MAX, 1), u64::MAX);
    assert_eq!(timeval_ns(18_446_744_073, 709_552), u64::MAX);
    assert_eq!(rss_bytes(1_024), 1_048_576);
    assert_eq!(rss_bytes(i64::MAX), u64::MAX);
}

#[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
pub(crate) fn thread() -> System {
    let (instructions, cycles) = perf::read();
    match usage(libc::RUSAGE_THREAD) {
        Ok((system, _)) => System { instructions, cycles, ..system },
        Err(why) => System { instructions, cycles, ..System::none(why) },
    }
}

#[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
pub(crate) fn process() -> Process {
    match usage(libc::RUSAGE_SELF) {
        Ok((system, most)) => Process { system, most_resident: Reading::Got(most) },
        Err(why) => Process { system: System::none(why), most_resident: Reading::Unavailable(why) },
    }
}

#[cfg(not(any(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")), target_os = "macos")))]
pub(crate) fn thread() -> System {
    System::none(Why::NotOnThisSystem)
}

#[cfg(not(any(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")), target_os = "macos")))]
pub(crate) fn process() -> Process {
    Process { system: System::none(Why::NotOnThisSystem), most_resident: Reading::Unavailable(Why::NotOnThisSystem) }
}
