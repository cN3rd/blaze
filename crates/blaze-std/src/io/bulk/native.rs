use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
#[cfg(target_os = "macos")]
use std::os::fd::AsRawFd;
use std::marker::PhantomData;

use rustix::{fs::{self, Mode, OFlags, CWD}, io::{self, Errno}};

use super::{
    BatchReadOutcome, BatchReadReq, BulkError, BulkOp, BulkReader, BulkStats, DisjointWrite,
    FixedSlabPool, FixedSliceWrite, ReadAction, ReadProgress, SliceWriter, BulkWriter,
    validate_disjoint_fixed_writes, validate_disjoint_writes,
};

fn open(dir: BorrowedFd<'_>, bytes: &[u8], flags: OFlags) -> Result<OwnedFd, BulkError> {
    let name = std::ffi::CString::new(bytes).map_err(|_| BulkError::InvalidPath { index: 0 })?;
    if bytes.is_empty() {
        return Err(BulkError::InvalidPath { index: 0 });
    }
    fs::openat(dir, name.as_c_str(), flags | OFlags::CLOEXEC, Mode::empty())
        .map_err(|errno| BulkError::Os { op: BulkOp::Open, errno })
}

pub struct NativeBulkReader<'a> {
    dir: OwnedFd,
    stats: BulkStats,
    _marker: PhantomData<&'a ()>,
}

impl NativeBulkReader<'static> {
    pub fn new_at(dir: BorrowedFd<'_>) -> Result<Self, BulkError> {
        Ok(Self {
            dir: io::fcntl_dupfd_cloexec(dir, 0)
                .map_err(|errno| BulkError::Os { op: BulkOp::Open, errno })?,
            stats: BulkStats::default(),
            _marker: PhantomData,
        })
    }
}

impl BulkReader for NativeBulkReader<'_> {
    fn read_batch_into_slab(
        &mut self,
        requests: &[BatchReadReq<'_>],
        pool: &mut FixedSlabPool,
        outcomes: &mut [Result<BatchReadOutcome, BulkError>],
    ) -> Result<usize, BulkError> {
        if requests.len() != outcomes.len() {
            return Err(BulkError::OutputMismatch { requests: requests.len(), outcomes: outcomes.len() });
        }
        for (index, (req, outcome)) in requests.iter().zip(outcomes).enumerate() {
            *outcome = self.read_one(req.path, req.slot_index, req.max_bytes, req.expected_len, pool, index);
        }
        Ok(requests.len())
    }

    fn read_file_into_slot(
        &mut self,
        path: &[u8],
        slot_index: usize,
        max_bytes: usize,
        pool: &mut FixedSlabPool,
    ) -> Result<BatchReadOutcome, BulkError> {
        self.read_one(path, slot_index, max_bytes, None, pool, 0)
    }

    fn stats(&self) -> BulkStats { self.stats }
}

impl NativeBulkReader<'_> {
    fn read_one(&mut self, bytes: &[u8], slot: usize, max: usize, expected: Option<usize>,
        pool: &mut FixedSlabPool, index: usize) -> Result<BatchReadOutcome, BulkError> {
        let buffer = pool.slot_slice_mut(slot)?;
        if max > buffer.len() {
            return Err(BulkError::BufferTooSmall { needed: max, capacity: buffer.len() });
        }
        let name = std::ffi::CString::new(bytes).map_err(|_| BulkError::InvalidPath { index })?;
        if bytes.is_empty() {
            return Err(BulkError::InvalidPath { index });
        }
        let file = fs::openat(&self.dir, name.as_c_str(), OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())
            .map_err(|errno| BulkError::Os { op: BulkOp::Open, errno })?;
        let mut progress = ReadProgress::new(max, expected, max);
        loop {
            match progress.next_action() {
                ReadAction::Read { offset, len } => {
                    let result = io::pread(&file, &mut buffer[offset..offset + len], offset as u64);
                    progress.on_read(result, &mut self.stats);
                }
                ReadAction::ProbeCap { offset } => {
                    let mut byte = [0];
                    progress.on_probe(io::pread(&file, &mut byte, offset), &mut self.stats);
                }
                ReadAction::Complete(result) => return Ok(result),
                ReadAction::Error(error) => return Err(error),
            }
        }
    }
}

pub struct NativeSliceWriter<'a> {
    file: OwnedFd,
    stats: BulkStats,
    _marker: PhantomData<&'a ()>,
}

