//! Resources on the memory model (docs/core/ARCHITECTURE.md, sections 5.2 and 6.4). A console
//! resource is memory at an address, and the address is the same for the CPU and the GPU.
//!
//! - Memory the CPU reaches is one copy in RAM that both sides use in place; nothing copies it on
//!   the CPU. A committed CPU-visible buffer is a host buffer on the matching host heap, mapped for
//!   its lifetime, its address the mapping, charged to `title.graphics`. A buffer placed on the
//!   title's own memory reaches those pages through the host's view of them as a heap ([`Chunk`]):
//!   a window of the pagefile section xmem maps that memory from (`xsemu_memory::sections`), the
//!   bytes the buffer needs rounded out to the window grid ([`set_window`]), through a view of it the Core maps for
//!   itself, so a buffer may span any number of the title's pieces of it, or else the one
//!   `VirtualAlloc` allocation holding it; both are opened by address
//!   (`OpenExistingHeapFromAddress`). A host without that call (Wine's vkd3d) cannot place one.
//! - GPU-only resources (default heaps: render targets, depth, textures, GPU buffers) exist only in
//!   VRAM, charged to `gpu.targets`, `gpu.textures` or `gpu.buffers`. A committed one gets an
//!   address range with no memory behind it, so its GPU address is its own; a placed one keeps the
//!   title's address, and the title's pages under it are never touched.

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::Win32::System::Memory::{
    MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3,
    MemExtendedParameterAddressRequirements, PAGE_READWRITE, UnmapViewOfFile, VIRTUAL_ALLOCATION_TYPE, VirtualQuery,
};
use windows::core::Interface;
use xsemu_memory::Region;
use xsemu_memory::title_alloc::{self, ALLOCATOR_D3D, MemoryType, Pages};
use xsemu_telemetry::alloc::owner_scope;
use xsemu_telemetry::ranges::{Span, span_of};
use xsemu_telemetry::{Charge, Domain, Owner, charge};

use super::abi::Iface;
use super::bindless::AddressIndex;
use super::com::{Class, Com, ComPtr, E_INVALIDARG, Hresult, S_OK, Unknown};
use super::descriptors::HostView;
use super::device::{Device, Queues, Work, finished};
use super::fill;
use super::heaps::{Bindless, Bound, Views};
use super::retire::Retiring;
use super::small::Block;
use super::states;
use super::translate::Target;
use super::views::Viewed;
use crate::formats::descriptors::SW_LINEAR;
use crate::formats::dxgi;

/// Title pages the host sees as a heap: a window of a pagefile section, or one whole `VirtualAlloc`
/// allocation, each opened by address (`OpenExistingHeapFromAddress`). Opening pins the pages, so a
/// chunk lives only while a resource on it does, and a section is opened a window at a time, only
/// where resources are placed. A window is opened through a view of its own: the host keeps a
/// section opened as a file mapping (`OpenExistingHeapFromFileMapping`) charged to the system's
/// commit until it restarts, whatever the process releases, while pages opened by address go back
/// when the heap does.
pub struct Chunk {
    pub heap: ID3D12Heap,
    pub size: u64,
    /// Where the heap starts in its source: a window's section offset, 0 for an allocation.
    base: u64,
    /// xmem's id for a window's section.
    section: Option<u64>,
    /// A buffer over the whole heap, for translated shaders that reach it by address.
    _raw: Option<ID3D12Resource>,
    /// The raw views over `_raw`. An allocation's pages the GPU may reach are in the directory at its base
    /// ([`Reached`]); a section's views can map its bytes anywhere and in any order, so its pages go in the directory
    /// as the resources placed on them ask ([`Held`]).
    views: Option<Views>,
    reached: Mutex<Reached>,
    pages: Arc<HeldPages>,
    bindless: Arc<Bindless>,
    /// [`xsemu_memory::releases`] when an allocation's chunk was last found to hold its addresses.
    confirmed: AtomicU64,
    /// [`xsemu_memory::releases_at`] its allocation's base when it was opened: once that moves, the allocation it was
    /// opened over is gone, and an allocation at the same base is another one, opened as a chunk of its own.
    generation: u64,
    /// A section's view the heap was opened from, unmapped after the heap and its buffer are released: the last field,
    /// so it drops after them.
    _view: Option<SectionView>,
    /// Where its heap, buffer, views and section view go when it does, until the GPU is done with them.
    retired: Arc<Retired>,
}

/// What closed chunks left the GPU, each with every queue's work as submitted when it closed ([`super::retire`]).
#[derive(Default)]
pub struct Retired {
    queues: Arc<Queues>,
    waiting: Mutex<Retiring<Remains, Work>>,
}

impl Retired {
    /// `remains` wait for the work submitted so far, or go at once with the queues idle; what's done waiting goes too.
    fn retire(&self, remains: Remains) {
        let _scope = owner_scope(Owner::GpuObjects);
        let now = self.queues.now();
        let gone = {
            let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
            waiting.retire(remains, now);
            waiting.release(finished)
        };
        drop(gone);
    }

    /// Releases what waits for work the GPU has finished.
    fn settle(&self) {
        let _scope = owner_scope(Owner::GpuObjects);
        let gone = self.waiting.lock().unwrap_or_else(|e| e.into_inner()).release(finished);
        drop(gone);
    }
}

/// What a chunk leaves the GPU when it goes: kept until every queue has finished the work submitted while the
/// directory could reach it ([`super::retire`]), then its views' slots go back to the bindless heap, its buffer and heap
/// are released and its section view is unmapped, in that order.
pub struct Remains {
    views: Option<Views>,
    bindless: Arc<Bindless>,
    _raw: Option<ID3D12Resource>,
    _heap: ID3D12Heap,
    _view: Option<SectionView>,
}

impl Drop for Remains {
    fn drop(&mut self) {
        if let Some(v) = self.views.take() {
            self.bindless.free_views(v);
        }
    }
}

/// A view of a window of a section, mapped for the Core alone.
struct SectionView(MEMORY_MAPPED_VIEW_ADDRESS);

// SAFETY: a view of shared memory; its address means the same on every thread.
unsafe impl Send for SectionView {}
// SAFETY: as above; it's only read to unmap it.
unsafe impl Sync for SectionView {}

impl SectionView {
    /// A view of `len` bytes of the section `handle` from `offset` (on 64 KiB), above 4 GiB, which
    /// titles keep for their 32-bit requests.
    fn map(handle: isize, offset: u64, len: u64) -> windows::core::Result<SectionView> {
        let mut requirements = MEM_ADDRESS_REQUIREMENTS { LowestStartingAddress: (1u64 << 32) as *mut c_void, ..Default::default() };
        let mut parameter = MEM_EXTENDED_PARAMETER::default();
        parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements.0 as u64;
        parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
        // SAFETY: a pagefile section xmem keeps open while any view of it is registered, mapped into this process with
        // requirements that outlive the call.
        let view = unsafe {
            MapViewOfFile3(
                windows::Win32::Foundation::HANDLE(handle as *mut c_void),
                None,
                None,
                offset,
                len as usize,
                VIRTUAL_ALLOCATION_TYPE(0),
                PAGE_READWRITE.0,
                Some(&mut [parameter]),
            )
        };
        if view.Value.is_null() {
            return Err(windows::core::Error::from_thread());
        }
        Ok(SectionView(view))
    }
}

/// Views of sections whose unmapping failed: each would keep its section committed until the process ends.
pub static UNMAP_FAILURES: AtomicU64 = AtomicU64::new(0);

impl Drop for SectionView {
    fn drop(&mut self) {
        // SAFETY: our own view, mapped once and unmapped once, after the heap opened from it is released.
        if let Err(e) = unsafe { UnmapViewOfFile(self.0) } {
            UNMAP_FAILURES.fetch_add(1, Ordering::Relaxed);
            eprintln!("xsemu-core: d3d12_xs: a section's view at {:?} wasn't unmapped: {e}", self.0.Value);
        }
    }
}

/// An allocation chunk's pages in the directory: those the GPU may reach (`xsemu_memory::gpu_visible`) as of
/// [`xsemu_memory::gpu_visible::changes`] `seen`.
#[derive(Default)]
struct Reached {
    seen: Option<u64>,
    pages: Vec<std::ops::Range<u64>>,
}

impl Chunk {
    /// Brings an allocation's pages in the directory up to what the GPU may reach of `[base, base + size)` now: the
    /// title's pages with a GPU access value, the rest left out, so a translated program's stray store to the title's
    /// CPU memory is dropped and its read gives 0, as the console's GPU would fault. An error when the directory is
    /// full.
    fn reach(&self, base: u64) -> windows::core::Result<()> {
        let (Some(views), None) = (&self.views, self.section) else { return Ok(()) };
        let _scope = owner_scope(Owner::GpuObjects);
        let mut reached = self.reached.lock().unwrap_or_else(|e| e.into_inner());
        let now = xsemu_memory::gpu_visible::changes();
        if reached.seen == Some(now) {
            return Ok(());
        }
        let pages = super::bindless::pages_holding(&xsemu_memory::gpu_visible::within(base..base + self.size));
        let (gained, lost) = super::bindless::page_changes(&reached.pages, &pages);
        let out = |rs: &[std::ops::Range<u64>]| rs.iter().map(|r| (r.end - r.start) / PAGE64K).sum::<u64>();
        let left_out = match reached.seen {
            None if reached.pages.is_empty() => self.size.div_ceil(PAGE64K).saturating_sub(out(&pages)),
            _ => out(&lost),
        };
        super::activity::add(super::activity::Count::KeptFromGpu, left_out);
        for r in lost {
            self.bindless.unmap_pages_of(views, r.start, r.end - r.start);
        }
        for (i, r) in gained.iter().enumerate() {
            if !self.bindless.map_pages(views, r.start, r.end - r.start, r.start - base) {
                self.bindless.unmap_pages_of(views, r.start, r.end - r.start);
                reached.pages = super::bindless::page_changes(&gained[i..], &pages).0;
                reached.seen = None;
                return Err(windows::core::Error::new(
                    windows::core::HRESULT(super::com::E_OUTOFMEMORY),
                    "the GPU address directory is full",
                ));
            }
        }
        reached.pages = pages;
        reached.seen = Some(now);
        Ok(())
    }
}

impl Drop for Chunk {
    fn drop(&mut self) {
        for r in std::mem::take(&mut self.reached.lock().unwrap_or_else(|e| e.into_inner()).pages) {
            match &self.views {
                Some(views) => self.bindless.unmap_pages_of(views, r.start, r.end - r.start),
                None => self.bindless.unmap_pages(r.start, r.end - r.start),
            }
        }
        let remains = Remains {
            views: self.views.take(),
            bindless: self.bindless.clone(),
            _raw: self._raw.take(),
            _heap: self.heap.clone(),
            _view: self._view.take(),
        };
        self.retired.retire(remains);
    }
}

