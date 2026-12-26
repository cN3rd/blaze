//! Random reads over 1 GiB of a region on base pages, transparent huge pages and the reserved
//! pool: a dependent chase through one random cycle of its 64-byte lines, the access pattern of
//! a memo, node or intern lookup, timed and counted in page walks per read.
//!
//! The bound: 1 GiB is 512 huge pages, inside the second-level TLB of every machine blaze
//! targets (Skylake and later 1536 entries, Zen 2 and later 2048, Neoverse N1 1280), so on
//! huge pages a read costs one DRAM access and no page walk; on 4 KiB pages it is 262144
//! pages, and nearly every read walks. The target is the bound within 10%: at most 0.1 walks
//! per read on huge pages. The last line is the verdict, and the exit status is 1 when a huge
//! mode is off the bound, 2 when no huge mode yielded a walk count or a counter failed.
//!
//! Run on the first build: `blaze bench -p blaze-mem --bench huge` (Linux; 1 GiB free, and for
//! the reserved mode `sysctl vm.nr_hugepages=600`).


use blaze_int::splitmix::SplitMixExt;
use std::{hint::black_box, time::Instant};

use blaze_mem::{Region, Tag, huge::Pages};

const BYTES: usize = 1 << 30;
const LINE: usize = 64;
const LINES: usize = BYTES / LINE;
/// Reads timed per mode: 8 Mi, about a second on base pages.
const HOPS: u32 = 1 << 23;
/// Walks per read a huge mode may have: the bound (0) within 10% of a read.
#[cfg(target_os = "linux")]
const TARGET_WALKS: f64 = 0.1;

/// One cycle through every line (Sattolo's shuffle): line `i` holds the line read after it.
fn cycle() -> Vec<u32> {
    let Ok(lines) = u32::try_from(LINES) else { panic!("cycle must fit u32 indices") };
    let mut next: Vec<u32> = (0..lines).collect();
    let mut rng = rand_xoshiro::SplitMix64::new(0x6875_6765);
    for i in (1..LINES).rev() {
        next.swap(i, rng.index(i));
    }
    next
}

/// A counter of the page walks of this thread's loads, or why there is none.
#[cfg(target_os = "linux")]
mod walks {
    use std::{io, os::fd::{AsRawFd, FromRawFd, OwnedFd}};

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
        config1: u64,
    }

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    const PERF_TYPE_RAW: u32 = 4;
    const IOC_ENABLE: u32 = 0x2400;
    const IOC_DISABLE: u32 = 0x2401;
    const IOC_RESET: u32 = 0x2403;

    pub(crate) struct Walks {
        fd: OwnedFd,
        pub event: &'static str,
    }

    /// The event that counts a load's page walk (a miss of every TLB level) here.
    #[cfg(target_arch = "x86_64")]
    fn event() -> Option<(u32, u64, &'static str)> {
        const PERF_TYPE_HW_CACHE: u32 = 3;
        let id = std::arch::x86_64::__cpuid(0);
        if [id.ebx, id.edx, id.ecx] == [0x6874_7541, 0x6974_6E65, 0x444D_4163] {
            // "AuthenticAMD": Zen's PMCx045 with every "L2 TLB miss" unit (bits 4 to 7).
            return Some((PERF_TYPE_RAW, 0xF045, "ls_l1_d_tlb_miss.all_l2_miss"));
        }
        // dTLB, read, miss: Intel's DTLB_LOAD_MISSES that cause a walk.
        Some((PERF_TYPE_HW_CACHE, 3 | 1 << 16, "dTLB-load-misses"))
    }

    /// Arm's common event `DTLB_WALK`.
    #[cfg(target_arch = "aarch64")]
    fn event() -> Option<(u32, u64, &'static str)> {
        Some((PERF_TYPE_RAW, 0x34, "dtlb_walk"))
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    fn event() -> Option<(u32, u64, &'static str)> {
        None
    }

    impl Walks {
        pub(crate) fn open() -> io::Result<Walks> {
            let Some((kind, config, event)) = event() else {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "no page walk event known for this architecture",
                ));
            };
            let attr = PerfAttr {
                kind,
                size: core::mem::size_of::<PerfAttr>() as u32,
                config,
                sample_period: 0,
                sample_type: 0,
                read_format: 0,
                flags: 1 | (1 << 5) | (1 << 6),
                wakeup_events: 0,
                bp_type: 0,
                config1: 0,
            };
            // SAFETY: attr is a live kernel ABI record; the kernel returns a new descriptor.
            let raw = unsafe { libc::syscall(libc::SYS_perf_event_open, &attr, 0, -1, -1, 1 << 3) };
            if raw < 0 { return Err(io::Error::last_os_error()); }
            // SAFETY: perf_event_open returned a fresh owned descriptor.
            let fd = unsafe { OwnedFd::from_raw_fd(raw as i32) };
            Ok(Walks { fd, event })
        }

        /// The walks while `f` runs.
        pub(crate) fn count(&self, f: impl FnOnce()) -> Result<u64, String> {
            let fd = self.fd.as_raw_fd();
            // SAFETY: self owns this live perf descriptor throughout both calls. RESET and
            // ENABLE take a scalar zero (this event only), never a user memory address.
            unsafe {
                if libc::ioctl(fd, IOC_RESET.into(), 0) < 0 {
                    return Err(format!("reset page walk counter: {}", io::Error::last_os_error()));
                }
                if libc::ioctl(fd, IOC_ENABLE.into(), 0) < 0 {
                    return Err(format!("enable page walk counter: {}", io::Error::last_os_error()));
                }
            }
            f();
            // SAFETY: self still owns the live perf descriptor. DISABLE takes the same
            // scalar zero as ENABLE and accesses no user memory.
            unsafe {
                if libc::ioctl(fd, IOC_DISABLE.into(), 0) < 0 {
                    return Err(format!("disable page walk counter: {}", io::Error::last_os_error()));
                }
            }
            let mut buf = [0u8; 8];
            let bytes = rustix::io::read(&self.fd, &mut buf)
                .map_err(|error| format!("read page walk counter: {error}"))?;
            if bytes != buf.len() {
                return Err(format!("page walk counter returned {bytes} bytes, expected 8"));
            }
            Ok(u64::from_ne_bytes(buf))
        }
    }
}

