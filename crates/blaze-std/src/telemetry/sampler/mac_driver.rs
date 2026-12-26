//! The Mach thread calls bstd's sampler stops a worker with (D178), arm64 macOS, behind a safe
//! interface: [`enter`] on the worker's thread, [`sample`] on the sampler's. All calls are
//! PUBLIC: declared in the SDK's `<mach/thread_act.h>`, `<mach/mach_port.h>`, `<pthread.h>`
//! and `<mach-o/dyld.h>`; none is private.
//!
//! | call | header | what it is for |
//! |---|---|---|
//! | `pthread_self`, `pthread_mach_thread_np` | pthread.h | a worker's own Mach thread port |
//! | `mach_port_mod_refs(+1 send)`, `mach_port_deallocate` | mach/mach_port.h | retain a port name for the lifetime of the slot |
//! | `pthread_get_stackaddr_np`, `pthread_get_stacksize_np` | pthread.h | its stack's exact range, the walk's bounds |
//! | `thread_suspend`, `thread_resume` | mach/thread_act.h | stop the worker and let it go |
//! | `thread_get_state(ARM_THREAD_STATE64)` | mach/thread_act.h | the stopped thread's `pc`, `fp` (x29), `sp` |
//! | `mach_vm_read_overwrite` | mach/mach_vm.h | copy frame records without dereferencing untrusted frame pointers |
//! | `_dyld_get_image_vmaddr_slide(0)` | mach-o/dyld.h | the main image's slide, the symbolizer's input |
//!
//! macOS opens no kernel sampler to a process for itself (no perf; kperf needs root), and a
//! signal would interrupt the kernel wait a worker is in; stopping the thread reads one exact
//! instant with nothing running on it.
//!
//! The rule between `thread_suspend` and `thread_resume`: no lock, no allocation, nothing but
//! the slot's own ring (reserved before). The stopped worker may hold the allocator's lock or
//! any other. Use only direct Mach calls and the slot while stopped.

use core::mem::size_of;

use super::sample::{Regs, SamplePlant, Slot, Stack, take_records};
use libc::{_dyld_get_image_vmaddr_slide, mach_task_self, pthread_mach_thread_np, pthread_self};


/// A Mach `kern_return_t` other than `KERN_SUCCESS`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Kern(pub i32);

/// `arm_thread_state64_t` (mach/arm/_structs.h): x0..x28, fp, lr, sp, pc, cpsr, pad.
#[repr(C)]
struct RawState {
    x: [u64; 29],
    fp: u64,
    lr: u64,
    sp: u64,
    pc: u64,
    cpsr: u32,
    pad: u32,
}

/// `ARM_THREAD_STATE64` (mach/arm/thread_status.h).
const ARM_THREAD_STATE64: i32 = 6;
/// `ARM_THREAD_STATE64_COUNT`: the state's size in `natural_t` words.
const STATE_COUNT: u32 = 68;
const _: () = assert!(size_of::<RawState>() == STATE_COUNT as usize * size_of::<u32>());
/// `MACH_PORT_RIGHT_SEND` (mach/port.h).
const MACH_PORT_RIGHT_SEND: u32 = 0;
/// `KERN_FAILURE` (mach/kern_return.h) for a successful call with an incomplete answer.
const KERN_FAILURE: i32 = 5;

// SAFETY: mach/mach_port.h and mach/thread_act.h use 32-bit names, flavors,
// word counts and return codes. The state parameter points to natural_t words.
unsafe extern "C" {
    // #[blaze::noalloc(trusted = "Mach C syscall")]
    // #[blaze::nopanic(trusted = "Mach C syscall")]
    fn mach_port_mod_refs(task: u32, name: u32, right: u32, delta: i32) -> i32;
    fn mach_port_deallocate(task: u32, name: u32) -> i32;
    fn mach_vm_read_overwrite(task: u32, addr: u64, size: u64, destination: u64, copied: *mut u64) -> i32;
    // #[blaze::noalloc(trusted = "Mach C syscall")]
    // #[blaze::nopanic(trusted = "Mach C syscall")]
    fn thread_suspend(target: u32) -> i32;
    // #[blaze::noalloc(trusted = "Mach C syscall")]
    // #[blaze::nopanic(trusted = "Mach C syscall")]
    fn thread_resume(target: u32) -> i32;
    // #[blaze::noalloc(trusted = "Mach C syscall")]
    // #[blaze::nopanic(trusted = "Mach C syscall")]
    fn thread_get_state(target: u32, flavor: i32, state: *mut u32, count: *mut u32) -> i32;
}

impl Drop for Slot {
    fn drop(&mut self) {
        if self.entered() {
            // SAFETY: only a successful record_stack owns the +1 from enter.
            // Exclusive drop excludes samplers. Deallocate also handles a dead name.
            if unsafe { mach_port_deallocate(mach_task_self(), self.marks().thread) } != 0 {
                // Drop cannot report the failure. Retrying could release a reused port name.
            }
        }
    }
}

