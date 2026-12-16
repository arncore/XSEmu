//! The host objects behind the binding contract: the one large shader-visible CBV/SRV/UAV heap
//! every translated pipeline indexes, the resource remap that names a host view pair for each slot
//! of the title's shader-visible heaps, the sampler remap, and the directory buffers with the raw
//! views of every buffer a shader can reach by address. The logic lives in [`super::bindless`]; this holds the D3D12 side.
//!
//! The directory and the remap are upload-heap buffers the CPU writes in place: an entry changes
//! only when the memory behind it appears or goes, never while work still reaching it is queued.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use xsemu_shader::binding::{Bindings, KnownRun, PLAIN_SAMPLERS, RESOURCE_STRIDE, SAMPLER_STRIDE, TABLES, UavFormats};
use xsemu_telemetry::alloc::owner_scope;
use xsemu_telemetry::ranges::{Span, span};
use xsemu_telemetry::{Charge, Domain, Owner, charge};

use super::bindless::{
    BLOCK_PAGES, Dependents, Directory, Entry, NONE, Ranges, SamplerPool, TOP_ENTRIES, Table, Tables, UNRESOLVED, readable_prefix,
};
use super::{mirror, translate};

mod dynamic;

/// Fixed places in the host heap.
pub const TOP: u32 = 0;
pub const DIRECTORY: u32 = 1;
pub const REMAP: u32 = 2;
pub const RESOURCE_REMAP: u32 = 3;
/// The pair every null or unmirrored console slot names: a null SRV here, a null UAV `uav_offset` above.
pub const NULL_PAIR: u32 = 4;
/// The dynamic table's raw write view ([`Bindings::dynamic`]).
pub const DYNAMIC: u32 = 5;
const FIRST_FREE: u32 = 6;
/// The host sampler (and its twin `PLAIN_SAMPLERS` above) that sampler remap entry 0 names, outside the pool: what an
/// S# looked up by its words that the dynamic table doesn't hold samples with.
const NULL_SAMPLER: u32 = PLAIN_SAMPLERS - 1;

/// The host heap's size: the most every resource binding tier allows.
pub const HEAP_DESCRIPTORS: u32 = 1_000_000;
/// 4 GiB regions the directory can cover at once (1 MiB of entries each).
pub const BLOCKS: usize = 16;
/// Console sampler slots the remap can mirror.
pub const REMAP_ENTRIES: u32 = 1 << 16;
/// Console CBV/SRV/UAV slots the resource remap can mirror, across every shader-visible heap.
pub const RESOURCE_REMAP_ENTRIES: u32 = 1 << 22;
/// The host's shader-visible sampler heap: the most D3D12 allows, half of it the samplers console slots and static
/// samplers name and half their twins without a depth comparison.
pub const SAMPLERS: u32 = 2 * PLAIN_SAMPLERS;
/// The most a raw view covers: the reach of a 32-bit byte offset.
const VIEW_BYTES: u64 = 1 << 32;
const PAGE: u64 = 1 << 16;

/// A descriptor table outside the shader-visible heaps, mirrored into a remap range of its own by
/// [`Bindless::loose_table`].
pub struct LooseTable {
    /// Its first remap index and its length in descriptors.
    pub base: u32,
    pub count: u32,
    pub sampler: bool,
    /// The descriptor bytes it was mirrored from.
    words: Vec<u32>,
    /// The descriptors asked for, before the readable cut.
    asked: u32,
    /// [`Bindless`]'s resource releases when it was mirrored.
    resources: u64,
    /// The host resources its views are of, held for as long as the lists that bound it: a resource of the Core's
    /// own (a retired raw-view texture) may otherwise go while they are on the GPU.
    _held: Vec<ID3D12Resource>,
}

/// An upload buffer mapped for its lifetime.
pub(super) struct Upload {
    pub(super) buffer: ID3D12Resource,
    pub(super) at: *mut u8,
    _span: Span,
}

impl Upload {
    pub(super) fn new(device: &ID3D12Device, bytes: u64) -> windows::core::Result<Upload> {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let desc = buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE);
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptions and out pointer.
        unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut r)? };
        let buffer = r.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY))?;
        let mut at = std::ptr::null_mut();
        // SAFETY: an upload buffer, mapped whole for its lifetime.
        unsafe { buffer.Map(0, None, Some(&mut at))? };
        Ok(Upload { buffer, _span: span(at as u64, bytes), at: at.cast() })
    }

    /// # Safety
    /// `index` is inside the buffer, counted in `T`s.
    unsafe fn write<T: Copy>(&self, index: usize, value: T) {
        // SAFETY: the caller's contract; the mapping lives as long as `self`.
        unsafe { self.at.cast::<T>().add(index).write_unaligned(value) }
    }
}

/// A remap's entries with entry 0 kept: null for the device's life, as the binding contract has it for descriptors
/// looked up by their words (`xsemu_shader::binding::dynamic`).
fn kept_null(entries: u32) -> Ranges {
    let mut r = Ranges::new(entries);
    r.alloc(1);
    r
}

fn buffer_desc(bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        Alignment: 0,
    }
}

struct State {
    /// The heap's lower half: raw view pairs for the directory, and the read view of each console
    /// slot's pair, whose write twin is `uav_offset` above it.
    ranges: Ranges,
    /// The resource remap's entries, a range per shader-visible console CBV/SRV/UAV heap.
    slot_ranges: Ranges,
    /// The host pair of each resource remap entry that has one; the rest name [`NULL_PAIR`].
    pairs: HashMap<u32, u32>,
    /// Each slot's kind of host views ([`super::activity::slot_kind`]), kept while `gpu.activity` counts.
    kinds: HashMap<u32, u8>,
    /// Slots that hold a view but found the pool full, by address: mirrored again at the next
    /// sync, and later in the same one once a pair is given back.
    starved: BTreeSet<u64>,
    /// Whether a pair was given back since the starved slots were last retried.
    freed: bool,
    /// The host samplers the console's sampler slots name.
    samplers_pool: SamplerPool,
    remap_ranges: Ranges,
    tables: Tables,
    samplers: Tables,
    directory: Directory,
    dependents: Dependents,
}

impl State {
    /// Gives `len` host descriptors at `start` back to the pool, so the slots it turned away are tried again.
    fn give_back(&mut self, start: u32, len: u32) {
        self.ranges.free(start, len);
        self.freed = true;
    }
}

