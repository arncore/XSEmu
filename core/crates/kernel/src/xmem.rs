//! xmem, the console's memory module, on the host (docs/core/ARCHITECTURE.md, section 5): the
//! default allocator and its hooks, `XMemVirtualAlloc` and `XMemVirtualQuery`, and the title's
//! memory budget. The ABI is in `xalloc.rs`; its sources are in the captain Drive's
//! handoffs/xmem-abi.md.
//!
//! Title memory is host memory at the addresses the host gives, one copy. The host gets each
//! page's CPU protection only; its console protection, and so its coherency class, is kept with
//! the reservation for the GPU module's tracking. The bytes the title commits through xmem are
//! charged to `title.heap` or, for graphics memory, `title.graphics`. The console's `VirtualAlloc`
//! is `XMemVirtualAlloc` for CPU memory, so the title's `VirtualAlloc` goes the same way. The title
//! frees that memory with `VirtualFree`, so the Core's `VirtualFree` updates those charges and
//! passes the call on to the host.
//!
//! Physical pages and their mappings are `physical.rs`'s; a mappable reservation is a host
//! placeholder, freed whole with `VirtualFree`. Not here yet: write watch, and the other xmem
//! functions, which trap by name. Graphics memory is given before a D3D12 device exists, where the console refuses it.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Wdk::Storage::FileSystem::RtlCreateHeap;
use windows::Win32::Foundation::{HANDLE, SetLastError, WIN32_ERROR};
use windows::Win32::System::Memory::{
    GetProcessHeap, HEAP_FLAGS, HeapAlloc, HeapFree, HeapSize, MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_DECOMMIT, MEM_EXTENDED_PARAMETER,
    MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE, MEM_RESERVE_PLACEHOLDER, MEMORY_BASIC_INFORMATION,
    MemExtendedParameterAddressRequirements, PAGE_NOACCESS, PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VIRTUAL_ALLOCATION_TYPE,
    VIRTUAL_FREE_TYPE, VirtualAlloc, VirtualAlloc2, VirtualFree, VirtualQuery, VirtualQueryEx,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessId};
use xsemu_memory::console::{ADDRESS_END, ConsoleProtect};
use xsemu_memory::gpu_visible;
use xsemu_memory::pages::{Remap, RemapError};
use xsemu_memory::tracking::Class;
use xsemu_memory::watch;
use xsemu_telemetry::alloc::owner_scope;
use xsemu_telemetry::ledger::LEDGER;
use xsemu_telemetry::ranges::{Span, span_of};
use xsemu_telemetry::{Charge, Domain, Owner, charge};

use crate::Export;
use crate::physical::{self, CLUSTER, PAGE};
use crate::xalloc::{Attributes, MemoryType, PageSize, Route, XFlags, XMEM_CPU};

const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
const ERROR_INVALID_PARAMETER: u32 = 87;
const MEM_FREE: u32 = 0x1_0000;
const MEM_PRIVATE: u32 = 0x2_0000;
const MEM_COALESCE_PLACEHOLDERS: u32 = 0x1;
const MEM_WRITE_WATCH: u32 = 0x20_0000;
const MIB: u64 = 1 << 20;

/// The console profile's title memory, and the part of it with GPU-optimal bandwidth.
fn title_memory() -> u64 {
    xsemu_memory::profile::budget().total
}
fn gpu_optimal() -> u64 {
    xsemu_memory::profile::budget().gpu_optimal
}