impl Chunk {
    /// Puts the title pages of `[address, address + len)` in the directory, pointing at the
    /// window's bytes from heap offset `into` (where `address` is) on, for as long as the returned
    /// [`Held`] lives. A page already held as the same section bytes keeps its entry, whichever
    /// window put it there: the same title page is the same section bytes for every resource on it.
    /// Pages the GPU may not reach (`xsemu_memory::gpu_visible`) stay out of the directory until a resource placed
    /// on them once they may goes in. `None` for an allocation (its pages the GPU may reach are in the directory
    /// already, [`Chunk::reach`]) or a window with no views; an error when the directory is full.
    pub(super) fn hold(self: &Arc<Self>, address: u64, len: u64, into: u64) -> windows::core::Result<Option<Held>> {
        let (Some(views), Some(section)) = (&self.views, self.section) else { return Ok(None) };
        let start = address & !(PAGE64K - 1);
        let first = into - (address - start);
        let pages = (address + len - start).div_ceil(PAGE64K);
        let _scope = owner_scope(Owner::GpuObjects);
        let mut held = self.pages.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut fresh = Vec::new();
        let mut replaced = Vec::new();
        let mut left_out = 0;
        for p in 0..pages {
            let bytes = (section, self.base + first + p * PAGE64K);
            let at = start + p * PAGE64K;
            let visible = !xsemu_memory::gpu_visible::within(at..at + PAGE64K).is_empty();
            match held.get_mut(&at) {
                Some(h) if h.bytes == bytes => {
                    h.count += 1;
                    if visible && !h.mapped {
                        h.mapped = true;
                        fresh.push(p);
                    }
                }
                entry => {
                    let page = HeldPage { count: 1, bytes, mapped: visible, _chunk: self.clone() };
                    match entry {
                        Some(h) => replaced.push(std::mem::replace(h, page)),
                        None => _ = held.insert(at, page),
                    }
                    if visible {
                        fresh.push(p);
                    } else {
                        left_out += 1;
                        self.bindless.unmap_pages(at, PAGE64K);
                    }
                }
            }
        }
        super::activity::add(super::activity::Count::KeptFromGpu, left_out);
        let held_pages = Held {
            pages: self.pages.clone(),
            bindless: self.bindless.clone(),
            section,
            first: self.base + first,
            start,
            count: pages,
            released: std::sync::atomic::AtomicBool::new(false),
        };
        // Each run of consecutive fresh pages goes into the directory in one call, so its runs are fixed once.
        let mut runs: Vec<(u64, u64)> = Vec::new();
        for p in fresh {
            match runs.last_mut() {
                Some((from, n)) if *from + *n == p => *n += 1,
                _ => runs.push((p, 1)),
            }
        }
        for (p, n) in runs {
            if !self.bindless.map_pages(views, start + p * PAGE64K, n * PAGE64K, first + p * PAGE64K) {
                drop(held);
                drop(replaced);
                drop(held_pages);
                return Err(windows::core::Error::new(
                    windows::core::HRESULT(super::com::E_OUTOFMEMORY),
                    "the GPU address directory is full",
                ));
            }
        }
        drop(held);
        drop(replaced);
        Ok(Some(held_pages))
    }
}

/// Which section bytes each title page in the directory points at, how many placed resources hold
/// it there, and the window whose views it points through, kept open while it does.
#[derive(Default)]
pub struct HeldPages(Mutex<HashMap<u64, HeldPage>>);

struct HeldPage {
    count: u32,
    /// The section's id and offset.
    bytes: (u64, u64),
    /// It is in the directory: the GPU may reach some of it (`xsemu_memory::gpu_visible`).
    mapped: bool,
    _chunk: Arc<Chunk>,
}

/// Title pages of a section a placed resource keeps in the directory: `count` pages from `start`,
/// the section's bytes from offset `first` on. A page the directory points elsewhere since (the
/// title mapped other bytes there, and a resource on those holds it) is no longer this one's.
pub struct Held {
    pages: Arc<HeldPages>,
    bindless: Arc<Bindless>,
    section: u64,
    first: u64,
    start: u64,
    count: u64,
    released: std::sync::atomic::AtomicBool,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.release();
    }
}

impl Held {
    /// Gives its pages back to the directory, once: at its drop, or earlier when its resource stops using them.
    fn release(&self) {
        if self.released.swap(true, Ordering::AcqRel) {
            return;
        }
        release_pages(&self.pages, &self.bindless, self.section, self.first, self.start, self.count);
    }

    /// Lets go of the handle while its pages stay held: whoever keeps them gives them back with [`release_pages`].
    fn keep(self) {
        self.released.store(true, Ordering::Release);
    }
}

/// Gives back `count` directory pages from title address `start`, held as section `section`'s bytes from `first` on.
fn release_pages(pages: &HeldPages, bindless: &Bindless, section: u64, first: u64, start: u64, count: u64) {
    let _scope = owner_scope(Owner::GpuObjects);
    let mut held = pages.0.lock().unwrap_or_else(|e| e.into_inner());
    let mut closed = Vec::new();
    for p in 0..count {
        let page = start + p * PAGE64K;
        if let Some(h) = held.get_mut(&page)
            && h.bytes == (section, first + p * PAGE64K)
        {
            h.count -= 1;
            if h.count == 0 {
                closed.extend(held.remove(&page));
                bindless.unmap_pages(page, PAGE64K);
            }
        }
    }
    drop(held);
    drop(closed);
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Chunk {}
// SAFETY: as above.
unsafe impl Sync for Chunk {}

/// What a chunk is opened from.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Source {
    /// A window of a pagefile section: xmem's id for it, and the window's first byte in it.
    Section(u64, u64),
    /// The base of a `VirtualAlloc` allocation.
    Allocation(u64),
}

/// The grid a section's windows are opened on (`gpu.section_window`): a window runs from the grid
/// line at or before the first byte a resource needs to the one at or after its last, or the
/// section's end.
static WINDOW: AtomicU64 = AtomicU64::new(crate::SECTION_WINDOW_BYTES[crate::SECTION_WINDOW_DEFAULT]);

/// Sets the window grid, a multiple of 64 KiB, for windows opened from now on.
pub fn set_window(bytes: u64) {
    WINDOW.store(bytes.next_multiple_of(PAGE64K).max(PAGE64K), Ordering::Relaxed);
}

/// The window grid.
pub fn window_grid() -> u64 {
    WINDOW.load(Ordering::Relaxed)
}

/// Open chunks, shared by the resources placed in them, in order: sections' windows by id and
/// start, then allocations by base; the section pages they keep in the directory; and the pages raw views named.
#[derive(Default)]
pub struct Chunks {
    open: Mutex<BTreeMap<Source, Weak<Chunk>>>,
    pages: Arc<HeldPages>,
    /// The largest window opened: a window covering a byte starts less than this before it.
    largest: AtomicU64,
    raw: Mutex<RawPages>,
    /// What closed chunks left the GPU, until it's done with it.
    retired: Arc<Retired>,
}

/// The 64 KiB title pages placed raw buffer views named, kept in the address directory as whatever is mapped there for
/// the device's life, as on the console, where a raw view is a descriptor of memory with no object behind it: the
/// directory is all a translated program reads a buffer view through. A page follows its mapping: the queue's remaps
/// ([`Chunks::follow_raw`]) and xmem's maps and unmaps ([`Chunks::follow_raw_changes`], before each descriptor sync).
#[derive(Default)]
struct RawPages {
    pages: BTreeMap<u64, RawPage>,
    /// The allocations raw views named, kept open: an open allocation's pages the GPU may reach are in the directory.
    allocations: BTreeMap<u64, Arc<Chunk>>,
    /// xmem's maps and unmaps since the last follow, from the first raw page on.
    changes: Option<xsemu_memory::sections::Changes>,
}

/// What a view of title memory with no buffer reaches it through ([`Chunks::target_at`]): its view of the chunk's buffer,
/// that buffer, which shaders also write, and the chunk, which must stay open while the GPU uses it.
pub struct MemoryTarget {
    pub target: Target,
    pub host: ID3D12Resource,
    pub chunk: Arc<Chunk>,
}

/// Where a raw page the directory couldn't take is named.
pub const RAW_PAGE_SITE: &str = "ID3D12Device::CreatePlacedRaw*ViewX (a raw view's page in the address directory)";

/// What holds a raw page in the directory.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RawPage {
    /// A count in [`HeldPages`] of the section's bytes from the offset, as mapped there when it was taken.
    Section(u64, u64),
    /// An allocation's chunk, kept open in [`RawPages::allocations`].
    Allocation,
    /// Nothing is mapped there: it goes in once something is.
    Unmapped,
}

impl Chunks {
    /// The chunks of a device whose queues' submits are `queues`.
    pub(super) fn new(queues: Arc<Queues>) -> Chunks {
        Chunks { retired: Arc::new(Retired { queues, waiting: Mutex::default() }), ..Chunks::default() }
    }

    /// Releases what closed chunks left the GPU once it has finished the work submitted when each closed: at each
    /// descriptor sync, besides each close.
    pub fn settle(&self) {
        self.retired.settle();
    }

