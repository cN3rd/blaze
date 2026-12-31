//! [`Code`] on the machine: code written through the write view runs through the run view,
//! is rewritten and runs again; the data after the code is in PC-relative reach; a decommit
//! gives the memory back and keeps the rest running; a forked child runs its code and holds
//! no write view.

#![cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]

#[cfg(unix)]
use super::retry_interrupted;
use super::{Code, Data, Handoff, page};

/// The code of `extern "C" fn() -> u32 { n }`: `mov w0, #n; ret`.
#[cfg(target_arch = "aarch64")]
fn returns(n: u16) -> [u8; 8] {
    let mov = 0x5280_0000u32 | (u32::from(n) << 5);
    let ret = 0xd65f_03c0u32;
    let [a, b, c, d] = mov.to_le_bytes();
    let [e, f, g, h] = ret.to_le_bytes();
    [a, b, c, d, e, f, g, h]
}

/// The code of `extern "C" fn() -> u32 { n }`: `mov eax, n; ret`.
#[cfg(target_arch = "x86_64")]
fn returns(n: u16) -> [u8; 6] {
    let [a, b, c, d] = u32::from(n).to_le_bytes();
    [0xb8, a, b, c, d, 0xc3]
}

/// The code, placed at `at`, of a function returning the `u32` at `data`, which it reaches
/// PC-relatively.
fn loads(at: usize, data: usize) -> [u8; 12] {
    let (at, data) = (i128::from(crate::wide(at)), i128::from(crate::wide(data)));
    #[cfg(target_arch = "x86_64")]
    {
        // mov eax, [rip + disp32]; ret
        let disp = i32::try_from(data - (at + 6)).expect("the data in reach");
        let [a, b, c, d] = disp.to_le_bytes();
        [0x8b, 0x05, a, b, c, d, 0xc3, 0, 0, 0, 0, 0]
    }
    #[cfg(target_arch = "aarch64")]
    {
        // adrp x1, data; ldr w0, [x1, #lo12]; ret
        let pages = (data >> 12) - (at >> 12);
        assert!((-(1 << 20)..1 << 20).contains(&pages), "the data in reach");
        let pages = i32::try_from(pages).expect("signed page offset").cast_unsigned();
        let adrp = 0x9000_0001 | ((pages & 3) << 29) | (((pages >> 2) & 0x7_ffff) << 5);
        let lo12 = u32::try_from(data & 0xfff).expect("twelve bits");
        let ldr = 0xb940_0020 | ((lo12 / 4) << 10);
        let [a, b, c, d] = adrp.to_le_bytes();
        let [e, f, g, h] = ldr.to_le_bytes();
        let [i, j, k, l] = 0xd65f_03c0u32.to_le_bytes();
        [a, b, c, d, e, f, g, h, i, j, k, l]
    }
}

/// Calls the function at `at`.
fn call(at: usize) -> u32 {
    // SAFETY: every caller passes the run-view address of code this file wrote, a function
    // `extern "C" fn() -> u32`, in a mapping that is never unmapped (`Code`).
    let function: extern "C" fn() -> u32 = unsafe { core::mem::transmute(at) };
    function()
}

#[test]
fn code_written_through_one_view_runs_through_the_other_and_is_rewritten() {
    let page = page().expect("a page size");
    let mut code = Code::map(page).expect("a mapping");
    assert_ne!(code.write.addr().get(), code.base(), "two views, at two addresses");
    code.write(0, &returns(42)).expect("the first body");
    assert_eq!(call(code.base()), 42);
    // Rewritten in place, after it ran: the cache maintenance of `write` is what makes the
    // second call run the new instructions.
    code.write(0, &returns(7)).expect("the second body");
    assert_eq!(call(code.base()), 7);
    // A word stored through the write view is read through the run view.
    code.store(64, 0x5eed).expect("a word");
    // SAFETY: offset 64 of the run view, mapped readable, 8-aligned, never unmapped.
    let word = unsafe {
        core::ptr::read_volatile(core::ptr::with_exposed_provenance::<u64>(code.base() + 64))
    };
    assert_eq!(word, 0x5eed);
}

/// No `mprotect` makes the run view writable or the write view executable: their maximum
/// protection was lowered when they were made.
#[cfg(target_os = "macos")]
#[test]
fn neither_view_can_gain_the_others_protection() {
    use rustix::mm::{MprotectFlags, mprotect};

    let page = page().expect("a page size");
    let code = Code::map(page).expect("a mapping");
    let (run, write) = (code.exec, code.write);
    let rw = MprotectFlags::READ | MprotectFlags::WRITE;
    let rx = MprotectFlags::READ | MprotectFlags::EXEC;
    for (view, protection, what) in [
        (run, rw, "the run view writable"),
        (run, rw | MprotectFlags::EXEC, "the run view writable and executable"),
        (write, rx, "the write view executable"),
        (write, rw | MprotectFlags::EXEC, "the write view writable and executable"),
    ] {
        // SAFETY: a protection change of a page of `code`'s own views, which the kernel is
        // expected to refuse; no reference needs a permission the call could take away.
        let changed = unsafe { mprotect(view.as_ptr().cast(), page, protection) };
        assert!(changed.is_err(), "mprotect made {what}");
    }
}