impl NativeSliceWriter<'static> {
    pub fn from_owned_fd(file: OwnedFd) -> Result<Self, BulkError> {
        Ok(Self { file, stats: BulkStats::default(), _marker: PhantomData })
    }

    pub fn from_owned_fd_worker_pool(file: OwnedFd) -> Result<Self, BulkError> {
        Self::from_owned_fd(file)
    }

}

impl SliceWriter for NativeSliceWriter<'_> {
    fn prepare_output(&mut self, len: u64) -> Result<(), BulkError> {
        Self::prepare_file(&self.file, len)
    }

    fn write_disjoint_slices(&mut self, _pool: &mut FixedSlabPool,
        slices: &[DisjointWrite<'_>]) -> Result<u64, BulkError> {
        validate_disjoint_writes(slices)?;
        let mut written = 0u64;
        for slice in slices {
            self.write_all(slice.file_offset, slice.bytes)?;
            written += slice.bytes.len() as u64;
        }
        Ok(written)
    }

    fn write_fixed_slices(&mut self, pool: &FixedSlabPool,
        slices: &[FixedSliceWrite]) -> Result<u64, BulkError> {
        validate_disjoint_fixed_writes(pool, slices)?;
        let mut written = 0u64;
        for slice in slices {
            let slot = pool.slot_slice(slice.slot_index)?;
            self.write_all(slice.file_offset, &slot[slice.slot_offset..slice.slot_offset + slice.len])?;
            written += slice.len as u64;
        }
        Ok(written)
    }

    fn sync_data(&mut self) -> Result<(), BulkError> {
        #[cfg(target_os = "macos")]
        {
            // SAFETY: this fcntl command takes no pointer and operates on the owned descriptor.
            if unsafe { libc::fcntl(self.file.as_raw_fd(), libc::F_BARRIERFSYNC) } < 0 {
                return Err(BulkError::Os { op: BulkOp::SyncData,
                    errno: Errno::from_raw_os_error(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)) });
            }
            return Ok(());
        }
        #[cfg(not(target_os = "macos"))]
        fs::fdatasync(&self.file).map_err(|errno| BulkError::Os { op: BulkOp::SyncData, errno })
    }

    fn sync_full(&mut self) -> Result<(), BulkError> {
        #[cfg(target_os = "macos")]
        {
            // SAFETY: this fcntl command takes no pointer and operates on the owned descriptor.
            if unsafe { libc::fcntl(self.file.as_raw_fd(), libc::F_FULLFSYNC) } < 0 {
                return Err(BulkError::Os { op: BulkOp::SyncFull,
                    errno: Errno::from_raw_os_error(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)) });
            }
            return Ok(());
        }
        #[cfg(not(target_os = "macos"))]
        fs::fsync(&self.file).map_err(|errno| BulkError::Os { op: BulkOp::SyncFull, errno })
    }

    fn stats(&self) -> BulkStats { self.stats }
}