    /// Waits up to `limit` for the GPU to finish the work every queue has been given so far, then releases what closed
    /// chunks left it: what was retired before this call is gone when it returns true. For tests that hand title memory
    /// back to the host themselves, which the host refuses while a heap opened on it lives.
    #[cfg(test)]
    pub fn settle_all(&self, limit: std::time::Duration) -> bool {
        let work = self.retired.queues.now();
        let start = std::time::Instant::now();
        while !finished(&work) {
            if start.elapsed() > limit {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        self.retired.settle();
        true
    }

    /// Keeps the 64 KiB pages under `[address, address + len)` in the directory for a placed raw buffer view, as
    /// whatever is mapped there, from now on: no resource is made for it. Pages a raw view named before are left as they
    /// are, as they follow their mapping on their own, but for those with nothing mapped when last taken, taken again.
    pub fn hold_raw(&self, device: &ID3D12Device, bindless: &Arc<Bindless>, address: u64, len: u64) {
        let _scope = owner_scope(Owner::GpuObjects);
        let end = address.saturating_add(len.max(1));
        let mut raw = self.raw.lock().unwrap_or_else(|e| e.into_inner());
        if raw.changes.is_none() {
            raw.changes = Some(xsemu_memory::sections::Changes::follow());
        }
        let mut page = address & !(PAGE64K - 1);
        while page < end {
            let was = raw.pages.get(&page).copied();
            if matches!(was, None | Some(RawPage::Unmapped)) {
                let now = self.take_raw(device, bindless, &mut raw, page);
                raw.pages.insert(page, now);
                if was.is_none() {
                    super::activity::add(super::activity::Count::RawPages, 1);
                }
            }
            page += PAGE64K;
        }
    }

    /// The raw pages in `[start, end)` whose mapping changed (the queue remapped them, or xmem mapped or unmapped
    /// them) give back what held them and take what is mapped there now.
    pub fn follow_raw(&self, device: &ID3D12Device, bindless: &Arc<Bindless>, start: u64, end: u64) {
        let _scope = owner_scope(Owner::GpuObjects);
        let mut raw = self.raw.lock().unwrap_or_else(|e| e.into_inner());
        self.follow_locked(device, bindless, &mut raw, start, end);
    }

    /// [`Chunks::follow_raw`] over every range xmem mapped or unmapped since the last call.
    pub fn follow_raw_changes(&self, device: &ID3D12Device, bindless: &Arc<Bindless>) {
        let _scope = owner_scope(Owner::GpuObjects);
        let mut raw = self.raw.lock().unwrap_or_else(|e| e.into_inner());
        let Some(changes) = raw.changes.as_ref().map(xsemu_memory::sections::Changes::take) else { return };
        for (start, end) in changes {
            self.follow_locked(device, bindless, &mut raw, start, end);
        }
    }

    fn follow_locked(&self, device: &ID3D12Device, bindless: &Arc<Bindless>, raw: &mut RawPages, start: u64, end: u64) {
        let pages: Vec<(u64, RawPage)> = raw.pages.range(start & !(PAGE64K - 1)..end).map(|(&p, &r)| (p, r)).collect();
        for (page, was) in pages {
            let now = xsemu_memory::sections::backing(page, PAGE64K).map(|(s, offset)| (s.id, offset));
            match (was, now) {
                (RawPage::Section(id, offset), Some(bytes)) if (id, offset) == bytes => continue,
                (RawPage::Allocation, None) => continue,
                (RawPage::Section(id, offset), _) => release_pages(&self.pages, bindless, id, offset, page, 1),
                _ => {}
            }
            let taken = self.take_raw(device, bindless, raw, page);
            raw.pages.insert(page, taken);
            super::activity::add(super::activity::Count::RawPagesFollowed, 1);
        }
    }

    /// What holds raw page `page` in the directory now: a count of the section's bytes mapped there, the allocation
    /// there kept open, or nothing where nothing is mapped (or the directory refused it, named).
    fn take_raw(&self, device: &ID3D12Device, bindless: &Arc<Bindless>, raw: &mut RawPages, page: u64) -> RawPage {
        const SITE: &str = RAW_PAGE_SITE;
        if let Some((s, offset)) = xsemu_memory::sections::backing(page, PAGE64K) {
            let held = self
                .window(device, bindless, s, offset, PAGE64K, xsemu_memory::releases())
                .and_then(|(c, into)| c.hold(page, PAGE64K, into));
            return match held {
                Ok(Some(h)) => {
                    h.keep();
                    RawPage::Section(s.id, offset)
                }
                Ok(None) => RawPage::Unmapped,
                Err(e) => {
                    super::failures::failed_each(e.code().0, SITE, "a section's page", || format!("the page at {page:#x}: {e}"));
                    RawPage::Unmapped
                }
            };
        }
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a query of our own address space.
        let n = unsafe { VirtualQuery(Some(page as *const c_void), &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if n == 0 || info.State != MEM_COMMIT {
            return RawPage::Unmapped;
        }
        match self.open(device, bindless, page, PAGE64K) {
            Ok((chunk, into)) => {
                raw.allocations.entry(page - into).or_insert(chunk);
                RawPage::Allocation
            }
            Err(e) => {
                super::failures::failed_each(e.code().0, SITE, "an allocation's page", || format!("the page at {page:#x}: {e}"));
                RawPage::Unmapped
            }
        }
    }

    /// The raw pages, and of them those no resource besides the raw views holds in the directory: a section's page with
    /// one count, an allocation's whose chunk only the raw views keep open.
    pub fn raw_census(&self) -> (usize, usize) {
        let raw = self.raw.lock().unwrap_or_else(|e| e.into_inner());
        let held = self.pages.0.lock().unwrap_or_else(|e| e.into_inner());
        let alone_allocation = |page: u64| {
            raw.allocations.range(..=page).next_back().is_some_and(|(&base, c)| page < base + c.size && Arc::strong_count(c) == 1)
        };
        let alone = raw
            .pages
            .iter()
            .filter(|&(&page, r)| match r {
                RawPage::Section(id, offset) => held.get(&page).is_some_and(|h| h.bytes == (*id, *offset) && h.count == 1),
                RawPage::Allocation => alone_allocation(page),
                RawPage::Unmapped => false,
            })
            .count();
        (raw.pages.len(), alone)
    }

    /// The target a view of title memory with no buffer at `address` reaches for `len` bytes (a UAV clear of a raw
    /// view): the buffer over a chunk holding all of them, a section's window opened over the whole range if none is,
    /// from the heap offset of `address` to the chunk's end. `None` where no one chunk holds the range (named by the
    /// clear). The caller holds [`MemoryTarget::chunk`] until the GPU is done with the target.
    pub fn target_at(&self, device: &ID3D12Device, bindless: &Arc<Bindless>, address: u64, len: u64) -> Option<MemoryTarget> {
        let (chunk, into) = self.open(device, bindless, address, len.max(1)).ok()?;
        let host = chunk.raw()?.clone();
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: chunk.size - into,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let target = Target {
            viewed: viewed_at(&desc, address),
            offset: into,
            host_format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN.0 as u32,
        };
        Some(MemoryTarget { target, host, chunk })
    }
}

impl Chunk {
    /// Whether the chunk still holds what `source` names now: a window always; an allocation while nothing has been
    /// released at its base since it was opened.
    fn current(&self, source: Source) -> bool {
        match source {
            Source::Allocation(base) => self.generation == xsemu_memory::releases_at(base),
            Source::Section(..) => true,
        }
    }

    /// The buffer over the whole heap, where the host could make one.
    pub fn raw(&self) -> Option<&ID3D12Resource> {
        self._raw.as_ref()
    }
}

/// The bytes of the allocation at `base` when the host can open it as a heap: every page committed and read-write, as
/// `OpenExistingHeapFromAddress` asks. Checked first, since the host reports a refused open as a runtime error. `None`
/// for one partly reserved or protected otherwise, such as a reservation committed as it fills.
fn openable(base: u64) -> Option<u64> {
    let mut len = 0u64;
    loop {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a query of our own address space.
        let n = unsafe { VirtualQuery(Some((base + len) as *const c_void), &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if n == 0 || info.AllocationBase as u64 != base || info.RegionSize == 0 {
            return (len > 0).then_some(len);
        }
        if info.State != MEM_COMMIT || info.Protect != PAGE_READWRITE {
            return None;
        }
        len += info.RegionSize as u64;
    }
}

impl Chunks {
    /// The chunk holding all of `[address, address + len)` as one run of its heap, and the heap
    /// offset of `address`: an open window of the section the range is mapped from, in order, that
    /// covers it, else a new one; else the allocation holding `address`.
    pub fn open(
        &self,
        device: &ID3D12Device,
        bindless: &Arc<Bindless>,
        address: u64,
        len: u64,
    ) -> windows::core::Result<(Arc<Chunk>, u64)> {
        let _scope = owner_scope(Owner::GpuObjects);
        let releases = xsemu_memory::releases();
        let (source, handle, into) = match xsemu_memory::sections::backing(address, len) {
            Some((s, offset)) if offset + len > s.size => {
                return Err(windows::core::Error::new(
                    windows::core::HRESULT(E_INVALIDARG),
                    format!("{len:#x} bytes at {address:#x} run past the end of its section, {:#x} bytes", s.size).as_str(),
                ));
            }
            Some((s, offset)) => return self.window(device, bindless, s, offset, len, releases),
            None if let Some(base) = self.allocation_holding(address) => (Source::Allocation(base), 0, address - base),
            None => {
                let mut info = MEMORY_BASIC_INFORMATION::default();
                // SAFETY: a query of our own address space.
                let n = unsafe { VirtualQuery(Some(address as *const c_void), &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
                if n == 0 || info.AllocationBase.is_null() {
                    return Err(windows::core::Error::new(windows::core::HRESULT(E_INVALIDARG), "no title memory at that address"));
                }
                let base = info.AllocationBase as u64;
                (Source::Allocation(base), 0, address - base)
            }
        };
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        let chunk = match open.get(&source).and_then(Weak::upgrade).filter(|c| c.current(source)) {
            Some(c) => c,
            None => {
                let c = Arc::new(self.open_new(device, bindless, source, handle, 0)?);
                open.retain(|_, w| w.strong_count() > 0);
                open.insert(source, Arc::downgrade(&c));
                c
            }
        };
        chunk.confirmed.fetch_max(releases, Ordering::Relaxed);
        if let Source::Allocation(base) = source {
            chunk.reach(base)?;
        }
        if into + len > chunk.size {
            return Err(windows::core::Error::new(
                windows::core::HRESULT(E_INVALIDARG),
                format!(
                    "{len:#x} bytes at {address:#x} run past the end of the one allocation of title memory the host can open there (no section maps it), {:#x} bytes",
                    chunk.size
                )
                .as_str(),
            ));
        }
        Ok((chunk, into))
    }

    /// An open window of `section` holding its bytes `[offset, offset + len)`, else a new one on the
    /// window grid, and the heap offset of `offset`.
    fn window(
        &self,
        device: &ID3D12Device,
        bindless: &Arc<Bindless>,
        section: xsemu_memory::sections::Section,
        offset: u64,
        len: u64,
        releases: u64,
    ) -> windows::core::Result<(Arc<Chunk>, u64)> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        let largest = self.largest.load(Ordering::Relaxed);
        let covering = open
            .range(Source::Section(section.id, 0)..=Source::Section(section.id, offset))
            .rev()
            .take_while(|(source, _)| matches!(source, Source::Section(_, start) if start + largest > offset))
            .filter_map(|(source, w)| match source {
                Source::Section(_, start) => w.upgrade().filter(|c| offset + len.max(1) <= start + c.size),
                Source::Allocation(_) => None,
            })
            .next();
        let chunk = match covering {
            Some(c) => c,
            None => {
                let grid = window_grid();
                let start = offset / grid * grid;
                let end = (offset + len.max(1)).next_multiple_of(grid).min(section.size);
                let source = Source::Section(section.id, start);
                let c = Arc::new(self.open_new(device, bindless, source, section.handle, end - start)?);
                self.largest.fetch_max(c.size, Ordering::Relaxed);
                open.retain(|_, w| w.strong_count() > 0);
                open.insert(source, Arc::downgrade(&c));
                c
            }
        };
        chunk.confirmed.fetch_max(releases, Ordering::Relaxed);
        let into = offset - chunk.base;
        Ok((chunk, into))
    }

    /// The base of the open allocation chunk holding `address`, while the title has released no
    /// address space since that chunk was last found to hold it: `VirtualQuery` would walk the page
    /// table of the whole region it's in to size it, milliseconds in the title's large allocations.
    pub(super) fn allocation_holding(&self, address: u64) -> Option<u64> {
        let releases = xsemu_memory::releases();
        let open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        let (&source, chunk) = open.range(Source::Allocation(0)..=Source::Allocation(address)).next_back()?;
        let Source::Allocation(base) = source else { return None };
        let current = |c: &Arc<Chunk>| address < base + c.size && c.confirmed.load(Ordering::Relaxed) == releases && c.current(source);
        chunk.upgrade().filter(current).map(|_| base)
    }

    /// A chunk opened from `source`: for a window, `len` bytes of the section `handle`.
    fn open_new(
        &self,
        device: &ID3D12Device,
        bindless: &Arc<Bindless>,
        source: Source,
        handle: isize,
        len: u64,
    ) -> windows::core::Result<Chunk> {
        let generation = match source {
            Source::Allocation(base) => xsemu_memory::releases_at(base),
            Source::Section(..) => 0,
        };
        let d3: ID3D12Device3 = device.cast()?;
        let (view, at, window) = match source {
            Source::Section(id, start) => {
                let view = SectionView::map(handle, start, len)?;
                let at = view.0.Value.cast_const();
                xsemu_memory::commit::section(id, start, len, at as u64).map_err(|code| {
                    windows::core::Error::new(
                        windows::core::HRESULT::from_win32(code),
                        format!("{len:#x} bytes of a section from {start:#x} couldn't be committed for the GPU").as_str(),
                    )
                })?;
                (Some(view), at, Some((id, start)))
            }
            Source::Allocation(base) => {
                openable(base).ok_or_else(|| {
                    windows::core::Error::new(
                        windows::core::HRESULT(E_INVALIDARG),
                        format!(
                            "the allocation at {base:#x} isn't committed and read-write throughout, so the host can't open it as a heap"
                        )
                        .as_str(),
                    )
                })?;
                (None, base as *const c_void, None)
            }
        };
        // SAFETY: the start of a committed allocation in this process: the section's view, or the title's allocation.
        let heap: ID3D12Heap = unsafe { d3.OpenExistingHeapFromAddress(at)? };
        // SAFETY: a valid heap.
        let size = unsafe { heap.GetDesc() }.SizeInBytes;
        if let Some((id, start)) = window {
            let raw = whole_chunk(device, &heap, size)?;
            let views = bindless
                .views_over(&raw, size)
                .ok_or_else(|| windows::core::Error::new(windows::core::HRESULT(super::com::E_OUTOFMEMORY), "the bindless heap is full"))?;
            return Ok(Chunk {
                heap,
                size,
                base: start,
                section: Some(id),
                _raw: Some(raw),
                views: Some(views),
                reached: Mutex::default(),
                pages: self.pages.clone(),
                bindless: bindless.clone(),
                confirmed: AtomicU64::new(0),
                generation: 0,
                _view: view,
                retired: self.retired.clone(),
            });
        }
        let Source::Allocation(base) = source else { return Err(invalid("a section's window opened as an allocation")) };
        let raw = whole_chunk(device, &heap, size)
            .inspect_err(|e| eprintln!("xsemu-core: d3d12_xs: title memory at {base:#x} isn't reachable by address: {e}"))
            .ok();
        let views = match &raw {
            Some(r) => Some(bindless.views_over(r, size).ok_or_else(|| {
                windows::core::Error::new(windows::core::HRESULT(super::com::E_OUTOFMEMORY), "the bindless heap is full")
            })?),
            None => None,
        };
        Ok(Chunk {
            heap,
            size,
            base: 0,
            section: None,
            _raw: raw,
            views,
            reached: Mutex::default(),
            pages: self.pages.clone(),
            bindless: bindless.clone(),
            confirmed: AtomicU64::new(0),
            generation,
            _view: None,
            retired: self.retired.clone(),
        })
    }
}

/// One host buffer of a console buffer whose title memory maps its sections out of order: bytes
/// `[at, at + len)` of the console buffer, placed on its section's heap.
pub struct Run {
    pub at: u64,
    pub len: u64,
    pub host: ID3D12Resource,
    /// Where the run starts in `host` (its first byte's place in its 64 KiB page).
    pub offset: u64,
    /// Where its first byte is in its source (for a section, the section offset).
    into: u64,
    _chunk: Arc<Chunk>,
    _held: Option<Held>,
    /// Its bytes were mapped elsewhere since: it holds no directory pages, and no new piece is cut from it.
    left: bool,
}

impl Run {
    fn leave(&mut self) {
        self._held = None;
        self.left = true;
    }

    /// Whether the run of section `section`'s bytes, starting at title address `start`, is in use: not left, or left and its bytes all mapped
    /// back where they were, so it holds their directory pages again and a buffer remapped back and forth keeps one
    /// run per mapping it has had rather than one per remap.
    fn back(&mut self, section: u64, start: u64) -> bool {
        if !self.left {
            return true;
        }
        if xsemu_memory::sections::backing(start, self.len).is_none_or(|(s, o)| s.id != section || o != self.into) {
            return false;
        }
        match self._chunk.hold(start, self.len, self.into - self._chunk.base) {
            Ok(held) => {
                self._held = held;
                self.left = false;
                true
            }
            Err(_) => false,
        }
    }
}

/// A host buffer placed on the title memory of `[address, address + len)`, one run of one heap.
fn run_at(
    device: &ComPtr<Device>,
    address: u64,
    len: u64,
    host_desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> windows::core::Result<Run> {
    let gpu = &device.inner.gpu.device;
    let (chunk, into) = device.inner.chunks.open(gpu, &device.inner.bindless, address, len)?;
    let offset = into % PAGE64K;
    if offset != address % PAGE64K {
        return Err(invalid("title memory whose section offset isn't at the same place in its 64 KiB page as its address"));
    }
    let wide = D3D12_RESOURCE_DESC { Width: len + offset, Flags: host_desc.Flags | cross_adapter(&chunk.heap), ..*host_desc };
    let host = placed(gpu, &chunk.heap, into - offset, &wide, state)?;
    let held = chunk.hold(address, len, into)?;
    Ok(Run { at: 0, len, host, offset, into: chunk.base + into, _chunk: chunk, _held: held, left: false })
}

/// A buffer of title memory in one run of one heap with no host buffer of its own yet: its bytes are the chunk's
/// buffer from the heap offset of `address`, and its own buffer is placed there the first time one is needed
/// ([`Host`]). None when the host made no buffer over the chunk; then [`run_at`] places one at once.
fn lazy_at(device: &ComPtr<Device>, address: u64, len: u64, host_desc: &D3D12_RESOURCE_DESC) -> windows::core::Result<Option<OnTitle>> {
    let gpu = &device.inner.gpu.device;
    let (chunk, into) = device.inner.chunks.open(gpu, &device.inner.bindless, address, len)?;
    let Some(raw) = chunk.raw().cloned() else { return Ok(None) };
    let offset = into % PAGE64K;
    if offset != address % PAGE64K {
        return Err(invalid("title memory whose section offset isn't at the same place in its 64 KiB page as its address"));
    }
    let desc = D3D12_RESOURCE_DESC { Width: len + offset, Flags: host_desc.Flags | cross_adapter(&chunk.heap), ..*host_desc };
    let held = chunk.hold(address, len, into)?;
    let lazy = Lazy { raw, heap: chunk.heap.clone(), at: into - offset, desc };
    Ok(Some(OnTitle { host: Host { made: OnceLock::new(), lazy: Some(Box::new(lazy)) }, chunk, held, offset }))
}

/// A buffer on title memory in one run of one heap: its host resource, the chunk and the directory pages it holds,
/// and where it starts in its host buffer.
struct OnTitle {
    host: Host,
    chunk: Arc<Chunk>,
    held: Option<Held>,
    offset: u64,
}

/// The host buffers of a console buffer at `address` over `views`: one per run of a section's
/// bytes in order, each placed on that section's heap. Shaders reach every page through the
/// directory; host commands split by run ([`Resource::pieces`]).
fn runs_on(
    device: &ComPtr<Device>,
    address: u64,
    views: &[xsemu_memory::sections::View],
    host_desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> windows::core::Result<Vec<Run>> {
    let _scope = owner_scope(Owner::GpuObjects);
    let mut groups: Vec<(u64, u64)> = Vec::new();
    let mut last: Option<xsemu_memory::sections::View> = None;
    for v in views {
        match (&mut last, groups.last_mut()) {
            (Some(l), Some(g)) if l.section.id == v.section.id && l.offset + l.len == v.offset => {
                g.1 += v.len;
                l.len += v.len;
            }
            _ => {
                groups.push((v.address, v.len));
                last = Some(*v);
            }
        }
    }
    groups
        .into_iter()
        .map(|(at, len)| {
            let mut run = run_at(device, at, len, host_desc, state)?;
            run.at = at - address;
            Ok(run)
        })
        .collect()
}

/// One buffer over all of a chunk, placed at its start.
fn whole_chunk(device: &ID3D12Device, heap: &ID3D12Heap, size: u64) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | cross_adapter(heap),
        ..Default::default()
    };
    placed(device, heap, 0, &desc, D3D12_RESOURCE_STATE_COMMON)
}

/// A resource's host resource. Most are made with the resource. A buffer on title memory in one run of one heap has
/// none of its own until a command needs that buffer itself (a transition, an aliasing barrier, a debug name):
/// until then its bytes are the chunk's buffer over the whole heap at the buffer's offset, which views, copies and
/// unordered-access barriers use, so the D3D12 object a placed buffer costs the host is paid only by those that
/// need one.
pub struct Host {
    made: OnceLock<ID3D12Resource>,
    lazy: Option<Box<Lazy>>,
}

/// Where a buffer's own host buffer goes once it is needed: the chunk's buffer and heap, the heap offset and the
/// description to place it with.
struct Lazy {
    raw: ID3D12Resource,
    heap: ID3D12Heap,
    at: u64,
    desc: D3D12_RESOURCE_DESC,
}

impl From<ID3D12Resource> for Host {
    fn from(r: ID3D12Resource) -> Host {
        Host { made: OnceLock::from(r), lazy: None }
    }
}

/// What a resource's address is backed by; held for its lifetime.
enum Backing {
    /// A committed CPU-visible buffer: host memory both sides reach, mapped for the resource's
    /// lifetime; its address is the mapping.
    Mapped { _span: Span },
    /// The title's own memory, under a placed buffer, and the section pages it keeps in the
    /// directory.
    Title { _chunk: Arc<Chunk>, _held: Option<Held> },
    /// An address range with nothing behind it, for a committed GPU-only resource.
    Address { _range: Region },
    /// A block of the title's allocator, for a committed GPU-only texture: title memory the GPU
    /// never reads, so it stays uncommitted until the title touches it.
    Block { _block: title_alloc::Block },
    /// The title's range, under a placed GPU-only resource.
    TitleRange,
    /// The title's range, under a placed GPU-only texture small enough to share a host heap with
    /// others ([`small`](super::small)); the heap's VRAM is charged once, to the heap.
    Small { _block: Block },
    /// The title's own memory, mapped out of order, under one placed buffer per run
    /// ([`Resource::runs`], which hold their chunks).
    Runs,
    /// The title's range, not all mapped when the buffer was placed: its host buffers are the ones the pages mapped
    /// there when a command or a view needs them call for ([`Unplaced`]).
    Unplaced(Unplaced),
    /// The title's range, under a placed texture filled from it: a reserved host texture whose tiles each
    /// subresource takes once its pages are mapped ([`tiles`](super::tiles)); the tile heaps' VRAM is charged to them.
    Reserved(super::tiles::Reserved),
}

/// A buffer placed on title memory the title hadn't mapped all of: as on the console, it is an address range, and the
/// pages mapped in it when the Core needs its bytes are its memory. Each run of a section's bytes in order a command
/// or view asks for gets a host buffer placed on that section's heap, as wide as the mapping lets it run, kept until
/// the resource goes (the title keeps it alive while the GPU uses it); a run made for pages mapped elsewhere since is
/// set aside until those pages are mapped back.
pub struct Unplaced {
    host_desc: D3D12_RESOURCE_DESC,
    /// Every run made so far, with the section of its first byte (its section offset is the run's `into`).
    runs: Mutex<Vec<(u64, Run)>>,
}

impl Unplaced {
    /// Host pieces of bytes `[at, at + len)` of title memory in the buffer from `base` of `width` bytes, as for
    /// [`Resource::pieces`]: each host buffer, where the bytes start in it, how many it holds, and where they start in
    /// the run. Empty when a byte of it has no page mapped, or the host refused a run. A run made now starts in
    /// `state`, the host state of the buffer's state now; one made for pages mapped elsewhere since leaves the address
    /// directory, so translated shaders reach the pages mapped there now through the new one.
    fn pieces(
        &self,
        device: &ComPtr<Device>,
        base: u64,
        width: u64,
        at: u64,
        len: u64,
        state: D3D12_RESOURCE_STATES,
    ) -> Vec<(ID3D12Resource, u64, u64)> {
        let Some(views) = xsemu_memory::sections::views(at, len.max(1)) else { return Vec::new() };
        let mut groups: Vec<(u64, u64, u64, u64)> = Vec::new();
        for v in views {
            match groups.last_mut() {
                Some(g) if g.2 == v.section.id && g.3 + g.1 == v.offset => g.1 += v.len,
                _ => groups.push((v.address, v.len, v.section.id, v.offset)),
            }
        }
        let _scope = owner_scope(Owner::GpuObjects);
        let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for (ga, gl, id, offset) in groups {
            let holds = |&mut (rid, ref mut r): &mut (u64, Run)| {
                let start = base + r.at;
                rid == id && start <= ga && ga + gl <= start + r.len && r.into + (ga - start) == offset && r.back(rid, start)
            };
            let index = match runs.iter_mut().position(holds) {
                Some(i) => i,
                None => {
                    let (wa, wl) = widest(base, width, ga, gl, id, offset);
                    for (rid, r) in runs.iter_mut() {
                        let (start, end) = (base + r.at, base + r.at + r.len);
                        let (lo, hi) = (start.max(wa), end.min(wa + wl));
                        let moved = lo < hi
                            && xsemu_memory::sections::backing(lo, hi - lo).is_none_or(|(s, o)| s.id != *rid || o != r.into + (lo - start));
                        if moved {
                            r.leave();
                        }
                    }
                    match run_at(device, wa, wl, &self.host_desc, state) {
                        Ok(mut run) => {
                            run.at = wa - base;
                            let section = xsemu_memory::sections::backing(wa, wl).map_or(id, |(s, _)| s.id);
                            runs.push((section, run));
                            runs.len() - 1
                        }
                        Err(e) => {
                            super::failures::failed_each(e.code().0, SITE_UNPLACED, "a run the host refused", || {
                                format!("{wl:#x} bytes at {wa:#x}: {e}")
                            });
                            return Vec::new();
                        }
                    }
                }
            };
            let r = &runs[index].1;
            out.push((r.host.clone(), r.offset + (ga - (base + r.at)), gl));
        }
        out
    }

    /// The pages of `[at, at + len)` were remapped: each run over them whose bytes are mapped elsewhere now leaves the
    /// address directory.
    fn remapped(&self, base: u64, at: u64, len: u64) {
        let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
        for (rid, r) in runs.iter_mut() {
            let (start, end) = (base + r.at, base + r.at + r.len);
            let (lo, hi) = (start.max(at), end.min(at + len));
            if lo < hi && xsemu_memory::sections::backing(lo, hi - lo).is_none_or(|(s, o)| s.id != *rid || o != r.into + (lo - start)) {
                r.leave();
            }
        }
    }

    /// The run the byte at `address` is in now, made if none is: where it starts in the buffer from `base` of
    /// `width` bytes, its host buffer and where it starts in that.
    fn run_holding(
        &self,
        device: &ComPtr<Device>,
        base: u64,
        width: u64,
        address: u64,
        state: D3D12_RESOURCE_STATES,
    ) -> Option<(u64, ID3D12Resource, u64)> {
        let (host, ..) = self.pieces(device, base, width, address, 1, state).into_iter().next()?;
        let runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
        let (_, r) = runs.iter().find(|(_, r)| r.host == host)?;
        Some((r.at, host, r.offset))
    }
}

/// Whether a 64 KiB page of `[address, address + len)` has nothing mapped: no section's view, and no committed
/// memory of another kind.
fn not_all_mapped(address: u64, len: u64) -> bool {
    let end = address + len.max(1);
    let mut page = address & !(PAGE64K - 1);
    while page < end {
        let (from, to) = (page.max(address), (page + PAGE64K).min(end));
        if xsemu_memory::sections::views(from, to - from).is_none() {
            let mut info = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: a query of our own address space.
            let n = unsafe { VirtualQuery(Some(from as *const c_void), &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
            if n == 0 || info.State != MEM_COMMIT {
                return true;
            }
        }
        page += PAGE64K;
    }
    false
}

const SITE_UNPLACED: &str = "ID3D12Device::CreatePlacedResource (a buffer on title memory not all mapped)";

/// The widest stretch of the buffer from `base` of `width` bytes around `[at, at + len)` (section `id`'s bytes from
/// `offset` on) whose mapped pages carry on as that section's bytes in order, a 64 KiB page at a time.
fn widest(base: u64, width: u64, at: u64, len: u64, id: u64, offset: u64) -> (u64, u64) {
    let in_order = |from: u64, to: u64| {
        let want = (offset + from).checked_sub(at);
        xsemu_memory::sections::backing(from, to - from).is_some_and(|(s, o)| s.id == id && Some(o) == want)
    };
    let (mut start, mut end) = (at, at + len);
    while end < base + width {
        let next = ((end & !(PAGE64K - 1)) + PAGE64K).min(base + width);
        if !in_order(end, next) {
            break;
        }
        end = next;
    }
    while start > base {
        let before = ((start - 1) & !(PAGE64K - 1)).max(base);
        if !in_order(before, start) {
            break;
        }
        start = before;
    }
    (start, end - start)
}

/// Every live resource by serial, so a descriptor (bytes in title memory) can name one without
/// keeping it alive.
static LIVE: Mutex<Option<HashMap<u64, usize>>> = Mutex::new(None);
/// Every live resource by its title address: where it ends, its object and serial. A descriptor
/// names memory by address, so the mirror finds the resource holding it here.
static BY_ADDRESS: Mutex<Option<AddressIndex<usize>>> = Mutex::new(None);
static SERIAL: AtomicU64 = AtomicU64::new(1);

/// The console resource object is just the header (16 bytes); everything here is the Core's.
#[repr(C)]
pub struct Resource {
    host: Host,
    /// The description as the title gave it, console values and all.
    pub desc: D3D12_RESOURCE_DESC,
    pub address: u64,
    /// Where the title's resource starts in `host`: a buffer placed at an address the host can't
    /// place at (host buffers sit on 64 KiB) is the tail of a host buffer placed at the 64 KiB
    /// boundary below it.
    pub offset: u64,
    pub cpu_visible: bool,
    pub serial: u64,
    heap: D3D12_HEAP_PROPERTIES,
    heap_flags: D3D12_HEAP_FLAGS,
    /// Host views made for descriptors that name this resource, by the view's bytes.
    pub views: Mutex<Vec<(u32, [u8; 24], HostView)>>,
    /// Its views and pages in the address directory, for a buffer translated shaders reach by
    /// address on memory of its own.
    bound: Mutex<Option<Bound>>,
    backing: Backing,
    /// For a buffer on title memory mapped out of order, its host buffers run by run; `host` and
    /// `offset` are the first run's. Empty otherwise.
    pub runs: Vec<Run>,
    /// For a buffer placed on title memory all mapped, once the title remapped pages under it: from then on it follows
    /// its mapping as one placed with pages unmapped does, and `host` and `runs` name pages no longer there.
    followed: OnceLock<Unplaced>,
    /// For a texture placed on title memory that is filled from it, its watched bytes and states.
    pub fill: Option<fill::Tracked>,
    /// The console state each subresource's last recorded transition left it in, or the one it was
    /// made in: what a barrier from `UNDEFINED` or no access transitions it from.
    pub states: States,
    /// For a depth target shaders also write ([`Resource::depth_shadowed`]), the texture its writes go to, made the
    /// first time the title moves it into unordered access.
    shadow: OnceLock<Option<Shadow>>,
    _charge: Option<Charge>,
    pub device: ComPtr<Device>,
    /// For a reserved resource, the address space its tile mappings map pages into, released after the rest.
    reservation: Option<xsemu_memory::pages::Reservation>,
}

/// A depth target's shadow: a texture of its typeless format and size that takes unordered access, which a depth
/// target can't on the host. Shaders write it while the title holds the target in unordered access, and the
/// transitions into and out of that state copy the depth there and back.
struct Shadow {
    host: ID3D12Resource,
    _charge: Charge,
}

// SAFETY: D3D12 resources are free-threaded; the rest is plain data and mutex-guarded state.
unsafe impl Send for Resource {}
// SAFETY: as above.
unsafe impl Sync for Resource {}

/// The host's description of a console one: the host's layout and flags, a depth format as its
/// typeless family so shaders can read it, a texture the title renders to or writes in a format the host does
/// neither with in the format it's [`rendered_as`], and unordered access wherever the host takes it
/// (`typed_uav` says which formats it writes through typed UAVs; a typeless format takes them when
/// one of its members does), so write views are real UAVs.
pub fn host_desc(console: &D3D12_RESOURCE_DESC, gpu_only: bool, typed_uav: impl Fn(u32) -> bool) -> D3D12_RESOURCE_DESC {
    let format = console.Format.0 as u32;
    let format = rendered_as(console).or_else(|| dxgi::typeless_depth(format)).unwrap_or(format);
    let flags = states::host_resource_flags(console.Flags.0 as u32);
    let buffer = is_buffer(console);
    let writes = || dxgi::family_members(format).map_or_else(|| typed_uav(format), |m| m.iter().any(|&f| typed_uav(f)));
    let flags = if gpu_only { states::with_unordered_access(flags, buffer, console.SampleDesc.Count, !buffer && writes()) } else { flags };
    D3D12_RESOURCE_DESC {
        Layout: D3D12_TEXTURE_LAYOUT(states::host_texture_layout(console.Layout.0 as u32) as i32),
        Flags: D3D12_RESOURCE_FLAGS(flags as i32),
        Format: DXGI_FORMAT(format as i32),
        Alignment: 0,
        ..*console
    }
}

/// Logs a depth target the title also asked to write through UAVs, which the host makes without unordered access
/// ([`states::host_resource_flags`]), in a format no shadow can take the writes of ([`Resource::depth_shadowed`]): its
/// UAV views are null, so shaders' reads and writes through them are lost.
fn depth_without_writes(console: &D3D12_RESOURCE_DESC, host: &D3D12_RESOURCE_DESC) {
    if states::depth_written_by_shaders(console.Flags.0 as u32) && !shadowable(host) {
        super::failures::failed(
            super::com::E_NOTIMPL,
            "ID3D12Device::CreateCommittedResource/CreatePlacedResource (a depth target shaders also write: made without its UAV, whose reads and writes are lost)",
            || format!("{console:?}"),
        );
    }
}

/// Whether a depth target's writes can go to a shadow: the host keeps its depth in a single-plane typeless format.
fn shadowable(host: &D3D12_RESOURCE_DESC) -> bool {
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R16_TYPELESS, DXGI_FORMAT_R32_TYPELESS};
    host.Format == DXGI_FORMAT_R16_TYPELESS || host.Format == DXGI_FORMAT_R32_TYPELESS
}

/// The host format a texture is stored in when the title renders to or writes it (a render target or UAV) in a
/// format the host does neither with ([`dxgi::rendered_as`]); none for every other resource.
pub fn rendered_as(console: &D3D12_RESOURCE_DESC) -> Option<u32> {
    const RENDERED: u32 = 0x1 | 0x4;
    (!is_buffer(console) && console.Flags.0 as u32 & RENDERED != 0).then(|| dxgi::rendered_as(console.Format.0 as u32)).flatten()
}

/// The host format a texture is stored in whose bytes aren't laid out as the title's format lays them: one
/// [`rendered_as`] a wider format, or the console's `D16_UNORM_S8_UINT` depth stored as `R24G8_TYPELESS`; none for
/// every other resource.
pub fn stored_form(console: &D3D12_RESOURCE_DESC) -> Option<u32> {
    let depth = !is_buffer(console) && console.Format.0 as u32 == dxgi::D16_UNORM_S8_UINT;
    rendered_as(console).or_else(|| depth.then(|| dxgi::typeless_depth(dxgi::D16_UNORM_S8_UINT)).flatten())
}

/// The clear value a host resource in `host` takes for the title's: a value in the console format of a texture
/// stored [`rendered_as`] another names the host's, with the alpha the console's format lacks 1, as its clears give.
fn host_clear(clear: Option<&D3D12_CLEAR_VALUE>, console: &D3D12_RESOURCE_DESC, host: &D3D12_RESOURCE_DESC) -> Option<D3D12_CLEAR_VALUE> {
    let stored = rendered_as(console).is_some();
    clear.map(|&c| {
        if !stored || c.Format != console.Format {
            let depth = DXGI_FORMAT(dxgi::host_depth(c.Format.0 as u32) as i32);
            return D3D12_CLEAR_VALUE { Format: depth, ..c };
        }
        // SAFETY: a colour format's clear value holds a colour.
        let mut color = unsafe { c.Anonymous.Color };
        if dxgi::stored_without_alpha(console.Format.0 as u32) {
            color[3] = 1.0;
        }
        D3D12_CLEAR_VALUE { Format: host.Format, Anonymous: D3D12_CLEAR_VALUE_0 { Color: color } }
    })
}

/// A console texture's description as `xg_xs` takes it: the same fields in the same order.
pub fn console_desc(d: &D3D12_RESOURCE_DESC) -> crate::formats::xg_layout::Desc {
    crate::formats::xg_layout::Desc {
        dimension: d.Dimension.0 as u32,
        alignment: d.Alignment,
        width: d.Width,
        height: d.Height,
        slices: d.DepthOrArraySize,
        mips: d.MipLevels,
        format: d.Format.0 as u32,
        samples: d.SampleDesc.Count,
        quality: d.SampleDesc.Quality,
        layout: d.Layout.0 as u32,
        flags: d.Flags.0 as u32,
    }
}

fn is_buffer(d: &D3D12_RESOURCE_DESC) -> bool {
    d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER
}

/// The host heap and initial state for a CPU-visible buffer: upload and readback keep the states
/// the host requires of them, a custom heap keeps its CPU page property in the system pool.
fn host_cpu_heap(heap: &D3D12_HEAP_PROPERTIES) -> (D3D12_HEAP_PROPERTIES, D3D12_RESOURCE_STATES) {
    match heap.Type {
        D3D12_HEAP_TYPE_UPLOAD => {
            (D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() }, D3D12_RESOURCE_STATE_GENERIC_READ)
        }
        D3D12_HEAP_TYPE_READBACK => {
            (D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() }, D3D12_RESOURCE_STATE_COPY_DEST)
        }
        _ => (
            D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: heap.CPUPageProperty,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_COMMON,
        ),
    }
}

fn cpu_visible(heap: &D3D12_HEAP_PROPERTIES) -> bool {
    match heap.Type {
        D3D12_HEAP_TYPE_UPLOAD | D3D12_HEAP_TYPE_READBACK => true,
        D3D12_HEAP_TYPE_CUSTOM => heap.CPUPageProperty != D3D12_CPU_PAGE_PROPERTY_NOT_AVAILABLE,
        _ => false,
    }
}

/// Where a GPU-only resource's VRAM shows in the census.
fn vram_owner(d: &D3D12_RESOURCE_DESC) -> Owner {
    let target =
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    if is_buffer(d) {
        Owner::GpuBuffers
    } else if d.Flags.0 & target.0 != 0 {
        Owner::GpuTargets
    } else {
        Owner::GpuTextures
    }
}

const PAGE64K: u64 = 0x10000;

fn round64k(n: u64) -> u64 {
    n.div_ceil(PAGE64K) * PAGE64K
}

fn invalid(what: &str) -> windows::core::Error {
    windows::core::Error::new(windows::core::HRESULT(E_INVALIDARG), what)
}

/// The console states of a resource's subresources, in the host's subresource order.
pub struct States(Mutex<Vec<u32>>);

impl States {
    fn new(count: u32, state: u32) -> States {
        States(Mutex::new(vec![state; count.max(1) as usize]))
    }

    /// Records `subresource` (every one at `D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES`) as in `state`.
    pub fn set(&self, subresource: u32, state: u32) {
        let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if subresource == D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES {
            all.fill(state);
        } else if let Some(s) = all.get_mut(subresource as usize) {
            *s = state;
        }
    }

    /// Each subresource's state.
    pub fn each(&self) -> Vec<u32> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// How many subresources the host counts in `host`: mips by slices by planes.
fn subresource_count(device: &ComPtr<Device>, host: &ID3D12Resource) -> u32 {
    // SAFETY: a valid resource.
    let d = unsafe { host.GetDesc() };
    if d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        return 1;
    }
    let slices = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize) };
    let mut info = D3D12_FEATURE_DATA_FORMAT_INFO { Format: d.Format, PlaneCount: 0 };
    // SAFETY: the format-info query with its own structure.
    let planes = unsafe {
        device.inner.gpu.device.CheckFeatureSupport(
            D3D12_FEATURE_FORMAT_INFO,
            (&raw mut info).cast(),
            size_of::<D3D12_FEATURE_DATA_FORMAT_INFO>() as u32,
        )
    }
    .map_or(1, |()| u32::from(info.PlaneCount.max(1)));
    u32::from(d.MipLevels.max(1)) * slices * planes
}

impl Resource {
    /// `CreateCommittedResource(X)`. A GPU-only resource lives in VRAM. A texture's address is a block
    /// the title's allocator gives for its size and alignment in title memory (`in_title_memory`),
    /// as the console's d3d12 takes its memory. A buffer's, and a texture's when the allocator
    /// gives none, is an address range of the Core's own: a buffer's address is its entry in the
    /// GPU address directory, which title memory opened for the GPU as one allocation maps whole,
    /// so a buffer inside one would lose its entry.
    pub fn committed(
        device: ComPtr<Device>,
        heap: D3D12_HEAP_PROPERTIES,
        heap_flags: D3D12_HEAP_FLAGS,
        desc: D3D12_RESOURCE_DESC,
        state: u32,
        clear: Option<&D3D12_CLEAR_VALUE>,
        in_title_memory: impl FnOnce() -> (u64, u64),
    ) -> windows::core::Result<Resource> {
        let host_desc = host_desc(&desc, !cpu_visible(&heap), |f| device.inner.bindless.typed_uav(f));
        depth_without_writes(&desc, &host_desc);
        let host_state = D3D12_RESOURCE_STATES(states::initial_state(state, is_buffer(&desc), &host_desc) as i32);
        let gpu = &device.inner.gpu.device;
        if cpu_visible(&heap) {
            if !is_buffer(&desc) {
                return Err(invalid("a CPU-visible heap holds buffers only"));
            }
            let (host_heap, host_state) = host_cpu_heap(&heap);
            let mut r: Option<ID3D12Resource> = None;
            // SAFETY: valid descriptions and out pointer.
            unsafe { gpu.CreateCommittedResource(&host_heap, D3D12_HEAP_FLAG_NONE, &host_desc, host_state, None, &mut r)? };
            let host = r.ok_or_else(|| invalid("no resource"))?;
            let mut at: *mut c_void = std::ptr::null_mut();
            // SAFETY: a CPU-visible buffer, mapped for its lifetime.
            unsafe { host.Map(0, None, Some(&mut at))? };
            let ram = charge(Owner::TitleGraphics, Domain::Ram, desc.Width);
            return Ok(Self::make(
                device,
                host,
                desc,
                at as u64,
                true,
                heap,
                heap_flags,
                Backing::Mapped { _span: span_of(at as u64, desc.Width, Owner::TitleGraphics) },
                Some(ram),
                state,
            ));
        }
        let mut r: Option<ID3D12Resource> = None;
        let default = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        // SAFETY: valid descriptions and out pointer.
        unsafe {
            let clear = host_clear(clear, &desc, &host_desc);
            gpu.CreateCommittedResource(
                &default,
                D3D12_HEAP_FLAG_NONE,
                &host_desc,
                host_state,
                clear.as_ref().map(|c| c as *const _),
                &mut r,
            )?
        };
        let host = r.ok_or_else(|| invalid("no resource"))?;
        // SAFETY: a valid device and description.
        let size = unsafe { gpu.GetResourceAllocationInfo(0, &[host_desc]) }.SizeInBytes;
        let block = (!is_buffer(&desc))
            .then(|| {
                let (title_size, alignment) = in_title_memory();
                let title_size = round64k(title_size.max(1));
                let attributes = title_alloc::attributes(
                    0,
                    Pages::for_graphics(title_size),
                    ALLOCATOR_D3D,
                    alignment.max(PAGE64K).trailing_zeros() as u8,
                    MemoryType::GraphicsWriteCombine,
                    false,
                );
                title_alloc::alloc(title_size as usize, attributes)
            })
            .flatten();
        let (address, backing) = match block {
            Some(block) => (block.base(), Backing::Block { _block: block }),
            None => {
                let range =
                    Region::reserve(None, round64k(size.max(1)) as usize, vram_owner(&desc)).map_err(|e| invalid(&e.to_string()))?;
                (range.base(), Backing::Address { _range: range })
            }
        };
        let vram = charge(vram_owner(&desc), Domain::Vram, size);
        let r = Self::make(device, host, desc, address, false, heap, heap_flags, backing, Some(vram), state);
        Ok(r)
    }

    /// `CreatePlacedResourceX`: a resource at a title address.
    pub fn placed_at(
        device: ComPtr<Device>,
        address: u64,
        desc: D3D12_RESOURCE_DESC,
        state: u32,
        clear: Option<&D3D12_CLEAR_VALUE>,
    ) -> windows::core::Result<Resource> {
        let host_desc = host_desc(&desc, true, |f| device.inner.bindless.typed_uav(f));
        depth_without_writes(&desc, &host_desc);
        let host_state = D3D12_RESOURCE_STATES(states::initial_state(state, is_buffer(&desc), &host_desc) as i32);
        let gpu = &device.inner.gpu.device;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        if is_buffer(&desc) {
            let width = desc.Width.max(1);
            if xsemu_memory::sections::backing(address, width).is_none()
                && let Some(views) = xsemu_memory::sections::views(address, width)
            {
                let runs = runs_on(&device, address, &views, &host_desc, host_state)?;
                let (host, offset) = (runs[0].host.clone(), runs[0].offset);
                let mut r = Self::make(device, host, desc, address, true, heap, D3D12_HEAP_FLAG_NONE, Backing::Runs, None, state);
                r.offset = offset;
                r.runs = runs;
                return Ok(r);
            }
            let made = lazy_at(&device, address, width, &host_desc).and_then(|lazy| match lazy {
                Some(lazy) => Ok(lazy),
                None => run_at(&device, address, width, &host_desc, host_state).map(|run| OnTitle {
                    host: run.host.into(),
                    chunk: run._chunk,
                    held: run._held,
                    offset: run.offset,
                }),
            });
            let OnTitle { host, chunk, held, offset } = match made {
                Ok(made) => made,
                Err(e) if not_all_mapped(address, width) => {
                    super::failures::failed_each(e.code().0, SITE_UNPLACED, "placed with pages unmapped", || {
                        format!("{width:#x} bytes at {address:#x}, its runs made as they are mapped: {e}")
                    });
                    let host = device.inner.unplaced_host()?;
                    let runs = Mutex::new(Vec::new());
                    let backing = Backing::Unplaced(Unplaced { host_desc, runs });
                    return Ok(Self::make(device, host, desc, address, true, heap, D3D12_HEAP_FLAG_NONE, backing, None, state));
                }
                Err(e) => return Err(e),
            };
            let mut r = Self::make(
                device,
                host,
                desc,
                address,
                true,
                heap,
                D3D12_HEAP_FLAG_NONE,
                Backing::Title { _chunk: chunk, _held: held },
                None,
                state,
            );
            r.offset = offset;
            return Ok(r);
        }
        let mut r = match device.inner.small.place(gpu, &host_desc, host_state) {
            Some(placed) => {
                let (host, block) = placed?;
                Self::make(device, host, desc, address, false, heap, D3D12_HEAP_FLAG_NONE, Backing::Small { _block: block }, None, state)
            }
            None if let Some((host, reserved)) =
                fill::fillable(&desc).then(|| device.inner.fills.tiles.reserve(gpu, &host_desc, host_state)).flatten() =>
            {
                Self::make(device, host, desc, address, false, heap, D3D12_HEAP_FLAG_NONE, Backing::Reserved(reserved), None, state)
            }
            None => {
                let mut r: Option<ID3D12Resource> = None;
                let clear = host_clear(clear, &desc, &host_desc);
                // SAFETY: valid descriptions and out pointer.
                unsafe {
                    gpu.CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &host_desc,
                        host_state,
                        clear.as_ref().map(|c| c as *const _),
                        &mut r,
                    )?
                };
                let host = r.ok_or_else(|| invalid("no resource"))?;
                // SAFETY: a valid device and description.
                let size = unsafe { gpu.GetResourceAllocationInfo(0, &[host_desc]) }.SizeInBytes;
                let vram = charge(vram_owner(&desc), Domain::Vram, size);
                Self::make(device, host, desc, address, false, heap, D3D12_HEAP_FLAG_NONE, Backing::TitleRange, Some(vram), state)
            }
        };
        // SAFETY: a valid resource.
        let subresources = u32::from(unsafe { r.host().GetDesc() }.MipLevels) * u32::from(desc.DepthOrArraySize);
        r.fill = fill::Tracked::new(&desc, address, subresources, host_state);
        Ok(r)
    }

    #[allow(clippy::too_many_arguments)]
    fn make(
        device: ComPtr<Device>,
        host: impl Into<Host>,
        desc: D3D12_RESOURCE_DESC,
        address: u64,
        cpu_visible: bool,
        heap: D3D12_HEAP_PROPERTIES,
        heap_flags: D3D12_HEAP_FLAGS,
        backing: Backing,
        charge: Option<Charge>,
        state: u32,
    ) -> Resource {
        let host = host.into();
        let subresources = host.made.get().map_or(1, |h| subresource_count(&device, h));
        let states = States::new(subresources, state);
        Resource {
            host,
            desc,
            address,
            offset: 0,
            cpu_visible,
            serial: SERIAL.fetch_add(1, Ordering::Relaxed),
            heap,
            heap_flags,
            views: Mutex::new(Vec::new()),
            bound: Mutex::new(None),
            backing,
            runs: Vec::new(),
            followed: OnceLock::new(),
            fill: None,
            states,
            shadow: OnceLock::new(),
            _charge: charge,
            device,
            reservation: None,
        }
    }

    /// A reserved resource (`CreateReservedResource`): placed at the start of `reservation`, its own address space with
    /// no pages mapped, which the queue's tile mappings map pages into. It follows them as a resource placed on pages
    /// the title maps later does, and keeps the reservation until it goes.
    pub fn reserved_at(
        device: ComPtr<Device>,
        reservation: xsemu_memory::pages::Reservation,
        desc: D3D12_RESOURCE_DESC,
        state: u32,
        clear: Option<&D3D12_CLEAR_VALUE>,
    ) -> windows::core::Result<Resource> {
        let mut r = Self::placed_at(device, reservation.base(), desc, state, clear)?;
        r.reservation = Some(reservation);
        Ok(r)
    }

    /// The bytes of address space a reserved resource's tile mappings map into, from its address.
    pub fn reserved_bytes(&self) -> Option<u64> {
        self.reservation.as_ref().map(|r| r.len())
    }

    /// The host buffers holding bytes `[from, from + len)` of this resource, in order: each
    /// host buffer, where the bytes start in it, and how many of them it holds. For a buffer on title memory not all
    /// mapped when it was placed, the pages mapped there now, or none when a byte of the range has none.
    pub fn pieces(&self, from: u64, len: u64) -> Vec<(ID3D12Resource, u64, u64)> {
        let _scope = owner_scope(Owner::GpuObjects);
        if let Some(u) = self.unplaced() {
            return u.pieces(&self.device, self.address, self.desc.Width, self.address + from, len, self.host_state_now());
        }
        if let Some((raw, at)) = self.shared().filter(|_| self.runs.is_empty()) {
            return vec![(raw.clone(), at + from, len)];
        }
        if self.runs.is_empty() {
            return vec![(self.host().clone(), self.offset + from, len)];
        }
        let end = from + len;
        self.runs
            .iter()
            .filter(|r| r.at < end && r.at + r.len > from)
            .map(|r| {
                let (lo, hi) = (from.max(r.at), end.min(r.at + r.len));
                (r.host.clone(), r.offset + lo - r.at, hi - lo)
            })
            .collect()
    }

    /// The resource's own host resource, placed now in the host state of its console state if it had none
    /// ([`Host`]). Where the host refuses to place it, the chunk's buffer, whose offset is [`Resource::shared`]'s:
    /// commands that reach a buffer's bytes ask `shared` first.
    pub fn host(&self) -> &ID3D12Resource {
        match self.host.made.get() {
            Some(made) => made,
            None => self.own(self.host_state_now()).unwrap_or_else(|| &self.host.lazy.as_ref().expect("lazy").raw),
        }
    }

    /// The resource's own host resource, placed now in `state` if it had none; none when the host refused to place
    /// it, and the resource goes on as its chunk's buffer at its offset ([`Resource::shared`]).
    pub fn own(&self, state: D3D12_RESOURCE_STATES) -> Option<&ID3D12Resource> {
        if let Some(made) = self.host.made.get() {
            return Some(made);
        }
        let _scope = owner_scope(Owner::GpuObjects);
        let lazy = self.host.lazy.as_ref().expect("a host resource not made with its resource has a place to go");
        match placed(&self.device.inner.gpu.device, &lazy.heap, lazy.at, &lazy.desc, state) {
            Ok(r) => Some(self.host.made.get_or_init(|| r)),
            Err(e) => {
                super::failures::failed(e.code().0, "ID3D12Device::CreatePlacedResource (a buffer's own host buffer)", || {
                    format!("{:#x} bytes at {:#x}, which go on as its chunk's buffer: {e}", self.desc.Width, self.address)
                });
                None
            }
        }
    }

    /// The chunk's buffer and where this resource starts in it, while the resource has no host buffer of its own.
    pub fn shared(&self) -> Option<(&ID3D12Resource, u64)> {
        let lazy = self.host.lazy.as_ref().filter(|_| self.host.made.get().is_none())?;
        Some((&lazy.raw, lazy.at + self.offset))
    }

    /// The host resource unordered-access barriers name: the resource's own, else the chunk's buffer it is part of.
    pub fn barrier_host(&self) -> &ID3D12Resource {
        self.shared().map_or_else(|| self.host(), |(raw, _)| raw)
    }

    /// Whether `host` from `offset` holds all of this resource: not a buffer on title memory mapped out of order or
    /// not all mapped.
    pub fn whole(&self) -> bool {
        self.runs.is_empty() && self.unplaced().is_none()
    }

    /// How a buffer that follows its mapping makes its host buffers: placed with pages unmapped, or remapped under.
    fn unplaced(&self) -> Option<&Unplaced> {
        match &self.backing {
            Backing::Unplaced(u) => Some(u),
            _ => self.followed.get(),
        }
    }

    /// Whether this is a buffer translated shaders can write, whose shader states are the host's
    /// `UNORDERED_ACCESS` ([`states::host_buffer_state`]).
    pub fn shader_writable(&self) -> bool {
        is_buffer(&self.desc) && self.takes_uav()
    }

    /// Whether the host resource takes unordered access: for a buffer on title memory not all mapped, its runs.
    pub fn takes_uav(&self) -> bool {
        let flags = match self.unplaced() {
            Some(u) => u.host_desc.Flags,
            None if let Some(lazy) = &self.host.lazy => lazy.desc.Flags,
            // SAFETY: a plain query on a live resource.
            None => unsafe { self.host().GetDesc() }.Flags,
        };
        flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
    }

    /// Whether this is a depth target shaders also write that a shadow can take the writes of: one whose depth the
    /// host keeps in a single-plane typeless format (`R16_TYPELESS`, `R32_TYPELESS`), which a colour texture can take
    /// unordered access in.
    pub fn depth_shadowed(&self) -> bool {
        // SAFETY: a plain query on a live resource.
        states::depth_written_by_shaders(self.desc.Flags.0 as u32) && shadowable(&unsafe { self.host().GetDesc() })
    }

    /// Bytes per texel of the host's format: 2 for `R16_TYPELESS`, else 4 (a shadowed depth target's two formats).
    pub fn host_format_bytes(&self) -> u64 {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16_TYPELESS;
        // SAFETY: a plain query on a live resource.
        if unsafe { self.host().GetDesc() }.Format == DXGI_FORMAT_R16_TYPELESS { 2 } else { 4 }
    }

    /// The shadow taking this depth target's writes, if made.
    pub fn shadow(&self) -> Option<&ID3D12Resource> {
        self.shadow.get().and_then(|s| s.as_ref()).map(|s| &s.host)
    }

    /// The shadow taking this depth target's writes, made in `UNORDERED_ACCESS` the first time it is asked for: by the
    /// first view made over the target ([`target_at`]) or its first move into unordered access, whichever comes first,
    /// so no write view is ever made without it. `None` for a resource that isn't [`Resource::depth_shadowed`] or one
    /// the host refused it for (named once).
    pub fn make_shadow(&self) -> Option<&ID3D12Resource> {
        if !self.depth_shadowed() {
            return None;
        }
        let made = self.shadow.get_or_init(|| {
            let _scope = owner_scope(Owner::GpuObjects);
            // SAFETY: a plain query on a live resource.
            let host = unsafe { self.host().GetDesc() };
            let desc = D3D12_RESOURCE_DESC {
                Flags: (host.Flags & !D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL) | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..host
            };
            let gpu = &self.device.inner.gpu.device;
            // SAFETY: a plain query.
            let bytes = unsafe { gpu.GetResourceAllocationInfo(0, &[desc]) }.SizeInBytes;
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let mut r: Option<ID3D12Resource> = None;
            // SAFETY: a valid description and heap.
            let made = unsafe {
                gpu.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, None, &mut r)
            };
            match (made, r) {
                (Ok(()), Some(host)) => Some(Shadow { host, _charge: charge(Owner::GpuTargets, Domain::Vram, bytes) }),
                (made, _) => {
                    let hr = made.err().map_or(super::com::E_OUTOFMEMORY, |e| e.code().0);
                    super::failures::failed(hr, "a depth target's shadow for the writes shaders make to it", || format!("{host:?}"));
                    None
                }
            }
        });
        made.as_ref().map(|s| &s.host)
    }

    /// The host state a buffer's run made now starts in: its console state now, as barriers map it.
    pub fn host_state_now(&self) -> D3D12_RESOURCE_STATES {
        let console = self.states.each().first().copied().unwrap_or(0);
        let host = if self.shader_writable() { states::host_buffer_state(console) } else { states::host_state(console) };
        D3D12_RESOURCE_STATES(host as i32)
    }

    /// The reserved host texture's tiles, for a placed texture made so.
    pub fn reserved(&self) -> Option<&super::tiles::Reserved> {
        match &self.backing {
            Backing::Reserved(r) => Some(r),
            _ => None,
        }
    }

    /// Every host resource behind this one: for a buffer on title memory not all mapped when it was placed, the runs
    /// made for it so far.
    pub fn hosts(&self) -> Vec<ID3D12Resource> {
        let _scope = owner_scope(Owner::GpuObjects);
        if let Some(u) = self.unplaced() {
            return u.runs.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(_, r)| r.host.clone()).collect();
        }
        if self.runs.is_empty() { vec![self.barrier_host().clone()] } else { self.runs.iter().map(|r| r.host.clone()).collect() }
    }

    /// The resource a descriptor names, if it is still alive.
    pub fn live(raw: u64, serial: u64) -> Option<ComPtr<Resource>> {
        let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        if live.as_ref()?.get(&serial) != Some(&(raw as usize)) {
            return None;
        }
        // SAFETY: the entry is removed in the resource's drop, under this lock, so the object's
        // memory is valid while we hold it.
        unsafe { ComPtr::upgrade(raw as *mut Com<Resource>) }
    }

    /// What a shader-visible view needs of this resource: its title address and description. The
    /// Core lays resources out the host's way, so their swizzle mode is linear.
    pub fn viewed(&self) -> Viewed {
        viewed_at(&self.desc, self.address)
    }
}

/// What a view of a resource described by `d` at title address `address` sees.
pub fn viewed_at(d: &D3D12_RESOURCE_DESC, address: u64) -> Viewed {
    Viewed {
        address,
        dimension: d.Dimension.0 as u32,
        width: d.Width,
        height: d.Height,
        depth_or_array: u32::from(d.DepthOrArraySize),
        mips: u32::from(d.MipLevels),
        format: d.Format.0 as u32,
        samples: d.SampleDesc.Count,
        sw_mode: SW_LINEAR,
    }
}

/// Placements on title memory hold it shared from reading the pages' mapping until the resource is
/// registered; a page remap holds it alone from the remap until the buffers under it follow their mapping.
static PLACING: RwLock<()> = RwLock::new(());

pub fn placing() -> RwLockReadGuard<'static, ()> {
    PLACING.read().unwrap_or_else(|e| e.into_inner())
}