/// A known run a recorded draw's or dispatch's `b1` holds ([`KnownRun`]): where its entry sits in upload memory, the
/// range it covers and what the entry holds now; for a guarded V#, where it is and the words its entry was found for,
/// which its `Bindings::known_words` entry holds (`Bindings::KNOWN_WORDS_DWORD` less `KNOWN_RUNS_DWORD` above `at`),
/// and the pipeline built for it.
pub struct KnownCheck {
    pub at: usize,
    pub base: u64,
    pub bytes: u64,
    pub run: KnownRun,
    pub guard: Option<(super::binder::Guarded, super::com::ComPtr<super::pipeline::PipelineState>)>,
}

/// The device's bindless heap and directory.
pub struct Bindless {
    device: ID3D12Device,
    pub heap: ID3D12DescriptorHeap,
    cpu_start: usize,
    stride: usize,
    /// Where a mirrored slot's write twin sits above its read view: half the heap.
    pub uav_offset: u32,
    pub sampler_heap: ID3D12DescriptorHeap,
    sampler_start: usize,
    sampler_stride: usize,
    /// The formats the host takes typed UAVs of and loads through them, for the binder and the shader translator.
    pub uav_formats: UavFormats,
    state: Mutex<State>,
    top: Upload,
    blocks: Upload,
    remap: Upload,
    resource_remap: Upload,
    /// The table shaders look descriptors up in by their words.
    dynamic: dynamic::Dynamic,
    _charges: [Charge; 4],
    /// Bumped whenever a resource is released: a loose table mirrored before may name a host resource that is gone.
    resources_released: AtomicU64,
    /// The one CPU-only descriptor UAV clears make their view in: a clear takes its view's CPU handle outside any
    /// shader-visible heap and reads it during the call, so the lock is held from the view's making to the call.
    clear: Mutex<ID3D12DescriptorHeap>,
}

/// The host side of a UAV clear: the view in the list's shader-visible heap (by both its handles), the resource and
/// its description.
pub struct ClearViews {
    pub gpu: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The pool entry whose write twin is the clear's GPU view, held until the GPU is done with the list.
    pub pair: u32,
    pub resource: ID3D12Resource,
    desc: D3D12_UNORDERED_ACCESS_VIEW_DESC,
    /// The chunk of title memory a raw view's clear goes through, kept open with \`pair\`.
    pub chunk: Option<std::sync::Arc<super::resource::Chunk>>,
}

// SAFETY: D3D12 objects are free-threaded; the mappings are written under the state lock.
unsafe impl Send for Bindless {}
// SAFETY: as above.
unsafe impl Sync for Bindless {}

/// Raw views over a buffer that pages point at through [`Bindless::map_pages`]; give them back
/// with [`Bindless::free_views`] once no page does.
pub struct Views(Vec<u32>);

/// Where a buffer view ends in its host buffer, in bytes; `None` for a texture or null view.
fn buffer_view_end(view: translate::View) -> Option<u64> {
    match view {
        translate::View::Raw { first_byte, bytes } => Some(first_byte + bytes),
        translate::View::Typed { format, first, count, .. } => {
            let element = crate::formats::dxgi::format(format).map_or(4, |f| u64::from(f.bytes));
            Some((first + u64::from(count)) * element)
        }
        _ => None,
    }
}

/// The views and pages a buffer took in the directory; give them back with [`Bindless::unmap`].
#[derive(Debug)]
pub struct Bound {
    address: u64,
    bytes: u64,
    views: Vec<u32>,
}

/// The host device's answer, format by format, to whether it takes typed UAVs and loads through them.
fn uav_formats(device: &ID3D12Device) -> UavFormats {
    UavFormats::new(|format| {
        let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(format as i32),
            ..Default::default()
        };
        // SAFETY: the feature's own structure and size.
        let asked = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_FORMAT_SUPPORT,
                (&mut support as *mut D3D12_FEATURE_DATA_FORMAT_SUPPORT).cast(),
                size_of::<D3D12_FEATURE_DATA_FORMAT_SUPPORT>() as u32,
            )
        };
        let asked = asked.is_ok();
        (
            asked && support.Support1.contains(D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW),
            asked && support.Support2.contains(D3D12_FORMAT_SUPPORT2_UAV_TYPED_LOAD),
        )
    })
}