/// Keep the region private so only initialized cycles can be chased.
fn made(pages: Pages, next: &[u32]) -> Result<impl Fn(u32), String> {
    if next.len() != LINES {
        return Err(format!("cycle has {} lines, expected {LINES}", next.len()));
    }
    let region =
        Region::reserve_pages(BYTES, pages, Tag::Other).map_err(|error| error.to_string())?;
    #[cfg(target_os = "linux")]
    if pages == Pages::Base {
        // So a machine with transparent huge pages `always` still measures base pages.
        // SAFETY: this fresh, page-aligned reservation is live and exclusively owned.
        // NoHugePage changes only the page policy and discards no data.
        unsafe { rustix::mm::madvise(region.base().as_ptr().cast(), region.reserved(), rustix::mm::Advice::LinuxNoHugepage) }
            .map_err(|error| format!("disable transparent huge pages: {error}"))?;
    }
    region.ensure(BYTES).map_err(|error| error.to_string())?;
    for (line, &to) in next.iter().enumerate() {
        if usize::try_from(to).map_err(|err| format!("cycle line {line}: {err}"))? >= LINES {
            return Err(format!("cycle line {line} points outside the region to {to}"));
        }
        // SAFETY: the fresh region is exclusively owned and committed through BYTES.
        // line < LINES, so the offset is at most BYTES - 64 and the page-aligned
        // base plus that multiple of 64 fits an aligned u32.
        unsafe { region.at(line * LINE).cast::<u32>().as_ptr().write(to) };
    }
    Ok(move |hops: u32| {
        let mut at = 0u32;
        for _ in 0..hops {
            let Ok(index) = usize::try_from(at) else { panic!("invalid cycle index {at}") };
            // SAFETY: zero and every stored successor are below LINES. Each step
            // reads one aligned u32 initialized above, and the closure owns the
            // committed region for its lifetime with no further writes.
            at = unsafe { region.at(index * LINE).cast::<u32>().as_ptr().read_volatile() };
        }
        black_box(at);
    })
}

#[cfg(target_os = "linux")]
fn main() {
    let next = cycle();
    let walks = walks::Walks::open();
    match &walks {
        Ok(walks) => println!("page walks counted by `{}`", walks.event),
        Err(why) => println!("no page walk counter ({why}): timing only"),
    }
    let mut off = Vec::new();
    let mut measured_huge = false;
    let mut counter_failed = false;
    for pages in [Pages::Base, Pages::Transparent, Pages::Reserved] {
        let chase = match made(pages, &next) {
            Ok(chase) => chase,
            Err(why) => {
                println!("{pages:?}: not measured: {why}");
                continue;
            }
        };
        chase(HOPS / 8);
        let start = Instant::now();
        let walked = match &walks {
            Ok(walks) => match walks.count(|| chase(HOPS)) {
                Ok(count) => Some(count),
                Err(why) => {
                    println!("{pages:?}: not measured: {why}");
                    counter_failed = true;
                    continue;
                }
            },
            Err(_) => {
                chase(HOPS);
                None
            }
        };
        let ns = start.elapsed().as_secs_f64() * 1e9 / f64::from(HOPS);
        match walked {
            Some(walked) => {
                let [a, b, c, d, e, f, g, h] = walked.to_le_bytes();
                let low = u32::from_le_bytes([a, b, c, d]);
                let high = u32::from_le_bytes([e, f, g, h]);
                let walks = f64::from(high) * (f64::from(u32::MAX) + 1.0) + f64::from(low);
                let per = walks / f64::from(HOPS);
                println!("{pages:?}: {ns:.1} ns and {per:.3} page walks per read");
                if pages.is_huge() {
                    measured_huge = true;
                    if per > TARGET_WALKS {
                        off.push(format!("{pages:?} at {per:.3} walks per read"));
                    }
                }
            }
            None => println!("{pages:?}: {ns:.1} ns per read"),
        }
    }
    if !off.is_empty() {
        println!("verdict: off the bound ({TARGET_WALKS} walks per read): {}", off.join(", "));
        std::process::exit(1);
    }
    if counter_failed || !measured_huge {
        println!("verdict: unmeasured: incomplete page walk measurements");
        std::process::exit(2);
    }
    println!("verdict: within the bound ({TARGET_WALKS} walks per read on huge pages)");
}

/// Elsewhere only base pages exist for anonymous memory (`blaze_mem::huge`): the reads are
/// timed, with no huge mode to hold to the bound.
#[cfg(not(target_os = "linux"))]
fn main() {
    let next = cycle();
    let chase = match made(Pages::Base, &next) {
        Ok(chase) => chase,
        Err(why) => {
            println!("verdict: unmeasured: Base: {why}");
            std::process::exit(2);
        }
    };
    chase(HOPS / 8);
    let start = Instant::now();
    chase(HOPS);
    let ns = start.elapsed().as_secs_f64() * 1e9 / f64::from(HOPS);
    println!("Base: {ns:.1} ns per read");
    println!(
        "verdict: unmeasured: {} has no huge pages for anonymous memory",
        std::env::consts::OS
    );
    std::process::exit(2);
}