pub fn remapping() -> RwLockWriteGuard<'static, ()> {
    PLACING.write().unwrap_or_else(|e| e.into_inner())
}

/// The title remapped the pages of `[address, address + len)`: each live buffer placed on title memory over them,
/// whose host buffers and directory entries name the pages mapped there when it was placed, follows its mapping from
/// now on, as on the console, where a buffer is an address range and the pages mapped in it are its memory. Its
/// directory pages for the old mapping are given back, and its runs for each stretch mapped now are made at once, so
/// the directory points translated shaders at the pages there and at nothing where none are.
pub fn remapped_under(address: u64, len: u64) {
    let _scope = owner_scope(Owner::GpuObjects);
    let over: Vec<(u64, usize)> = match BY_ADDRESS.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(index) => index.buffers_over(address, address.saturating_add(len)).collect(),
        None => return,
    };
    for r in over.into_iter().filter_map(|(serial, raw)| Resource::live(raw as u64, serial)) {
        let res = &r.inner;
        let u = match &res.backing {
            Backing::Unplaced(u) => u,
            Backing::Title { .. } | Backing::Runs => res.followed.get_or_init(|| {
                if let Backing::Title { _held: Some(h), .. } = &res.backing {
                    h.release();
                }
                for run in &res.runs {
                    if let Some(h) = &run._held {
                        h.release();
                    }
                }
                Unplaced { host_desc: host_desc(&res.desc, true, |f| res.device.inner.bindless.typed_uav(f)), runs: Mutex::new(Vec::new()) }
            }),
            _ => continue,
        };
        u.remapped(res.address, address, len);
        let (start, end) = (res.address, res.address + res.desc.Width.max(1));
        let mut page = start & !(PAGE64K - 1);
        let mut mapped: Option<u64> = None;
        while page < end {
            let (lo, hi) = (page.max(start), (page + PAGE64K).min(end));
            match (xsemu_memory::sections::views(lo, hi - lo).is_some(), mapped) {
                (true, None) => mapped = Some(lo),
                (false, Some(from)) => {
                    let _ = u.pieces(&res.device, res.address, res.desc.Width, from, lo - from, res.host_state_now());
                    mapped = None;
                }
                _ => {}
            }
            page += PAGE64K;
        }
        if let Some(from) = mapped {
            let _ = u.pieces(&res.device, res.address, res.desc.Width, from, end - from, res.host_state_now());
        }
        res.device.inner.bindless.resource_changed(res.address, res.desc.Width);
    }
}