#[test]
fn the_data_follows_the_code_in_pc_relative_reach() {
    let page = page().expect("a page size");
    let mut code = Code::map_with_data(page, 2 * page).expect("a mapping");
    assert_eq!(code.data_base(), code.base() + page);
    assert_eq!(code.data_len(), 2 * page);
    let at = code.data_base() + page + 12;
    code.write(0, &loads(code.base(), at)).expect("the load");
    assert_eq!(call(code.base()), 0, "the data starts zeroed");
    // SAFETY: `at` is 4-aligned and inside the data, which is readable and writable and never
    // unmapped; the only reader is the call below, on this thread.
    unsafe {
        core::ptr::write_volatile(core::ptr::with_exposed_provenance_mut::<u32>(at), 0x5eed_f00d)
    };
    assert_eq!(call(code.base()), 0x5eed_f00d);
    assert!(code.write(page, &[0; 4]).is_err(), "the data is not code: a write is refused");
}

#[test]
fn a_decommitted_page_leaves_the_others_running() {
    let page = page().expect("a page size");
    let mut code = Code::map(3 * page).expect("a mapping");
    code.write(0, &returns(1)).expect("the first page's body");
    code.write(page, &returns(2)).expect("the second page's body");
    code.write(2 * page, &returns(3)).expect("the third page's body");
    code.decommit(page, page).expect("the second page given back");
    assert_eq!((call(code.base()), call(code.base() + 2 * page)), (1, 3));
    assert!(code.decommit(page / 2, page).is_err(), "a decommit of part of a page");
    assert!(code.write(page, &[1]).is_err());
    assert!(code.store(page, 0).is_err());
    assert!(code.write_window(page - 1, 2).is_err());
    assert!(code.write_window(0, 3 * page).is_err());
    assert!(code.write_window(usize::MAX, 2).is_err());
    let mut batch = code.begin_patch_batch();
    batch.write_exec(page - 1, &[1]).expect("before hole");
    batch.write_exec(2 * page, &[1]).expect("after hole");
    assert_eq!(batch.finish().expect("flush disjoint ranges"), 2);
    // SAFETY: the test is single-threaded and all calls and patch borrows ended.
    unsafe { code.release() };
}

#[test]
fn invalid_reservations_do_not_advance_data() {
    let len = page().expect("page size");
    assert!(Data::map(usize::MAX).is_err());
    assert!(Code::layout(len, usize::MAX).is_err());
    let mut data = Data::map(len).expect("data mapping");
    assert!(data.reserve(1, 0).is_err());
    assert!(data.reserve(1, 3).is_err());
    assert!(data.reserve(usize::MAX, 8).is_err());
    assert_eq!(data.used(), 0);
    let at = data.reserve(len, 8).expect("whole mapping");
    assert!(data.fill(at + len, &[0]).is_err());
    assert!(data.add_u64_le(usize::MAX, 1).is_err());
    // SAFETY: no pointers to this private data escape the test.
    unsafe { data.release() };
}

#[test]
fn handoff_moves_after_first_use_and_wakes_a_waiter() {
    let handoff = Handoff::new();
    handoff.put(1);
    let moved = Box::new(handoff);
    assert_eq!(moved.take(), 1);
    std::thread::scope(|scope| {
        scope.spawn(|| moved.put(2));
        assert_eq!(moved.take(), 2);
    });
}

/// The process's footprint, as macOS counts it (`TASK_VM_INFO`'s `phys_footprint`).
#[cfg(target_os = "macos")]
fn footprint() -> u64 {
    // SAFETY: Darwin task_info uses 32-bit task, flavor and count fields and
    // returns an array of integer_t words via the caller-provided buffer.
    unsafe extern "C" {
        /// `<mach/task.h>`.
        fn task_info(task: u32, flavor: u32, out: *mut i32, count: *mut u32) -> i32;
    }
    const TASK_VM_INFO: u32 = 22;
    // `task_vm_info_data_t` up to `phys_footprint` (revision 1): 152 bytes, the footprint at
    // byte 144 (`offsetof`, from the SDK's header).
    let mut info = [0u64; 19];
    let mut count = 38u32;
    // SAFETY: `info` has `count` writable 4-byte units, which the call fills at most.
    let asked = unsafe {
        task_info(super::macos::task(), TASK_VM_INFO, info.as_mut_ptr().cast(), &raw mut count)
    };
    assert_eq!(asked, 0, "task_info(TASK_VM_INFO)");
    assert_eq!(count, 38, "task_info returned a truncated revision");
    info[18]
}