/// The calling thread enters `slot`: its port (with one more send reference, held until the
/// slot drops, so the port's name stays this thread's: a dead thread's name is a dead name
/// that `thread_suspend` refuses, never another thread) and its stack's exact top. `false`
/// when the slot was entered already.
// #[blaze::noalloc]
// #[blaze::nopanic]
pub fn enter(slot: &Slot) -> Result<bool, Kern> {
    if slot.entered() {
        return Ok(false);
    }
    // Darwin mach/error.h: unix_err(errno) = err_kern | err_sub(3) | errno.
    // Keep the pthread stack query's ERANGE distinct from Mach call failures.
    // SAFETY: pthread_self identifies this live worker thread.
    let thread = unsafe { pthread_self() };
    let top = unsafe { libc::pthread_get_stackaddr_np(thread) } as usize;
    let size = unsafe { libc::pthread_get_stacksize_np(thread) };
    let stack = (top.checked_sub(size).ok_or(Kern(KERN_FAILURE))?, top);
    // SAFETY: pthread_self identifies the calling thread, alive for the query.
    let port = unsafe { pthread_mach_thread_np(pthread_self()) };
    let task = unsafe { mach_task_self() };
    // SAFETY: pthread lends this task's thread send right. Retain one user reference.
    let said = unsafe { mach_port_mod_refs(task, port, MACH_PORT_RIGHT_SEND, 1) };
    if said != 0 {
        return Err(Kern(said));
    }
    if slot.record_stack(port, stack.0 as u64, stack.1 as u64) {
        return Ok(true);
    }
    // Another thread claimed the slot after our first check. Only its reference
    // must outlive registration. Our thread and its port are still live here.
    // SAFETY: undo exactly the successful +1 above, on the same send right.
    let released = unsafe { mach_port_mod_refs(task, port, MACH_PORT_RIGHT_SEND, -1) };
    if released == 0 { Ok(false) } else { Err(Kern(released)) }
}

/// What one sample of a worker did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Taken {
    /// The worker was walked (or counted parked, as its mark said while it was stopped).
    Sampled,
    /// Marked parked before the stop: counted, not stopped.
    Parked,
    /// Not entered yet, or its ring is closed or being written.
    Skipped,
}

/// One sample of the worker of `slot`, from the sampler thread, which must not be a thread that
/// entered a slot: stops it, reads its registers, walks its stack inside its recorded range, and
/// lets it go. The worker's mark is read while it is stopped, so a parked worker is counted
/// parked, never walked.
// #[blaze::noalloc]
// #[blaze::nopanic]
pub fn sample(slot: &Slot, tick: u64) -> Result<Taken, Kern> {
    if !slot.entered() {
        return Ok(Taken::Skipped);
    }
    if slot.marks().parked {
        let counted = slot.write(|ring, _| ring.parked_tick());
        return Ok(if counted { Taken::Parked } else { Taken::Skipped });
    }
    let port = slot.marks().thread;
    let (low, high) = slot.stack();
    // SAFETY: pthread_self identifies the live calling thread for this query.
    if port == unsafe { pthread_mach_thread_np(pthread_self()) } {
        return Ok(Taken::Skipped);
    }
    // Resolve before suspension: the worker may be holding dyld's lock.
    // SAFETY: entered() acquired the send reference published by enter. The
    // slot borrow keeps its name reserved even if the worker has since exited.
    let said = unsafe { thread_suspend(port) };
    if said != 0 {
        return Err(Kern(said));
    }
    // From here to the resume: no lock, no allocation, only this slot's ring.
    let mut state = RawState { x: [0; 29], fp: 0, lr: 0, sp: 0, pc: 0, cpsr: 0, pad: 0 };
    let mut count = STATE_COUNT;
    // SAFETY: `state` is an `arm_thread_state64_t` of `count` words for the kernel to fill; the
    // thread is suspended, so the state is the instant it stopped at.
    let got = unsafe { thread_get_state(port, ARM_THREAD_STATE64, core::ptr::addr_of_mut!(state).cast(), &mut count) };
    let mut taken = Taken::Skipped;
    if got == 0 && count == STATE_COUNT {
        // On an alternate stack keep just the PC. Even an aligned, in-range FP
        // need not name initialized Rust memory. Let Mach copy each whole record
        // and let the walker record Stop::Bounds on a failed or short copy.
        let fp = if state.sp >= low && state.sp < high { state.fp } else { 0 };
        let regs = Regs { pc: state.pc, fp, sp: state.sp };
        let wrote = slot.write(|ring, marks| {
            let stack = Stack { low: state.sp, high };
            let read = |addr| read_frame(stack, addr);
            take_records(ring, marks.parked, regs, high, marks.span, tick, read, SamplePlant::None);
        });
        if wrote {
            taken = Taken::Sampled;
        }
    }
    // SAFETY: suspended above, not yet resumed: one suspend, one resume.
    let resumed = unsafe { thread_resume(port) };
    if resumed != 0 {
        return Err(Kern(resumed));
    }
    if got != 0 {
        return Err(Kern(got));
    }
    if count != STATE_COUNT {
        return Err(Kern(KERN_FAILURE));
    }
    Ok(taken)
}

/// The main executable's slide (`_dyld_get_image_vmaddr_slide(0)`): what ASLR added to every
/// address its symbol table names.
// #[blaze::noalloc]
// #[blaze::nopanic]
pub fn main_image_slide() -> u64 {
    // SAFETY: index 0 is always loaded (the main executable); the call reads dyld's table.
    u64::from_ne_bytes(unsafe { _dyld_get_image_vmaddr_slide(0) }.to_ne_bytes())
}

fn read_frame(stack: Stack, at: u64) -> Option<(u64, u64)> {
    if at == 0 || at & (super::sample::ALIGN - 1) != 0 || !stack.holds_record(at) { return None; }
    let mut words = [0u64; 2];
    let mut copied = 0u64;
    // SAFETY: Mach validates the source address; the destination is our live 16-byte buffer.
    if unsafe { mach_vm_read_overwrite(mach_task_self(), at, 16, words.as_mut_ptr() as u64, &mut copied) } != 0 || copied != 16 {
        return None;
    }
    Some((words[0], words[1]))
}