/// Under `gpu.frame_diag`: the address of each live texture of console format `format` with every live texture starting
/// there (it among them), at most `most` addresses.
pub fn sharing_address(format: u32, most: usize) -> Vec<(u64, Vec<ComPtr<Resource>>)> {
    let entries: Vec<(u64, u64, usize)> =
        BY_ADDRESS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|i| i.textures().collect()).unwrap_or_default();
    let live: Vec<(u64, ComPtr<Resource>)> =
        entries.into_iter().filter_map(|(start, serial, raw)| Some((start, Resource::live(raw as u64, serial)?))).collect();
    let mut groups: Vec<(u64, Vec<ComPtr<Resource>>)> = Vec::new();
    for (start, r) in &live {
        if groups.len() < most && r.inner.desc.Format.0 as u32 == format && !groups.iter().any(|(a, _)| a == start) {
            groups.push((*start, live.iter().filter(|(s, _)| s == start).map(|(_, r)| r.clone()).collect()));
        }
    }
    groups
}

/// The live buffer holding title GPU address `address`.
pub fn buffer_at(address: u64) -> Option<ComPtr<Resource>> {
    let (serial, raw) = BY_ADDRESS.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.find(address, true)?;
    Resource::live(raw as u64, serial)
}

/// The newest live texture starting at title GPU address `address`: the one a texture view there sees.
pub fn texture_at(address: u64) -> Option<ComPtr<Resource>> {
    let (serial, raw) = BY_ADDRESS.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.find(address, false)?;
    Resource::live(raw as u64, serial)
}