impl Bindless {
    pub fn new(device: &ID3D12Device, descriptors: u32) -> windows::core::Result<Bindless> {
        let _scope = owner_scope(Owner::GpuObjects);
        let desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: descriptors,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        // SAFETY: a valid device and description.
        let heap: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&desc)? };
        // SAFETY: plain queries.
        let (cpu_start, stride) = unsafe {
            (
                heap.GetCPUDescriptorHandleForHeapStart().ptr,
                device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize,
            )
        };
        // SAFETY: a valid device and description.
        let clear: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })?
        };
        let sampler_heap: ID3D12DescriptorHeap = unsafe {
            // SAFETY: a valid device and description.
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                NumDescriptors: SAMPLERS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?
        };
        // SAFETY: plain queries.
        let (sampler_start, sampler_stride) = unsafe {
            (
                sampler_heap.GetCPUDescriptorHandleForHeapStart().ptr,
                device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER) as usize,
            )
        };
        let top_bytes = (TOP_ENTRIES * 4) as u64;
        let block_bytes = (BLOCKS * BLOCK_PAGES * size_of::<Entry>()) as u64;
        let remap_bytes = u64::from(REMAP_ENTRIES) * 4;
        let resource_remap_bytes = u64::from(RESOURCE_REMAP_ENTRIES) * 8;
        let (top, blocks, remap) = (Upload::new(device, top_bytes)?, Upload::new(device, block_bytes)?, Upload::new(device, remap_bytes)?);
        let resource_remap = Upload::new(device, resource_remap_bytes)?;
        let mut remap_ranges = kept_null(REMAP_ENTRIES);
        let mut slot_ranges = kept_null(RESOURCE_REMAP_ENTRIES);
        let kept = |r: Option<u32>| r.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY));
        let dynamic = dynamic::Dynamic::new(
            device,
            kept(slot_ranges.alloc(dynamic::RESOURCE_SLOTS))?,
            kept(remap_ranges.alloc(dynamic::SAMPLER_SLOTS))?,
        )?;
        // SAFETY: each index is inside its buffer.
        unsafe {
            for i in 0..TOP_ENTRIES {
                top.write(i, NONE);
            }
            for i in 0..BLOCKS * BLOCK_PAGES {
                blocks.write(i, Entry::UNMAPPED);
            }
            for i in 0..REMAP_ENTRIES as usize {
                remap.write(i, NONE);
            }
            for i in 0..RESOURCE_REMAP_ENTRIES as usize {
                resource_remap.write(i, [NULL_PAIR, NULL_PAIR + descriptors / 2]);
            }
        }
        let b = Bindless {
            device: device.clone(),
            heap,
            cpu_start,
            stride,
            uav_offset: descriptors / 2,
            sampler_heap,
            sampler_start,
            sampler_stride,
            uav_formats: uav_formats(device),
            state: Mutex::new(State {
                samplers_pool: SamplerPool::new(NULL_SAMPLER),
                ranges: {
                    let mut r = Ranges::new(descriptors / 2);
                    r.alloc(FIRST_FREE);
                    r
                },
                remap_ranges,
                slot_ranges,
                pairs: HashMap::new(),
                kinds: HashMap::new(),
                starved: BTreeSet::new(),
                freed: false,
                tables: Tables::default(),
                samplers: Tables::default(),
                directory: Directory::new(BLOCKS),
                dependents: Dependents::default(),
            }),
            _charges: [
                charge(Owner::GpuDescriptors, Domain::Ram, top_bytes + block_bytes + remap_bytes + resource_remap_bytes),
                charge(Owner::GpuDescriptors, Domain::Vram, u64::from(descriptors) * stride as u64),
                charge(Owner::GpuDescriptors, Domain::Vram, u64::from(SAMPLERS) * sampler_stride as u64),
                charge(Owner::GpuDescriptors, Domain::Ram, xsemu_shader::binding::dynamic::BYTES.into()),
            ],
            top,
            blocks,
            remap,
            resource_remap,
            dynamic,
            resources_released: AtomicU64::new(0),
            clear: Mutex::new(clear),
        };
        b.structured(TOP, &b.top.buffer, TOP_ENTRIES as u32, 4);
        b.structured(DIRECTORY, &b.blocks.buffer, (BLOCKS * BLOCK_PAGES) as u32, size_of::<Entry>() as u32);
        b.structured(REMAP, &b.remap.buffer, REMAP_ENTRIES, 4);
        b.structured(RESOURCE_REMAP, &b.resource_remap.buffer, RESOURCE_REMAP_ENTRIES, 8);
        b.null_pair(NULL_PAIR);
        // SAFETY: the table's own buffer and view; the handle is inside our heap.
        unsafe {
            b.device.CreateUnorderedAccessView(b.dynamic.buffer(), None, Some(&dynamic::Dynamic::view_desc()), b.cpu_handle(DYNAMIC))
        };
        let null_sampler = translate::sampler(&[0; 4]).ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
        b.make_sampler(NULL_SAMPLER, &null_sampler);
        // SAFETY: inside the remap: entry 0, kept null, names the null sampler.
        unsafe { b.remap.write(0, NULL_SAMPLER) };
        Ok(b)
    }

    pub fn cpu_handle(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu_start + index as usize * self.stride }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        match self.state.try_lock() {
            Ok(s) => s,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                super::activity::timed(super::activity::Count::BindingWaitNs, || self.state.lock().unwrap_or_else(|e| e.into_inner()))
            }
        }
    }

    fn structured(&self, index: u32, buffer: &ID3D12Resource, count: u32, stride: u32) {
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 0,
                    NumElements: count,
                    StructureByteStride: stride,
                    Flags: D3D12_BUFFER_SRV_FLAG_NONE,
                },
            },
        };
        // SAFETY: a valid buffer and view; the handle is inside our heap.
        unsafe { self.device.CreateShaderResourceView(buffer, Some(&desc), self.cpu_handle(index)) };
    }

    /// Gives a shader-visible console heap of `count` descriptors at `start` its range of the
    /// resource remap (or, for a sampler heap, of the sampler remap); `None` when the remap is used up.
    pub fn add_heap(&self, start: u64, count: u32, stride: u32, sampler: bool) -> Option<u32> {
        let _scope = owner_scope(Owner::GpuObjects);
        let mut s = self.lock();
        let base = if sampler { s.remap_ranges.alloc(count)? } else { s.slot_ranges.alloc(count)? };
        let table = Table { bytes: u64::from(count) * u64::from(stride), stride, base };
        if sampler {
            s.samplers.insert(start, table)
        } else {
            s.tables.insert(start, table)
        }
        Some(base)
    }

    pub fn remove_heap(&self, start: u64, sampler: bool) {
        let _scope = owner_scope(Owner::GpuObjects);
        let mut s = self.lock();
        let Some(t) = (if sampler { s.samplers.remove(start) } else { s.tables.remove(start) }) else { return };
        let count = (t.bytes / u64::from(t.stride)) as u32;
        if sampler {
            s.remap_ranges.free(t.base, count);
            for i in t.base..t.base + count {
                s.samplers_pool.release(i);
                // SAFETY: inside the remap.
                unsafe { self.remap.write(i as usize, NONE) };
            }
        } else {
            s.slot_ranges.free(t.base, count);
            let end = start + t.bytes;
            s.starved.retain(|a| !(start..end).contains(a));
            for i in t.base..t.base + count {
                if let Some(pair) = s.pairs.remove(&i) {
                    super::activity::slot_changed(s.kinds.remove(&i), None);
                    s.give_back(pair, 1);
                    // SAFETY: inside the resource remap.
                    unsafe { self.resource_remap.write(i as usize, self.remap_pair(NULL_PAIR)) };
                }
            }
            s.dependents.forget(start..start + t.bytes);
        }
    }

    /// A resource was released: a loose table mirrored before may hold a host view of it.
    pub fn resource_released(&self) {
        self.resources_released.fetch_add(1, Ordering::Relaxed);
    }

    /// A resource was made or released over `bytes` of title memory from `start`: the slots whose
    /// descriptors name an address there are mirrored again at the next sync.
    pub fn resource_changed(&self, start: u64, bytes: u64) {
        let _scope = owner_scope(Owner::GpuObjects);
        self.lock().dependents.changed(start, bytes);
    }

    /// The CBV/SRV/UAV slots to mirror again whatever their bytes, cleared: those whose resource changed. The slots the pool was full for wait for [`Bindless::take_starved`]: retried every
    /// submit, a full pool would mirror every one of them again each time for nothing.
    pub fn take_stale(&self) -> Vec<u64> {
        let mut s = self.lock();
        let stale = s.dependents.take_stale();
        super::activity::add(super::activity::Count::SlotsForResource, stale.len() as u64);
        stale
    }

    /// The slots the pool was full for, cleared, once a pair was given back since they were last
    /// tried; none otherwise.
    pub fn take_starved(&self) -> Vec<u64> {
        let mut s = self.lock();
        if !std::mem::take(&mut s.freed) {
            return Vec::new();
        }
        let starved: Vec<u64> = std::mem::take(&mut s.starved).into_iter().collect();
        super::activity::add(super::activity::Count::SlotsRetried, starved.len() as u64);
        starved
    }

    /// `b1` before its tables: where the directory and the remap are, the write-view offset, and the clock now.
    pub fn bindings(&self) -> Bindings {
        Bindings {
            directory_top: TOP,
            directory: DIRECTORY,
            sampler_remap: REMAP,
            null_write_view: NULL_PAIR + self.uav_offset,
            resource_remap: RESOURCE_REMAP,
            tables: [UNRESOLVED; TABLES],
            start_instance: 0,
            clock: xsemu_shader::binding::clock(),
            first_vertex: 0,
            null_view: NULL_PAIR,
            dynamic: DYNAMIC,
            reserved: 0,
            vertex_buffers: [[0; 4]; xsemu_shader::binding::VERTEX_BUFFER_SLOTS as usize],
            known_runs: Default::default(),
            known_words: Default::default(),
        }
    }

    /// The resource remap index of the CBV/SRV/UAV descriptor at `address`, or `UNRESOLVED`.
    pub fn resolve(&self, address: u64) -> u32 {
        self.lock().tables.resolve(address)
    }

    /// The dword at `address` inside a shader-visible console heap of resources, read under the lock a heap leaves the
    /// registered ones by before its memory is freed; `None` outside every one.
    pub fn heap_word(&self, address: u64) -> Option<u32> {
        let s = self.lock();
        // SAFETY: the 4 bytes are inside a registered heap, whose memory lives while it is registered.
        s.tables.holds(address, 4).then(|| unsafe { std::ptr::read_unaligned(address as *const u32) })
    }

    /// The remap index of the sampler at `address`, or `UNRESOLVED`.
    pub fn resolve_sampler(&self, address: u64) -> u32 {
        self.lock().samplers.resolve(address)
    }

    /// Raw read and write views over the first `bytes` of `host`, at most 4 GiB each, in no
    /// directory page yet: for [`Bindless::map_pages`] to point pages at. `None` when the heap is
    /// full.
    pub fn views_over(&self, host: &ID3D12Resource, bytes: u64) -> Option<Views> {
        let _scope = owner_scope(Owner::GpuObjects);
        let mut s = self.lock();
        let mut views = Views(Vec::new());
        let mut at = 0;
        while at < bytes {
            let len = (bytes - at).min(VIEW_BYTES);
            let Some(srv) = s.ranges.alloc(2) else {
                super::activity::raw_views(-(views.0.len() as i64));
                for v in views.0 {
                    s.give_back(v, 2);
                }
                return None;
            };
            views.0.push(srv);
            super::activity::raw_views(1);
            self.raw_views(host, at, len, srv, true);
            at += len;
        }
        Some(views)
    }

    pub fn free_views(&self, views: Views) {
        let mut s = self.lock();
        super::activity::raw_views(-(views.0.len() as i64));
        for v in views.0 {
            s.give_back(v, 2);
        }
    }

    /// Points the pages of `[address, address + bytes)` at `views`, the page at `address` at
    /// byte `offset` of their buffer. `address` and `offset` are on 64 KiB pages. False when the
    /// directory is full; the pages mapped so far stay, for [`Bindless::unmap_pages`].
    pub fn map_pages(&self, views: &Views, address: u64, bytes: u64, offset: u64) -> bool {
        let _scope = owner_scope(Owner::GpuObjects);
        let mut s = self.lock();
        let mut at = 0;
        let mut whole = true;
        while at < bytes && whole {
            let o = offset + at;
            let len = (bytes - at).min(VIEW_BYTES - o % VIEW_BYTES);
            let Some(&srv) = views.0.get((o / VIEW_BYTES) as usize) else { return false };
            whole = s.directory.map(address + at, len, srv, srv + 1, (o % VIEW_BYTES) as u32);
            at += len;
        }
        self.write_pages(&mut s);
        whole
    }

    pub fn unmap_pages(&self, address: u64, bytes: u64) {
        let _scope = owner_scope(Owner::GpuObjects);
        let mut s = self.lock();
        s.directory.unmap(address, bytes);
        self.write_pages(&mut s);
    }

    /// Unmaps the pages of `[address, address + bytes)` that point into `views`, leaving those another heap's views
    /// took since.
    pub fn unmap_pages_of(&self, views: &Views, address: u64, bytes: u64) {
        let _scope = owner_scope(Owner::GpuObjects);
        let mut s = self.lock();
        s.directory.unmap_where(address, bytes, |srv| views.0.contains(&srv));
        self.write_pages(&mut s);
    }

    /// Makes `bytes` of `host` reachable by address from `address` on: raw views over it, at most
    /// 4 GiB each, and its pages in the directory. `writable` adds the views shaders write
    /// through. The range must be [`Bindless::reachable`] and inside `host`: the host removes its
    /// device for a view past a buffer's end. `None`, with nothing left mapped, when the heap or
    /// the directory is full.
    pub fn map_buffer(&self, host: &ID3D12Resource, address: u64, bytes: u64, writable: bool) -> Option<Bound> {
        let _scope = owner_scope(Owner::GpuObjects);
        debug_assert!(Self::reachable(address, bytes));
        // SAFETY: a plain query on a live resource.
        debug_assert!(bytes <= unsafe { host.GetDesc() }.Width, "a view past the buffer's end");
        let mut s = self.lock();
        let mut bound = Bound { address, bytes, views: Vec::new() };
        let mut at = 0;
        while at < bytes {
            let len = (bytes - at).min(VIEW_BYTES);
            let Some(srv) = s.ranges.alloc(2) else {
                drop(s);
                self.unmap(bound);
                return None;
            };
            bound.views.push(srv);
            super::activity::raw_views(1);
            let uav = if writable { srv + 1 } else { NONE };
            self.raw_views(host, at, len, srv, writable);
            let whole = s.directory.map(address + at, len, srv, uav, 0);
            self.write_pages(&mut s);
            if !whole {
                eprintln!("xsemu-core: d3d12_xs: the GPU address directory is full; a buffer at {:#x} can't be made", address + at);
                drop(s);
                self.unmap(Bound { bytes: at + len, ..bound });
                return None;
            }
            at += len;
        }
        Some(bound)
    }

    /// Whether a buffer at `address` can be in the directory: it starts on a 64 KiB page and holds
    /// at least one dword.
    pub fn reachable(address: u64, bytes: u64) -> bool {
        address.is_multiple_of(PAGE) && bytes >= 4
    }

    pub fn unmap(&self, bound: Bound) {
        let _scope = owner_scope(Owner::GpuObjects);
        let mut s = self.lock();
        s.directory.unmap(bound.address, bound.bytes);
        self.write_pages(&mut s);
        super::activity::raw_views(-(bound.views.len() as i64));
        for v in bound.views {
            s.give_back(v, 2);
        }
    }

    fn raw_views(&self, host: &ID3D12Resource, first: u64, bytes: u64, srv: u32, writable: bool) {
        let elements = (bytes / 4) as u32;
        let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: first / 4,
                    NumElements: elements,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        // SAFETY: a valid buffer and view inside it; the handle is inside our heap.
        unsafe { self.device.CreateShaderResourceView(host, Some(&srv_desc), self.cpu_handle(srv)) };
        if writable {
            let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: first / 4,
                        NumElements: elements,
                        StructureByteStride: 0,
                        CounterOffsetInBytes: 0,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    },
                },
            };
            // SAFETY: as above, on a buffer that allows unordered access.
            unsafe { self.device.CreateUnorderedAccessView(host, None, Some(&uav_desc), self.cpu_handle(srv + 1)) };
        }
    }

    /// Copies the directory's entries that changed, last first, then the top level if it changed, to the buffers the
    /// GPU reads.
    fn write_pages(&self, s: &mut State) {
        for i in s.directory.take_dirty() {
            // SAFETY: inside the blocks buffer: the directory never hands out more than BLOCKS blocks.
            unsafe { self.blocks.write(i, s.directory.entry(i)) };
        }
        if s.directory.take_top_dirty() {
            for (i, b) in s.directory.top.iter().enumerate() {
                // SAFETY: inside the top buffer.
                unsafe { self.top.write(i, *b) };
            }
        }
    }

    /// A resource remap entry naming host pair `pair`: its read view and its write twin.
    fn remap_pair(&self, pair: u32) -> [u32; 2] {
        [pair, pair + self.uav_offset]
    }

    /// Brings the host descriptors of the console CBV/SRV/UAV slot at `address` up to date with
    /// `words`, its bytes: for a T#, the read view in the slot's host pair and the write twin `uav_offset`
    /// above, the pair taken from the pool the first time the slot holds a view and given back when
    /// it holds none or a V#, its resource remap entry naming it (or [`NULL_PAIR`]). Nothing for an address
    /// in no shader-visible heap.
    pub fn mirror(&self, address: u64, words: &[u32; 8]) {
        let index = self.resolve(address);
        if index == UNRESOLVED {
            return;
        }
        self.mirror_slot(index, address, words, true);
    }

    /// The views a UAV clear of the console slot at `address` takes, from the descriptor `read` gives: a descriptor of
    /// the clear's own from the pool, its GPU view, apart from the slot's pair so no sync rewrites or reuses it before
    /// the clear runs. The caller holds [`ClearViews::pair`] until the GPU is done with the list (its allocator's
    /// reset) and gives it back with [`Bindless::free_clears`]. A buffer view of title memory no buffer holds (a raw
    /// view's) clears through `memory`'s target for the bytes the V# names there. `None` when the address is in no shader-visible heap,
    /// `read` gives nothing, the slot names nothing the host can write, or the pool is full (named).
    pub fn clear_views(
        &self,
        address: u64,
        read: impl FnOnce() -> Option<[u32; 8]>,
        memory: impl Fn(u64, u64) -> Option<super::resource::MemoryTarget>,
    ) -> Option<ClearViews> {
        if self.resolve(address) == UNRESOLVED {
            return None;
        }
        let words = read()?;
        let bytes = translate::buffer_bytes(&words);
        let found = RefCell::new(None);
        let twins = translate::slot(&words, |a, buffer| {
            super::activity::add(super::activity::Count::Lookups, 1);
            let (target, write, chunk) = super::activity::timed(super::activity::Count::LookupNs, || {
                super::resource::target_at(a, buffer).map(|(target, _, write)| (target, write, None)).or_else(|| {
                    let m = memory(a, bytes.filter(|_| buffer)?)?;
                    Some((m.target, Some(m.host), Some(m.chunk)))
                })
            })?;
            *found.borrow_mut() = Some((write, chunk));
            Some(target)
        });
        let (resource, chunk) = found.into_inner()?;
        let resource = resource.filter(|_| mirror::typed_format(twins.write).is_none_or(|f| self.typed_uav(f)))?;
        let desc = mirror::uav(twins.write)?;
        // SAFETY: a plain query on a live resource.
        let width = unsafe { resource.GetDesc() }.Width;
        if buffer_view_end(twins.write).is_some_and(|end| end > width) {
            return None;
        }
        let Some(pair) = self.lock().ranges.alloc(1) else {
            super::failures::failed(
                super::com::E_OUTOFMEMORY,
                "ID3D12GraphicsCommandList::ClearUnorderedAccessView* (the host descriptor pool is full)",
                || format!("slot at {address:#x}"),
            );
            return None;
        };
        // SAFETY: a view inside the live resource the descriptor names; the handle is the clear's own, in our heap.
        unsafe { self.device.CreateUnorderedAccessView(&resource, None, Some(&desc), self.cpu_handle(pair + self.uav_offset)) };
        Some(ClearViews { gpu: self.gpu_handle(pair + self.uav_offset), pair, resource, desc, chunk })
    }

    /// Runs `clear` with the CPU view of `views`, made in the clear descriptor, which no other clear touches until
    /// `clear` returns: the host requires a CPU-only descriptor of the same view beside the GPU one.
    pub fn with_clear_view<R>(&self, views: &ClearViews, clear: impl FnOnce(D3D12_CPU_DESCRIPTOR_HANDLE) -> R) -> R {
        let heap = self.clear.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a plain query.
        let cpu = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
        // SAFETY: the clear's view, in our CPU-only descriptor, held under its lock.
        unsafe { self.device.CreateUnorderedAccessView(&views.resource, None, Some(&views.desc), cpu) };
        clear(cpu)
    }

    /// Gives back the descriptors of clears the GPU is done with ([`ClearViews::pair`]).
    pub fn free_clears(&self, pairs: Vec<u32>) {
        let mut s = self.lock();
        for pair in pairs {
            s.give_back(pair, 1);
        }
    }

    /// [`Bindless::mirror`] into resource remap entry `index`. Only a T# takes a host pair, since shaders read buffers
    /// from title memory by address. A `tracked` slot is in a mirrored heap: it is noted
    /// against the memory its descriptor names, to be mirrored again when that changes, and retried once the pool has
    /// room; a loose table's isn't, since it lives only as long as the lists that bound it.
    fn mirror_slot(&self, index: u32, address: u64, words: &[u32; 8], tracked: bool) -> Option<(ID3D12Resource, Option<ID3D12Resource>)> {
        let _scope = owner_scope(Owner::GpuObjects);
        if !translate::holds_image(words) {
            if tracked {
                self.lock().dependents.named(address, None);
            }
            let mut s = self.lock();
            s.starved.remove(&address);
            self.release_slot(&mut s, index);
            return None;
        }
        let found = RefCell::new(None);
        let looked = std::cell::Cell::new(false);
        let twins = translate::slot(words, |a, buffer| {
            looked.set(true);
            // Before the lookup, so a resource made or released after it marks the slot stale.
            if tracked {
                self.lock().dependents.named(address, Some(a));
            }
            super::activity::add(super::activity::Count::Lookups, 1);
            let (target, host, write) = super::activity::timed(super::activity::Count::LookupNs, || super::resource::target_at(a, buffer))?;
            *found.borrow_mut() = Some((host, write));
            Some(target)
        });
        if tracked && !looked.get() {
            self.lock().dependents.named(address, None);
        }
        let mut found = found.into_inner();
        if let Some((h, _)) = &found
            && let Some(end) = [twins.read, twins.write].into_iter().filter_map(buffer_view_end).max()
        {
            // SAFETY: a plain query on a live resource.
            let width = unsafe { h.GetDesc() }.Width;
            if end > width {
                super::failures::failed(
                    super::com::E_NOTIMPL,
                    "ID3D12Device::CreateShaderResourceView/CreateUnorderedAccessView (a buffer view across runs of title memory)",
                    || format!("slot at {address:#x}, view to byte {end:#x} of a host buffer of {width:#x}"),
                );
                found = None;
            }
        }
        let host = found.as_ref().map(|(h, _)| h);
        let write_host =
            found.as_ref().and_then(|(_, w)| w.as_ref()).filter(|_| mirror::typed_format(twins.write).is_none_or(|f| self.typed_uav(f)));
        let read = host.and(mirror::srv(twins.read));
        let write = write_host.and(mirror::uav(twins.write));
        let mut s = self.lock();
        if read.is_none() && write.is_none() {
            s.starved.remove(&address);
            self.release_slot(&mut s, index);
            return None;
        }
        let pair = match s.pairs.get(&index) {
            Some(&pair) => pair,
            None => match s.ranges.alloc(1) {
                Some(pair) => {
                    s.pairs.insert(index, pair);
                    pair
                }
                None => {
                    if tracked {
                        s.starved.insert(address);
                    }
                    drop(s);
                    super::failures::failed(
                        super::com::E_OUTOFMEMORY,
                        "ID3D12Device::CreateShaderResourceView/CreateUnorderedAccessView (the host descriptor pool is full)",
                        || format!("slot at {address:#x}, {} pairs in use", self.lock().pairs.len()),
                    );
                    return None;
                }
            },
        };
        s.starved.remove(&address);
        let views = super::activity::on().then(std::time::Instant::now);
        match (read, host) {
            // SAFETY: a view inside the live resource the descriptor names; the handle is in our heap.
            (Some(desc), Some(h)) => unsafe { self.device.CreateShaderResourceView(h, Some(&desc), self.cpu_handle(pair)) },
            // SAFETY: a null view; the handle is in our heap.
            _ => unsafe { self.device.CreateShaderResourceView(None, Some(&mirror::null_srv()), self.cpu_handle(pair)) },
        }
        let twin = self.cpu_handle(pair + self.uav_offset);
        match (write, write_host) {
            // SAFETY: as above, on a resource that allows unordered access.
            (Some(desc), Some(h)) => unsafe { self.device.CreateUnorderedAccessView(h, None, Some(&desc), twin) },
            // SAFETY: a null view; the handle is in our heap.
            _ => unsafe { self.device.CreateUnorderedAccessView(None, None, Some(&mirror::null_uav()), twin) },
        }
        if let Some(views) = views {
            super::activity::add(super::activity::Count::ViewNs, views.elapsed().as_nanos() as u64);
            let buffer = read.is_some_and(|d| d.ViewDimension == D3D12_SRV_DIMENSION_BUFFER)
                || write.is_some_and(|d| d.ViewDimension == D3D12_UAV_DIMENSION_BUFFER);
            let kind = super::activity::slot_kind(read.is_some(), write.is_some(), buffer);
            super::activity::slot_changed(s.kinds.insert(index, kind), Some(kind));
        }
        // SAFETY: inside the resource remap; written under the state lock, after the views it names are made.
        unsafe { self.resource_remap.write(index as usize, self.remap_pair(pair)) };
        found
    }

    /// Gives back the host pair of console slot `index`, if it holds one, its remap entry naming the null pair first.
    fn release_slot(&self, s: &mut State, index: u32) {
        if let Some(pair) = s.pairs.remove(&index) {
            super::activity::slot_changed(s.kinds.remove(&index), None);
            // SAFETY: inside the resource remap; the entry stops naming the pair before it's freed.
            unsafe { self.resource_remap.write(index as usize, self.remap_pair(NULL_PAIR)) };
            s.give_back(pair, 1);
        }
    }

    /// Gives the descriptor table at `start` that no mirrored heap holds (a title writes console descriptors in its
    /// own memory and binds them as a table) a range of the resource remap, or for a sampler table of the sampler
    /// remap, and mirrors the descriptors it holds now into it. The table is the first `count` descriptors, or as many
    /// of them as are readable title memory; `None` when none are or the remap is used up. Give it back with
    /// [`Bindless::free_loose`] once the GPU is done with every list that bound it.
    pub fn loose_table(&self, start: u64, count: u32, sampler: bool) -> Option<LooseTable> {
        let stride = u64::from(if sampler { SAMPLER_STRIDE } else { RESOURCE_STRIDE });
        let asked = count;
        let count = readable_prefix(count, |n| super::fill::readable(start, u64::from(n) * stride));
        if count == 0 {
            return None;
        }
        let _scope = owner_scope(Owner::GpuDescriptors);
        let resources = self.resources_released.load(Ordering::Relaxed);
        let base = {
            let mut s = self.lock();
            if sampler { s.remap_ranges.alloc(count) } else { s.slot_ranges.alloc(count) }
        };
        let Some(base) = base else {
            super::failures::failed(
                super::com::E_OUTOFMEMORY,
                "a descriptor table outside the shader-visible heaps (the remap is full)",
                || format!("{count} descriptors at {start:#x}"),
            );
            return None;
        };
        // SAFETY: readable title memory, checked above.
        let words = unsafe { std::slice::from_raw_parts(start as *const u32, (u64::from(count) * stride / 4) as usize) }.to_vec();
        let mut held = Vec::new();
        for i in 0..count as usize {
            if sampler {
                let w: [u32; 4] = words[4 * i..4 * i + 4].try_into().unwrap_or_default();
                self.mirror_sampler_slot(base + i as u32, &w);
            } else {
                let w: [u32; 8] = words[8 * i..8 * i + 8].try_into().unwrap_or_default();
                if let Some((host, write)) = self.mirror_slot(base + i as u32, start + i as u64 * stride, &w, false) {
                    held.push(host);
                    held.extend(write);
                }
            }
        }
        Some(LooseTable { base, count, sampler, words, asked, resources, _held: held })
    }

    /// Whether `t`, mirrored from `start`, still shows what the title has there, `count` descriptors of it: asked for
    /// with at least that many, the same descriptor bytes, and for resources none released since, so every host view
    /// it holds is of a live resource (one made since only turns a null view into a real one).
    pub fn loose_current(&self, t: &LooseTable, start: u64, count: u32) -> bool {
        count <= t.asked
            && (t.sampler || t.resources == self.resources_released.load(Ordering::Relaxed))
            // SAFETY: the same span was readable when `t` was mirrored, and title memory a list binds stays committed.
            && super::fill::readable(start, t.words.len() as u64 * 4)
            && unsafe { std::slice::from_raw_parts(start as *const u32, t.words.len()) } == &t.words[..]
    }

    /// Gives back the remap range of a table [`Bindless::loose_table`] made, and the host views it held.
    pub fn free_loose(&self, t: &LooseTable) {
        let LooseTable { base, count, sampler, .. } = *t;
        let _scope = owner_scope(Owner::GpuDescriptors);
        let mut s = self.lock();
        for i in base..base + count {
            if sampler {
                s.samplers_pool.release(i);
                // SAFETY: inside the remap.
                unsafe { self.remap.write(i as usize, NONE) };
            } else if let Some(pair) = s.pairs.remove(&i) {
                super::activity::slot_changed(s.kinds.remove(&i), None);
                // SAFETY: inside the resource remap; the entry stops naming the pair before it's freed.
                unsafe { self.resource_remap.write(i as usize, self.remap_pair(NULL_PAIR)) };
                s.give_back(pair, 1);
            }
        }
        if sampler {
            s.remap_ranges.free(base, count);
        } else {
            s.slot_ranges.free(base, count);
        }
    }

    /// A null SRV at `index` and a null UAV `uav_offset` above it.
    fn null_pair(&self, index: u32) {
        // SAFETY: null views; the handles are in our heap.
        unsafe {
            self.device.CreateShaderResourceView(None, Some(&mirror::null_srv()), self.cpu_handle(index));
            self.device.CreateUnorderedAccessView(None, None, Some(&mirror::null_uav()), self.cpu_handle(index + self.uav_offset));
        }
    }

    /// The host read view the resource remap names for remap index `index`.
    #[cfg(test)]
    pub fn host_index(&self, index: u32) -> u32 {
        // SAFETY: inside the mapped resource remap.
        unsafe { self.resource_remap.at.cast::<u32>().add(2 * index as usize).read_unaligned() }
    }

    /// Takes every free index of the pool but `leave`, for a test of a full pool; give them back
    /// with [`Bindless::give_back`].
    #[cfg(test)]
    pub fn hold_pool(&self, leave: usize) -> Vec<u32> {
        let mut s = self.lock();
        let mut held: Vec<u32> = std::iter::from_fn(|| s.ranges.alloc(1)).collect();
        for i in held.split_off(held.len().saturating_sub(leave)) {
            s.give_back(i, 1);
        }
        held
    }

    #[cfg(test)]
    pub fn give_back(&self, held: Vec<u32>) {
        let mut s = self.lock();
        for i in held {
            s.give_back(i, 1);
        }
    }

    /// Host view pairs console slots hold.
    #[cfg(test)]
    pub fn pairs_in_use(&self) -> usize {
        self.lock().pairs.len()
    }

    /// Whether the console slot with remap entry `index` holds a host view pair of its own.
    #[cfg(test)]
    pub fn holds_pair(&self, index: u32) -> bool {
        self.lock().pairs.contains_key(&index)
    }

    /// Points the remap entry of the console sampler slot at `address` at a host sampler made
    /// from `words`, its bytes, sharing one per distinct S#. Nothing for an address in no
    /// shader-visible sampler heap.
    pub fn mirror_sampler(&self, address: u64, words: &[u32; 4]) {
        let index = self.resolve_sampler(address);
        if index == UNRESOLVED {
            return;
        }
        self.mirror_sampler_slot(index, words);
    }

    /// [`Bindless::mirror_sampler`] into sampler remap entry `index`.
    fn mirror_sampler_slot(&self, index: u32, words: &[u32; 4]) {
        let _scope = owner_scope(Owner::GpuObjects);
        let sampler = translate::sampler(words);
        let mut st = self.lock();
        let host = match sampler {
            Some(s) => {
                let placed = st.samplers_pool.assign(index, *words);
                if placed.make {
                    self.make_sampler(placed.index, &s);
                }
                placed.index
            }
            None => {
                st.samplers_pool.release(index);
                NULL_SAMPLER
            }
        };
        // SAFETY: the remap holds every remap index; written under the state lock, after the
        // sampler it names is made.
        unsafe { self.remap.write(index as usize, host) };
    }

    /// The `SamplerDescriptorHeap` index of a static sampler made from `words`, held for the device's life (shared
    /// with every slot and program of the same S#); `None` for an S# the host can't make or with every host sampler in
    /// use.
    pub fn static_sampler(&self, words: &[u32; 4]) -> Option<u32> {
        let _scope = owner_scope(Owner::GpuObjects);
        let sampler = translate::sampler(words)?;
        let mut st = self.lock();
        let placed = st.samplers_pool.pin(*words)?;
        if placed.make {
            self.make_sampler(placed.index, &sampler);
        }
        drop(st);
        super::record::sampler(words, placed.index);
        Some(placed.index)
    }

    /// Pins each static sampler where an earlier run of the title placed it (the pipeline record's), before anything
    /// else is placed, so its programs translate to the DXIL they did then; how many were placed.
    pub fn place_static_samplers(&self, placed: &[([u32; 4], u32)]) -> usize {
        let _scope = owner_scope(Owner::GpuObjects);
        let mut st = self.lock();
        let mut count = 0;
        for &(words, index) in placed {
            let Some(sampler) = translate::sampler(&words) else { continue };
            if let Some(p) = st.samplers_pool.pin_at(words, index) {
                if p.make {
                    self.make_sampler(p.index, &sampler);
                }
                count += usize::from(p.index == index);
            }
        }
        count
    }

    /// Makes host sampler `index` from `s`, and its twin without a depth comparison `PLAIN_SAMPLERS` above it (the
    /// binding contract). Under the state lock, so no one names it before it is made.
    fn make_sampler(&self, index: u32, s: &translate::Sampler) {
        for (at, s) in [(index, *s), (index + PLAIN_SAMPLERS, translate::without_comparison(*s))] {
            let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.sampler_start + at as usize * self.sampler_stride };
            // SAFETY: a valid description; the handle is in our sampler heap.
            unsafe { self.device.CreateSampler(&mirror::sampler(&s), handle) };
        }
    }

    #[cfg(test)]
    pub fn target_of(&self, slot: u64) -> Option<u64> {
        self.lock().dependents.target_of(slot)
    }

    /// Whether the host writes `format` through typed UAVs.
    pub fn typed_uav(&self, format: u32) -> bool {
        self.uav_formats.typed_uav(format)
    }

    /// The directory entry a shader would read for `address`.
    pub fn lookup(&self, address: u64) -> Entry {
        self.lock().directory.lookup(address)
    }

    /// At a list's submit, after the sync: rewrites each of its known runs whose range the directory now holds
    /// otherwise, with the run covering it now or, where none does, the null pair, named under `gpu.log_failures`. A
    /// guarded V# is read again first, and one the title has changed since takes the range and run of its words now,
    /// which its `known_words` entry is rewritten to; where none covers it, that work reaches nothing through it and its
    /// pipeline reads volatile V#s as it runs from then on (`PipelineState::volatile_changed`), as for a changed word 3.
    pub fn recheck(&self, checks: &mut [KnownCheck]) {
        if checks.is_empty() {
            return;
        }
        let null = KnownRun { srv: NULL_PAIR, uav: NULL_PAIR + self.uav_offset, delta: 0, reserved: 0 };
        let s = self.lock();
        for c in checks {
            if let Some((guard, _)) = &mut c.guard {
                // SAFETY: each dword is inside a registered heap, whose memory lives while it is registered.
                let word = |i: u64| {
                    s.tables.holds(guard.at + 4 * i, 4).then(|| unsafe { std::ptr::read_unaligned((guard.at + 4 * i) as *const u32) })
                };
                if let Some(words) = (|| Some([word(0)?, word(1)?, word(2)?, word(3)?]))().filter(|w| *w != guard.words) {
                    (c.base, c.bytes) = KnownRun::range(words).unwrap_or((0, 0));
                    let row = c.at + 4 * (Bindings::KNOWN_WORDS_DWORD - Bindings::KNOWN_RUNS_DWORD) as usize;
                    // SAFETY: the entry's row in the list's `b1`, as for the run's below.
                    unsafe { (row as *mut [u32; 4]).write_unaligned(words) };
                    guard.words = words;
                }
            }
            let run = (c.bytes > 0).then(|| s.directory.run_covering(c.base, c.bytes)).flatten();
            let now = run.map_or(null, |(srv, uav, delta)| KnownRun { srv, uav, delta, reserved: 0 });
            if now == c.run {
                continue;
            }
            if let (true, Some((_, pipeline))) = (now == null, &c.guard) {
                pipeline.inner.volatile_changed.store(true, Ordering::Relaxed);
                super::failures::failed(
                    super::com::E_NOTIMPL,
                    "ExecuteCommandLists (a guarded V# of a recorded draw or dispatch is in no one run now: that work reaches nothing through it, and its pipeline reads volatile V#s as it runs from now on)",
                    || format!("{:#x}+{:#x}", c.base, c.bytes),
                );
            } else if now == null {
                super::failures::failed(
                    super::com::E_NOTIMPL,
                    "ExecuteCommandLists (a known run of a recorded draw or dispatch is no longer one run: its V# reads null)",
                    || format!("{:#x}+{:#x}", c.base, c.bytes),
                );
            }
            // SAFETY: the entry's 16 bytes in the list's `b1`, in upload memory that lives until its allocator's reset,
            // which the title may not do while the list can still run.
            unsafe { (c.at as *mut [u32; 4]).write_unaligned([now.srv, now.uav, now.delta, now.reserved]) };
            c.run = now;
            super::activity::add(super::activity::Count::KnownRunsRewritten, 1);
        }
    }

    /// [`Directory::run_covering`] on the directory as it is now.
    pub fn run_covering(&self, address: u64, bytes: u64) -> Option<(u32, u32, u32)> {
        self.lock().directory.run_covering(address, bytes)
    }

    pub fn run_extent(&self, address: u64) -> u64 {
        self.lock().directory.run_extent(address)
    }

    pub fn gpu_handle(&self, index: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        // SAFETY: a plain query.
        let start = unsafe { self.heap.GetGPUDescriptorHandleForHeapStart() }.ptr;
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: start + u64::from(index) * self.stride as u64 }
    }

    /// The host sampler the remap names for remap index `index`.
    #[cfg(test)]
    pub fn remap_entry(&self, index: u32) -> u32 {
        // SAFETY: inside the mapped remap.
        unsafe { self.remap.at.cast::<u32>().add(index as usize).read_unaligned() }
    }

    /// The entry the GPU's copy holds for `address`, read back from the buffers it reads.
    #[cfg(test)]
    pub fn gpu_entry(&self, address: u64) -> Entry {
        let (top, page) = super::bindless::split(address);
        // SAFETY: inside the mapped buffers.
        unsafe {
            let b = self.top.at.cast::<u32>().add(top).read_unaligned();
            if b == NONE {
                return Entry::UNMAPPED;
            }
            self.blocks.at.cast::<Entry>().add(b as usize * BLOCK_PAGES + page).read_unaligned()
        }
    }
}
