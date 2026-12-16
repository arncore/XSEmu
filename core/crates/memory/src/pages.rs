//! Remapping physical pages for the GPU's page pools (`RegisterPagePoolX`, `CopyPageMappingsX`
//! and the rest): the 64 KiB pages already mapped at one run of title addresses are mapped again
//! at another, in batches, as aliases of the same memory. The physical pages are the kernel's
//! (`xsemu_kernel`'s `physical.rs`), which installs the implementation when a title starts; the
//! GPU crate only depends on this one. Until it is installed, [`remap`] fails with
//! [`RemapError::Unavailable`].

use std::fmt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// A physical page: 64 KiB.
pub const PAGE: u64 = 0x1_0000;

/// What a run of destination pages gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The physical pages mapped at `va`, `va + PAGE`, … in order.
    Run(u64),
    /// The one physical page mapped at `va`, at every destination page.
    Repeat(u64),
    /// No page: the destination goes back to an unmapped placeholder.
    Nothing,
}

/// `pages` destination pages from `at` get `from`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Remap {
    pub at: u64,
    pub pages: u64,
    pub from: Source,
}

impl Remap {
    /// The address whose page the `i`th destination page gets, or `None` to unmap it.
    pub fn source(&self, i: u64) -> Option<u64> {
        match self.from {
            Source::Run(va) => Some(va.wrapping_add(i.wrapping_mul(PAGE))),
            Source::Repeat(va) => Some(va),
            Source::Nothing => None,
        }
    }
}

/// Why a batch changed nothing, with the first page that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemapError {
    /// A destination or source address that isn't 64 KiB aligned.
    Misaligned { at: u64 },
    /// A destination page outside every reservation the title made mappable with 64 KiB pages.
    NotMappable { at: u64 },
    /// A source page with no physical page mapped at it.
    SourceUnmapped { va: u64 },
    /// The host refused to map or unmap the destination page `at`; the pages done before it were
    /// put back.
    Host { at: u64, code: u32 },
    /// No title is running, so there are no physical pages to remap.
    Unavailable,
}

impl fmt::Display for RemapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            RemapError::Misaligned { at } => write!(f, "{at:#x} is not 64 KiB aligned"),
            RemapError::NotMappable { at } => write!(f, "{at:#x} is not in a mappable reservation of 64 KiB pages"),
            RemapError::SourceUnmapped { va } => write!(f, "no physical page is mapped at {va:#x}"),
            RemapError::Host { at, code } => write!(f, "the host refused to remap {at:#x} (error {code})"),
            RemapError::Unavailable => write!(f, "page remap not available: no title is running"),
        }
    }
}

impl std::error::Error for RemapError {}

/// What remapping costs, for the overlay and the log.
pub struct Stats {
    pub batches: AtomicU64,
    /// Destination pages mapped as aliases.
    pub mapped: AtomicU64,
    /// Destination pages unmapped.
    pub unmapped: AtomicU64,
    /// Batches that failed and changed nothing.
    pub failed: AtomicU64,
    /// Time spent in batches.
    pub ns: AtomicU64,
}

pub static STATS: Stats = Stats {
    batches: AtomicU64::new(0),
    mapped: AtomicU64::new(0),
    unmapped: AtomicU64::new(0),
    failed: AtomicU64::new(0),
    ns: AtomicU64::new(0),
};

/// Applies a whole batch, or none of it.
pub type Remapper = fn(&[Remap]) -> Result<(), RemapError>;

static REMAPPER: OnceLock<Remapper> = OnceLock::new();

/// Makes `remapper` the process's; the first one installed stays.
pub fn install(remapper: Remapper) {
    let _ = REMAPPER.get_or_init(|| remapper);
}

/// Applies `batch` in order: all of it, checked before anything changes, or none of it. A
/// destination page maps the same physical page as its source address, one copy shared, with
/// the destination reservation's protection and the source page's cache attribute; a page
/// already mapped there is replaced. [`crate::sections`] has the new views before it returns.
pub fn remap(batch: &[Remap]) -> Result<(), RemapError> {
    let remapper = REMAPPER.get().ok_or(RemapError::Unavailable)?;
    let started = std::time::Instant::now();
    let result = remapper(batch);
    STATS.batches.fetch_add(1, Ordering::Relaxed);
    if result.is_err() {
        STATS.failed.fetch_add(1, Ordering::Relaxed);
    }
    STATS.ns.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    result
}

/// Reserves `len` bytes of remappable title address space, 64 KiB pages with nothing mapped, and gives it back.
#[derive(Clone, Copy)]
pub struct Reserver {
    pub reserve: fn(len: u64) -> u64,
    pub release: fn(base: u64),
}

static RESERVER: OnceLock<Reserver> = OnceLock::new();

/// Makes `reserver` the process's; the first one installed stays.
pub fn install_reserver(reserver: Reserver) {
    let _ = RESERVER.get_or_init(|| reserver);
}

/// Remappable address space: [`remap`] can map pages into it. Released when dropped.
pub struct Reservation {
    base: u64,
    len: u64,
    release: Option<fn(u64)>,
    #[cfg(windows)]
    _fallback: Option<crate::Region>,
}

impl Reservation {
    pub fn base(&self) -> u64 {
        self.base
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(release) = self.release {
            release(self.base);
        }
    }
}

/// `len` bytes (a whole number of pages) of remappable address space from the installed reserver; with none (no
/// title), plain reserved address space of the Core's own under `owner` on Windows, which nothing maps into.
pub fn reserve(len: u64, owner: xsemu_telemetry::Owner) -> Option<Reservation> {
    let len = len.max(1).div_ceil(PAGE) * PAGE;
    match RESERVER.get() {
        Some(r) => {
            let base = (r.reserve)(len);
            #[cfg(windows)]
            let r = Reservation { base, len, release: Some(r.release), _fallback: None };
            #[cfg(not(windows))]
            let r = Reservation { base, len, release: Some(r.release) };
            (base != 0).then_some(r)
        }
        #[cfg(windows)]
        None => {
            let region = crate::Region::reserve(None, usize::try_from(len).ok()?, owner).ok()?;
            Some(Reservation { base: region.base(), len, release: None, _fallback: Some(region) })
        }
        #[cfg(not(windows))]
        None => {
            let _ = owner;
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_source_kind_names_its_pages() {
        let run = Remap { at: 0x10_0000, pages: 3, from: Source::Run(0x40_0000) };
        assert_eq!((0..3).map(|i| run.source(i)).collect::<Vec<_>>(), [Some(0x40_0000), Some(0x41_0000), Some(0x42_0000)]);
        let repeat = Remap { from: Source::Repeat(0x40_0000), ..run };
        assert!((0..3).all(|i| repeat.source(i) == Some(0x40_0000)));
        assert_eq!(Remap { from: Source::Nothing, ..run }.source(1), None);
    }
}