/// The families and names these functions take over.
pub fn exports() -> Vec<Export> {
    let xmem: [(&'static str, u64); 14] = [
        ("XMemAlloc", xmem_alloc as *const () as u64),
        ("XMemAllocDefault", xmem_alloc_default as *const () as u64),
        ("XMemFree", xmem_free as *const () as u64),
        ("XMemFreeDefault", xmem_free_default as *const () as u64),
        ("XMemSetAllocationHooks", xmem_set_allocation_hooks as *const () as u64),
        ("XMemVirtualAlloc", xmem_virtual_alloc as *const () as u64),
        ("XMemVirtualQuery", xmem_virtual_query as *const () as u64),
        ("XMemGetWorkingSetStatistics", xmem_get_working_set_statistics as *const () as u64),
        ("XMemIsToolsMemAvailable", xmem_is_tools_mem_available as *const () as u64),
        ("XMemTransferMemory", xmem_transfer_memory as *const () as u64),
        ("XMemAllocatePhysicalPages", xmem_allocate_physical_pages as *const () as u64),
        ("XMemFreePhysicalPages", xmem_free_physical_pages as *const () as u64),
        ("XMemMapPhysicalPages", xmem_map_physical_pages as *const () as u64),
        ("XMemMapPhysicalPagesScatter", xmem_map_physical_pages_scatter as *const () as u64),
    ];
    let mut all: Vec<Export> = xmem.iter().map(|&(name, address)| Export { family: "xmem", name, address }).collect();
    for family in ["api-ms-win-core-memory", "kernel32", "kernelbase"] {
        all.push(Export { family, name: "VirtualAlloc", address: title_virtual_alloc as *const () as u64 });
        all.push(Export { family, name: "VirtualFree", address: virtual_free as *const () as u64 });
        all.push(Export { family, name: "VirtualProtect", address: virtual_protect as *const () as u64 });
    }
    all
}

fn fail<T>(code: u32, value: T) -> T {
    // SAFETY: sets this thread's last-error value.
    unsafe { SetLastError(WIN32_ERROR(code)) };
    value
}

fn round_up(n: u64, to: u64) -> u64 {
    n.div_ceil(to) * to
}

/// A range the title reserved through xmem.
struct Reservation {
    len: u64,
    flags: XFlags,
    pages: PageSize,
    /// The console protection it was reserved with.
    protect: u32,
    /// A host placeholder whose pieces the GPU's page pools may remap: every mappable reservation,
    /// and every graphics one reserved with 64 KiB pages and nothing committed, whose commits are
    /// pages of the Core's (`physical.rs`). Charged as those pages, not here.
    remappable: bool,
    class: Class,
    /// What its committed pages are charged; `None` for an internal heap, whose blocks are
    /// charged one by one.
    committed: Option<Charge>,
    _span: Span,
}

static RESERVATIONS: Mutex<BTreeMap<u64, Reservation>> = Mutex::new(BTreeMap::new());
static PEAK: AtomicU64 = AtomicU64::new(0);
/// What the title gave the system with `XMemTransferMemory`.
static GIVEN: AtomicU64 = AtomicU64::new(0);

fn reservations() -> std::sync::MutexGuard<'static, BTreeMap<u64, Reservation>> {
    RESERVATIONS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The base of the xmem reservation holding `address`.
fn holding(all: &BTreeMap<u64, Reservation>, address: u64) -> Option<u64> {
    let (&base, r) = all.range(..=address).next_back()?;
    (address < base + r.len).then_some(base)
}

/// The committed bytes of [base, base + len), as the host has them.
fn committed(base: u64, len: u64) -> u64 {
    let mut at = base;
    let mut bytes = 0;
    while at < base + len {
        let mut m = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: queries this process's own address space into `m`.
        if unsafe { VirtualQuery(Some(at as *const c_void), &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            break;
        }
        let end = (m.BaseAddress as u64 + m.RegionSize as u64).min(base + len);
        if m.State == MEM_COMMIT {
            bytes += end - at;
        }
        at = end;
    }
    bytes
}

/// Brings the reservation at `base`'s charge up to date, and forgets it once the host freed it.
fn recount(base: u64) {
    let mut all = reservations();
    let Some(r) = all.get_mut(&base).filter(|r| !r.remappable) else { return };
    let mut m = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: queries this process's own address space into `m`.
    let gone = unsafe { VirtualQuery(Some(base as *const c_void), &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0
        || m.State.0 == MEM_FREE
        || m.AllocationBase as u64 != base;
    if gone {
        all.remove(&base);
        return;
    }
    let Some(charge) = &mut r.committed else { return };
    charge.resize(committed(base, r.len));
    let used = title_used();
    PEAK.fetch_max(used, Ordering::Relaxed);
}

/// The title's memory against its budget: what the ledger charges it, and the physical pages it
/// allocated that aren't committed yet.
fn title_used() -> u64 {
    let charged: u64 =
        [Owner::TitleHeap, Owner::TitleGraphics, Owner::TitleImage].iter().map(|&o| LEDGER.bytes(o, Domain::Ram).max(0) as u64).sum();
    charged + physical::unbacked()
}

/// Reserves `len` bytes on the host, at `base` or where the host picks, aligned to `align` and
/// below `highest` when it picks, and always in the console's address space.
fn reserve(base: u64, len: u64, kind: u32, protect: u32, align: u64, highest: Option<u64>) -> u64 {
    let highest = highest.map_or(ADDRESS_END - 1, |h| h.min(ADDRESS_END - 1));
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: std::ptr::null_mut(),
        HighestEndingAddress: highest as *mut c_void,
        Alignment: if align > 0x1_0000 { align as usize } else { 0 },
    };
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements.0 as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    let picked = base == 0;
    let mut parameters = [parameter];
    // SAFETY: reserves (and maybe commits) address space in this process, with requirements that
    // outlive the call.
    let at = unsafe {
        VirtualAlloc2(
            None,
            (base != 0).then_some(base as *const c_void),
            len as usize,
            VIRTUAL_ALLOCATION_TYPE(kind),
            protect,
            picked.then_some(&mut parameters[..]),
        )
    };
    at as u64
}

/// The title's own placeholders, base to length, as it reserved, split and joined them: the host
/// can't tell a placeholder from a plain reservation when asked.
static PLACEHOLDERS: Mutex<BTreeMap<u64, u64>> = Mutex::new(BTreeMap::new());

fn placeholders() -> std::sync::MutexGuard<'static, BTreeMap<u64, u64>> {
    PLACEHOLDERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Follows a `VirtualFree` the host carried out on the title's placeholders: a split
/// (`MEM_PRESERVE_PLACEHOLDER`) cuts [at, at + len) out of the one holding it, a join
/// (`MEM_COALESCE_PLACEHOLDERS`) makes the ones inside it one, a piece it replaced and gives back
/// preserving the placeholder is one again, and a release forgets one.
fn follow_free(at: u64, len: u64, free_type: u32) {
    let mut all = placeholders();
    let Some((&base, &whole)) = all.range(..=at).next_back().filter(|(b, l)| at < *b + *l) else {
        // A piece it had replaced, given back as a placeholder.
        if free_type & MEM_PRESERVE_PLACEHOLDER.0 != 0 && len != 0 {
            all.insert(at, len);
        }
        return;
    };
    if free_type & MEM_PRESERVE_PLACEHOLDER.0 != 0 {
        all.remove(&base);
        for (start, end) in [(base, at), (at, at + len), (at + len, base + whole)] {
            if start < end {
                all.insert(start, end - start);
            }
        }
    } else if free_type & MEM_COALESCE_PLACEHOLDERS != 0 {
        let inside: Vec<u64> = all.range(at..at + len).map(|(&b, _)| b).collect();
        inside.iter().for_each(|b| {
            all.remove(b);
        });
        all.insert(at, len);
    } else if at == base {
        all.remove(&base);
    }
}

/// `XMemVirtualAlloc`: `VirtualAlloc` with console page sizes, `XMemFlags` and console
/// protections.
extern "system" fn xmem_virtual_alloc(base: *mut c_void, size: usize, allocation_type: u32, xmem_flags: u64, protect: u32) -> *mut c_void {
    virtual_alloc(base as u64, size as u64, allocation_type, xmem_flags, protect, 0, None) as *mut c_void
}

/// `VirtualAlloc`: `XMemVirtualAlloc` for CPU memory, with the same allocation types and console
/// protections. A reset changes no commitment, so it goes to the host as it is.
extern "system" fn title_virtual_alloc(base: *mut c_void, size: usize, allocation_type: u32, protect: u32) -> *mut c_void {
    const MEM_RESET: u32 = 0x8_0000;
    const MEM_RESET_UNDO: u32 = 0x100_0000;
    if allocation_type & (MEM_RESET | MEM_RESET_UNDO) != 0 {
        // SAFETY: the host's VirtualAlloc with the title's own arguments.
        return unsafe {
            VirtualAlloc(Some(base.cast_const()), size, VIRTUAL_ALLOCATION_TYPE(allocation_type), PAGE_PROTECTION_FLAGS(protect))
        };
    }
    virtual_alloc(base as u64, size as u64, allocation_type, XMEM_CPU, protect, 0, None) as *mut c_void
}

/// `XMemVirtualAlloc`, with the default allocator's own alignment and address limit on top of
/// what the flags ask.
fn virtual_alloc(base: u64, size: u64, allocation_type: u32, xmem_flags: u64, protect: u32, align: u64, below: Option<u64>) -> u64 {
    let (Some(flags), Some(split)) = (XFlags::parse(xmem_flags), ConsoleProtect::parse(protect)) else {
        return fail(ERROR_INVALID_PARAMETER, 0);
    };
    if flags.tool {
        return fail(ERROR_NOT_ENOUGH_MEMORY, 0);
    }
    let (pages, mut kind) = PageSize::split(allocation_type);
    if kind & (MEM_RESERVE.0 | MEM_COMMIT.0) == 0 || size == 0 {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let replace = kind & MEM_REPLACE_PLACEHOLDER.0 != 0;
    if replace && base == 0 {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    if flags.mappable && (kind & !MEM_REPLACE_PLACEHOLDER.0 != MEM_RESERVE.0 || pages == PageSize::K4) {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // A commit with no base reserves too, as `VirtualAlloc` does.
    if base == 0 {
        kind |= MEM_RESERVE.0;
    }
    if kind & MEM_RESERVE.0 == 0 {
        let into = {
            let all = reservations();
            holding(&all, base).filter(|b| all[b].remappable && !all[b].flags.mappable).map(|b| b + all[&b].len)
        };
        if let Some(end) = into {
            // Whole pages of the reservation's, whatever page size the commit names.
            let (start, stop) = (base / PAGE * PAGE, round_up(base + size, PAGE));
            if stop > end {
                return fail(ERROR_INVALID_PARAMETER, 0);
            }
            let (host, cache) = mapping(protect);
            let budget = title_memory().saturating_sub(GIVEN.load(Ordering::Relaxed) + title_used());
            return match physical::commit(start, stop - start, host, cache, budget) {
                Ok(()) => {
                    note(start, stop, protect);
                    PEAK.fetch_max(title_used(), Ordering::Relaxed);
                    start
                }
                Err(code) => fail(code, 0),
            };
        }
        let page = pages.bytes();
        let start = base / page * page;
        let len = round_up(base + size, page) - start;
        let at = reserve(start, len, kind, split.host, 0, None);
        if at != 0 {
            note(start, start + len, protect);
        }
        let held = holding(&reservations(), start);
        if let (true, Some(r)) = (at != 0, held) {
            recount(r);
        }
        return at;
    }
    let align = align.max(pages.bytes()).max(if flags.align_2mb { 0x20_0000 } else { 0 });
    let granule = align.max(0x1_0000);
    let start = base / granule * granule;
    let len = round_up(base + size, pages.bytes().max(0x1000)) - start;
    let highest = match (flags.highest, below) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    if base != 0 && highest.is_some_and(|h| start + len - 1 > h) {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    if kind & MEM_RESERVE_PLACEHOLDER.0 != 0 {
        // The title's own placeholder: address space only, nothing committed or charged, until
        // it splits it (`VirtualFree` preserving the placeholder) and replaces the pieces.
        if kind != MEM_RESERVE.0 | MEM_RESERVE_PLACEHOLDER.0 || flags.mappable {
            return fail(ERROR_INVALID_PARAMETER, 0);
        }
        let at = reserve(start, len, kind, PAGE_NOACCESS.0, align, highest);
        if at != 0 {
            placeholders().insert(at, len);
        }
        return at;
    }
    // A remappable reservation is a placeholder the physical pages' views replace piece by piece:
    // one that replaces a placeholder of the title's keeps it as it is.
    let remappable = flags.mappable || (kind == MEM_RESERVE.0 && pages == PageSize::K64 && flags.graphics);
    let at = if flags.mappable && replace {
        if placeholders().get(&start) != Some(&len) {
            return fail(ERROR_INVALID_PARAMETER, 0);
        }
        start
    } else {
        if remappable {
            reserve(start, len, kind | MEM_RESERVE_PLACEHOLDER.0, PAGE_NOACCESS.0, align, highest)
        } else {
            // Recording writes lets write tracking see the title's writes to pages a GPU heap
            // opened in place pins, whose protection the host won't change any more. A title
            // that asked for the record itself keeps it to itself.
            let at = match reserve(start, len, kind | MEM_WRITE_WATCH, split.host, align, highest) {
                0 => reserve(start, len, kind, split.host, align, highest),
                at => at,
            };
            if at != 0 && kind & MEM_WRITE_WATCH != 0 {
                watch::titles_own_log(at, len);
            }
            at
        }
    };
    if at == 0 {
        return 0;
    }
    if replace {
        placeholders().remove(&start);
    }
    let owner = if split.gpu || flags.graphics { Owner::TitleGraphics } else { Owner::TitleHeap };
    let reservation = Reservation {
        len,
        flags,
        pages,
        protect,
        remappable,
        class: split.class,
        committed: Some(charge(owner, Domain::Ram, 0)),
        _span: span_of(at, len, owner),
    };
    reservations().insert(at, reservation);
    if kind & MEM_COMMIT.0 != 0 {
        note(at, at + len, protect);
    }
    recount(at);
    at
}

/// The coherency class of the title memory at `address`, if xmem reserved it.
pub fn class(address: u64) -> Option<Class> {
    let all = reservations();
    holding(&all, address).map(|b| all[&b].class)
}

/// `VirtualProtect`: the host's, keeping the pages armed for write tracking (`xsemu_memory::watch`)
/// armed, and telling the title the protection it gave a page rather than the arming's.
extern "system" fn virtual_protect(address: *const c_void, size: usize, new: u32, old: *mut u32) -> i32 {
    const ERROR_NOACCESS: u32 = 998;
    if old.is_null() {
        return fail(ERROR_NOACCESS, 0);
    }
    const ERROR_INVALID_ADDRESS: u32 = 487;
    let Some(end) = (address as u64).checked_add(size as u64) else { return fail(ERROR_INVALID_PARAMETER, 0) };
    let (start, end) = (address as u64 / 0x1000 * 0x1000, round_up(end, 0x1000));
    let remappable = {
        let all = reservations();
        holding(&all, start).is_some_and(|b| size != 0 && all[&b].remappable && end <= b + all[&b].len)
    };
    // A remappable reservation's pieces are host allocations of their own: each is protected in
    // turn, once all of them are found committed.
    // Physical pages mapped there and committed on use are committed now, so the host can protect them.
    physical::back(start, end - start);
    let mut pieces = vec![(address as u64, size as u64)];
    if remappable {
        pieces.clear();
        let mut at = start;
        while at < end {
            let mut m = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: queries this process's own address space into `m`.
            let found = unsafe { VirtualQuery(Some(at as *const c_void), &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) } != 0;
            if !found || m.State != MEM_COMMIT {
                return fail(ERROR_INVALID_ADDRESS, 0);
            }
            let piece = (m.BaseAddress as u64 + m.RegionSize as u64).min(end);
            pieces.push((at, piece - at));
            at = piece;
        }
    }
    // Graphics memory keeps a host protection the Core can read and write whatever CPU access
    // the title gives it; the title's own is kept beside it, for its queries and this call's
    // old protection.
    let graphics = {
        let all = reservations();
        holding(&all, start).filter(|b| all[b].flags.graphics || ConsoleProtect::parse(all[b].protect).is_some_and(|p| p.gpu))
    };
    let host = match graphics {
        Some(_) if new & 0xff == PAGE_NOACCESS.0 => new & !0xff | PAGE_READWRITE.0,
        _ => new,
    };
    let mut first = None;
    for (at, len) in pieces {
        let Ok(before) = watch::virtual_protect(at, len, host) else { return 0 };
        first.get_or_insert(before);
    }
    let first = first.unwrap_or_default();
    let was = set_by_title(start).map_or(first, |cpu| cpu | (first & PAGE_GUARD_BIT));
    title_sets(start, end, (graphics.is_some() && host != new).then_some(new & 0xff));
    if ConsoleProtect::parse(new).is_some_and(|p| p.gpu) {
        gpu_visible::set(start..end, true);
    }
    // SAFETY: the title's out-parameter, checked non-null.
    unsafe { old.write(was) };
    1
}

/// The CPU protection the title gave graphics memory where the host's is wider (no access for
/// the title, readable and writable for the Core), by range: start to end and protection.
static SET_BY_TITLE: Mutex<BTreeMap<u64, (u64, u32)>> = Mutex::new(BTreeMap::new());

/// The title set `[start, end)` to `cpu`, or the range was released (`None`).
fn title_sets(start: u64, end: u64, cpu: Option<u32>) {
    let mut all = SET_BY_TITLE.lock().unwrap_or_else(|e| e.into_inner());
    let hit: Vec<(u64, (u64, u32))> = all.range(..end).filter(|(_, (e, _))| *e > start).map(|(&s, &v)| (s, v)).collect();
    for (s, (e, p)) in hit {
        all.remove(&s);
        if s < start {
            all.insert(s, (start, p));
        }
        if e > end {
            all.insert(end, (e, p));
        }
    }
    if let Some(cpu) = cpu {
        all.insert(start, (end, cpu));
    }
}

/// The title gave `[start, end)` the console protection `protect`: what the host can't show of it.
fn note(start: u64, end: u64, protect: u32) {
    let split = ConsoleProtect::parse(protect);
    gpu_visible::set(start..end, split.is_some_and(|p| p.gpu));
    let widened = split.is_some_and(|p| p.host & 0xff != protect & 0xff);
    title_sets(start, end, widened.then_some(protect & 0xff));
}

/// A guard page's bit, which the host keeps and clears when the guard fires.
const PAGE_GUARD_BIT: u32 = 0x100;

/// The CPU protection the title gave `address` where the host's is wider.
fn set_by_title(address: u64) -> Option<u32> {
    let all = SET_BY_TITLE.lock().unwrap_or_else(|e| e.into_inner());
    all.range(..=address).next_back().filter(|(_, (end, _))| *end > address).map(|(_, &(_, cpu))| cpu)
}

/// `VirtualFree`: the host's, keeping xmem's charges right.
extern "system" fn virtual_free(address: *mut c_void, size: usize, free_type: u32) -> i32 {
    let placeholder = {
        let all = reservations();
        holding(&all, address as u64).filter(|b| all[b].remappable).map(|b| (b, all[&b].len, all[&b].pages.bytes()))
    };
    if let Some((base, len, page)) = placeholder {
        if free_type & MEM_RELEASE.0 != 0 && address as u64 == base && size == 0 {
            reservations().remove(&base);
            gpu_visible::set(base..base + len, false);
            let freed = physical::release(base, len);
            xsemu_memory::released_at(base);
            return i32::from(freed);
        }
        if free_type & MEM_DECOMMIT.0 != 0 {
            // Whole pages, as a decommit takes them, and within this reservation only.
            let start = address as u64 / page * page;
            let end = if size == 0 {
                Some(base + len)
            } else {
                (address as u64).checked_add(size as u64).and_then(|e| e.checked_next_multiple_of(page))
            };
            let Some(end) = end.filter(|&e| e <= base + len) else { return fail(ERROR_INVALID_PARAMETER, 0) };
            gpu_visible::set(start..end, false);
            return match physical::decommit(start, end - start) {
                Ok(()) => 1,
                Err(code) => fail(code, 0),
            };
        }
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the host's VirtualFree with the title's own arguments.
    let freed = unsafe { VirtualFree(address, size, VIRTUAL_FREE_TYPE(free_type)) }.is_ok();
    if freed {
        follow_free(address as u64, size as u64, free_type);
        if free_type & MEM_DECOMMIT.0 != 0 && size != 0 {
            gpu_visible::set(address as u64..address as u64 + size as u64, false);
        }
        if free_type & MEM_RELEASE.0 != 0 {
            let len = {
                let all = reservations();
                all.get(&(address as u64)).map(|r| r.len)
            };
            if let Some(len) = len {
                title_sets(address as u64, address as u64 + len, None);
                gpu_visible::set(address as u64..address as u64 + len, false);
            }
            watch::titles_own_log_released(address as u64);
            xsemu_memory::released_at(address as u64);
        }
    }
    let held = holding(&reservations(), address as u64);
    if let (true, Some(base)) = (freed, held) {
        recount(base);
    }
    i32::from(freed)
}

/// `XMEM_BASIC_INFORMATION`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct BasicInformation {
    base: u64,
    allocation_base: u64,
    allocation_protect: u32,
    region_size: u64,
    state: u32,
    protect: u32,
    kind: u32,
    xmem_flags: u64,
    tag_code: u32,
    tag_fourcc: [u8; 4],
}

const _: () = assert!(size_of::<BasicInformation>() == 64);

/// `XMemVirtualQuery`: `VirtualQueryEx` with the `XMemFlags`, console protections, page size
/// and tag of what xmem reserved.
extern "system" fn xmem_virtual_query(process: isize, address: *const c_void, out: *mut BasicInformation) -> i32 {
    if out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let process = HANDLE(process as *mut c_void);
    let mut m = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: the host's query for the process the title named, into `m`.
    if unsafe { VirtualQueryEx(process, Some(address), &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
        return 0;
    }
    let mut info = BasicInformation {
        base: m.BaseAddress as u64,
        allocation_base: m.AllocationBase as u64,
        allocation_protect: m.AllocationProtect.0,
        region_size: m.RegionSize as u64,
        state: m.State.0,
        protect: m.Protect.0,
        kind: m.Type.0,
        xmem_flags: if m.Type.0 == MEM_PRIVATE { XMEM_CPU } else { 0 },
        ..BasicInformation::default()
    };
    // SAFETY: compares process ids; the current-process pseudo handle is always valid.
    let ours = unsafe { GetProcessId(process) == GetProcessId(GetCurrentProcess()) };
    let all = reservations();
    if let Some(base) = holding(&all, address as u64).filter(|_| ours) {
        let r = &all[&base];
        info.allocation_base = base;
        info.allocation_protect = r.protect;
        // A mapped page committed on use is the title's committed page before its first use too.
        if m.State == MEM_RESERVE
            && let Some((end, protect)) = physical::view_at(m.BaseAddress as u64)
        {
            info.state = MEM_COMMIT.0;
            info.protect = set_by_title(info.base)
                .map_or_else(|| current_protect(r.protect, protect), |cpu| cpu | (protect & PAGE_GUARD_BIT) | (r.protect & !0x1ff));
            info.region_size = info.region_size.min(end - info.base);
        } else if m.State == MEM_COMMIT {
            let (seen, len) = watch::title_view(m.BaseAddress as u64, m.RegionSize as u64, m.Protect.0);
            info.protect = set_by_title(m.BaseAddress as u64)
                .map_or_else(|| current_protect(r.protect, seen), |cpu| cpu | (seen & PAGE_GUARD_BIT) | (r.protect & !0x1ff));
            info.region_size = len;
        }
        info.state |= r.pages.allocation_type();
        info.xmem_flags = r.flags.raw;
        info.tag_code = r.flags.tag;
    }
    // SAFETY: the title's out-parameter.
    unsafe { out.write(info) };
    1
}

/// The console protection of committed pages: the host's current CPU protection (the title may
/// have changed it, or a guard page may have fired), with the console's own bits (cache mode and
/// GPU access) from the reservation. Graphics memory reserved with no CPU access keeps none.
fn current_protect(reserved: u32, host: u32) -> u32 {
    const HOST: u32 = 0x1ff;
    let cpu = if reserved & 0xff == 0 { 0 } else { host & HOST };
    cpu | (reserved & !HOST)
}

type AllocRoutine = unsafe extern "system" fn(usize, u64) -> *mut c_void;
type FreeRoutine = unsafe extern "system" fn(*mut c_void, u64);

/// `XMEM_ALLOCATION_HOOKS`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Hooks {
    alloc: Option<AllocRoutine>,
    free: Option<FreeRoutine>,
}

static SET_HOOKS: Mutex<Option<Hooks>> = Mutex::new(None);

/// The title's hooks: the executable's `__XMemAllocationHooks__` export, else what it set with
/// `XMemSetAllocationHooks`.
fn hooks() -> Option<Hooks> {
    let exported = crate::title::get().and_then(|t| {
        let exe = t.exe()?;
        let address = match exe.exports.by_name("__XMemAllocationHooks__")? {
            xsemu_loader::Export::Rva(rva) => exe.base + u64::from(*rva),
            xsemu_loader::Export::Forward(_) => return None,
        };
        // SAFETY: the executable's exported hooks, a pair of function pointers in its mapped data.
        Some(unsafe { (address as *const Hooks).read() })
    });
    exported.or_else(|| *SET_HOOKS.lock().unwrap_or_else(|e| e.into_inner()))
}

extern "system" fn xmem_set_allocation_hooks(alloc: Option<AllocRoutine>, free: Option<FreeRoutine>) {
    let hooks = (alloc.is_some() || free.is_some()).then_some(Hooks { alloc, free });
    *SET_HOOKS.lock().unwrap_or_else(|e| e.into_inner()) = hooks;
}

extern "system" fn xmem_alloc(size: usize, attributes: u64) -> *mut c_void {
    match hooks().and_then(|h| h.alloc) {
        // SAFETY: the title's own allocation routine, called as XMemAlloc was.
        Some(alloc) => unsafe { alloc(size, attributes) },
        None => xmem_alloc_default(size, attributes),
    }
}

extern "system" fn xmem_free(address: *mut c_void, attributes: u64) {
    match hooks().and_then(|h| h.free) {
        // SAFETY: the title's own free routine, called as XMemFree was.
        Some(free) => unsafe { free(address, attributes) },
        None => xmem_free_default(address, attributes),
    }
}

/// `XMemAlloc` and `XMemFree` for the console's system components the Core stands in for, which
/// allocate through the title's hooks as the console's do (`xsemu_memory::title_alloc`).
pub fn title_alloc_hooks() -> xsemu_memory::title_alloc::Hooks {
    xsemu_memory::title_alloc::Hooks {
        alloc: |size, attributes| xmem_alloc(size, attributes) as u64,
        free: |address, attributes| xmem_free(address as *mut c_void, attributes),
    }
}

/// The GPU's reserved resources' address space (`CreateReservedResource`): a graphics reservation of 64 KiB pages with
/// nothing committed, so a queue's tile mappings can remap pages into it, released whole.
pub fn reserver() -> xsemu_memory::pages::Reserver {
    xsemu_memory::pages::Reserver {
        reserve: |len| {
            // Read-write for the CPU and the GPU, as the console's d3d12 reserves it.
            const RW_GPU_RW: u32 = 0x04 | 0x2000;
            let kind = MEM_RESERVE.0 | crate::xalloc::MEM_64K_PAGES;
            virtual_alloc(0, len, kind, crate::xalloc::XMEM_GRAPHICS, RW_GPU_RW, 0, None)
        },
        release: |base| {
            virtual_free(base as *mut c_void, 0, MEM_RELEASE.0);
        },
    }
}

/// The address space each memory type's internal heap reserves.
const POOL_SIZE: u64 = 1 << 30;

/// The internal heap for each memory type and page size, so each type's pages hold that type
/// only. Each is one fixed-size range reserved up front in the console's address space, where the
/// heap commits pages as it needs them, registered like an xmem reservation of its type, so a
/// query on a small block reports what a large one of the same type does. Its blocks are charged
/// as they are given, not by the pages the heap commits.
fn pool(a: &Attributes) -> Option<HANDLE> {
    static POOLS: [OnceLock<usize>; 26] = [const { OnceLock::new() }; 26];
    let index = a.memory_type as usize * 2 + usize::from(a.pages() != PageSize::K4);
    let heap = *POOLS[index].get_or_init(|| {
        let base = reserve(0, POOL_SIZE, MEM_RESERVE.0, PAGE_NOACCESS.0, 0, None);
        if base == 0 {
            return 0;
        }
        // SAFETY: a fixed-size heap in the range just reserved, kept for the life of the process.
        if unsafe { RtlCreateHeap(0, Some(base as *const c_void), Some(POOL_SIZE as usize), None, None, None) }.is_null() {
            // SAFETY: releases the range reserved above, which nothing else holds.
            let _ = unsafe { VirtualFree(base as *mut c_void, 0, MEM_RELEASE) };
            return 0;
        }
        let (protect, flags) = (a.memory_type.protect(), a.xmem_flags());
        let (Some(flags), Some(split)) = (XFlags::parse(flags), ConsoleProtect::parse(protect)) else { return base as usize };
        let pages = a.pages();
        gpu_visible::set(base..base + extent(base), split.gpu);
        let pooled = Reservation {
            len: extent(base),
            flags,
            pages,
            protect,
            remappable: false,
            class: split.class,
            committed: None,
            _span: span_of(base, extent(base), owner(a.memory_type)),
        };
        reservations().insert(base, pooled);
        base as usize
    });
    (heap != 0).then_some(HANDLE(heap as *mut c_void))
}

/// The length of the host allocation that starts at `base`.
fn extent(base: u64) -> u64 {
    let mut at = base;
    loop {
        let mut m = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: queries this process's own address space into `m`.
        let found = unsafe { VirtualQuery(Some(at as *const c_void), &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) } != 0;
        if !found || m.AllocationBase as u64 != base || m.State.0 == MEM_FREE {
            return at - base;
        }
        at = m.BaseAddress as u64 + m.RegionSize as u64;
    }
}

fn owner(memory_type: MemoryType) -> Owner {
    if memory_type.graphics() { Owner::TitleGraphics } else { Owner::TitleHeap }
}

/// A block from `heap` aligned to `align`; past 16 bytes the heap's own pointer is kept just
/// before the block.
fn heap_alloc(heap: HANDLE, size: u64, align: u64, owner: Owner) -> *mut c_void {
    let extra = if align > 16 { align } else { 0 };
    // SAFETY: a fresh block from a heap of this process.
    let raw = unsafe { HeapAlloc(heap, HEAP_FLAGS(0), (size + extra) as usize) };
    if raw.is_null() {
        return fail(ERROR_NOT_ENOUGH_MEMORY, std::ptr::null_mut());
    }
    // SAFETY: `raw` is a live block of this heap.
    charge_block(heap, owner, unsafe { HeapSize(heap, HEAP_FLAGS(0), raw) } as i64);
    if extra == 0 {
        return raw;
    }
    let block = round_up(raw as u64 + 8, align);
    // SAFETY: `block` is at least 8 bytes into the block and `size` bytes fit after it.
    unsafe { ((block - 8) as *mut u64).write_unaligned(raw as u64) };
    block as *mut c_void
}

/// Charges a block's bytes; a block of the process heap is also the Core's in that heap, which the
/// books leave out of `host.heaps`.
fn charge_block(heap: HANDLE, owner: Owner, bytes: i64) {
    LEDGER.add(owner, Domain::Ram, bytes);
    // SAFETY: a plain query.
    if unsafe { GetProcessHeap() }.is_ok_and(|process| process == heap) {
        xsemu_telemetry::alloc::add_heap_bytes(bytes);
    }
}

fn heap_free(heap: HANDLE, block: *mut c_void, align: u64, owner: Owner) {
    // SAFETY: `block` came from `heap_alloc` with the same alignment, so the heap's own pointer
    // is the block itself or just before it.
    unsafe {
        let raw = if align > 16 { ((block as u64 - 8) as *const u64).read_unaligned() as *mut c_void } else { block };
        charge_block(heap, owner, -(HeapSize(heap, HEAP_FLAGS(0), raw) as i64));
        let _ = HeapFree(heap, HEAP_FLAGS(0), Some(raw));
    }
}

/// `XMemAllocDefault`: the title's Win32 heap for small CPU blocks, a heap per memory type for
/// the rest of the small blocks, and `XMemVirtualAlloc` for large, physical, 32-bit, 2 MiB-page
/// or widely aligned ones.
extern "system" fn xmem_alloc_default(size: usize, attributes: u64) -> *mut c_void {
    let Some(a) = Attributes::parse(attributes).filter(|_| size != 0) else { return std::ptr::null_mut() };
    let size = size as u64;
    match a.route(size) {
        Route::Heap => {
            // SAFETY: the process heap, the title's Win32 heap.
            let Ok(heap) = (unsafe { GetProcessHeap() }) else { return std::ptr::null_mut() };
            heap_alloc(heap, size, 16, Owner::TitleHeap)
        }
        Route::Pooled => {
            // A full pool hands the block its own reservation.
            let pooled = pool(&a).map(|heap| heap_alloc(heap, size, a.alignment_bytes(), owner(a.memory_type)));
            pooled.filter(|block| !block.is_null()).unwrap_or_else(|| direct(&a, size))
        }
        Route::Direct => direct(&a, size),
    }
}

/// A block of its own: an xmem reservation with the block's type, page size and limits.
fn direct(a: &Attributes, size: u64) -> *mut c_void {
    let pages = a.pages();
    let align = if a.alignment > 16 { 0x20_0000 } else { 0 };
    let kind = MEM_RESERVE.0 | MEM_COMMIT.0 | pages.allocation_type();
    let below = a.address_32bit.then_some(0xffff_ffff);
    virtual_alloc(0, round_up(size, pages.bytes()), kind, a.xmem_flags(), a.memory_type.protect(), align, below) as *mut c_void
}

extern "system" fn xmem_free_default(address: *mut c_void, attributes: u64) {
    if address.is_null() {
        return;
    }
    let direct = reservations().get(&(address as u64)).is_some();
    if direct {
        virtual_free(address, 0, MEM_RELEASE.0);
        return;
    }
    let Some(a) = Attributes::parse(attributes) else { return };
    let heap = match a.route(0) {
        // SAFETY: the process heap, the title's Win32 heap.
        Route::Heap => unsafe { GetProcessHeap() }.ok(),
        Route::Pooled => pool(&a),
        Route::Direct => None,
    };
    if let Some(heap) = heap {
        let (align, owner) = if a.route(0) == Route::Heap { (16, Owner::TitleHeap) } else { (a.alignment_bytes(), owner(a.memory_type)) };
        heap_free(heap, address, align, owner);
    }
}

/// `XMEM_WORKING_SET_STATISTICS`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct WorkingSet {
    game_limit: u64,
    game_used: u64,
    tools_limit: u64,
    tools_used: u64,
    stack_used: u32,
    game_physical_pages: u32,
    gpu_optimal_limit: u64,
    gpu_optimal_used: u64,
    tools_gpu_optimal_limit: u64,
    tools_gpu_optimal_used: u64,
    kernel_pool_used: u32,
    kernel_pool_limit: u32,
    direct_storage_used: u32,
    frame_preserve_buffer: u32,
    game_used_peak: u64,
    gpu_page_table: u32,
    cpu_page_table: u32,
    reserved: [u64; 2],
}

const _: () = assert!(size_of::<WorkingSet>() == 120);

/// `XMemGetWorkingSetStatistics`: the title's memory against the console profile's budget,
/// from the Core's ledger: what the title committed through xmem, its images and its TLS. Memory
/// it takes from the host's heap functions directly isn't counted yet.
extern "system" fn xmem_get_working_set_statistics(_flags: u32, out: *mut WorkingSet) -> i32 {
    if out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let used = title_used();
    let peak = PEAK.fetch_max(used, Ordering::Relaxed).max(used);
    let given = GIVEN.load(Ordering::Relaxed);
    let graphics = LEDGER.bytes(Owner::TitleGraphics, Domain::Ram).max(0) as u64;
    let stats = WorkingSet {
        game_limit: title_memory().saturating_sub(given),
        game_used: used,
        gpu_optimal_limit: gpu_optimal().min(title_memory().saturating_sub(given)),
        gpu_optimal_used: graphics,
        game_used_peak: peak,
        ..WorkingSet::default()
    };
    // SAFETY: the title's out-parameter.
    unsafe { out.write(stats) };
    1
}

/// Retail consoles have no tools memory.
extern "system" fn xmem_is_tools_mem_available() -> i32 {
    0
}

/// `XMemTransferMemory`: the title can give the system memory, in 2 MiB steps; there is no tools
/// memory to move.
extern "system" fn xmem_transfer_memory(kind: u32, size: usize) -> i32 {
    if size == 0 {
        return 1;
    }
    if kind != 0 {
        return fail(if kind <= 2 { ERROR_NOT_ENOUGH_MEMORY } else { ERROR_INVALID_PARAMETER }, 0);
    }
    let size = round_up(size as u64, 2 * MIB);
    let used = title_used();
    let mut given = GIVEN.load(Ordering::Acquire);
    loop {
        if used + given + size > title_memory() {
            return fail(ERROR_NOT_ENOUGH_MEMORY, 0);
        }
        match GIVEN.compare_exchange_weak(given, given + size, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return 1,
            Err(now) => given = now,
        }
    }
}

/// The mappable reservation holding [at, at + len), with its page size and console protection.
fn mappable(at: u64, len: u64) -> Option<(PageSize, u32)> {
    let all = reservations();
    let base = holding(&all, at)?;
    let r = &all[&base];
    (r.flags.mappable && at + len <= base + r.len).then_some((r.pages, r.protect))
}

/// `xsemu_memory::pages::remap`, for the GPU's page pools: every destination in a remappable
/// reservation of 64 KiB pages, whose pages get the reservation's protection.
pub fn remap(batch: &[Remap]) -> Result<(), RemapError> {
    let _scope = owner_scope(Owner::TitleHeap);
    let mut protect = Vec::with_capacity(batch.len());
    let mut gpu = Vec::with_capacity(batch.len());
    for r in batch {
        if !r.at.is_multiple_of(PAGE) {
            return Err(RemapError::Misaligned { at: r.at });
        }
        let end = r.pages.checked_mul(PAGE).and_then(|len| r.at.checked_add(len));
        let all = reservations();
        let held = holding(&all, r.at).map(|base| (base, &all[&base])).filter(|(_, v)| v.remappable && v.pages == PageSize::K64);
        let Some((base, reservation)) = held else { return Err(RemapError::NotMappable { at: r.at }) };
        let limit = base + reservation.len;
        if end.is_none_or(|end| end > limit) {
            return Err(RemapError::NotMappable { at: limit });
        }
        protect.push(mapping(reservation.protect).0);
        gpu.push(reservation.flags.graphics || ConsoleProtect::parse(reservation.protect).is_some_and(|p| p.gpu));
    }
    physical::remap(batch, &protect)?;
    for (r, gpu) in batch.iter().zip(gpu) {
        gpu_visible::set(r.at..r.at + r.pages * PAGE, gpu);
    }
    Ok(())
}

/// The host protection and cache attribute a mapping in a reservation of console protection
/// `protect` gets.
fn mapping(protect: u32) -> (u32, u32) {
    let host = ConsoleProtect::parse(protect).map_or(PAGE_NOACCESS.0, |p| p.host);
    (host, protect & (PAGE_NOCACHE | PAGE_WRITECOMBINE))
}

const PAGE_NOCACHE: u32 = 0x200;
const PAGE_WRITECOMBINE: u32 = 0x400;
const BANDWIDTH: u64 = 0x380;

/// The console's page numbers are 4 KiB frame numbers, so a 64 KiB page's is a multiple of 16:
/// titles keep them shifted down by 4 and shift them back. `physical.rs` numbers 64 KiB pages.
const FRAMES: u64 = PAGE / 0x1000;

fn frame(page: u64) -> u64 {
    page * FRAMES
}

/// The 64 KiB page a title's page number names, or None for one that isn't a page's first frame.
fn page_of(frame: u64) -> Option<u64> {
    frame.is_multiple_of(FRAMES).then_some(frame / FRAMES)
}

/// `XMemAllocatePhysicalPages`: page numbers for 64 KiB each, as many as fit the title's budget.
/// The page-size field is read whole: none or `MEM_64K_PAGES` asks for plain 64 KiB pages,
/// `MEM_2MB_PAGES` for whole 2 MiB clusters of them.
extern "system" fn xmem_allocate_physical_pages(flags: u64, count: *mut usize, pages: *mut u64) -> i32 {
    let (size, rest) = PageSize::split(flags as u32);
    if count.is_null() || pages.is_null() || flags >> 32 != 0 || u64::from(rest) & !BANDWIDTH != 0 {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the title's in-out count.
    let asked = unsafe { count.read() } as u64;
    let budget = title_memory().saturating_sub(GIVEN.load(Ordering::Relaxed) + title_used());
    match physical::allocate(asked, size == PageSize::M2, budget) {
        Ok(given) => {
            // SAFETY: the title's array has room for the `asked` it passed, and `given` is no more.
            unsafe {
                for (i, &page) in given.iter().enumerate() {
                    pages.add(i).write(frame(page));
                }
                count.write(given.len());
            }
            1
        }
        Err(code) => fail(code, 0),
    }
}

/// `XMemFreePhysicalPages`: TRUE when every page was freed.
extern "system" fn xmem_free_physical_pages(count: usize, pages: *const u64) -> i32 {
    if pages.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the title's array of `count` page numbers.
    let frames = unsafe { std::slice::from_raw_parts(pages, count) };
    let Some(pages) = frames.iter().map(|&f| page_of(f)).collect::<Option<Vec<u64>>>() else { return fail(ERROR_INVALID_PARAMETER, 0) };
    if physical::free(&pages) == count { 1 } else { fail(ERROR_INVALID_PARAMETER, 0) }
}

/// `XMemMapPhysicalPages`: maps `count` entries of `pages` from `address` on: a page each in a
/// 64 KiB-page reservation, a 2 MiB cluster each (by its first page) in a 2 MiB-page one. With no
/// pages, unmaps the range; a zero entry unmaps its page.
extern "system" fn xmem_map_physical_pages(address: *mut c_void, count: usize, pages: *const u64) -> *mut c_void {
    let at = address as u64;
    let Some((size, protect)) = mappable(at, 1) else { return fail(ERROR_INVALID_PARAMETER, std::ptr::null_mut()) };
    let span = if size == PageSize::M2 { CLUSTER } else { 1 };
    let step = span * PAGE;
    if !at.is_multiple_of(step) || mappable(at, count as u64 * step).is_none() {
        return fail(ERROR_INVALID_PARAMETER, std::ptr::null_mut());
    }
    let (host, cache) = mapping(protect);
    note(at, at + count as u64 * step, protect);
    for i in 0..count {
        // SAFETY: the title's array of `count` page numbers, when it passed one; a zero entry
        // unmaps its page, as no array unmaps them all.
        let frame = (!pages.is_null()).then(|| unsafe { pages.add(i).read() }).filter(|&f| f != 0);
        let page = match frame.map(page_of) {
            Some(None) => return fail(ERROR_INVALID_PARAMETER, std::ptr::null_mut()),
            page => page.flatten(),
        };
        if let Err(code) = physical::map(at + i as u64 * step, page, span, host, cache) {
            return fail(code, std::ptr::null_mut());
        }
    }
    address
}

/// `XMemMapPhysicalPagesScatter`: each page at its own address, in 64 KiB-page reservations; a
/// zero page, or no pages at all, unmaps.
extern "system" fn xmem_map_physical_pages_scatter(addresses: *const u64, count: usize, pages: *const u64) -> i32 {
    if addresses.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    for i in 0..count {
        // SAFETY: the title's parallel arrays of `count` entries.
        let (at, frame) = unsafe { (addresses.add(i).read(), if pages.is_null() { 0 } else { pages.add(i).read() }) };
        let Some(page) = page_of(frame) else { return fail(ERROR_INVALID_PARAMETER, 0) };
        let Some((PageSize::K64, protect)) = mappable(at, PAGE).filter(|_| at.is_multiple_of(PAGE)) else {
            return fail(ERROR_INVALID_PARAMETER, 0);
        };
        let (host, cache) = mapping(protect);
        note(at, at + PAGE, protect);
        if let Err(code) = physical::map(at, (page != 0).then_some(page), 1, host, cache) {
            return fail(code, 0);
        }
    }
    1
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::GetLastError;

    use super::*;
    use crate::xalloc::{MEM_2MB_PAGES, MEM_64K_PAGES, XMEM_GRAPHICS, XMEM_GRAPHICS_32BIT_ADDRESS};

    const RW: u32 = 0x04;
    const GPU_RW: u32 = 0x2000;
    const COHERENT: u32 = 0x2_0000;

    /// The tests that count `title.graphics` bytes, or page remaps, run one at a time.
    use crate::physical::tests::SERIAL;

    fn graphics_ram() -> i64 {
        LEDGER.bytes(Owner::TitleGraphics, Domain::Ram)
    }

    fn query(at: u64) -> BasicInformation {
        let mut info = BasicInformation::default();
        assert_eq!(xmem_virtual_query(-1, at as *const c_void, &mut info), 1);
        info
    }

    #[test]
    fn xmem_virtual_alloc_reserves_commits_and_reports_console_memory() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tag = 0x41_4243u64 << 40;
        let kind = MEM_RESERVE.0 | MEM_COMMIT.0 | MEM_64K_PAGES;
        let before = graphics_ram();
        let at = xmem_virtual_alloc(std::ptr::null_mut(), 0x3_0000, kind, XMEM_GRAPHICS | tag, RW | GPU_RW | COHERENT) as u64;
        assert_ne!(at, 0);
        assert_eq!(at % 0x1_0000, 0);
        // SAFETY: committed read-write above.
        unsafe { (at as *mut u64).write(7) };
        assert!(graphics_ram() - before >= 0x3_0000, "charged to title.graphics");
        let info = query(at);
        assert_eq!((info.xmem_flags, info.tag_code), (XMEM_GRAPHICS | tag, 0x41_4243));
        assert_eq!(info.protect, RW | GPU_RW | COHERENT, "the console protection");
        assert_eq!(info.state, MEM_COMMIT.0 | MEM_64K_PAGES, "with the page size");
        assert_eq!(class(at + 0x100), Some(Class::Coherent));
        assert_eq!(virtual_free(at as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert!(graphics_ram() - before < 0x3_0000, "and uncharged once freed");
        assert_eq!(class(at), None);

        let big = xmem_virtual_alloc(std::ptr::null_mut(), 0x1000, MEM_RESERVE.0 | MEM_2MB_PAGES, XMEM_GRAPHICS, RW | GPU_RW) as u64;
        assert_ne!(big, 0);
        assert_eq!(big % 0x20_0000, 0, "2 MiB pages are 2 MiB aligned");
        let part = xmem_virtual_alloc((big + 0x1234) as *mut c_void, 0x10, MEM_COMMIT.0 | MEM_2MB_PAGES, XMEM_GRAPHICS, RW | GPU_RW);
        assert_eq!(part as u64, big, "a commit inside a reservation, from the start of its page");
        assert_eq!(query(big).state & MEM_COMMIT.0, MEM_COMMIT.0);
        assert_eq!(virtual_free(big as *mut c_void, 0, MEM_RELEASE.0), 1);

        let low = xmem_virtual_alloc(std::ptr::null_mut(), 0x1_0000, MEM_RESERVE.0 | MEM_COMMIT.0, XMEM_GRAPHICS_32BIT_ADDRESS, RW | GPU_RW)
            as u64;
        assert!(low != 0 && low + 0x1_0000 <= 1 << 32, "below 4 GB: {low:#x}");
        assert_eq!(virtual_free(low as *mut c_void, 0, MEM_RELEASE.0), 1);
    }

    /// A release is counted, so caches of which allocation holds an address know to ask again; a
    /// decommit isn't one.
    #[test]
    fn a_release_is_counted_and_a_decommit_is_not() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let at = title_virtual_alloc(std::ptr::null_mut(), 0x2_0000, MEM_RESERVE.0 | MEM_COMMIT.0, RW);
        assert!(!at.is_null());
        let before = xsemu_memory::releases();
        assert_eq!(virtual_free(at, 0x1_0000, MEM_DECOMMIT.0), 1);
        assert_eq!(xsemu_memory::releases(), before, "a decommit");
        assert_eq!(virtual_free(at, 0, MEM_RELEASE.0), 1);
        assert!(xsemu_memory::releases() > before, "a release");
    }

    #[test]
    fn the_titles_virtual_alloc_is_title_memory() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        const WRITECOMBINE: u32 = 0x400;
        // The reservation's own charge: title.heap as a whole also moves with every test thread that starts or ends
        // with title TLS once a title has started, which no lock holds still.
        let committed = |at: u64| reservations().get(&at).and_then(|r| r.committed.as_ref().map(|c| (c.owner(), c.bytes())));
        let at = title_virtual_alloc(std::ptr::null_mut(), 0x4_0000, MEM_RESERVE.0, RW) as u64;
        assert_ne!(at, 0);
        assert_eq!(title_virtual_alloc((at + 0x1_0000) as *mut c_void, 0x2_0000, MEM_COMMIT.0, RW) as u64, at + 0x1_0000);
        assert_eq!(committed(at), Some((Owner::TitleHeap, 0x2_0000)), "its commits are charged to title.heap");
        assert_eq!(class(at), Some(Class::Cached));
        assert_eq!(title_virtual_alloc((at + 0x1_0000) as *mut c_void, 0x1_0000, 0x8_0000, RW) as u64, at + 0x1_0000, "a reset");
        assert_eq!(virtual_free(at as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(committed(at), None, "and uncharged once freed");

        let before = graphics_ram();
        let wc = title_virtual_alloc(std::ptr::null_mut(), 0x1_0000, MEM_RESERVE.0 | MEM_COMMIT.0, RW | WRITECOMBINE | GPU_RW) as u64;
        assert_ne!(wc, 0);
        assert!(graphics_ram() - before >= 0x1_0000, "memory the GPU reads is title.graphics");
        assert_eq!(class(wc), Some(Class::WriteCombined));
        assert_eq!(query(wc).protect, RW | WRITECOMBINE | GPU_RW);
        assert_eq!(virtual_free(wc as *mut c_void, 0, MEM_RELEASE.0), 1);
    }

    /// Memory the CPU can't access but the GPU reads is readable to the Core, and the title still
    /// sees the protection it asked for.
    #[test]
    fn gpu_read_memory_with_no_cpu_access_reads_back_as_the_title_asked() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let at = xmem_virtual_alloc(std::ptr::null_mut(), 0x1_0000, MEM_RESERVE.0 | MEM_COMMIT.0, XMEM_GRAPHICS, 0x01 | GPU_RW) as u64;
        assert_ne!(at, 0);
        assert_eq!(query(at).protect, 0x01 | GPU_RW);
        // SAFETY: the Core can read it.
        assert_eq!(unsafe { std::ptr::read_volatile(at as *const u8) }, 0);
        let mut was = 0;
        assert_eq!(virtual_protect(at as *const c_void, 0x1000, RW, &mut was), 1);
        assert_eq!(was, 0x01, "the old protection is the title's");
        assert_eq!(query(at).protect, RW | GPU_RW, "and so is the new one");
        assert_eq!(virtual_protect(at as *const c_void, 0x1000, 0x02, &mut was), 1);
        assert_eq!(was, RW);
        assert_eq!(virtual_protect(at as *const c_void, 0x1000, 0x01, &mut was), 1);
        assert_eq!(was, 0x02);
        assert_eq!(query(at).protect, 0x01 | GPU_RW, "no access again, as the title sees it");
        assert_eq!(virtual_protect(at as *const c_void, 0x1000, 0x101, &mut was), 1);
        assert_eq!(query(at).protect, 0x101 | GPU_RW, "with the guard it asked for");
        assert_eq!(virtual_protect(at as *const c_void, 0x1000, 0x01, &mut was), 1);
        assert_eq!(was, 0x101);
        // SAFETY: still readable to the Core.
        assert_eq!(unsafe { std::ptr::read_volatile(at as *const u8) }, 0);
        assert_eq!(virtual_free(at as *mut c_void, 0, MEM_RELEASE.0), 1);
    }

    /// The title's plain allocations record their writes, which write tracking reads where a GPU
    /// heap opened in place pins the pages against being made read-only.
    #[test]
    fn the_titles_allocations_record_their_writes() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let at = title_virtual_alloc(std::ptr::null_mut(), 0x2_0000, MEM_RESERVE.0 | MEM_COMMIT.0, RW | GPU_RW) as u64;
        assert_ne!(at, 0);
        let written = || {
            let mut pages = [std::ptr::null_mut::<c_void>(); 32];
            let (mut count, mut granularity) = (pages.len(), 0);
            // SAFETY: `pages` holds `count` entries; the range is the allocation.
            let failed = unsafe {
                windows::Win32::System::Memory::GetWriteWatch(
                    1,
                    at as *const c_void,
                    0x2_0000,
                    Some(pages.as_mut_ptr()),
                    Some(&mut count),
                    Some(&mut granularity),
                )
            };
            (failed == 0).then(|| pages[..count].iter().map(|&p| p as u64).collect::<Vec<_>>())
        };
        assert_eq!(written(), Some(Vec::new()), "nothing written yet");
        // SAFETY: a committed, writable page of the allocation.
        unsafe { ((at + 0x1_3008) as *mut u8).write_volatile(1) };
        assert_eq!(written(), Some(vec![at + 0x1_3000]));
        assert_eq!(virtual_free(at as *mut c_void, 0, MEM_RELEASE.0), 1);
    }

    #[test]
    fn reservations_cover_what_was_asked_where_and_how_it_was_asked() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let both = MEM_RESERVE.0 | MEM_COMMIT.0;
        // A fixed base past a 64 KiB boundary: the reservation starts at the boundary and still
        // reaches the end of what was asked.
        let free = xmem_virtual_alloc(std::ptr::null_mut(), 0x2_0000, MEM_RESERVE.0, XMEM_CPU, RW) as u64;
        assert_eq!(virtual_free(free as *mut c_void, 0, MEM_RELEASE.0), 1);
        let at = xmem_virtual_alloc((free + 0xf000) as *mut c_void, 0x2000, both, XMEM_CPU, RW) as u64;
        assert_eq!(at, free);
        // SAFETY: committed read-write above, up to free + 0x11000.
        unsafe { ((free + 0x1_0ff8) as *mut u64).write(1) };
        assert_eq!(virtual_free(at as *mut c_void, 0, MEM_RELEASE.0), 1);

        let aligned =
            xmem_virtual_alloc(std::ptr::null_mut(), 0x1_0000, MEM_RESERVE.0 | MEM_64K_PAGES, XMEM_GRAPHICS | 0x40, RW | GPU_RW) as u64;
        assert!(aligned != 0 && aligned.is_multiple_of(0x20_0000), "XMEM_2MB_ALIGN: {aligned:#x}");
        assert_eq!(virtual_free(aligned as *mut c_void, 0, MEM_RELEASE.0), 1);

        let before = graphics_ram();
        let commit_only =
            xmem_virtual_alloc(std::ptr::null_mut(), 0x1_0000, MEM_COMMIT.0 | MEM_64K_PAGES, XMEM_GRAPHICS, RW | GPU_RW) as u64;
        assert_ne!(commit_only, 0, "a commit with no base reserves too");
        assert_eq!(query(commit_only).xmem_flags, XMEM_GRAPHICS);
        assert!(graphics_ram() - before >= 0x1_0000, "and is charged");
        assert_eq!(virtual_free(commit_only as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(graphics_ram(), before);

        let none = xmem_virtual_alloc(std::ptr::null_mut(), 0x2_0000, MEM_RESERVE.0 | MEM_64K_PAGES, XMEM_GRAPHICS, 0x01 | GPU_RW) as u64;
        assert_ne!(
            xmem_virtual_alloc(none as *mut c_void, 0x1_0000, MEM_COMMIT.0 | MEM_64K_PAGES, XMEM_GRAPHICS, RW | GPU_RW),
            std::ptr::null_mut()
        );
        assert_eq!(query(none).protect, RW | GPU_RW, "the protection it was committed with");
        assert_eq!(query(none).allocation_protect, 0x01 | GPU_RW, "the one it was reserved with");
        assert_eq!(virtual_free(none as *mut c_void, 0, MEM_RELEASE.0), 1);
    }

    #[test]
    fn small_blocks_report_what_large_ones_of_their_type_do() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let write_combined = 1 << 29;
        let small = xmem_alloc_default(40, write_combined) as u64;
        assert_ne!(small, 0);
        assert_eq!(query(small).xmem_flags, XMEM_GRAPHICS);
        assert_eq!(class(small), Some(Class::WriteCombined));
        xmem_free_default(small as *mut c_void, write_combined);

        let (k64, k4) = (1u64 << 14, 5u64 << 24);
        let (big_pages, small_pages) = (xmem_alloc_default(40, k64) as u64, xmem_alloc_default(40, k4) as u64);
        assert_eq!(query(big_pages).state & MEM_64K_PAGES, MEM_64K_PAGES, "a 64 KiB-page pool");
        assert_eq!(query(small_pages).state & MEM_64K_PAGES, 0, "and a 4 KiB-page one");
        xmem_free_default(big_pages as *mut c_void, k64);
        xmem_free_default(small_pages as *mut c_void, k4);

        let below_4g = 1u64 << 33;
        let cpu = xmem_alloc_default(64, below_4g) as u64;
        assert!(cpu != 0 && cpu < 1 << 32, "a CPU block asked below 4 GB: {cpu:#x}");
        xmem_free_default(cpu as *mut c_void, below_4g);
    }

    #[test]
    fn title_memory_is_in_the_consoles_address_space() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let graphics = 3u64 << 29;
        let pooled: Vec<u64> = (0..2048).map(|_| xmem_alloc_default(4000, graphics) as u64).collect();
        for &block in &pooled {
            assert!(block != 0 && block + 4000 <= ADDRESS_END, "a pooled block at {block:#x}");
            // SAFETY: a live block of 4000 bytes.
            unsafe { (block as *mut u8).write_bytes(1, 4000) };
        }
        let direct = xmem_alloc_default(1 << 20, graphics) as u64;
        let reserved = xmem_virtual_alloc(std::ptr::null_mut(), 0x1_0000, MEM_RESERVE.0 | MEM_64K_PAGES, XMEM_GRAPHICS, RW | GPU_RW) as u64;
        let cpu = title_virtual_alloc(std::ptr::null_mut(), 0x1000, MEM_RESERVE.0 | MEM_COMMIT.0, RW) as u64;
        for (what, at, len) in
            [("a large block", direct, 1 << 20), ("a graphics reservation", reserved, 0x1_0000), ("a CPU allocation", cpu, 0x1000)]
        {
            assert!(at != 0 && at + len <= ADDRESS_END, "{what} at {at:#x}");
        }
        for block in pooled {
            xmem_free_default(block as *mut c_void, graphics);
        }
        xmem_free_default(direct as *mut c_void, graphics);
        for at in [reserved, cpu] {
            virtual_free(at as *mut c_void, 0, MEM_RELEASE.0);
        }
    }

    #[test]
    fn xmem_refuses_what_a_retail_console_has_not() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let alloc = |flags, protect| xmem_virtual_alloc(std::ptr::null_mut(), 0x1_0000, MEM_RESERVE.0 | MEM_64K_PAGES, flags, protect);
        assert!(alloc(XMEM_GRAPHICS | 0x10, RW | GPU_RW).is_null(), "no tools memory");
        let commit =
            xmem_virtual_alloc(std::ptr::null_mut(), 0x1_0000, MEM_RESERVE.0 | MEM_COMMIT.0 | MEM_64K_PAGES, XMEM_GRAPHICS | 0x20, RW);
        assert!(commit.is_null(), "a mappable reservation is never committed");
        assert!(alloc(XMEM_GRAPHICS | 0x8, RW | GPU_RW).is_null(), "an undefined flag");
        assert!(alloc(XMEM_GRAPHICS, RW | 0x80_0000).is_null(), "an undefined protection");
        assert_eq!(unsafe { GetLastError() }.0, ERROR_INVALID_PARAMETER);
        let unreserved = xmem_virtual_alloc(0x7_0000_0000 as *mut c_void, 0x1000, MEM_COMMIT.0, XMEM_CPU, RW);
        assert!(unreserved.is_null(), "a commit outside any reservation");
        assert_eq!(xmem_is_tools_mem_available(), 0);
        assert_eq!(xmem_transfer_memory(1, 0x1000), 0);
        assert_eq!(xmem_transfer_memory(0, 0), 1);
    }

    #[test]
    fn the_default_allocator_places_blocks_by_their_attributes() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let attributes = |memory_type: u64, alignment: u64| alignment << 24 | memory_type << 29;
        let before = graphics_ram();
        let small = xmem_alloc_default(40, attributes(0, 0));
        assert!(!small.is_null() && (small as u64).is_multiple_of(16));
        let aligned = xmem_alloc_default(100, attributes(1, 12));
        assert!(!aligned.is_null() && (aligned as u64).is_multiple_of(4096), "4 KiB alignment in the write-combined pool");
        assert!(graphics_ram() > before);
        let large = xmem_alloc_default(1 << 20, attributes(3, 0));
        assert!(!large.is_null());
        assert_eq!(query(large as u64).xmem_flags, XMEM_GRAPHICS, "large blocks are xmem reservations");
        // SAFETY: each block is live and as large as asked.
        unsafe {
            (small as *mut u8).write_bytes(1, 40);
            (aligned as *mut u8).write_bytes(2, 100);
            (large as *mut u8).add((1 << 20) - 1).write(3);
        }
        xmem_free_default(small, attributes(0, 0));
        xmem_free_default(aligned, attributes(1, 12));
        xmem_free_default(large, attributes(3, 0));
        assert_eq!(graphics_ram(), before, "every graphics byte uncharged");
        assert!(xmem_alloc_default(0, 0).is_null());
        assert!(xmem_alloc_default(16, attributes(0xd, 0)).is_null(), "no memory type 13");
    }

    #[test]
    fn xmem_alloc_goes_through_the_title_hooks() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        static CALLS: AtomicU64 = AtomicU64::new(0);
        unsafe extern "system" fn alloc(size: usize, attributes: u64) -> *mut c_void {
            CALLS.fetch_add(1, Ordering::Relaxed);
            xmem_alloc_default(size, attributes)
        }
        unsafe extern "system" fn free(address: *mut c_void, attributes: u64) {
            CALLS.fetch_add(1, Ordering::Relaxed);
            xmem_free_default(address, attributes)
        }
        xmem_set_allocation_hooks(Some(alloc), Some(free));
        let block = xmem_alloc(32, 0);
        xmem_free(block, 0);
        xmem_set_allocation_hooks(None, None);
        xmem_free(xmem_alloc(32, 0), 0);
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);
    }

    fn mappable(size: usize, pages: u32, protect: u32) -> u64 {
        let at = xmem_virtual_alloc(std::ptr::null_mut(), size, MEM_RESERVE.0 | pages, XMEM_GRAPHICS | 0x20, protect) as u64;
        assert_ne!(at, 0, "a mappable reservation");
        at
    }

    /// Pages allocated together are one section, numbered as its offsets, whole clusters of it;
    /// an allocation no section has room for gets a section of its own.
    #[test]
    fn pages_allocated_together_are_one_section() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 40usize;
        let mut pages = [0u64; 40];
        assert_eq!(xmem_allocate_physical_pages(0, &mut count, pages.as_mut_ptr()), 1);
        assert_eq!(count, 40);
        assert!(pages.windows(2).all(|w| w[1] == w[0] + FRAMES), "consecutive");
        let mut more = [0u64; 100];
        let mut count = 100usize;
        assert_eq!(xmem_allocate_physical_pages(0, &mut count, more.as_mut_ptr()), 1);
        assert!(more.windows(2).all(|w| w[1] == w[0] + FRAMES), "consecutive");
        assert!(more[0] >= pages[0] + 2 * CLUSTER * FRAMES || more[99] < pages[0], "another section: the first has 24 pages free");

        let a = mappable(0x28_0000, MEM_64K_PAGES, RW | GPU_RW);
        assert_eq!(xmem_map_physical_pages(a as *mut c_void, 40, pages.as_ptr()) as u64, a);
        // SAFETY: mapped read-write, 40 pages.
        unsafe { ((a + 0x27_fff8) as *mut u64).write(7) };
        let alias = [a + 0x1_0000];
        assert_eq!(xmem_map_physical_pages_scatter(alias.as_ptr(), 1, &pages[39]), 1);
        // SAFETY: the last page, mapped a second time.
        assert_eq!(unsafe { ((a + 0x1_fff8) as *const u64).read() }, 7, "one copy");
        assert_eq!(virtual_free(a as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(xmem_free_physical_pages(40, pages.as_ptr()), 1);
        assert_eq!(xmem_free_physical_pages(100, more.as_ptr()), 1);
    }

    /// Page numbers are 4 KiB frame numbers: a title that keeps them shifted down by 4 gets each
    /// page back, so pages mapped at 16 addresses are 16 pages, not one. Any other number is refused.
    #[test]
    fn page_numbers_are_frame_numbers() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let (mut count, mut pages) = (16usize, [0u64; 16]);
        assert_eq!(xmem_allocate_physical_pages(0, &mut count, pages.as_mut_ptr()), 1);
        assert!(pages.iter().all(|p| p % FRAMES == 0 && *p != 0), "{pages:x?}");
        let kept: Vec<u64> = pages.iter().map(|p| (p >> 4) << 4).collect();
        assert_eq!(kept, pages, "shifted down by 4 and back");

        let a = mappable(0x10_0000, MEM_64K_PAGES, RW | GPU_RW);
        let addresses: Vec<u64> = (0..16).map(|i| a + i * PAGE).collect();
        assert_eq!(xmem_map_physical_pages_scatter(addresses.as_ptr(), 16, kept.as_ptr()), 1);
        for (i, at) in addresses.iter().enumerate() {
            // SAFETY: mapped read-write, one page each.
            unsafe { (*at as *mut u64).write(i as u64 + 1) };
        }
        // SAFETY: as above.
        assert!(addresses.iter().enumerate().all(|(i, at)| unsafe { (*at as *const u64).read() } == i as u64 + 1), "16 pages, not one");

        let off = [pages[0] + 1];
        assert_eq!(xmem_map_physical_pages_scatter(&a, 1, off.as_ptr()), 0, "not a page's first frame");
        assert!(xmem_map_physical_pages(a as *mut c_void, 1, off.as_ptr()).is_null());
        assert_eq!(xmem_free_physical_pages(1, off.as_ptr()), 0);
        assert_eq!(virtual_free(a as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(xmem_free_physical_pages(16, pages.as_ptr()), 1);
    }

    /// The page-size field read whole: plain 64 KiB pages with no size or `MEM_64K_PAGES`, whole
    /// 2 MiB clusters with `MEM_2MB_PAGES`, and `MEM_PHYSICAL` alone or unknown bits refused.
    #[test]
    fn physical_pages_take_either_page_size() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        for flags in [0, u64::from(MEM_64K_PAGES), u64::from(MEM_64K_PAGES) | 0x100] {
            let (mut count, mut pages) = (3usize, [0u64; 3]);
            assert_eq!(xmem_allocate_physical_pages(flags, &mut count, pages.as_mut_ptr()), 1, "{flags:#x}");
            assert_eq!(count, 3);
            assert_eq!(xmem_free_physical_pages(3, pages.as_ptr()), 1);
        }
        let cluster = CLUSTER as usize;
        let (mut count, mut pages) = (cluster, vec![0u64; cluster]);
        assert_eq!(xmem_allocate_physical_pages(u64::from(MEM_2MB_PAGES), &mut count, pages.as_mut_ptr()), 1);
        assert_eq!((count, pages[0] % (CLUSTER * FRAMES)), (cluster, 0), "one whole cluster");
        assert_eq!(xmem_free_physical_pages(count, pages.as_ptr()), 1);
        let mut count = 3usize;
        assert_eq!(xmem_allocate_physical_pages(u64::from(MEM_2MB_PAGES), &mut count, pages.as_mut_ptr()), 0, "not whole clusters");
        for flags in [0x40_0000, 0x8000_0000, 1 << 32] {
            let mut count = 1usize;
            assert_eq!(xmem_allocate_physical_pages(flags, &mut count, pages.as_mut_ptr()), 0, "{flags:#x}");
        }
    }

    /// Mapped pages are views of their section for the GPU: in order, one backing; out of order,
    /// runs with their offsets; unmapped, gone. A section stays open while a view of it is mapped.
    #[test]
    fn mapped_pages_are_registered_as_views_of_their_section() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        use xsemu_memory::sections;
        let mut count = 8usize;
        let mut pages = [0u64; 8];
        assert_eq!(xmem_allocate_physical_pages(0, &mut count, pages.as_mut_ptr()), 1);
        let a = mappable(0x8_0000, MEM_64K_PAGES, RW | GPU_RW);
        assert_eq!(xmem_map_physical_pages(a as *mut c_void, 4, pages.as_ptr()) as u64, a);
        let (section, offset) = sections::backing(a, 0x4_0000).expect("in order");
        assert_eq!(section.size % (CLUSTER * PAGE), 0);
        let swapped = [pages[6], pages[7], pages[4], pages[5]];
        assert_eq!(xmem_map_physical_pages((a + 0x4_0000) as *mut c_void, 4, swapped.as_ptr()) as u64, a + 0x4_0000);
        assert_eq!(sections::backing(a, 0x8_0000), None, "out of order");
        let runs = sections::views(a, 0x8_0000).expect("every byte a view");
        let at = |address: u64| runs.iter().find(|v| v.address <= address && address < v.address + v.len).expect("covered");
        let offset_of = |address: u64| at(address).offset + (address - at(address).address);
        assert_eq!(offset_of(a + 0x4_0000), offset + 0x6_0000);
        assert_eq!(offset_of(a + 0x6_0000), offset + 0x4_0000);
        assert!(runs.iter().all(|v| v.section.id == section.id && v.section.handle == section.handle));

        assert_eq!(xmem_free_physical_pages(8, pages.as_ptr()), 1);
        // SAFETY: still mapped read-write, freed or not.
        unsafe { (a as *mut u64).write(1) };
        assert_eq!(sections::backing(a, 0x4_0000), Some((section, offset)), "its section stays while mapped");
        assert_eq!(virtual_free(a as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(sections::views(a, 0x8_0000), None, "unmapped");
    }

    /// Title memory is section views, which the OS's write watch can't see: armed, its writes
    /// are seen, and a page mapped over an armed one counts as written.
    #[test]
    fn writes_to_mapped_physical_pages_are_seen_once_armed() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        use xsemu_memory::watch;
        let mut count = 2usize;
        let mut pages = [0u64; 2];
        assert_eq!(xmem_allocate_physical_pages(0, &mut count, pages.as_mut_ptr()), 1);
        let a = mappable(0x2_0000, MEM_64K_PAGES, RW | GPU_RW);
        assert_eq!(xmem_map_physical_pages(a as *mut c_void, 2, pages.as_ptr()) as u64, a);
        watch::arm(a, 0x2_0000);
        // SAFETY: mapped read-write for the title; armed, the first write faults once and runs again.
        unsafe { ((a + 0x1_2345) as *mut u8).write_volatile(5) };
        let unit: Vec<u64> = (a + 0x1_0000..a + 0x2_0000).step_by(0x1000).collect();
        assert_eq!(watch::take_written(a, 0x2_0000), unit, "the 64 KiB unit written, opened at once");
        let swapped = [pages[1]];
        assert_eq!(xmem_map_physical_pages(a as *mut c_void, 1, swapped.as_ptr()) as u64, a);
        let written = watch::take_written(a, 0x2_0000);
        assert_eq!(written.len(), 16, "every host page of the 64 KiB page mapped over it: {written:x?}");
        // SAFETY: the page mapped just now, aliasing the second.
        assert_eq!(unsafe { ((a + 0x2345) as *const u8).read_volatile() }, 5, "the same page as the write");
        watch::disarm(a, 0x2_0000);
        assert_eq!(virtual_free(a as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(xmem_free_physical_pages(2, pages.as_ptr()), 1);
    }

    /// The title changing a watched page's protection itself keeps it watched, and the title is
    /// told its own protections, not the arming's.
    #[test]
    fn the_titles_virtual_protect_keeps_its_pages_armed() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        use xsemu_memory::watch;
        let mut count = 1usize;
        let mut page = [0u64; 1];
        assert_eq!(xmem_allocate_physical_pages(0, &mut count, page.as_mut_ptr()), 1);
        let a = mappable(0x1_0000, MEM_64K_PAGES, RW | GPU_RW);
        assert_eq!(xmem_map_physical_pages(a as *mut c_void, 1, page.as_ptr()) as u64, a);
        watch::arm(a, 0x1_0000);
        let mut info = BasicInformation::default();
        assert_eq!(xmem_virtual_query(-1, a as *const c_void, &mut info), 1);
        assert_eq!(info.protect & 0xff, 0x04, "read-write to the title, armed or not");
        let mut old = 0u32;
        assert_eq!(virtual_protect(a as *const c_void, 0x1000, 0x02, &mut old), 1);
        assert_eq!(old, 0x04);
        assert_eq!(virtual_protect(a as *const c_void, 0x1000, 0x04, &mut old), 1);
        assert_eq!(old, 0x02, "what the title set");
        assert_eq!(watch::title_protection(a), Some(0x04), "armed again");
        // SAFETY: read-write for the title; armed, the write faults once and runs again.
        unsafe { (a as *mut u8).write_volatile(9) };
        assert_eq!(watch::take_written(a, 0x1000), [a]);
        assert_eq!(virtual_protect(a as *const c_void, 0x1000, 0x04, std::ptr::null_mut()), 0, "as the host: no old protection, no change");
        watch::disarm(a, 0x1_0000);
        assert_eq!(virtual_free(a as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(xmem_free_physical_pages(1, page.as_ptr()), 1);
    }

    /// A page's cache attribute is its mapped views' own: once the last view with one attribute
    /// is unmapped, the page maps with another.
    #[test]
    fn a_pages_cache_attribute_leaves_with_its_last_view() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 1usize;
        let mut page = [0u64; 1];
        assert_eq!(xmem_allocate_physical_pages(0, &mut count, page.as_mut_ptr()), 1);
        let cached = mappable(0x2_0000, MEM_64K_PAGES, RW | GPU_RW);
        let wc = mappable(0x2_0000, MEM_64K_PAGES, RW | 0x400 | GPU_RW);
        assert_eq!(xmem_map_physical_pages(cached as *mut c_void, 1, &page[0]) as u64, cached);
        let again = [cached + 0x1_0000];
        assert_eq!(xmem_map_physical_pages_scatter(again.as_ptr(), 1, &page[0]), 1, "a second view, the same attribute");
        assert_eq!(xmem_map_physical_pages(cached as *mut c_void, 1, &page[0]) as u64, cached, "mapped again where it is");
        assert!(xmem_map_physical_pages(wc as *mut c_void, 1, &page[0]).is_null(), "while cached views are left");
        assert_eq!(xmem_map_physical_pages_scatter(again.as_ptr(), 1, &0), 1);
        assert!(xmem_map_physical_pages(wc as *mut c_void, 1, &page[0]).is_null(), "while one cached view is left");
        assert_eq!(xmem_map_physical_pages_scatter([cached].as_ptr(), 1, &0), 1);
        assert_eq!(xmem_map_physical_pages(wc as *mut c_void, 1, &page[0]) as u64, wc, "write-combined, with no cached view left");
        assert!(xmem_map_physical_pages(cached as *mut c_void, 1, &page[0]).is_null(), "and now cached is the second attribute");
        assert_eq!(virtual_free(cached as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(virtual_free(wc as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(xmem_free_physical_pages(1, page.as_ptr()), 1);
    }

    #[test]
    fn physical_pages_map_once_or_many_times_as_one_copy() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 3usize;
        let mut pages = [0u64; 3];
        assert_eq!(xmem_allocate_physical_pages(0, &mut count, pages.as_mut_ptr()), 1);
        assert_eq!(count, 3);
        assert!(pages[0] != 0 && pages[0] != pages[1] && pages[1] != pages[2]);

        let a = mappable(0x10_0000, MEM_64K_PAGES, RW | GPU_RW);
        assert_eq!(xmem_map_physical_pages(a as *mut c_void, 2, pages.as_ptr()) as u64, a);
        // SAFETY: both pages are mapped read-write at `a`.
        unsafe { ((a + 0x1_0000) as *mut u64).write(0x5eed) };
        let alias = [a + 0x4_0000];
        assert_eq!(xmem_map_physical_pages_scatter(alias.as_ptr(), 1, &pages[1]), 1);
        // SAFETY: the same page, mapped a second time.
        assert_eq!(unsafe { ((a + 0x4_0000) as *const u64).read() }, 0x5eed, "one copy, two addresses");
        assert_eq!(xmem_map_physical_pages_scatter(alias.as_ptr(), 1, &0), 1, "a zero page unmaps");
        assert_eq!(query(a + 0x4_0000).state & MEM_COMMIT.0, 0);

        let wc = mappable(0x10_0000, MEM_64K_PAGES, RW | 0x400 | GPU_RW);
        assert!(xmem_map_physical_pages(wc as *mut c_void, 1, &pages[0]).is_null(), "a second cache attribute for one page");
        assert!(xmem_map_physical_pages((a + 0x1000) as *mut c_void, 1, &pages[2]).is_null(), "not on a page boundary");

        let next = mappable(0x10_0000, MEM_64K_PAGES, RW | GPU_RW);
        assert_eq!(xmem_map_physical_pages(next as *mut c_void, 1, &pages[2]) as u64, next);
        assert_eq!(virtual_free((a + 0xf_0000) as *mut c_void, 0x2_0000, MEM_DECOMMIT.0), 0, "a decommit past its reservation");
        assert_eq!(virtual_free(a as *mut c_void, usize::MAX - a as usize - 1, MEM_DECOMMIT.0), 0, "an end past the address space");
        assert_eq!(virtual_free((a + 0x1000) as *mut c_void, 0x1000, MEM_DECOMMIT.0), 1, "inside a page: the whole page");
        assert_eq!(query(a).state & MEM_COMMIT.0, 0);
        assert_eq!(query(a + 0x1_0000).state & MEM_COMMIT.0, MEM_COMMIT.0, "the next page stays");
        assert_eq!(query(next).state & MEM_COMMIT.0, MEM_COMMIT.0, "and so does the other reservation's");
        assert_eq!(virtual_free(next as *mut c_void, 0, MEM_RELEASE.0), 1);
        let code = mappable(0x10_0000, MEM_64K_PAGES, 0x40 | 0x1_0000);
        assert_eq!(xmem_map_physical_pages(code as *mut c_void, 1, &pages[2]) as u64, code, "executable pages map");
        assert_eq!(virtual_free(code as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(xmem_map_physical_pages(a as *mut c_void, 2, std::ptr::null()) as u64, a, "no pages unmaps");
        assert_eq!(query(a).state & MEM_COMMIT.0, 0);
        assert_eq!(xmem_free_physical_pages(3, pages.as_ptr()), 1);
        assert_eq!(xmem_free_physical_pages(1, pages.as_ptr()), 0, "already free");
        assert_eq!(virtual_free(a as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(virtual_free(wc as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(query(a).state, MEM_FREE);
    }

    #[test]
    fn a_zero_page_number_unmaps_its_page() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 2usize;
        let mut pages = [0u64; 2];
        assert_eq!(xmem_allocate_physical_pages(0, &mut count, pages.as_mut_ptr()), 1);
        let a = mappable(0x10_0000, MEM_64K_PAGES, RW | GPU_RW);
        assert_eq!(xmem_map_physical_pages(a as *mut c_void, 2, pages.as_ptr()) as u64, a);
        let some = [pages[0], 0];
        assert_eq!(xmem_map_physical_pages(a as *mut c_void, 2, some.as_ptr()) as u64, a, "a zero entry isn't a page");
        assert_eq!(query(a).state & MEM_COMMIT.0, MEM_COMMIT.0, "the page named stays mapped");
        assert_eq!(query(a + 0x1_0000).state & MEM_COMMIT.0, 0, "the zero entry's is unmapped");
        assert_eq!(xmem_map_physical_pages((a + 0x1_0000) as *mut c_void, 1, &0) as u64, a + 0x1_0000, "and unmapping it again is fine");
        assert_eq!(xmem_free_physical_pages(2, pages.as_ptr()), 1);
        assert_eq!(virtual_free(a as *mut c_void, 0, MEM_RELEASE.0), 1);
    }

    #[test]
    fn a_2mib_cluster_maps_whole_or_page_by_page() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 32usize;
        let mut pages = [0u64; 32];
        let mut odd = 33usize;
        assert_eq!(xmem_allocate_physical_pages(0x2000_0000, &mut odd, pages.as_mut_ptr()), 0, "clusters come in 32s");
        assert_eq!(xmem_allocate_physical_pages(0x2000_0000, &mut count, pages.as_mut_ptr()), 1);
        assert!(pages.windows(2).all(|w| w[1] == w[0] + FRAMES), "one contiguous cluster");
        let big = mappable(0x40_0000, MEM_2MB_PAGES, RW | GPU_RW);
        assert_eq!(big % 0x20_0000, 0);
        assert_eq!(xmem_map_physical_pages(big as *mut c_void, 1, pages.as_ptr()) as u64, big, "one entry maps 2 MiB");
        // SAFETY: the cluster is mapped read-write at `big`.
        unsafe { ((big + 5 * PAGE) as *mut u32).write(55) };
        let small = mappable(0x10_0000, MEM_64K_PAGES, RW | GPU_RW);
        assert_eq!(xmem_map_physical_pages(small as *mut c_void, 1, &pages[5]) as u64, small);
        // SAFETY: page 5 of the cluster, mapped on its own.
        assert_eq!(unsafe { (small as *const u32).read() }, 55);
        assert_eq!(virtual_free((big + PAGE) as *mut c_void, PAGE as usize, MEM_DECOMMIT.0), 1, "64 KiB of a 2 MiB page");
        assert_eq!(query(big).state & MEM_COMMIT.0, 0, "takes the whole page");
        assert_eq!(virtual_free(big as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(virtual_free(small as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(xmem_free_physical_pages(32, pages.as_ptr()), 1);
    }

    fn read(at: u64) -> u64 {
        // SAFETY: a page the test mapped readable.
        unsafe { (at as *const u64).read_volatile() }
    }

    /// What the GPU may reach follows the title's protections: a commit with GPU access, a remap into a graphics
    /// reservation, a CPU-only protection change keeping the GPU's access, and a release taking it away.
    #[test]
    fn the_gpu_reaches_the_memory_the_title_gave_it_access_to() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        use xsemu_memory::pages::Source;
        gpu_visible::enforce();
        let both = MEM_RESERVE.0 | MEM_COMMIT.0;
        let cpu = xmem_virtual_alloc(std::ptr::null_mut(), 0x1_0000, both, XMEM_CPU, RW) as u64;
        let gpu = xmem_virtual_alloc(std::ptr::null_mut(), 0x1_0000, both, XMEM_GRAPHICS, RW | GPU_RW) as u64;
        assert!(cpu != 0 && gpu != 0);
        assert!(!gpu_visible::all(cpu..cpu + 0x1_0000), "CPU memory");
        assert!(gpu_visible::all(gpu..gpu + 0x1_0000), "graphics memory");
        let mut was = 0;
        assert_eq!(virtual_protect(gpu as *const c_void, 0x1000, 0x02, &mut was), 1);
        assert!(gpu_visible::all(gpu..gpu + 0x1_0000), "a CPU-only protection keeps the GPU's access");

        let mut count = 32usize;
        let mut cluster = [0u64; 32];
        assert_eq!(xmem_allocate_physical_pages(0x2000_0000, &mut count, cluster.as_mut_ptr()), 1);
        let pool = mappable(0x20_0000, MEM_2MB_PAGES, RW | GPU_RW);
        assert_eq!(xmem_map_physical_pages(pool as *mut c_void, 1, cluster.as_ptr()) as u64, pool);
        let dest = mappable(0x4_0000, MEM_64K_PAGES, RW | GPU_RW);
        assert!(!gpu_visible::all(dest..dest + PAGE), "reserved, nothing there yet");
        assert_eq!(remap(&[Remap { at: dest, pages: 2, from: Source::Run(pool) }]), Ok(()));
        assert!(gpu_visible::all(dest..dest + 2 * PAGE), "pages remapped into graphics memory");
        assert!(!gpu_visible::all(dest + 2 * PAGE..dest + 3 * PAGE), "and only those");

        assert_eq!(virtual_free(gpu as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert!(gpu_visible::within(gpu..gpu + 0x1_0000).is_empty(), "released");
        assert_eq!(virtual_free(cpu as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(virtual_free(dest as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(virtual_free(pool as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(xmem_free_physical_pages(32, cluster.as_ptr()), 1);
    }

    /// A page pool's pages, mapped again elsewhere in a batch: in order, one page many times, a
    /// page an earlier remap of the batch put there, and none; each the same copy as its source,
    /// with its section and offset for the GPU.
    #[test]
    fn page_pools_remap_as_aliases_of_one_copy() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        use xsemu_memory::pages::{self, Source};
        use xsemu_memory::sections;
        let mut count = 32usize;
        let mut cluster = [0u64; 32];
        assert_eq!(xmem_allocate_physical_pages(0x2000_0000, &mut count, cluster.as_mut_ptr()), 1);
        let pool = mappable(0x20_0000, MEM_2MB_PAGES, RW | GPU_RW);
        assert_eq!(xmem_map_physical_pages(pool as *mut c_void, 1, cluster.as_ptr()) as u64, pool);
        for i in 0..4 {
            // SAFETY: the cluster is mapped read-write at `pool`.
            unsafe { ((pool + i * PAGE) as *mut u64).write(100 + i) };
        }
        let dest = mappable(0x8_0000, MEM_64K_PAGES, RW | GPU_RW);
        pages::install(remap);
        let before = pages::STATS.mapped.load(Ordering::Relaxed);
        let batch = [
            Remap { at: dest, pages: 2, from: Source::Run(pool + PAGE) },
            Remap { at: dest + 2 * PAGE, pages: 3, from: Source::Repeat(pool) },
            Remap { at: dest + 5 * PAGE, pages: 1, from: Source::Run(dest) },
        ];
        assert_eq!(pages::remap(&batch), Ok(()));
        let seen: Vec<u64> = (0..6).map(|i| read(dest + i * PAGE)).collect();
        assert_eq!(seen, [101, 102, 100, 100, 100, 101]);
        assert_eq!(pages::STATS.mapped.load(Ordering::Relaxed) - before, 6);
        // SAFETY: the alias is mapped read-write.
        unsafe { ((dest + 3 * PAGE + 8) as *mut u64).write(7) };
        assert_eq!(read(pool + 8), 7, "one copy");
        let (section, offset) = sections::backing(pool, 0x20_0000).expect("the cluster");
        let views = sections::views(dest, 6 * PAGE).expect("every page a view");
        assert!(views.iter().all(|v| v.section.id == section.id));
        assert_eq!(views[0].offset, offset + PAGE);

        assert_eq!(remap(&[Remap { at: dest + PAGE, pages: 2, from: Source::Run(dest) }]), Ok(()));
        assert_eq!([read(dest + PAGE), read(dest + 2 * PAGE)], [101, 102], "a run onto itself takes its pages as they were");
        assert_eq!(remap(&[Remap { at: dest + PAGE, pages: 4, from: Source::Nothing }]), Ok(()));
        assert_eq!(sections::views(dest + PAGE, 4 * PAGE), None, "unmapped");
        assert_eq!(query(dest + PAGE).state & MEM_COMMIT.0, 0);
        assert_eq!(read(dest + 5 * PAGE), 101, "the rest stays");
        assert_eq!(virtual_free(dest as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(virtual_free(pool as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(xmem_free_physical_pages(32, cluster.as_ptr()), 1);
    }

    /// A watched page's aliases are watched too: a write through either address is seen at the
    /// one armed.
    #[test]
    fn a_write_through_an_alias_is_seen_where_it_is_watched() {
        use xsemu_memory::pages::Source;
        use xsemu_memory::watch;
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 1usize;
        let mut page = [0u64; 1];
        assert_eq!(xmem_allocate_physical_pages(0, &mut count, page.as_mut_ptr()), 1);
        let pool = mappable(0x1_0000, MEM_64K_PAGES, RW | GPU_RW);
        assert_eq!(xmem_map_physical_pages(pool as *mut c_void, 1, page.as_ptr()) as u64, pool);
        let dest = mappable(0x1_0000, MEM_64K_PAGES, RW | GPU_RW);
        watch::arm(dest, 0x1_0000);
        assert_eq!(remap(&[Remap { at: dest, pages: 1, from: Source::Run(pool) }]), Ok(()));
        assert_eq!(watch::take_written(dest, 0x1_0000).len(), 16, "new contents");
        // SAFETY: the pool page is mapped read-write; armed through its alias, the write faults once.
        unsafe { ((pool + 0x3008) as *mut u64).write_volatile(3) };
        let unit = |at: u64| (at..at + 0x1_0000).step_by(0x1000).collect::<Vec<u64>>();
        assert_eq!(watch::take_written(dest, 0x1_0000), unit(dest), "the unit opened through the alias, seen at the watched one");
        assert_eq!(read(dest + 0x3008), 3);
        watch::disarm(dest, 0x1_0000);
        watch::arm(pool, 0x1_0000);
        // SAFETY: the alias is mapped read-write.
        unsafe { ((dest + 0x5000) as *mut u64).write_volatile(5) };
        assert_eq!(watch::take_written(pool, 0x1_0000), unit(pool), "and the other way");
        watch::disarm(pool, 0x1_0000);
        assert_eq!(virtual_free(dest as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(virtual_free(pool as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(xmem_free_physical_pages(1, page.as_ptr()), 1);
    }

    /// A graphics reservation of 64 KiB pages with nothing committed takes the page pools'
    /// remaps; commits into it are pages of their own beside them, sections the GPU can open, and
    /// a decommitted piece takes remaps again.
    #[test]
    fn a_reserved_graphics_range_takes_remaps_and_commits() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        use xsemu_memory::pages::Source;
        use xsemu_memory::sections;
        let mut count = 1usize;
        let mut page = [0u64; 1];
        assert_eq!(xmem_allocate_physical_pages(0, &mut count, page.as_mut_ptr()), 1);
        let pool = mappable(0x1_0000, MEM_64K_PAGES, RW | GPU_RW);
        assert_eq!(xmem_map_physical_pages(pool as *mut c_void, 1, page.as_ptr()) as u64, pool);
        // SAFETY: the pool page is mapped read-write.
        unsafe { (pool as *mut u64).write(42) };
        let reserve =
            |protect: u32| xmem_virtual_alloc(std::ptr::null_mut(), 0x8_0000, MEM_RESERVE.0 | MEM_64K_PAGES, XMEM_GRAPHICS, protect) as u64;
        let gpu_only = reserve(0x01 | 0x800);
        assert_eq!(remap(&[Remap { at: gpu_only, pages: 1, from: Source::Run(pool) }]), Ok(()), "GPU-only memory takes remaps too");
        assert!(sections::views(gpu_only, PAGE).is_some());
        assert_eq!(virtual_free(gpu_only as *mut c_void, 0, MEM_RELEASE.0), 1);
        let dest = reserve(RW | GPU_RW);
        assert_ne!(dest, 0, "reserved");

        assert_eq!(remap(&[Remap { at: dest + PAGE, pages: 2, from: Source::Repeat(pool) }]), Ok(()));
        assert_eq!([read(dest + PAGE), read(dest + 2 * PAGE)], [42, 42]);
        let commit = |at: u64, len: usize| {
            xmem_virtual_alloc(at as *mut c_void, len, MEM_COMMIT.0 | MEM_64K_PAGES, XMEM_GRAPHICS, RW | GPU_RW) as u64
        };
        let before = graphics_ram();
        assert_eq!(commit(dest + 4 * PAGE, 0x2_0000), dest + 4 * PAGE);
        assert!(graphics_ram() - before >= 0x2_0000, "charged to title.graphics");
        assert_eq!(read(dest + 5 * PAGE + 8), 0, "zeroed");
        // SAFETY: committed read-write above.
        unsafe { ((dest + 5 * PAGE + 8) as *mut u64).write(9) };
        assert_eq!(commit(dest + 4 * PAGE, 0x1_0000), dest + 4 * PAGE, "committed again in place");
        assert_eq!(read(dest + 5 * PAGE + 8), 9, "keeping its contents");
        assert_eq!(commit(dest, 0x2_0000), 0, "not over a remapped page");
        assert_eq!(sections::views(dest + 4 * PAGE, 2 * PAGE).map(|v| v.len()), Some(2), "sections for the GPU");
        let mut was = 0;
        assert_eq!(virtual_protect((dest + 4 * PAGE) as *const c_void, 0x2_0000, 0x02, &mut was), 1, "across both pieces");
        assert_eq!(was, RW);
        assert_eq!(query(dest + 5 * PAGE).protect & 0xff, 0x02);
        assert_eq!(virtual_protect((dest + 3 * PAGE) as *const c_void, 0x2_0000, RW, &mut was), 0, "not with a piece uncommitted");
        assert_eq!(query(dest + 4 * PAGE).protect & 0xff, 0x02, "which changes nothing");
        assert_eq!(virtual_protect((dest + 4 * PAGE) as *const c_void, 0x2_0000, RW, &mut was), 1, "and raised again");
        assert_eq!(was, 0x02);
        assert_eq!(query(dest + 4 * PAGE).allocation_base, dest);
        let small = xmem_virtual_alloc((dest + 6 * PAGE + 0x1000) as *mut c_void, 0x1000, MEM_COMMIT.0, XMEM_GRAPHICS, RW | GPU_RW);
        assert_eq!(small as u64, dest + 6 * PAGE, "a whole page of the reservation's");

        assert_eq!(virtual_free((dest + 4 * PAGE) as *mut c_void, 0x3_0000, MEM_DECOMMIT.0), 1);
        assert_eq!(sections::views(dest + 4 * PAGE, 3 * PAGE), None, "decommitted");
        assert_eq!(remap(&[Remap { at: dest + 5 * PAGE, pages: 1, from: Source::Run(pool) }]), Ok(()), "a placeholder again");
        assert_eq!(read(dest + 5 * PAGE), 42);
        assert_eq!(commit(dest + 4 * PAGE, 0x1_0000), dest + 4 * PAGE);
        assert_eq!(read(dest + 4 * PAGE + 8), 0, "zeroed again");
        assert_eq!(remap(&[Remap { at: dest + 4 * PAGE, pages: 1, from: Source::Run(pool) }]), Ok(()), "over a commit");
        assert_eq!(read(dest + 4 * PAGE), 42);
        assert_eq!(virtual_free((dest + PAGE) as *mut c_void, PAGE as usize, MEM_DECOMMIT.0), 1);
        assert_eq!(query(dest + PAGE).state & MEM_COMMIT.0, 0, "unmapped");
        assert_eq!(read(dest + 2 * PAGE), 42, "the rest stays");

        assert_eq!(virtual_free(dest as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(graphics_ram(), before, "its section closed with its last page");
        assert_eq!(virtual_free(pool as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(xmem_free_physical_pages(1, page.as_ptr()), 1);
    }

    /// DirectStorage writes a destination in physical pages through the Core's view of their section: the
    /// bytes land in the title's pages, in the order given, each page at the same address of the Core's every time, and
    /// write tracking counts the write at the title's watched address of them, mapped with no CPU
    /// access as titles map them. Finding the pages commits them.
    #[test]
    fn physical_pages_written_through_a_core_view_are_written_at_the_titles_addresses() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 2usize;
        let mut pages = [0u64; 2];
        assert_eq!(xmem_allocate_physical_pages(0, &mut count, pages.as_mut_ptr()), 1);
        let at = mappable(0x2_0000, MEM_64K_PAGES, 0x01 | GPU_RW);
        assert_eq!(xmem_map_physical_pages(at as *mut c_void, 2, pages.as_ptr()) as u64, at);
        watch::arm(at + PAGE, 0x1000);
        let _ = watch::take_written(at, 2 * PAGE);
        use xsemu_memory::core_view::CoreView;
        let one = CoreView::map(&pages[..1], 0x10, PAGE - 0x10).unwrap();
        let [(start, len)] = *one.pieces() else { panic!("one run: {:?}", one.pieces()) };
        assert_eq!(len, PAGE - 0x10);
        {
            let view = CoreView::map(&[pages[1], pages[0]], 0, 2 * PAGE).unwrap();
            let [(second, _), (first, _)] = *view.pieces() else { panic!("two runs: {:?}", view.pieces()) };
            assert_eq!((first + 0x10, second), (start, first + PAGE), "the same addresses every time, by arithmetic");
            let held = watch::writing(second, 0x1000);
            // SAFETY: the view's first page, the title's second, committed and writable.
            unsafe { (second as *mut u64).write(77) };
            drop(held);
        }
        assert_eq!(read(at + PAGE), 77, "the view's first page is the title's second");
        assert_eq!(watch::take_written(at + PAGE, 0x1000), [at + PAGE], "seen at the watched address");
        assert!(CoreView::map(&[pages[0] + 1], 0, 8).is_err(), "not a page's first frame");
        assert!(CoreView::map(&[pages[0]], 0, PAGE + 1).is_err(), "too few pages for the bytes");
        watch::disarm(at + PAGE, 0x1000);
        assert_eq!(virtual_free(at as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(xmem_free_physical_pages(2, pages.as_ptr()), 1);
    }

    /// A batch that can't be applied whole changes nothing, and names the first page that failed;
    /// one the host refuses partway gets the pages done before it back.
    #[test]
    fn a_batch_that_fails_changes_nothing() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        use xsemu_memory::pages::Source;
        let mut count = 2usize;
        let mut two = [0u64; 2];
        assert_eq!(xmem_allocate_physical_pages(0, &mut count, two.as_mut_ptr()), 1);
        let pool = mappable(0x2_0000, MEM_64K_PAGES, RW | GPU_RW);
        assert_eq!(xmem_map_physical_pages(pool as *mut c_void, 2, two.as_ptr()) as u64, pool);
        // SAFETY: both pages are mapped read-write at `pool`.
        unsafe { (pool as *mut u64).write(1) };
        // SAFETY: as above.
        unsafe { ((pool + PAGE) as *mut u64).write(2) };
        let dest = mappable(0x4_0000, MEM_64K_PAGES, RW | GPU_RW);
        let first = Remap { at: dest, pages: 1, from: Source::Run(pool + PAGE) };
        assert_eq!(remap(&[first]), Ok(()));
        let unmappable = xmem_virtual_alloc(std::ptr::null_mut(), 0x1_0000, MEM_RESERVE.0, XMEM_GRAPHICS, RW) as u64;
        let cases = [
            (Remap { at: dest + 1, pages: 1, from: Source::Nothing }, RemapError::Misaligned { at: dest + 1 }),
            (Remap { at: dest + 2 * PAGE, pages: 3, from: Source::Run(pool) }, RemapError::NotMappable { at: dest + 4 * PAGE }),
            (Remap { at: unmappable, pages: 1, from: Source::Nothing }, RemapError::NotMappable { at: unmappable }),
            (Remap { at: dest + PAGE, pages: 1, from: Source::Run(pool + 8) }, RemapError::Misaligned { at: pool + 8 }),
            (Remap { at: dest + PAGE, pages: 2, from: Source::Run(dest + 2 * PAGE) }, RemapError::SourceUnmapped { va: dest + 2 * PAGE }),
        ];
        for (bad, error) in cases {
            let batch = [Remap { at: dest, pages: 1, from: Source::Run(pool) }, bad];
            assert_eq!(remap(&batch), Err(error));
            assert_eq!(read(dest), 2, "the first remap of a failed batch isn't applied");
        }
        let mut old = 0u32;
        assert_eq!(virtual_protect(dest as *const c_void, 0x1000, 0x02, &mut old), 1);
        let host = mapping(RW | GPU_RW).0;
        let batch = [Remap { at: dest, pages: 1, from: Source::Run(pool) }, Remap { at: dest + PAGE, pages: 1, from: Source::Run(pool) }];
        let refused = physical::remap(&batch, &[host, 0xdead]);
        assert!(matches!(refused, Err(RemapError::Host { at, .. }) if at == dest + PAGE), "{refused:?}");
        assert_eq!(read(dest), 2, "put back");
        assert_eq!([query(dest).protect & 0xff, query(dest + 0x1000).protect & 0xff], [0x02, 0x04], "as the title left it");
        assert_eq!(query(dest + PAGE).state & MEM_COMMIT.0, 0, "left unmapped, as it was");
        assert_eq!(virtual_free(unmappable as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(virtual_free(dest as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(virtual_free(pool as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(xmem_free_physical_pages(2, two.as_ptr()), 1);
    }

    /// As a title sets up its descriptor memory: a placeholder of its own below 4 GiB, split, one
    /// piece made a mappable reservation and another committed memory, both in place.
    #[test]
    fn a_title_placeholder_splits_into_reservations_in_place() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let placeholder = (MEM_RESERVE | MEM_RESERVE_PLACEHOLDER).0;
        let whole = xmem_virtual_alloc(std::ptr::null_mut(), 0x40_0000, placeholder, XMEM_GRAPHICS_32BIT_ADDRESS, 0x01) as u64;
        assert_ne!(whole, 0);
        assert!(whole + 0x40_0000 <= 1 << 32, "below 4 GiB, as its flags ask");
        assert!(holding(&reservations(), whole).is_none(), "nothing to commit or charge yet");
        assert_eq!(
            xmem_virtual_alloc(whole as *mut c_void, 0x1000, MEM_COMMIT.0, XMEM_GRAPHICS, RW),
            std::ptr::null_mut(),
            "a placeholder doesn't commit"
        );
        let split = MEM_RELEASE.0 | MEM_PRESERVE_PLACEHOLDER.0;
        assert_eq!(virtual_free(whole as *mut c_void, 0x10_0000, split), 1);

        let replace = MEM_RESERVE.0 | MEM_REPLACE_PLACEHOLDER.0;
        let mapped =
            xmem_virtual_alloc(whole as *mut c_void, 0x10_0000, MEM_64K_PAGES | replace, XMEM_GRAPHICS_32BIT_ADDRESS | 0x20, RW | 0x1000)
                as u64;
        assert_eq!(mapped, whole, "the first piece, mappable, in place");
        assert_eq!(
            xmem_virtual_alloc(whole as *mut c_void, 0x10_0000, MEM_64K_PAGES | replace, XMEM_GRAPHICS | 0x20, RW),
            std::ptr::null_mut(),
            "replaced once"
        );
        let mut count = 1usize;
        let mut page = 0u64;
        assert_eq!(xmem_allocate_physical_pages(0, &mut count, &mut page), 1);
        assert_eq!(xmem_map_physical_pages(mapped as *mut c_void, 1, &page) as u64, mapped);
        // SAFETY: the page is mapped read-write there.
        unsafe { (mapped as *mut u64).write(0xdec0de) };

        let before = graphics_ram();
        let rest = xmem_virtual_alloc((whole + 0x10_0000) as *mut c_void, 0x30_0000, replace | MEM_COMMIT.0, XMEM_GRAPHICS, RW) as u64;
        assert_eq!(rest, whole + 0x10_0000, "the rest, committed, in place");
        // SAFETY: committed read-write.
        unsafe { ((rest + 0x2f_fff8) as *mut u64).write(1) };
        assert_eq!(graphics_ram() - before, 0x30_0000);
        assert_eq!(
            xmem_virtual_alloc(std::ptr::null_mut(), 0x10_0000, MEM_64K_PAGES | replace, XMEM_GRAPHICS | 0x20, RW),
            std::ptr::null_mut(),
            "a replace names its placeholder"
        );
        // SAFETY: a plain reservation of the host's, released below.
        let plain = unsafe { windows::Win32::System::Memory::VirtualAlloc(None, 0x10_0000, MEM_RESERVE, PAGE_NOACCESS) } as u64;
        assert_ne!(plain, 0);
        let refused = xmem_virtual_alloc(plain as *mut c_void, 0x10_0000, MEM_64K_PAGES | replace, XMEM_GRAPHICS | 0x20, RW);
        assert_eq!(refused, std::ptr::null_mut(), "a plain reservation is no placeholder");
        assert_eq!(virtual_free(plain as *mut c_void, 0, MEM_RELEASE.0), 1);

        assert_eq!(virtual_free(rest as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(graphics_ram(), before);
        assert_eq!(xmem_map_physical_pages(mapped as *mut c_void, 1, std::ptr::null()) as u64, mapped);
        assert_eq!(virtual_free(mapped as *mut c_void, 0, MEM_RELEASE.0), 1);
        assert_eq!(xmem_free_physical_pages(1, &page), 1);
        assert_eq!(query(whole).state, MEM_FREE);
    }

    #[test]
    fn the_working_set_is_the_series_s_budget() {
        let mut stats = WorkingSet::default();
        assert_eq!(xmem_get_working_set_statistics(0x2000_0001, &mut stats), 1);
        assert_eq!((stats.game_limit, stats.gpu_optimal_limit, stats.tools_limit), (7_998 * MIB, 7_904 * MIB, 0));
        assert!(stats.game_used_peak >= stats.game_used);
    }
}