/// The cause test of `Code::decommit` on macOS: pages written through the write view count in
/// the footprint, and stop counting once decommitted (what `madvise` on two views did not do).
#[cfg(target_os = "macos")]
#[test]
fn a_decommit_takes_its_pages_out_of_the_footprint() {
    let page = page().expect("a page size");
    let len = 64 << 20;
    let mut code = Code::map(len).expect("a mapping");
    let before = footprint();
    for at in (0..len).step_by(page) {
        code.write(at, &[1]).expect("a byte of each page");
    }
    let written = footprint();
    code.decommit(0, len).expect("given back");
    let after = footprint();
    let mib = |bytes: u64| bytes >> 20;
    assert!(
        written.saturating_sub(before) >= 48 << 20,
        "64 MiB written counted {} MiB",
        mib(written.saturating_sub(before))
    );
    assert!(
        after.saturating_sub(before) <= 8 << 20,
        "64 MiB decommitted still count {} MiB of the {} MiB written",
        mib(after.saturating_sub(before)),
        mib(written.saturating_sub(before))
    );
}

/// The fork rule: a child forked from the program runs its code at the same address, with no
/// step after the fork, and holds no write view. The parent rewrites the code after the fork:
/// a macOS child runs its snapshot (the run view is inherited as a copy), a Linux child the
/// parent's new code (the memfd's pages are shared).
#[cfg(unix)]
#[test]
fn a_forked_child_runs_its_code_and_holds_no_write_view() {
    use rustix::{io, pipe, process};
    use std::os::fd::AsRawFd;

    let page = page().expect("a page size");
    let mut code = Code::map(page).expect("a mapping");
    code.write(0, &returns(42)).expect("the body");
    let (run, write) = (code.base(), code.write);
    // Probe before fork too, so Darwin resolves the mincore symbol in the parent.
    // SAFETY: write points at one page-aligned page. mincore writes one byte per page.
    let mut held = [0];
    assert_eq!(unsafe { libc::mincore(write.as_ptr().cast(), page, held.as_mut_ptr()) }, 0);
    let replacement = returns(7);
    #[cfg(target_os = "linux")]
    let (reader, writer) = pipe::pipe_with(pipe::PipeFlags::CLOEXEC).expect("pipe2");
    #[cfg(target_os = "macos")]
    let (reader, writer) = pipe::pipe().expect("pipe");
    #[cfg(target_os = "macos")]
    for fd in [reader.as_raw_fd(), writer.as_raw_fd()] {
        assert_ne!(unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) }, -1);
    }
    #[cfg(unix)]
    let pid = {
        // SAFETY: child uses direct descriptor IO, pre-resolved mincore and pure
        // machine code, then exits immediately without running destructors.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork: {}", std::io::Error::last_os_error());
        pid
    };
    if pid == 0 {
        if unsafe { libc::close(writer.as_raw_fd()) } != 0 {
            unsafe { libc::_exit(201) };
        }
        if retry_interrupted(|| io::read(&reader, &mut [0]), |e| *e == rustix::io::Errno::INTR)
            != Ok(1)
        {
            unsafe { libc::_exit(202) };
        }
        // SAFETY: mincore probes exactly one aligned page, even if absent, and
        // the output slice has the required one byte. No mapped byte is read.
        let probe = unsafe { libc::mincore(write.as_ptr().cast(), page, held.as_mut_ptr()) };
        if probe != -1 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOMEM) {
            unsafe { libc::_exit(200) };
        }
        let got = call(run);
        unsafe { libc::_exit(got.cast_signed()) };
    }
    // Close the writer even on failure so the child sees EOF instead of
    // waiting forever. Reap before reporting any parent-side failure.
    let rewritten = code.write(0, &replacement);
    let sent = rewritten
        .is_ok()
        .then(|| retry_interrupted(|| io::write(&writer, &[0]), |e| *e == rustix::io::Errno::INTR));
    drop(writer);
    drop(reader);
    let (waited, status) = retry_interrupted(
        || process::waitpid(process::Pid::from_raw(pid), process::WaitOptions::empty()),
        |e| *e == rustix::io::Errno::INTR,
    )
    .unwrap_or_else(|err| {
        panic!("waitpid: {}", std::io::Error::from_raw_os_error(err.raw_os_error()))
    })
    .expect("waitpid with no WNOHANG returns a child");
    assert_eq!(waited.as_raw_pid(), pid, "waitpid");
    rewritten.expect("the parent's new body");
    assert_eq!(sent, Some(Ok(1)), "write to the pipe");
    let expected = if cfg!(target_os = "macos") { 42 } else { 7 };
    assert!(
        status.exited() && status.exit_status() == Some(expected),
        "the child ended with status {:#x} (signal {}; 200 is a write view it should not \
         hold), not by returning {expected} from its code",
        status.as_raw(),
        status.terminating_signal().unwrap_or(0),
    );
    assert_eq!(call(run), 7, "the parent runs its new body");
}