impl NativeSliceWriter<'_> {
    pub fn prepare_file(fd: impl AsFd, len: u64) -> Result<(), BulkError> {
        if len > i64::MAX as u64 {
            return Err(BulkError::InvalidArg {
                op: BulkOp::Preallocate, what: "output length exceeds signed file offset",
            });
        }
        #[cfg(target_os = "linux")]
        if len != 0 {
            match fs::fallocate(&fd, fs::FallocateFlags::empty(), 0, len) {
                Ok(()) | Err(Errno::OPNOTSUPP) => {}
                Err(errno) => return Err(BulkError::Os { op: BulkOp::Preallocate, errno }),
            }
        }
        #[cfg(target_os = "macos")]
        {
            let size = fs::fstat(&fd).map_err(|errno| BulkError::Os { op: BulkOp::Stat, errno })?.st_size;
            let additional = i64::try_from(len).unwrap() - size.max(0);
            if additional > 0 {
                let mut store = libc::fstore_t {
                    fst_flags: libc::F_ALLOCATECONTIG | libc::F_ALLOCATEALL,
                    fst_posmode: libc::F_PEOFPOSMODE,
                    fst_offset: 0, fst_length: additional, fst_bytesalloc: 0,
                };
                // SAFETY: fcntl synchronously reads/writes this live fstore_t.
                let status = unsafe { libc::fcntl(fd.as_fd().as_raw_fd(), libc::F_PREALLOCATE, &mut store) };
                if status < 0 {
                    store.fst_flags = libc::F_ALLOCATEALL;
                    // SAFETY: same live fstore_t; retry without contiguous-allocation preference.
                    if unsafe { libc::fcntl(fd.as_fd().as_raw_fd(), libc::F_PREALLOCATE, &mut store) } < 0 {
                        return Err(BulkError::Os {
                            op: BulkOp::Preallocate,
                            errno: Errno::from_raw_os_error(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)),
                        });
                    }
                }
            }
        }
        fs::ftruncate(fd, len).map_err(|errno| BulkError::Os { op: BulkOp::Preallocate, errno })
    }
    fn write_all(&mut self, offset: u64, mut bytes: &[u8]) -> Result<(), BulkError> {
        let mut at = offset;
        let mut retries = 0;
        while !bytes.is_empty() {
            match io::pwrite(&self.file, bytes, at) {
                Ok(0) => return Err(BulkError::ShortIoExhausted {
                    op: BulkOp::WriteFixed, offset, transferred: (at - offset) as usize,
                    expected: bytes.len() + (at - offset) as usize,
                }),
                Ok(n) => { at += n as u64; bytes = &bytes[n..]; retries = 0; }
                Err(Errno::INTR | Errno::AGAIN) if retries < super::MAX_SHORT_IO_RETRIES => {
                    retries += 1;
                    self.stats.short_io_retries += 1;
                }
                Err(Errno::INTR | Errno::AGAIN) => return Err(BulkError::ShortIoExhausted {
                    op: BulkOp::WriteFixed, offset, transferred: (at - offset) as usize,
                    expected: bytes.len() + (at - offset) as usize,
                }),
                Err(errno) => return Err(BulkError::Os { op: BulkOp::WriteFixed, errno }),
            }

        }
        self.stats.fixed_writes += 1;
        Ok(())
    }
}

impl BulkWriter for NativeSliceWriter<'_> {}

pub fn read_output_slice_at(fd: BorrowedFd<'_>, offset: u64, mut dst: &mut [u8]) -> Result<(), BulkError> {
    if offset.checked_add(dst.len() as u64).is_none_or(|end| end > i64::MAX as u64) {
        return Err(BulkError::InvalidArg { op: BulkOp::ReadFixed, what: "output read range overflows" });
    }
    let mut at = offset;
    let mut retries = 0;
    while !dst.is_empty() {
        match io::pread(fd, &mut *dst, at) {
            Ok(0) => return Err(BulkError::ShortIoExhausted {
                op: BulkOp::ReadFixed, offset, transferred: (at - offset) as usize,
                expected: dst.len() + (at - offset) as usize,
            }),
            Ok(n) => { at += n as u64; dst = &mut dst[n..]; retries = 0; }
            Err(Errno::INTR | Errno::AGAIN) if retries < super::MAX_SHORT_IO_RETRIES => retries += 1,
            Err(Errno::INTR | Errno::AGAIN) => return Err(BulkError::ShortIoExhausted {
                op: BulkOp::ReadFixed, offset, transferred: (at - offset) as usize,
                expected: dst.len() + (at - offset) as usize,
            }),
            Err(errno) => return Err(BulkError::Os { op: BulkOp::ReadFixed, errno }),
        }
    }
    Ok(())
}

pub fn read_host_file_chunked(path: &[u8], pool: &mut FixedSlabPool, stats: &mut BulkStats,
    on_chunk: &mut impl FnMut(&[u8])) -> Result<u64, BulkError> {
    let file = open(CWD, path, OFlags::RDONLY)?;
    let buf = pool.slot_slice_mut(0)?;
    let mut offset = 0u64;
    let mut retries = 0;
    loop {
        match io::pread(&file, &mut *buf, offset) {
            Ok(0) => return Ok(offset),
            Ok(n) => {
                on_chunk(&buf[..n]);
                offset += n as u64;
                stats.fixed_reads += 1;
                retries = 0;
            }
            Err(Errno::INTR | Errno::AGAIN) if retries < super::MAX_SHORT_IO_RETRIES => {
                retries += 1;
                stats.short_io_retries += 1;
            }
            Err(Errno::INTR | Errno::AGAIN) => return Err(BulkError::ShortIoExhausted {
                op: BulkOp::ReadFixed, offset, transferred: 0, expected: buf.len(),
            }),
            Err(errno) => return Err(BulkError::Os { op: BulkOp::ReadFixed, errno }),
        }
    }
}