/// The live buffer holding title GPU address `address`, or with `buffer` false the texture
/// starting there, with what the descriptor mirror needs of it: the translation's view of it, its
/// host resource, and the host resource shaders write it through, if any: the same one, or a depth target's shadow.
pub fn target_at(address: u64, buffer: bool) -> Option<(Target, ID3D12Resource, Option<ID3D12Resource>)> {
    let (serial, raw) = BY_ADDRESS.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.find(address, buffer)?;
    let r = Resource::live(raw as u64, serial)?;
    let res = &r.inner;
    if let Some(u) = res.unplaced() {
        let (at, host, offset) = u.run_holding(&res.device, res.address, res.desc.Width, address, res.host_state_now())?;
        // SAFETY: a valid resource.
        let h = unsafe { host.GetDesc() };
        let desc = D3D12_RESOURCE_DESC { Width: res.desc.Width - at, ..res.desc };
        let target = Target { viewed: viewed_at(&desc, res.address + at), offset, host_format: h.Format.0 as u32 };
        let write = h.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).then(|| host.clone());
        return Some((target, host, write));
    }
    if let Some(run) = res.runs.iter().find(|run| (res.address + run.at..res.address + run.at + run.len).contains(&address)) {
        // SAFETY: a valid resource.
        let host = unsafe { run.host.GetDesc() };
        // The rest of the console buffer from the run on, so a view running past the run keeps its
        // size and the mirror refuses it rather than cutting it short.
        let desc = D3D12_RESOURCE_DESC { Width: res.desc.Width - run.at, ..res.desc };
        let target = Target { viewed: viewed_at(&desc, res.address + run.at), offset: run.offset, host_format: host.Format.0 as u32 };
        let write = host.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).then(|| run.host.clone());
        return Some((target, run.host.clone(), write));
    }
    if let Some((raw, at)) = res.shared() {
        let target =
            Target { viewed: res.viewed(), offset: at, host_format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN.0 as u32 };
        return Some((target, raw.clone(), res.takes_uav().then(|| raw.clone())));
    }
    let host = res.host();
    // SAFETY: a valid resource.
    let desc = unsafe { host.GetDesc() };
    let target = Target { viewed: res.viewed(), offset: res.offset, host_format: desc.Format.0 as u32 };
    let write =
        if desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) { Some(host.clone()) } else { res.make_shadow().cloned() };
    Some((target, host.clone(), write))
}

