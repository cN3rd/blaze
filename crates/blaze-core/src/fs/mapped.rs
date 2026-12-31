//! Read-only file mappings. The length and range are checked against the same open descriptor
//! that is mapped. Callers must not write or truncate mapped bytes while a mapping lives.

use std::{fmt, fs::File, io, ops::Deref, path::Path};

pub(crate) fn map(path: &Path) -> io::Result<crate::Mapping> {
    map_extent(path, crate::Extent::Whole)
}

pub(crate) fn map_extent(path: &Path, extent: crate::Extent) -> io::Result<crate::Mapping> {
    let file = File::open(path)?;
    // SAFETY: Effect::Map requires mapped bytes to remain unchanged and the file untruncated
    // for the lifetime of the mapping. Callers replace sealed files by rename.
    let mapped = unsafe {
        match extent {
            crate::Extent::Whole => MapOptions::new().map(&file),
            crate::Extent::Range { at, len } => MapOptions::new().map_range(&file, at, len),
        }
    }?;
    Ok(crate::Mapping::file(mapped))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Advice {
    #[default]
    Normal,
    Sequential,
    Random,
    WillNeed,
    PageOut,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MapOptions {
    populate: bool,
    #[cfg(target_os = "linux")]
    huge: bool,
    advice: Advice,
}

impl Default for MapOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl MapOptions {
    pub(crate) const fn new() -> Self {
        Self {
            populate: false,
            #[cfg(target_os = "linux")]
            huge: true,
            advice: Advice::Normal,
        }
    }

    #[cfg(test)]
    pub(crate) const fn populate(self, populate: bool) -> Self {
        Self { populate, ..self }
    }

    #[cfg(test)]
    pub(crate) const fn huge_pages(self, huge: bool) -> Self {
        #[cfg(target_os = "linux")]
        {
            Self { huge, ..self }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = huge;
            self
        }
    }

    #[cfg(test)]
    pub(crate) const fn advise(self, advice: Advice) -> Self {
        Self { advice, ..self }
    }

    /// # Safety
    /// The file must not be written or truncated while the returned mapping lives.
    #[cfg(test)]
    pub(crate) unsafe fn open(self, path: &Path) -> io::Result<Mapped> {
        let file = File::open(path)?;
        // SAFETY: delegated to the caller.
        unsafe { self.map(&file) }
    }

    /// # Safety
    /// The file must not be written or truncated while the returned mapping lives.
    pub(crate) unsafe fn map(self, file: &File) -> io::Result<Mapped> {
        let len = file.metadata()?.len();
        // SAFETY: delegated to the caller.
        unsafe { self.map_range_known(file, 0, len, len) }
    }

    /// # Safety
    /// The mapped range must not be written or truncated while the mapping lives.
    pub(crate) unsafe fn map_range(self, file: &File, at: u64, len: u64) -> io::Result<Mapped> {
        let file_len = file.metadata()?.len();
        // SAFETY: delegated to the caller.
        unsafe { self.map_range_known(file, at, len, file_len) }
    }

    unsafe fn map_range_known(
        self,
        file: &File,
        at: u64,
        len: u64,
        file_len: u64,
    ) -> io::Result<Mapped> {
        if at.checked_add(len).is_none_or(|end| end > file_len) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("a mapping of {len} bytes at {at} runs past the file's end at {file_len}"),
            ));
        }
        if len == 0 {
            return Ok(Mapped::EMPTY);
        }
        let granule = crate::wide_len(granularity());
        let from = at - at % granule;
        let slack = usize::try_from(at - from).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "mapping alignment exceeds address space")
        })?;
        let len = usize::try_from(len).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "a range larger than memory")
        })?;
        let mapped =
            slack.checked_add(len).filter(|&n| isize::try_from(n).is_ok()).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "a range larger than memory")
            })?;
        let mut options = memmap2::MmapOptions::new();
        options.offset(from).len(mapped);
        #[cfg(target_os = "linux")]
        if self.populate {
            options.populate();
        }
        // SAFETY: the caller keeps the bytes immutable and untruncated; the descriptor was
        // checked above, the offset is aligned and the mapped length fits the address space.
        let inner = unsafe { options.map(file) }?;
        #[cfg(target_os = "linux")]
        if self.huge && mapped >= 2 << 20 {
            let _ = inner.advise(memmap2::Advice::HugePage);
        }
        #[cfg(target_os = "macos")]
        if self.populate && self.advice != Advice::WillNeed {
            let _ = inner.advise(memmap2::Advice::WillNeed);
        }
        let result = Mapped { inner: Some(inner), slack, len };
        if self.advice != Advice::Normal {
            let _ = result.advise(self.advice);
        }
        Ok(result)
    }
}

pub fn granularity() -> usize {
    #[cfg(unix)]
    {
        rustix::param::page_size()
    }
    #[cfg(windows)]
    {
        64 << 10
    }
    #[cfg(not(any(unix, windows)))]
    {
        1
    }
}

pub struct Mapped {
    inner: Option<memmap2::Mmap>,
    slack: usize,
    len: usize,
}

impl Mapped {
    pub(crate) const EMPTY: Self = Self { inner: None, slack: 0, len: 0 };

    #[cfg(test)]
    pub(crate) unsafe fn open(path: &Path) -> io::Result<Self> {
        // SAFETY: delegated to the caller.
        unsafe { MapOptions::new().open(path) }
    }

    #[cfg(test)]
    pub(crate) unsafe fn map(file: &File) -> io::Result<Self> {
        // SAFETY: delegated to the caller.
        unsafe { MapOptions::new().map(file) }
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        self.inner.as_ref().map_or(&[], |map| &map[self.slack..self.slack + self.len])
    }

    #[cfg(test)]
    pub(crate) fn slack(&self) -> usize {
        self.slack
    }

    pub(crate) fn advise(&self, advice: Advice) -> io::Result<()> {
        #[cfg(unix)]
        if let Some(map) = &self.inner {
            if advice == Advice::PageOut {
                // SAFETY: these are shared, read-only file pages; dropping them from memory
                // causes a subsequent access to re-fault the same immutable file bytes.
                return unsafe { map.unchecked_advise(memmap2::UncheckedAdvice::DontNeed) };
            }
            let advice = match advice {
                Advice::Normal => memmap2::Advice::Normal,
                Advice::Sequential => memmap2::Advice::Sequential,
                Advice::Random => memmap2::Advice::Random,
                Advice::WillNeed => memmap2::Advice::WillNeed,
                Advice::PageOut => unreachable!(),
            };
            return map.advise(advice);
        }
        let _ = advice;
        Ok(())
    }
}

impl Deref for Mapped {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.bytes()
    }
}

impl AsRef<[u8]> for Mapped {
    fn as_ref(&self) -> &[u8] {
        self.bytes()
    }
}

impl fmt::Debug for Mapped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Mapped({} bytes)", self.len)
    }
}

#[cfg(test)]
mod tests;