/// Puts a new resource in the registry descriptors read, and a buffer with memory of its own in
/// the address directory; call once it has its final address. False when the directory has no
/// room for it: the resource can't be made.
pub fn register(r: &ComPtr<Resource>) -> bool {
    let _scope = owner_scope(Owner::GpuObjects);
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(r.inner.serial, r.as_raw() as usize);
    let res = &r.inner;
    BY_ADDRESS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(AddressIndex::new).insert(
        res.address,
        res.desc.Width,
        res.serial,
        is_buffer(&res.desc),
        r.as_raw() as usize,
    );
    res.device.inner.bindless.resource_changed(res.address, res.desc.Width);
    if !is_buffer(&res.desc) {
        if res.fill.is_some() {
            res.device.inner.fills.add(r);
        }
        return true;
    }
    let writable = match res.backing {
        Backing::Mapped { .. } if res.heap.Type == D3D12_HEAP_TYPE_UPLOAD => false,
        Backing::Address { .. } => res.takes_uav(),
        _ => return true,
    };
    if !Bindless::reachable(res.address, res.desc.Width) {
        return true;
    }
    let bound = res.device.inner.bindless.map_buffer(res.host(), res.address, res.desc.Width, writable);
    let made = bound.is_some();
    *res.bound.lock().unwrap_or_else(|e| e.into_inner()) = bound;
    made
}

impl Drop for Resource {
    fn drop(&mut self) {
        if let Some(live) = LIVE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            live.remove(&self.serial);
        }
        if let Some(index) = BY_ADDRESS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            index.remove(self.address, self.serial);
        }
        self.device.inner.bindless.resource_changed(self.address, self.desc.Width);
        self.device.inner.bindless.resource_released();
        if let Some(b) = self.bound.lock().unwrap_or_else(|e| e.into_inner()).take() {
            self.device.inner.bindless.unmap(b);
        }
        let views = std::mem::take(&mut *self.views.lock().unwrap_or_else(|e| e.into_inner()));
        for (_, _, v) in views {
            self.device.inner.views.free(v);
        }
        if let Some(t) = &self.fill {
            self.device.inner.fills.forget(self.address, t.bytes, self.serial);
            if t.bytes != 0 {
                xsemu_memory::watch::disarm(self.address, t.bytes);
            }
        }
    }
}

/// A heap opened on title memory is a cross-adapter heap, and the host places only cross-adapter
/// resources in one.
fn cross_adapter(heap: &ID3D12Heap) -> D3D12_RESOURCE_FLAGS {
    // SAFETY: a valid heap.
    let flags = unsafe { heap.GetDesc() }.Flags;
    if flags.contains(D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER) { D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER } else { D3D12_RESOURCE_FLAG_NONE }
}

fn placed(
    gpu: &ID3D12Device,
    heap: &ID3D12Heap,
    offset: u64,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> windows::core::Result<ID3D12Resource> {
    let mut r: Option<ID3D12Resource> = None;
    // SAFETY: a valid heap and description; the out pointer is ours.
    unsafe { gpu.CreatePlacedResource(heap, offset, desc, state, None, &mut r)? };
    r.ok_or_else(|| invalid("no resource"))
}

type This = *mut Com<Resource>;

fn this<'a>(p: This) -> &'a Resource {
    // SAFETY: the table only reaches these functions through our resources.
    unsafe { &(*p).inner }
}

impl Class for Resource {
    const IFACE: Iface = Iface::Resource;

    fn methods() -> Vec<(&'static str, usize)> {
        vec![
            ("Map", map as *const () as usize),
            ("Unmap", unmap as *const () as usize),
            ("GetDesc", get_desc as *const () as usize),
            ("GetGPUVirtualAddress", gpu_address as *const () as usize),
            ("GetHeapProperties", heap_properties as *const () as usize),
        ]
    }

    fn parent(&self) -> Option<Unknown> {
        Some(self.device.clone().into())
    }

    fn named(&self, name: &[u16]) {
        if !matches!(self.backing, Backing::Unplaced(_)) && self.shared().is_none() {
            super::device::name_host(self.host(), name);
        }
    }
}

/// `Map`: CPU-visible memory is the title's own, so the pointer is the resource's address. So is a
/// texture placed on title memory that the Core can fill from it ([`fill`]): the title writes its texels
/// there in the console's layout, and those writes fill the host texture again at the next submit, as
/// any write to its pages does. Its first subresource only: where the console puts the others' bytes
/// for `Map` isn't known. The GPU's own writes to it (copies into it) stay in VRAM, so a title reading
/// them back through the pointer sees its own last bytes. Any other GPU-only resource's contents
/// live in VRAM, where the CPU can't reach them; its failure names the resource.
unsafe extern "system" fn map(p: This, subresource: u32, _read: *const c_void, out: *mut *mut c_void) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        let r = this(p);
        if !(r.cpu_visible || r.fill.as_ref().is_some_and(|t| t.fillable)) || subresource != 0 {
            return E_INVALIDARG;
        }
        if !out.is_null() {
            // SAFETY: the title's out pointer.
            unsafe { *out = r.address as *mut c_void };
        }
        S_OK
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Resource::Map", || {
        let r = this(p);
        format!(
            "p = {:?}, subresource = {:?}, read = {:?}, out = {:?}; at {:#x}, heap type {}, {:?}, {}x{}",
            p, subresource, _read, out, r.address, r.heap.Type.0, r.desc.Dimension, r.desc.Width, r.desc.Height
        )
    })
}

unsafe extern "system" fn unmap(_: This, _subresource: u32, _written: *const c_void) {}

unsafe extern "system" fn get_desc(p: This, out: *mut D3D12_RESOURCE_DESC) {
    if !out.is_null() {
        // SAFETY: the title's out pointer.
        unsafe { *out = this(p).desc };
    }
}

/// The address the CPU uses too: console graphics memory is one address space.
unsafe extern "system" fn gpu_address(p: This) -> u64 {
    this(p).address
}

unsafe extern "system" fn heap_properties(p: This, props: *mut D3D12_HEAP_PROPERTIES, flags: *mut D3D12_HEAP_FLAGS) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        let r = this(p);
        // SAFETY: the title's out pointers, either may be null.
        unsafe {
            if let Some(props) = props.as_mut() {
                *props = r.heap;
            }
            if let Some(flags) = flags.as_mut() {
                *flags = r.heap_flags;
            }
        }
        S_OK
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Resource::GetHeapProperties", || {
        format!(
            "p = {:?}, props = {:?}, flags = {:?}",
            p,
            (!props.is_null()).then(|| unsafe { props.read_unaligned() }),
            (!flags.is_null()).then(|| unsafe { flags.read_unaligned() })
        )
    })
}
