//! The console device (`ID3D12Device` in the console's order, up to Device11). It wraps the host
//! device; this file holds what a device is and the methods that only describe it. The creation
//! methods arrive with the classes they make.

use std::ffi::c_void;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;
use xsemu_memory::{Protect, Region};
use xsemu_telemetry::Owner;
use xsemu_telemetry::alloc::owner_scope;

use super::abi::{Edition, Guid, Iface};
use super::allocator::{Allocator, Kind, Pools};
use super::com::{
    Class, Com, ComPtr, DXGI_ERROR_UNSUPPORTED, E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY, Hresult, S_OK, Unknown, downcast, hand_out,
};
use super::descriptors::{DSV, DescriptorHeap, HeapMemory, HostViews, RTV, write_view};
use super::dxgi::DxgiDevice;
use super::entry::CreateDeviceParams;
use super::fence::Fence;
use super::fill::Fills;
use super::frame::Frames;
use super::heaps::{Bindless, HEAP_DESCRIPTORS};
use super::list::{DmaList, GraphicsList};
use super::pacing::{EVENTS, ORIGIN};
use super::pageables::{CommandSignature, CommandSignatureDesc, Heap, QueryHeap};
use super::queue::{Queue, QueueDesc, QueueDescX, Submitted};
use super::rawviews::{Desc, RawViews};
use super::resource::{Chunks, Resource, console_desc, host_desc, register};
use super::signature::RootSignature;
use super::small::SmallHeaps;
use super::states;
use super::views::{self, CbvDesc, SamplerDesc, SamplerDesc2, SamplerDescX, SrvDesc, UavDesc, Viewed};
use crate::device::Gpu;

/// Descriptor sizes on the console, by heap type: CBV/SRV/UAV, sampler, RTV, DSV, unbounded
/// sampler. Titles compute handles with them (and may assume them), so they are the console's,
/// whatever the host's are.
pub const DESCRIPTOR_SIZES: [u32; 5] = [32, 16, 112, 128, 16];
const _: () = {
    use xsemu_shader::binding::{RESOURCE_STRIDE, SAMPLER_STRIDE};
    assert!(DESCRIPTOR_SIZES[0] == RESOURCE_STRIDE && DESCRIPTOR_SIZES[1] == SAMPLER_STRIDE && DESCRIPTOR_SIZES[4] == SAMPLER_STRIDE);
};

/// The device's fields the title's inlined code reads, at +0x10 (the device object is 0x58 bytes).
#[repr(C)]
pub struct DeviceFields {
    /// Address of a zeroed constant buffer the title's inlined CBV writes use for a null view.
    pub null_constant_buffer: u64,
    /// The first byte is the out-of-line flag: non-zero sends a title built without
    /// `D3DCOMPILE_NO_DEBUG` through the table for CBV writes and descriptor copies.
    pub reserved: [u32; 16],
}

#[repr(C)]
pub struct Device {
    pub fields: DeviceFields,
    pub gpu: Arc<Gpu>,
    pub params: CreateDeviceParams,
    pub raytracing: bool,
    /// The table generation of the title's queues and lists.
    pub edition: Edition,
    pub lists: Pools,
    pub chunks: Chunks,
    /// The host heaps small placed textures share.
    pub small: SmallHeaps,
    pub views: HostViews,
    /// The bindless heap and the address directory translated shaders reach title memory through.
    pub bindless: Arc<Bindless>,
    pub frames: Frames,
    /// The shader-visible heaps whose mirrors follow their memory, synced before each submit.
    pub mirrored_heaps: Mutex<Vec<Weak<HeapMemory>>>,
    /// One sync at a time, from taking the stale slots to the last heap, so a submit on another
    /// queue waits until the mirror is current.
    syncing: Mutex<()>,
    /// Textures placed on title memory, filled from it at the next submit.
    pub fills: Fills,
    /// The resources behind placed raw views.
    raw_views: Mutex<RawViews<ComPtr<Resource>, Work>>,
    /// When the raw-view pages were last counted for `gpu.activity`.
    raw_census: Mutex<Option<std::time::Instant>>,
    /// Every queue's submits, by which retired raw-view textures are released.
    queues: Arc<Queues>,
    /// The device's DXGI view, made when the title first asks for it.
    dxgi: OnceLock<ComPtr<DxgiDevice>>,
    /// The host pipelines its pipelines' builds compiled or are compiling, by their compiled-pipeline cache key, while
    /// any pipeline holds them: a build of the same programs and host state takes the one there (`pipeline::compiled`).
    pub host_pipelines: super::compile::Shared<Result<ID3D12PipelineState, (super::com::Hresult, String)>>,
    /// The binding contract's host root signature, made with the first pipeline (`pipeline::host_root`).
    pub compute_root: OnceLock<Result<ID3D12RootSignature, Hresult>>,
    /// Its graphics form, with a `b0` per stage (`pipeline::graphics_root`).
    pub graphics_root: OnceLock<Result<ID3D12RootSignature, Hresult>>,
    /// The Core's own compute pass that flattens indirect mesh dispatches' group counts into one row
    /// (`draw::Flatten`), made at the first.
    pub flatten: OnceLock<Result<super::draw::Flatten, String>>,
    /// The indirect guard's pass (`clamp::Pass`), made at the first guarded indirect dispatch.
    pub clamp: OnceLock<Result<super::clamp::Pass, String>>,
    /// The copies of pipelines' program code translated programs read (`s_getpc_b64`).
    pub code: super::code::CodeArena,
    /// The page pools the title registered.
    pub page_pools: super::pages::Pools,
    /// The memory model's page remap; tests put their own.
    pub remap: Mutex<xsemu_memory::pages::Remapper>,
    /// A queue's remap returns once it is queued, applied when the queue reaches it ([`super::pages::queued`]).
    pub queued_remaps: AtomicBool,
    /// Its queued remaps not yet applied.
    pub unapplied_remaps: super::pages::Unapplied,
    /// The host's result when a queued remap had to be dropped, which every later remap returns; 0 while none was.
    pub dropped_remap: std::sync::atomic::AtomicI32,
    /// The host buffer standing in as `host` for buffers placed on title memory not all mapped
    /// (`resource::Unplaced`), whose bytes are their runs; made with the first.
    unplaced: OnceLock<(ID3D12Resource, xsemu_telemetry::Charge)>,
    _null_constant_buffer: Region,
}

const _: () = assert!(size_of::<DeviceFields>() == 0x58 - 0x10);

/// A resource description's fields, packed without its padding, which holds whatever the title's memory had there.
fn desc_key(d: &D3D12_RESOURCE_DESC) -> Desc {
    [
        d.Dimension.0 as u32 as u64 | u64::from(d.Layout.0 as u32) << 32,
        d.Alignment,
        d.Width,
        u64::from(d.Height) | u64::from(d.DepthOrArraySize) << 32 | u64::from(d.MipLevels) << 48,
        u64::from(d.Format.0 as u32) | u64::from(d.SampleDesc.Count) << 32,
        u64::from(d.SampleDesc.Quality) | u64::from(d.Flags.0 as u32) << 32,
    ]
}

/// Each queue's fence and the submit count it reaches once the work given to it by some moment is done.
pub(super) type Work = Vec<(ID3D12Fence, u64)>;

/// Every queue's submits, by which what the GPU may still use is released ([`RawViews`], `resource::Remains`).
#[derive(Default)]
pub(super) struct Queues(Mutex<Vec<Arc<Submitted>>>);

impl Queues {
    /// What every queue has been given so far: a queue the title released counts until the GPU is done with its work.
    pub(super) fn now(&self) -> Work {
        let mut queues = self.0.lock().unwrap_or_else(|e| e.into_inner());
        queues.retain(|q| Arc::strong_count(q) > 1 || !q.done());
        queues.iter().map(|q| q.now()).collect()
    }
}

/// Whether the GPU has finished `work`.
pub(super) fn finished(work: &Work) -> bool {
    // SAFETY: plain queries on live fences.
    work.iter().all(|(fence, n)| unsafe { fence.GetCompletedValue() } >= *n)
}

impl Device {
    /// The host buffer standing in as `host` for buffers placed on title memory not all mapped: 64 KiB of VRAM, made
    /// the first time one is.
    pub fn unplaced_host(&self) -> windows::core::Result<ID3D12Resource> {
        if let Some((host, _)) = self.unplaced.get() {
            return Ok(host.clone());
        }
        const BYTES: u64 = 0x1_0000;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: BYTES,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptions and out pointer.
        unsafe { self.gpu.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r)? };
        let host = r.ok_or_else(|| windows::core::Error::from(windows::core::HRESULT(super::com::E_OUTOFMEMORY)))?;
        let charge = xsemu_telemetry::charge(Owner::GpuObjects, xsemu_telemetry::Domain::Vram, BYTES);
        Ok(self.unplaced.get_or_init(|| (host, charge)).0.clone())
    }

    /// The device's DXGI view; `me` is this device.
    pub fn dxgi(&self, me: &ComPtr<Device>) -> ComPtr<DxgiDevice> {
        self.dxgi.get_or_init(|| ComPtr::new(DxgiDevice::new(me.clone()))).clone()
    }

    /// Makes sure what a placed raw view of title memory reads is there for the GPU. A buffer view's pages are kept in
    /// the address directory, through which translated programs read buffers, with no resource
    /// ([`Chunks::hold_raw`](super::resource::Chunks::hold_raw)), as on the console, where a raw view has no object. A
    /// texture view needs a host texture: a resource of the Core's holds `address` as `desc` describes it.
    fn raw_backing(&self, device: ComPtr<Device>, desc: &D3D12_RESOURCE_DESC, address: u64) {
        if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            let _placing = super::resource::placing();
            self.chunks.hold_raw(&self.gpu.device, &self.bindless, address, desc.Width);
            return;
        }
        let key = desc_key(desc);
        if self.raw_backed(address, &key, &self.raw_views.lock().unwrap_or_else(|e| e.into_inner())) {
            return;
        }
        let _scope = owner_scope(Owner::GpuObjects);
        // The placement waits out any page remap and is made without the raw views held, so descriptor syncs don't
        // wait behind either.
        let _placing = super::resource::placing();
        let r = match Resource::placed_at(device, address, *desc, 0, None) {
            Ok(r) => ComPtr::new(r),
            Err(e) => {
                eprintln!("xsemu-core: d3d12_xs: no resource behind a placed raw view at {address:#x}: {e}");
                return;
            }
        };
        let mut views = self.raw_views.lock().unwrap_or_else(|e| e.into_inner());
        // Another view backed the address meanwhile, or kept a texture made after `r` there: `r` is dropped once the
        // views are let go, as lookups take the latest made.
        if self.raw_backed(address, &key, &views) || views.superseded(address, r.inner.serial) {
            return;
        }
        let order = r.inner.serial;
        if register(&r) && views.keep(address, key, order, r) {
            // Loose tables mirrored before view the retired texture: they are mirrored again.
            self.bindless.resource_released();
        }
    }

    /// Whether a texture view at `address` as `key` describes is backed already: by a texture made there as it
    /// describes, the title's own or one made for a view before, which the view must see the writes of, so it's used
    /// again, after any placed over it since.
    fn raw_backed(&self, address: u64, key: &Desc, views: &RawViews<ComPtr<Resource>, Work>) -> bool {
        if let Some(r) = super::resource::texture_at(address).filter(|r| desc_key(&r.inner.desc) == *key) {
            self.fills.touch(&r.inner);
            return true;
        }
        views.holds(address, key)
    }

    /// Notes a new queue's submits, which retired raw-view textures wait for.
    pub fn add_queue(&self, submitted: &Arc<Submitted>) {
        self.queues.0.lock().unwrap_or_else(|e| e.into_inner()).push(submitted.clone());
    }

    /// What every queue has been given so far.
    fn submitted_now(&self) -> Work {
        self.queues.now()
    }

    /// Brings every mirrored heap's host descriptors up to date with what the title wrote into
    /// it, however it wrote it (the device's view methods, descriptor copies or its own stores),
    /// and with the resources its descriptors name.
    pub fn sync_descriptors(&self) {
        let _scope = owner_scope(Owner::GpuObjects);
        let started = std::time::Instant::now();
        {
            let _placing = super::resource::placing();
            self.chunks.follow_raw_changes(&self.gpu.device, &self.bindless);
        }
        if super::activity::on() {
            let mut last = self.raw_census.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_none_or(|t| t.elapsed() >= super::activity::PERIOD) {
                *last = Some(started);
                let (pages, alone) = self.chunks.raw_census();
                super::activity::raw_pages(pages, alone);
            }
        }
        self.small.sweep();
        let _one = super::activity::timed(super::activity::Count::SyncWaitNs, || self.syncing.lock().unwrap_or_else(|e| e.into_inner()));
        self.raw_views.lock().unwrap_or_else(|e| e.into_inner()).begin_sync();
        let heaps: Vec<_> = {
            let mut list = self.mirrored_heaps.lock().unwrap_or_else(|e| e.into_inner());
            list.retain(|h| h.strong_count() > 0);
            list.iter().filter_map(Weak::upgrade).collect()
        };
        let stale = self.bindless.take_stale();
        let mut pages = Vec::new();
        for heap in &heaps {
            heap.sync(&self.bindless, &stale, &mut pages);
        }
        self.bindless.sync_dynamic(&stale);
        let starved = self.bindless.take_starved();
        if !starved.is_empty() {
            for heap in &heaps {
                heap.sync(&self.bindless, &starved, &mut pages);
            }
            self.bindless.sync_dynamic(&starved);
        }
        self.bindless.take_dynamic();
        let now = self.submitted_now();
        let released = {
            let mut views = self.raw_views.lock().unwrap_or_else(|e| e.into_inner());
            views.stamp(now);
            views.release(finished)
        };
        drop(released);
        self.chunks.settle();
        super::activity::add(super::activity::Count::SyncUs, started.elapsed().as_micros() as u64);
    }

    pub fn new(gpu: Arc<Gpu>, params: CreateDeviceParams, raytracing: bool, edition: Edition) -> Result<Device, Hresult> {
        let null_cb = (|| {
            let mut r = Region::reserve(None, 0x10000, Owner::GpuObjects)?;
            r.commit(0, 0x10000, Protect::ReadWrite)?;
            r.protect(0, 0x10000, Protect::Read)?;
            std::io::Result::Ok(r)
        })()
        .map_err(|_| E_OUTOFMEMORY)?;
        let mut reserved = [0; 16];
        reserved[0] = 1;
        let views = HostViews::new(&gpu.device);
        let bindless = Arc::new(Bindless::new(&gpu.device, HEAP_DESCRIPTORS).map_err(|e| e.code().0)?);
        let frames = Frames::new().map_err(|e| e.code().0)?;
        let queues = Arc::new(Queues::default());
        Ok(Device {
            fields: DeviceFields { null_constant_buffer: null_cb.base(), reserved },
            gpu,
            params,
            raytracing,
            edition,
            lists: Pools::default(),
            chunks: Chunks::new(queues.clone()),
            small: SmallHeaps::default(),
            views,
            bindless,
            frames,
            mirrored_heaps: Mutex::new(Vec::new()),
            syncing: Mutex::new(()),
            fills: Fills::default(),
            raw_views: Mutex::new(RawViews::default()),
            raw_census: Mutex::new(None),
            queues,
            dxgi: OnceLock::new(),
            compute_root: OnceLock::new(),
            graphics_root: OnceLock::new(),
            flatten: OnceLock::new(),
            clamp: OnceLock::new(),
            code: Default::default(),
            host_pipelines: Default::default(),
            page_pools: Default::default(),
            remap: Mutex::new(xsemu_memory::pages::remap),
            queued_remaps: AtomicBool::new(super::pages::queued()),
            unapplied_remaps: Default::default(),
            dropped_remap: Default::default(),
            unplaced: OnceLock::new(),
            _null_constant_buffer: null_cb,
        })
    }
}

type This = *mut Com<Device>;

fn this<'a>(p: This) -> &'a Device {
    // SAFETY: the table only reaches these functions through our device objects.
    unsafe { &(*p).inner }
}

impl Class for Device {
    const IFACE: Iface = Iface::Device;

    /// The DXGI device interfaces: the device's DXGI view, as on the console.
    fn other(me: &ComPtr<Self>, iid: &Guid) -> Option<Unknown> {
        Iface::DxgiDevice.layout().iids.contains(iid).then(|| me.inner.dxgi(me).into())
    }

    fn methods() -> Vec<(&'static str, usize)> {
        vec![
            ("GetNodeCount", get_node_count as *const () as usize),
            ("CheckFeatureSupport", check_feature_support as *const () as usize),
            ("GetDescriptorHandleIncrementSize", descriptor_size as *const () as usize),
            ("GetDeviceRemovedReason", removed_reason as *const () as usize),
            ("GetAdapterLuid", adapter_luid as *const () as usize),
            ("CreateCommandQueue", create_queue as *const () as usize),
            ("CreateCommandQueueX", create_queue_x as *const () as usize),
            ("CreateCommandAllocator", create_allocator as *const () as usize),
            ("CreateCommandList", create_list as *const () as usize),
            ("CreateCommandListX", create_list_x as *const () as usize),
            ("CreateCommandList1", create_list1 as *const () as usize),
            ("CreateFence", create_fence as *const () as usize),
            ("CreateCommittedResource", create_committed as *const () as usize),
            ("CreateCommittedResourceX", create_committed as *const () as usize),
            ("CreatePlacedResourceX", create_placed_x as *const () as usize),
            ("GetResourceAllocationInfo", allocation_info as *const () as usize),
            ("GetCustomHeapProperties", custom_heap_properties as *const () as usize),
            ("GetResourceAllocationInfo1", allocation_info1 as *const () as usize),
            ("GetResourceAllocationInfo2", allocation_info2 as *const () as usize),
            ("GetCopyableFootprints", footprints as *const () as usize),
            ("GetCopyableFootprints1", footprints1 as *const () as usize),
            ("CreateCommittedResource1", create_committed1 as *const () as usize),
            ("CreateCommittedResource2", create_committed2 as *const () as usize),
            ("CreateHeap", create_heap as *const () as usize),
            ("CreateHeap1", create_heap1 as *const () as usize),
            ("CreatePlacedResource", create_placed as *const () as usize),
            ("CreatePlacedResource1", create_placed1 as *const () as usize),
            ("CreateReservedResource", create_reserved as *const () as usize),
            ("CreateReservedResource1", create_reserved1 as *const () as usize),
            ("CreateQueryHeap", create_query_heap as *const () as usize),
            ("CreateCommandSignature", create_command_signature as *const () as usize),
            ("CreateCommittedResource3", create_committed3 as *const () as usize),
            ("CreatePlacedResource2", create_placed2 as *const () as usize),
            ("CreatePlacedResourceX1", create_placed_x1 as *const () as usize),
            ("CreatePlacedRawShaderResourceViewX", create_placed_raw_srv as *const () as usize),
            ("CreatePlacedRawUnorderedAccessViewX", create_placed_raw_uav as *const () as usize),
            ("GetGpuHardwareConfigurationX", hardware_configuration as *const () as usize),
            ("CreateCommandQueue1", create_queue1 as *const () as usize),
            ("EnqueueMakeResident", enqueue_make_resident as *const () as usize),
            ("SetEventOnMultipleFenceCompletion", event_on_fences as *const () as usize),
            ("CreatePipelineLibrary", create_pipeline_library as *const () as usize),
            ("CreateGraphicsPipelineState", super::pipeline::create_graphics as *const () as usize),
            ("CreateGraphicsPipelineStateX", super::pipeline::create_graphics_x as *const () as usize),
            ("CreateComputePipelineState", super::pipeline::create_compute as *const () as usize),
            ("CreateComputePipelineStateX", super::pipeline::create_compute_x as *const () as usize),
            ("CreatePipelineState", super::pipeline::create_from_stream as *const () as usize),
            ("EnumerateMetaCommands", meta_commands as *const () as usize),
            ("DeserializeGraphicsPipelineStateX", super::pipeline::deserialize_graphics_x as *const () as usize),
            ("CreateDerivedGraphicsPipelineStateX", super::pipeline::create_derived_graphics_x as *const () as usize),
            ("DeserializeComputePipelineStateX", super::pipeline::deserialize_compute_x as *const () as usize),
            ("CreateDerivedComputePipelineStateX", super::pipeline::create_derived_compute_x as *const () as usize),
            ("CreateCounterSetX", create_counter_set as *const () as usize),
            ("EnableManualGraphicsTLBInvalidationX", accepted as *const () as usize),
            ("MakeResident", accepted as *const () as usize),
            ("Evict", accepted as *const () as usize),
            ("SetResidencyPriority", accepted as *const () as usize),
            ("SetStablePowerState", accepted as *const () as usize),
            ("SetBackgroundProcessingMode", accepted as *const () as usize),
            ("SetDriverHintX", accepted as *const () as usize),
            ("SetHangCallbacksX", accepted as *const () as usize),
            ("SetDebugFlagsX", accepted as *const () as usize),
            ("GetDebugFlagsX", accepted as *const () as usize),
            ("SetDebugCallbackX", accepted as *const () as usize),
            ("SetDebugErrorFilterX", accepted as *const () as usize),
            ("SetGpuMemoryPriorityX", accepted as *const () as usize),
            ("SetShaderRecompileCallbackX", accepted as *const () as usize),
            ("SetCompileTimeShaderPdbPathX", accepted as *const () as usize),
            ("AddBlobToGpuHangDumpX", accepted as *const () as usize),
            ("EnableLiveDebuggingX", accepted as *const () as usize),
            ("IsLiveDebugServerActiveX", accepted as *const () as usize),
            ("CreateDescriptorHeap", create_descriptor_heap as *const () as usize),
            ("CreateRootSignature", create_root_signature as *const () as usize),
            ("CreateRenderTargetView", create_rtv as *const () as usize),
            ("CreateDepthStencilView", create_dsv as *const () as usize),
            ("CreateConstantBufferView", create_cbv as *const () as usize),
            ("CreateShaderResourceView", create_srv as *const () as usize),
            ("CreateUnorderedAccessView", create_uav as *const () as usize),
            ("CreateSampler", create_sampler as *const () as usize),
            ("CreateSamplerX", create_sampler_x as *const () as usize),
            ("CreateSampler2", create_sampler2 as *const () as usize),
            ("CopyDescriptorsSimple", copy_descriptors_simple as *const () as usize),
            ("CopyDescriptors", copy_descriptors as *const () as usize),
            ("SetFrameIntervalX", set_frame_interval as *const () as usize),
            ("ScheduleFrameEventX", schedule_frame_event as *const () as usize),
            ("WaitFrameEventX", wait_frame_event as *const () as usize),
            ("GetFrameStatisticsX", frame_statistics as *const () as usize),
            ("RegisterPagePoolX", register_page_pool as *const () as usize),
            ("RegisterPagePool2X", register_page_pool2 as *const () as usize),
            ("UnregisterPagePoolX", unregister_page_pool as *const () as usize),
        ]
    }

    fn named(&self, name: &[u16]) {
        name_host(&self.gpu.device, name);
    }
}

/// Gives a host object the title's name, so PIX and debuggers show it.
pub(super) fn name_host<T: windows::core::Interface>(host: &T, name: &[u16]) {
    let mut z = name.to_vec();
    z.push(0);
    if let Ok(o) = host.cast::<windows::Win32::Graphics::Direct3D12::ID3D12Object>() {
        // SAFETY: a NUL-terminated name.
        let _ = unsafe { o.SetName(windows::core::PCWSTR(z.as_ptr())) };
    }
}

unsafe extern "system" fn get_node_count(_: This) -> u32 {
    1
}

/// `CheckFeatureSupport`: the host's answers, in the layouts the console shares with the PC, with
/// ray tracing reported absent while `gpu.raytracing` is off (docs/core/ARCHITECTURE.md, section 8).
unsafe extern "system" fn check_feature_support(p: This, feature: u32, data: *mut c_void, size: u32) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        let d = this(p);
        // SAFETY: the title's buffer of `size` bytes.
        let r = unsafe { d.gpu.device.CheckFeatureSupport(D3D12_FEATURE(feature as i32), data, size) };
        if let Err(e) = r {
            return e.code().0;
        }
        if D3D12_FEATURE(feature as i32) == D3D12_FEATURE_D3D12_OPTIONS5 && !d.raytracing && size >= 12 {
            // SAFETY: the raytracing tier is the u32 at +8, inside the `size` bytes checked above.
            unsafe { *data.cast::<u8>().add(8).cast::<u32>() = 0 };
        }
        S_OK
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CheckFeatureSupport", || {
        format!("p = {:?}, feature = {:?}, data = {:?}, size = {:?}", p, feature, data, size)
    })
}

unsafe extern "system" fn descriptor_size(_: This, kind: u32) -> u32 {
    DESCRIPTOR_SIZES.get(kind as usize).copied().unwrap_or(0)
}

unsafe extern "system" fn removed_reason(p: This) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: a valid host device.
        match unsafe { this(p).gpu.device.GetDeviceRemovedReason() } {
            Ok(()) => S_OK,
            Err(e) => e.code().0,
        }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::GetDeviceRemovedReason", || format!("p = {:?}", p))
}

/// An 8-byte struct return: in RAX, as a plain C function returns it.
unsafe extern "system" fn adapter_luid(p: This) -> u64 {
    let l = this(p).gpu.luid;
    u64::from(l.LowPart) | (l.HighPart as u32 as u64) << 32
}

/// A new reference to the device a method was called on, for the objects it makes.
fn me(p: This) -> ComPtr<Device> {
    // SAFETY: `p` is our live device.
    unsafe { ComPtr::from_title(p.cast()) }.expect("our device")
}

fn made<T: Class>(object: windows::core::Result<T>, iid: *const Guid, out: *mut *mut c_void) -> Hresult {
    match object {
        // SAFETY: the title's IID and out pointer.
        Ok(o) => unsafe { hand_out(o, iid, out) },
        Err(e) => e.code().0,
    }
}

unsafe extern "system" fn create_queue(p: This, desc: *const QueueDesc, iid: *const Guid, out: *mut *mut c_void) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the title's description, or null.
        let Some(d) = (unsafe { desc.as_ref() }) else { return E_INVALIDARG };
        let Some(kind) = Kind::of_queue(d.kind) else { return E_INVALIDARG };
        made(Queue::new(me(p), kind, d.kind, d.flags, d.priority), iid, out)
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateCommandQueue", || {
        format!(
            "p = {:?}, desc = {:?}, iid = {:?}, out = {:?}",
            p,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

unsafe extern "system" fn create_queue_x(p: This, desc: *const QueueDescX, iid: *const Guid, out: *mut *mut c_void) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the title's description, or null.
        let Some(d) = (unsafe { desc.as_ref() }) else { return E_INVALIDARG };
        let Some(kind) = Kind::of_queue(d.kind) else { return E_INVALIDARG };
        made(Queue::new(me(p), kind, d.kind, d.flags, 0), iid, out)
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateCommandQueueX", || {
        format!(
            "p = {:?}, desc = {:?}, iid = {:?}, out = {:?}",
            p,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

unsafe extern "system" fn create_allocator(p: This, kind: u32, iid: *const Guid, out: *mut *mut c_void) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        let Some(kind) = Kind::from_console(kind) else { return E_INVALIDARG };
        made(Allocator::new(me(p), kind), iid, out)
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateCommandAllocator", || {
        format!("p = {:?}, kind = {:?}, iid = {:?}, out = {:?}", p, kind, (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }), out)
    })
}

/// A list of `kind`, recording on `allocator` when there is one.
fn new_list(p: This, kind: u32, allocator: *mut c_void, pipeline: *mut c_void, iid: *const Guid, out: *mut *mut c_void) -> Hresult {
    let Some(kind) = Kind::from_console(kind) else { return E_INVALIDARG };
    // SAFETY: the title's pipeline pointer, or null.
    let Ok(pipeline) = (unsafe { super::list::initial_pipeline(pipeline) }) else { return E_INVALIDARG };
    let device = me(p);
    let allocator = if allocator.is_null() {
        None
    } else {
        // SAFETY: the title's allocator pointer.
        match unsafe { ComPtr::<Allocator>::from_title(allocator) } {
            Some(a) => Some(a),
            None => return E_INVALIDARG,
        }
    };
    let start = |rec: &super::list::Recorder| allocator.map_or(S_OK, |a| rec.reset(a, pipeline));
    // SAFETY: the title's IID and out pointer.
    unsafe {
        if kind == Kind::Dma {
            let l = DmaList::new(device);
            let hr = start(&l.rec);
            if hr < 0 { hr } else { hand_out(l, iid, out) }
        } else {
            let l = GraphicsList::new(device, kind);
            let hr = start(&l.rec);
            if hr < 0 { hr } else { hand_out(l, iid, out) }
        }
    }
}

unsafe extern "system" fn create_list(
    p: This,
    _node_mask: u32,
    kind: u32,
    allocator: *mut c_void,
    pipeline: *mut c_void,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        if allocator.is_null() {
            return E_INVALIDARG;
        }
        new_list(p, kind, allocator, pipeline, iid, out)
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateCommandList", || {
        format!(
            "p = {:?}, node_mask = {:?}, kind = {:?}, allocator = {:?}, pipeline = {:?}, iid = {:?}, out = {:?}",
            p,
            _node_mask,
            kind,
            allocator,
            pipeline,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

/// `CreateCommandListX`'s description: type, console list flags, node mask, barrier batch size.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ListDescX {
    pub kind: u32,
    pub flags: u32,
    pub node_mask: u32,
    pub barrier_batch: u32,
}

unsafe extern "system" fn create_list_x(
    p: This,
    desc: *const ListDescX,
    allocator: *mut c_void,
    pipeline: *mut c_void,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the title's description, or null.
        let Some(d) = (unsafe { desc.as_ref() }) else { return E_INVALIDARG };
        if allocator.is_null() {
            return E_INVALIDARG;
        }
        new_list(p, d.kind, allocator, pipeline, iid, out)
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateCommandListX", || {
        format!(
            "p = {:?}, desc = {:?}, allocator = {:?}, pipeline = {:?}, iid = {:?}, out = {:?}",
            p,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            allocator,
            pipeline,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

/// `CreateCommandList1`: a list made closed, with no allocator yet.
unsafe extern "system" fn create_list1(
    p: This,
    _node_mask: u32,
    kind: u32,
    _flags: u32,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult { new_list(p, kind, std::ptr::null_mut(), std::ptr::null_mut(), iid, out) })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateCommandList1", || {
        format!(
            "p = {:?}, node_mask = {:?}, kind = {:?}, flags = {:?}, iid = {:?}, out = {:?}",
            p,
            _node_mask,
            kind,
            _flags,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

unsafe extern "system" fn create_fence(p: This, initial: u64, flags: u32, iid: *const Guid, out: *mut *mut c_void) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult { made(Fence::new(me(p), initial, flags), iid, out) })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateFence", || {
        format!(
            "p = {:?}, initial = {:?}, flags = {:?}, iid = {:?}, out = {:?}",
            p,
            initial,
            flags,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

fn hand_resource(r: windows::core::Result<Resource>, iid: *const Guid, out: *mut *mut c_void) -> Hresult {
    match r {
        Ok(r) => {
            let r = ComPtr::new(r);
            if !register(&r) {
                return E_OUTOFMEMORY;
            }
            if out.is_null() {
                return super::com::S_FALSE;
            }
            // SAFETY: the title's IID and out pointer.
            unsafe { r.query(iid, out) }
        }
        Err(e) => {
            eprintln!("xsemu-core: d3d12_xs: resource creation failed: {e}");
            e.code().0
        }
    }
}

/// `CreateCommittedResource` and `CreateCommittedResourceX`: the same shape; the console's 0x40-byte
/// description starts with the PC's 0x38 bytes (its DCC options sit in the PC's tail padding and
/// are the console's own).
unsafe extern "system" fn create_committed(
    p: This,
    heap: *const D3D12_HEAP_PROPERTIES,
    heap_flags: u32,
    desc: *const D3D12_RESOURCE_DESC,
    state: u32,
    clear: *const D3D12_CLEAR_VALUE,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the title's descriptions, or null.
        let (Some(heap), Some(desc)) = (unsafe { heap.as_ref() }, unsafe { desc.as_ref() }) else { return E_INVALIDARG };
        // SAFETY: as above.
        let clear = unsafe { clear.as_ref() };
        let in_title_memory = || allocation(p, desc);
        hand_resource(
            Resource::committed(me(p), *heap, D3D12_HEAP_FLAGS(heap_flags as i32), *desc, state, clear, in_title_memory),
            iid,
            out,
        )
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateCommittedResource/CreateCommittedResourceX", || {
        format!(
            "p = {:?}, heap = {:?}, heap_flags = {:?}, desc = {:?}, state = {:?}, clear = {:?}, iid = {:?}, out = {:?}",
            p,
            (!heap.is_null()).then(|| unsafe { heap.read_unaligned() }),
            heap_flags,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            state,
            clear,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

/// `CreatePlacedResourceX(address, desc, state, clear, iid, out)`: a resource at a title address.
unsafe extern "system" fn create_placed_x(
    p: This,
    address: u64,
    desc: *const D3D12_RESOURCE_DESC,
    state: u32,
    clear: *const D3D12_CLEAR_VALUE,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the title's description, or null.
        let Some(desc) = (unsafe { desc.as_ref() }) else { return E_INVALIDARG };
        if address == 0 {
            return E_INVALIDARG;
        }
        // SAFETY: as above.
        let clear = unsafe { clear.as_ref() };
        let _placing = super::resource::placing();
        hand_resource(Resource::placed_at(me(p), address, *desc, state, clear), iid, out)
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreatePlacedResourceX", || {
        format!(
            "p = {:?}, address = {:?}, desc = {:?}, state = {:?}, clear = {:?}, iid = {:?}, out = {:?}",
            p,
            address,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            state,
            clear,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

/// `GetResourceAllocationInfo`, a 16-byte struct return: the caller's buffer comes first, then the
/// device (the C rule). The resources one after another, as [`allocation_info_each`] lays them.
unsafe extern "system" fn allocation_info(
    ret: *mut D3D12_RESOURCE_ALLOCATION_INFO,
    p: This,
    _visible: u32,
    count: u32,
    descs: *const D3D12_RESOURCE_DESC,
) -> *mut D3D12_RESOURCE_ALLOCATION_INFO {
    allocation_info_each(ret, p, &title_descs(count, descs.cast(), size_of::<D3D12_RESOURCE_DESC>()), std::ptr::null_mut())
}

/// One resource's size and alignment in title memory. A texture takes the console's layout
/// ([`states::texture_surface`]), which the title's own data is tiled for; a buffer, and a texture
/// whose layout family the Core hasn't checked against the console, take the host's, the latter
/// logged under `gpu.log_failures`. A multisampled texture outside the console layouts the Core
/// models takes the host's by policy, noted rather than failed: the GPU alone reads and writes its
/// samples (the Core never fills one from title memory), and the host's size is what the Core
/// places there. A depth-stencil texture outside those layouts takes its planes' size
/// ([`states::depth_stencil_size`]): the host's packs depth and stencil into one wider format, and
/// titles that size their pools by the console's answer overrun them on the host's.
fn allocation(p: This, d: &D3D12_RESOURCE_DESC) -> (u64, u64) {
    if d.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER {
        let desc = console_desc(d);
        match states::texture_surface(desc) {
            Ok(surface) => return (surface.size(), surface.alignment()),
            Err(_) if let Some(sized) = states::depth_stencil_size(desc) => return sized,
            Err(super::com::E_NOTIMPL) if d.SampleDesc.Count > 1 => {
                super::failures::noted("ID3D12Device::GetResourceAllocationInfo (a GPU-only multisampled texture, host-sized)", || {
                    format!("{desc:?}")
                });
            }
            Err(hr) => {
                super::failures::failed(hr, "ID3D12Device::GetResourceAllocationInfo", || format!("{desc:?}, the host's size instead"));
            }
        }
    }
    let host = host_desc(d, true, |f| this(p).bindless.typed_uav(f));
    // SAFETY: a valid device and description.
    let i = unsafe { this(p).gpu.device.GetResourceAllocationInfo(0, &[host]) };
    (i.SizeInBytes, i.Alignment)
}

/// `GetCustomHeapProperties(node mask, heap type)`, a 20-byte struct return (the C rule, as
/// above): the custom heap a standard one is, on the console.
unsafe extern "system" fn custom_heap_properties(
    ret: *mut D3D12_HEAP_PROPERTIES,
    _: This,
    _node_mask: u32,
    kind: u32,
) -> *mut D3D12_HEAP_PROPERTIES {
    let props = match states::custom_heap_properties(kind) {
        Some((page, pool)) => D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY(page as i32),
            MemoryPoolPreference: D3D12_MEMORY_POOL(pool as i32),
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
        },
        None => {
            eprintln!("xsemu-core: d3d12_xs: GetCustomHeapProperties of heap type {kind}, which isn't default, upload or readback");
            D3D12_HEAP_PROPERTIES::default()
        }
    };
    // SAFETY: the caller's return buffer.
    unsafe { ret.write(props) };
    ret
}

/// Methods with nothing to do on the host, answering 0: S_OK for those returning a result, no
/// flags for `GetDebugFlagsX`, false for `IsLiveDebugServerActiveX`. Residency (title memory is
/// always resident), power and background processing, and the console's debugging, hang and
/// driver-hint hooks.
unsafe extern "system" fn accepted(_: This) -> u64 {
    0
}

/// Methods whose work has no host form and whose callers fall back without it: precompiled
/// console pipelines (titles then create them from shaders) and performance counter sets.
/// `RegisterPagePoolX(base, pages, handle out)`: a pool of 64 KiB pages the queue's page remaps
/// take pages from; its handle is its base.
unsafe extern "system" fn register_page_pool(p: This, base: u64, pages: u32, out: *mut u64) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let _scope = owner_scope(Owner::GpuObjects);
        let Some(handle) = this(p).page_pools.register(base, pages) else { return E_INVALIDARG };
        this(p).fills.forget_pool(handle);
        // SAFETY: the title's out pointer, checked above.
        unsafe { out.write_unaligned(handle) };
        S_OK
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::RegisterPagePoolX", || {
        format!("p = {:?}, base = {:#x}, pages = {:?}, out = {:?}", p, base, pages, out)
    })
}

/// `RegisterPagePool2X(base, pages, flags, handle out)`: the flags change nothing a host remap does.
unsafe extern "system" fn register_page_pool2(p: This, base: u64, pages: u32, _flags: u32, out: *mut u64) -> Hresult {
    // SAFETY: RegisterPagePoolX's arguments, passed on.
    unsafe { register_page_pool(p, base, pages, out) }
}

unsafe extern "system" fn unregister_page_pool(p: This, handle: u64) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        if !this(p).page_pools.unregister(handle) {
            return E_INVALIDARG;
        }
        this(p).fills.forget_pool(handle);
        S_OK
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::UnregisterPagePoolX", || format!("p = {:?}, handle = {:#x}", p, handle))
}

/// `CreateCounterSetX(desc, iid, out)`: the console GPU's performance counters, which the host doesn't have.
unsafe extern "system" fn create_counter_set(p: *mut Com<Device>, desc: *const c_void, iid: *const Guid, out: *mut *mut c_void) -> Hresult {
    if !out.is_null() {
        // SAFETY: the title's out pointer.
        unsafe { *out = std::ptr::null_mut() };
    }
    super::failures::failed(E_NOTIMPL, "ID3D12Device::CreateCounterSetX", || {
        format!("p = {:?}, desc = {:?}, iid = {:?}, out = {:?}", p, desc, super::pipeline::iid_of(iid), out)
    })
}

/// `CreateCommittedResource3(heap, flags, desc1, layout, clear, session, castable count,
/// castable formats, iid, out)`: as `CreateCommittedResource`, starting in the state its layout
/// allows.
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn create_committed3(
    p: This,
    heap: *const D3D12_HEAP_PROPERTIES,
    heap_flags: u32,
    desc: *const ResourceDesc1,
    layout: u32,
    clear: *const D3D12_CLEAR_VALUE,
    _session: *mut c_void,
    _castable_count: u32,
    _castable: *const u32,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the description starts with the PC's.
        unsafe { create_committed(p, heap, heap_flags, desc.cast(), states::state_of_layout(layout), clear, iid, out) }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateCommittedResource3", || {
        format!(
            "p = {:?}, heap = {:?}, heap_flags = {:?}, desc = {:?}, layout = {:?}, clear = {:?}, session = {:?}, castable_count = {:?}, castable = {:?}, iid = {:?}, out = {:?}",
            p,
            (!heap.is_null()).then(|| unsafe { heap.read_unaligned() }),
            heap_flags,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            layout,
            clear,
            _session,
            _castable_count,
            _castable,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

/// `CreatePlacedResource2(heap, offset, desc1, layout, clear, castable count, castable formats,
/// iid, out)`.
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn create_placed2(
    p: This,
    heap: *mut c_void,
    offset: u64,
    desc: *const ResourceDesc1,
    layout: u32,
    clear: *const D3D12_CLEAR_VALUE,
    _castable_count: u32,
    _castable: *const u32,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the description starts with the PC's.
        unsafe { create_placed(p, heap, offset, desc.cast(), states::state_of_layout(layout), clear, iid, out) }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreatePlacedResource2", || {
        format!(
            "p = {:?}, heap = {:?}, offset = {:?}, desc = {:?}, layout = {:?}, clear = {:?}, castable_count = {:?}, castable = {:?}, iid = {:?}, out = {:?}",
            p,
            heap,
            offset,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            layout,
            clear,
            _castable_count,
            _castable,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

/// `CreatePlacedResourceX1(address, desc1, layout, clear, iid, out)`.
unsafe extern "system" fn create_placed_x1(
    p: This,
    address: u64,
    desc: *const ResourceDesc1,
    layout: u32,
    clear: *const D3D12_CLEAR_VALUE,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the description starts with the PC's.
        unsafe { create_placed_x(p, address, desc.cast(), states::state_of_layout(layout), clear, iid, out) }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreatePlacedResourceX1", || {
        format!(
            "p = {:?}, address = {:?}, desc = {:?}, layout = {:?}, clear = {:?}, iid = {:?}, out = {:?}",
            p,
            address,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            layout,
            clear,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

/// A placed raw view's description: the PC's view description, then the title GPU address the
/// view's resource starts at.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PlacedRaw<T> {
    pub view: T,
    pub address: u64,
}

const _: () = assert!(std::mem::offset_of!(PlacedRaw<SrvDesc>, address) == 40);
const _: () = assert!(std::mem::offset_of!(PlacedRaw<UavDesc>, address) == 40);

/// The resource a placed raw view sees: the title's description at the title's address. A buffer's pages are kept in
/// the address directory with no resource; a texture is backed by a texture of the Core's at that address (made once
/// per address and description, retired once another is made at its address and released when the GPU is past it:
/// `rawviews`) so the descriptor mirror finds a host texture there as for any other view.
///
/// # Safety
/// `desc` is null or points to a resource description.
unsafe fn placed_viewed(p: This, desc: *const D3D12_RESOURCE_DESC, address: u64) -> Option<Viewed> {
    // SAFETY: the caller's contract.
    let d = unsafe { read_desc(desc) }?;
    if address != 0 {
        this(p).raw_backing(me(p), &d, address);
    }
    Some(super::resource::viewed_at(&d, address))
}

/// `CreatePlacedRawShaderResourceViewX(resource desc, {view desc, address}, handle)`: a view of
/// title memory with no resource object.
unsafe extern "system" fn create_placed_raw_srv(
    p: This,
    resource: *const D3D12_RESOURCE_DESC,
    desc: *const PlacedRaw<SrvDesc>,
    handle: u64,
) {
    // SAFETY: the title's arguments, in the method's shape.
    let Some(d) = (unsafe { read_desc(desc) }) else { return };
    // SAFETY: as above.
    unsafe { put(handle, views::srv(placed_viewed(p, resource, d.address).as_ref(), Some(&d.view))) }
}

unsafe extern "system" fn create_placed_raw_uav(
    p: This,
    resource: *const D3D12_RESOURCE_DESC,
    desc: *const PlacedRaw<UavDesc>,
    handle: u64,
) {
    // SAFETY: the title's arguments, in the method's shape.
    let Some(d) = (unsafe { read_desc(desc) }) else { return };
    // SAFETY: as above.
    unsafe { put(handle, views::uav(placed_viewed(p, resource, d.address).as_ref(), Some(&d.view))) }
}

/// The console's `GPU_HARDWARE_CONFIGURATION`: the GPU clock and the hardware version.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardwareConfiguration {
    pub frequency: u64,
    pub version: u32,
    _pad: u32,
}

/// The Series S, the console profile the Core presents: its GPU's public clock (1.565 GHz) and
/// its hardware version.
pub const SERIES_S: HardwareConfiguration = HardwareConfiguration { frequency: 1_565_000_000, version: 4, _pad: 0 };

unsafe extern "system" fn hardware_configuration(_: This, out: *mut HardwareConfiguration) {
    if !out.is_null() {
        // SAFETY: the title's out pointer.
        unsafe { out.write_unaligned(SERIES_S) };
    }
}

/// `CreateCommandQueue1(desc, creator, iid, out)`: the creator only groups work in the host's
/// scheduling, which the Core doesn't use.
unsafe extern "system" fn create_queue1(
    p: This,
    desc: *const QueueDesc,
    _creator: *const Guid,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the same arguments without the creator.
        unsafe { create_queue(p, desc, iid, out) }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateCommandQueue1", || {
        format!(
            "p = {:?}, desc = {:?}, creator = {:?}, iid = {:?}, out = {:?}",
            p,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            (!_creator.is_null()).then(|| unsafe { _creator.read_unaligned() }),
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

/// `EnqueueMakeResident(flags, count, objects, fence, value)`: title memory is always resident,
/// so the fence is signalled at once.
unsafe extern "system" fn enqueue_make_resident(
    _arg0: This,
    _flags: u32,
    _count: u32,
    _objects: *const *mut c_void,
    fence: *mut c_void,
    value: u64,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the title's fence, or null.
        if unsafe { super::fence::signal_from_cpu(fence, value) } { S_OK } else { E_INVALIDARG }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::EnqueueMakeResident", || {
        format!(
            "arg0 = {:?}, flags = {:?}, count = {:?}, objects = {:?}, fence = {:?}, value = {:?}",
            _arg0, _flags, _count, _objects, fence, value
        )
    })
}

/// `SetEventOnMultipleFenceCompletion(fences, values, count, flags, event)`: the host's, on the
/// host fences behind the title's.
unsafe extern "system" fn event_on_fences(
    p: This,
    fences: *const *mut c_void,
    values: *const u64,
    count: u32,
    flags: u32,
    event: *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        if count == 0 {
            return S_OK;
        }
        if fences.is_null() || values.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: the title's arrays of `count` entries.
        let (raws, values) =
            unsafe { (std::slice::from_raw_parts(fences, count as usize), std::slice::from_raw_parts(values, count as usize)) };
        let _scope = owner_scope(Owner::GpuObjects);
        let Some(host) = raws
            .iter()
            // SAFETY: the title's fences.
            .map(|&f| unsafe { downcast::<Fence>(f) }.map(|f| Some(f.inner.host.clone())))
            .collect::<Option<Vec<_>>>()
        else {
            return E_INVALIDARG;
        };
        let Ok(d1) = this(p).gpu.device.cast::<ID3D12Device1>() else { return E_NOTIMPL };
        // SAFETY: valid host fences and the title's event handle (a host handle) or null.
        match unsafe {
            d1.SetEventOnMultipleFenceCompletion(
                host.as_ptr(),
                values.as_ptr(),
                count,
                D3D12_MULTIPLE_FENCE_WAIT_FLAGS(flags as i32),
                HANDLE(event),
            )
        } {
            Ok(()) => S_OK,
            Err(e) => e.code().0,
        }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::SetEventOnMultipleFenceCompletion", || {
        format!("p = {:?}, fences = {:?}, values = {:?}, count = {:?}, flags = {:?}, event = {:?}", p, fences, values, count, flags, event)
    })
}

/// `CreatePipelineLibrary(blob, size, iid, out)`: unsupported, as on a PC driver without
/// pipeline libraries; titles then create their pipelines one by one.
unsafe extern "system" fn create_pipeline_library(
    _arg0: This,
    _blob: *const c_void,
    _size: usize,
    _iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        if !out.is_null() {
            // SAFETY: the title's out pointer.
            unsafe { *out = std::ptr::null_mut() };
        }
        DXGI_ERROR_UNSUPPORTED
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreatePipelineLibrary", || {
        format!(
            "arg0 = {:?}, blob = {:?}, size = {:?}, iid = {:?}, out = {:?}",
            _arg0,
            _blob,
            _size,
            (!_iid.is_null()).then(|| unsafe { _iid.read_unaligned() }),
            out
        )
    })
}

/// `EnumerateMetaCommands(count, descs)`: there are none.
unsafe extern "system" fn meta_commands(_arg0: This, count: *mut u32, _descs: *mut c_void) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        if count.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: the title's out pointer.
        unsafe { *count = 0 };
        S_OK
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::EnumerateMetaCommands", || {
        format!("arg0 = {:?}, count = {:?}, descs = {:?}", _arg0, count, _descs)
    })
}

/// The console's `D3D12_RESOURCE_DESC1`: the PC's 56-byte description, then the sampler
/// feedback mip region the Core doesn't use (72 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ResourceDesc1 {
    pub desc: D3D12_RESOURCE_DESC,
    pub mip_region: [u32; 3],
    _pad: std::mem::MaybeUninit<u32>,
}

const _: () = assert!(size_of::<ResourceDesc1>() == 72);

fn title_descs(count: u32, descs: *const u8, stride: usize) -> Vec<D3D12_RESOURCE_DESC> {
    let _scope = owner_scope(Owner::GpuObjects);
    if descs.is_null() {
        return Vec::new();
    }
    (0..count as usize)
        // SAFETY: the title's array of `count` descriptions `stride` bytes apart, each starting
        // with the PC's description.
        .map(|i| unsafe { descs.add(i * stride).cast::<D3D12_RESOURCE_DESC>().read_unaligned() })
        .collect()
}

/// `GetResourceAllocationInfo1`/`2`: the resources one after another, each at its own alignment,
/// as D3D12 lays them out; each one's offset and size in `each` when given, each sized by
/// [`allocation`].
fn allocation_info_each(
    ret: *mut D3D12_RESOURCE_ALLOCATION_INFO,
    p: This,
    descs: &[D3D12_RESOURCE_DESC],
    each: *mut D3D12_RESOURCE_ALLOCATION_INFO1,
) -> *mut D3D12_RESOURCE_ALLOCATION_INFO {
    let _scope = owner_scope(Owner::GpuObjects);
    let (laid, info) = lay_out(descs.iter().map(|d| allocation(p, d)));
    if !each.is_null() {
        // SAFETY: the title's array of one entry per description.
        unsafe { std::ptr::copy_nonoverlapping(laid.as_ptr(), each, laid.len()) };
    }
    // SAFETY: the caller's return buffer.
    unsafe { ret.write(info) };
    ret
}

/// Resources of (size, alignment) placed in order, each at the next offset its alignment allows;
/// the whole is as aligned as the most aligned one, its size padded to that alignment. A resource the host can't make (size
/// `u64::MAX`) makes the whole `u64::MAX`, as D3D12 answers.
fn lay_out(infos: impl Iterator<Item = (u64, u64)>) -> (Vec<D3D12_RESOURCE_ALLOCATION_INFO1>, D3D12_RESOURCE_ALLOCATION_INFO) {
    let (mut end, mut alignment, mut failed) = (0u64, 0u64, false);
    let laid = infos
        .map(|(size, align)| {
            failed |= size == u64::MAX;
            let offset = end.checked_next_multiple_of(align.max(1)).unwrap_or(u64::MAX);
            end = offset.saturating_add(size);
            alignment = alignment.max(align);
            D3D12_RESOURCE_ALLOCATION_INFO1 { Offset: offset, Alignment: align, SizeInBytes: size }
        })
        .collect();
    let size = if failed { u64::MAX } else { end.checked_next_multiple_of(alignment.max(1)).unwrap_or(u64::MAX) };
    (laid, D3D12_RESOURCE_ALLOCATION_INFO { SizeInBytes: size, Alignment: alignment })
}

unsafe extern "system" fn allocation_info1(
    ret: *mut D3D12_RESOURCE_ALLOCATION_INFO,
    p: This,
    _visible: u32,
    count: u32,
    descs: *const D3D12_RESOURCE_DESC,
    each: *mut D3D12_RESOURCE_ALLOCATION_INFO1,
) -> *mut D3D12_RESOURCE_ALLOCATION_INFO {
    allocation_info_each(ret, p, &title_descs(count, descs.cast(), size_of::<D3D12_RESOURCE_DESC>()), each)
}

unsafe extern "system" fn allocation_info2(
    ret: *mut D3D12_RESOURCE_ALLOCATION_INFO,
    p: This,
    _visible: u32,
    count: u32,
    descs: *const ResourceDesc1,
    each: *mut D3D12_RESOURCE_ALLOCATION_INFO1,
) -> *mut D3D12_RESOURCE_ALLOCATION_INFO {
    allocation_info_each(ret, p, &title_descs(count, descs.cast(), size_of::<ResourceDesc1>()), each)
}

/// `GetCopyableFootprints`: the host's footprints of the host's form of the resource, which is
/// what the Core's copies between buffers and textures use; any out array may be null. A texture stored in a wider
/// format than its own ([`super::resource::rendered_as`]) has its own format's footprints, the bytes the title lays
/// out (worked out for a plain format of its element size, which every host takes), and copies of it to buffers are
/// refused; so does the console's `D16_UNORM_S8_UINT` ([`depth_and_stencil_footprints`]).
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn footprints(
    p: This,
    desc: *const D3D12_RESOURCE_DESC,
    first: u32,
    count: u32,
    base: u64,
    layouts: *mut D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    rows: *mut u32,
    row_bytes: *mut u64,
    total: *mut u64,
) {
    // SAFETY: the title's description, or null.
    let Some(desc) = (unsafe { desc.as_ref() }) else { return };
    let mut host = host_desc(desc, true, |f| this(p).bindless.typed_uav(f));
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER && desc.Format.0 as u32 == crate::formats::dxgi::D16_UNORM_S8_UINT {
        let out = Footprints { layouts, rows, row_bytes, total };
        // SAFETY: the caller's out arrays of `count` entries, each optional.
        return unsafe { depth_and_stencil_footprints(&this(p).gpu.device, &host, desc, first, count, base, out) };
    }
    let stored = super::resource::rendered_as(desc).is_some();
    if stored {
        host = D3D12_RESOURCE_DESC {
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(stand_in(desc.Format.0 as u32) as i32),
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..host
        };
    }
    // SAFETY: a valid device; the title's out arrays of `count` entries, each optional.
    unsafe {
        this(p).gpu.device.GetCopyableFootprints(
            &host,
            first,
            count,
            base,
            (!layouts.is_null()).then_some(layouts),
            (!rows.is_null()).then_some(rows),
            (!row_bytes.is_null()).then_some(row_bytes),
            (!total.is_null()).then_some(total),
        )
    }
    if stored && !layouts.is_null() {
        // SAFETY: the title's out array of `count` entries, just written.
        for l in unsafe { std::slice::from_raw_parts_mut(layouts, count as usize) } {
            l.Footprint.Format = desc.Format;
        }
    }
}

/// `GetCopyableFootprints`' out arrays, each optional.
struct Footprints {
    layouts: *mut D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    rows: *mut u32,
    row_bytes: *mut u64,
    total: *mut u64,
}

/// The footprints of the console's `D16_UNORM_S8_UINT`, the bytes the title lays out: its depth plane's subresources
/// with 2-byte elements, then its stencil plane's with 1-byte ones (worked out for `R16_UINT` and `R8_UINT`), each
/// at the next placement boundary after the one before. `host` is the host's form of `desc`, for its layout.
///
/// # Safety
/// `out`'s arrays hold `count` entries each, or are null.
unsafe fn depth_and_stencil_footprints(
    gpu: &ID3D12Device,
    host: &D3D12_RESOURCE_DESC,
    desc: &D3D12_RESOURCE_DESC,
    first: u32,
    count: u32,
    base: u64,
    out: Footprints,
) {
    let extent = desc.Width.max(u64::from(desc.Height)).max(1);
    let mips = if desc.MipLevels == 0 { extent.ilog2() + 1 } else { u32::from(desc.MipLevels) };
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(desc.DepthOrArraySize).max(1) };
    let per_plane = mips * slices;
    let mut end = base;
    for k in 0..count {
        let i = first + k;
        let format = if i < per_plane { 57 } else { 62 };
        let plane = D3D12_RESOURCE_DESC {
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(format),
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..*host
        };
        let mut layout = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let (mut rows, mut row_bytes, mut bytes) = (0u32, 0u64, 0u64);
        let at = end.next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT));
        // SAFETY: a valid device and description, and out values of one entry each.
        unsafe {
            gpu.GetCopyableFootprints(
                &plane,
                i % per_plane,
                1,
                at,
                Some(&mut layout),
                Some(&mut rows),
                Some(&mut row_bytes),
                Some(&mut bytes),
            )
        };
        layout.Footprint.Format = desc.Format;
        // SAFETY: the caller's arrays of `count` entries, each optional.
        unsafe {
            if !out.layouts.is_null() {
                out.layouts.add(k as usize).write(layout);
            }
            if !out.rows.is_null() {
                out.rows.add(k as usize).write(rows);
            }
            if !out.row_bytes.is_null() {
                out.row_bytes.add(k as usize).write(row_bytes);
            }
        }
        end = if bytes == u64::MAX { u64::MAX } else { at.saturating_add(bytes) };
    }
    if !out.total.is_null() {
        // SAFETY: the caller's out value.
        unsafe { out.total.write(if end == u64::MAX { u64::MAX } else { end - base }) };
    }
}

/// The plain format whose footprints a [`super::resource::rendered_as`] texture's own format `dxgi` has: one of its
/// element's size, `R16_UINT` or `R32_UINT`.
fn stand_in(dxgi: u32) -> u32 {
    if crate::formats::dxgi::format(dxgi).is_some_and(|f| f.bytes == 2) { 57 } else { 42 }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn footprints1(
    p: This,
    desc: *const ResourceDesc1,
    first: u32,
    count: u32,
    base: u64,
    layouts: *mut D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    rows: *mut u32,
    row_bytes: *mut u64,
    total: *mut u64,
) {
    // SAFETY: the title's description, or null; the same shape after it.
    unsafe { footprints(p, desc.cast(), first, count, base, layouts, rows, row_bytes, total) }
}

/// `CreateCommittedResource1(heap, flags, desc, state, clear, protected session, iid, out)`: no
/// protected sessions on the console.
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn create_committed1(
    p: This,
    heap: *const D3D12_HEAP_PROPERTIES,
    heap_flags: u32,
    desc: *const D3D12_RESOURCE_DESC,
    state: u32,
    clear: *const D3D12_CLEAR_VALUE,
    _session: *mut c_void,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the same arguments without the session.
        unsafe { create_committed(p, heap, heap_flags, desc, state, clear, iid, out) }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateCommittedResource1", || {
        format!(
            "p = {:?}, heap = {:?}, heap_flags = {:?}, desc = {:?}, state = {:?}, clear = {:?}, session = {:?}, iid = {:?}, out = {:?}",
            p,
            (!heap.is_null()).then(|| unsafe { heap.read_unaligned() }),
            heap_flags,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            state,
            clear,
            _session,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

/// `CreateCommittedResource2`: as `1`, with the 72-byte description.
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn create_committed2(
    p: This,
    heap: *const D3D12_HEAP_PROPERTIES,
    heap_flags: u32,
    desc: *const ResourceDesc1,
    state: u32,
    clear: *const D3D12_CLEAR_VALUE,
    _session: *mut c_void,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the description starts with the PC's.
        unsafe { create_committed(p, heap, heap_flags, desc.cast(), state, clear, iid, out) }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateCommittedResource2", || {
        format!(
            "p = {:?}, heap = {:?}, heap_flags = {:?}, desc = {:?}, state = {:?}, clear = {:?}, session = {:?}, iid = {:?}, out = {:?}",
            p,
            (!heap.is_null()).then(|| unsafe { heap.read_unaligned() }),
            heap_flags,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            state,
            clear,
            _session,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

unsafe extern "system" fn create_heap(p: This, desc: *const D3D12_HEAP_DESC, iid: *const Guid, out: *mut *mut c_void) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the title's description, or null.
        let Some(desc) = (unsafe { desc.as_ref() }) else { return E_INVALIDARG };
        match Heap::new(me(p), *desc) {
            // SAFETY: the title's IID and out pointer.
            Ok(h) => unsafe { hand_out(h, iid, out) },
            Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => E_INVALIDARG,
            Err(e) => {
                eprintln!("xsemu-core: d3d12_xs: a heap of {:#x} bytes: {e}", desc.SizeInBytes);
                E_OUTOFMEMORY
            }
        }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateHeap", || {
        format!(
            "p = {:?}, desc = {:?}, iid = {:?}, out = {:?}",
            p,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

unsafe extern "system" fn create_heap1(
    p: This,
    desc: *const D3D12_HEAP_DESC,
    _session: *mut c_void,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the same arguments without the session.
        unsafe { create_heap(p, desc, iid, out) }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateHeap1", || {
        format!(
            "p = {:?}, desc = {:?}, session = {:?}, iid = {:?}, out = {:?}",
            p,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            _session,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

/// `CreatePlacedResource(heap, offset, desc, state, clear, iid, out)`: a resource at the heap's
/// title memory from `offset`.
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn create_placed(
    p: This,
    heap: *mut c_void,
    offset: u64,
    desc: *const D3D12_RESOURCE_DESC,
    state: u32,
    clear: *const D3D12_CLEAR_VALUE,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the title's heap pointer and description, or null.
        let (Some(heap), Some(desc)) = (unsafe { downcast::<Heap>(heap) }, unsafe { desc.as_ref() }) else { return E_INVALIDARG };
        let bytes = allocation(p, desc).0;
        let Some(address) = heap.inner.address(offset, bytes) else {
            eprintln!("xsemu-core: d3d12_xs: a placed resource of {bytes:#x} bytes at {offset:#x} is past its heap's end");
            return E_INVALIDARG;
        };
        // SAFETY: the title's clear value, or null.
        let clear = unsafe { clear.as_ref() };
        let _placing = super::resource::placing();
        hand_resource(Resource::placed_at(me(p), address, *desc, state, clear), iid, out)
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreatePlacedResource", || {
        format!(
            "p = {:?}, heap = {:?}, offset = {:?}, desc = {:?}, state = {:?}, clear = {:?}, iid = {:?}, out = {:?}",
            p,
            heap,
            offset,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            state,
            clear,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn create_placed1(
    p: This,
    heap: *mut c_void,
    offset: u64,
    desc: *const ResourceDesc1,
    state: u32,
    clear: *const D3D12_CLEAR_VALUE,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the description starts with the PC's.
        unsafe { create_placed(p, heap, offset, desc.cast(), state, clear, iid, out) }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreatePlacedResource1", || {
        format!(
            "p = {:?}, heap = {:?}, offset = {:?}, desc = {:?}, state = {:?}, clear = {:?}, iid = {:?}, out = {:?}",
            p,
            heap,
            offset,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            state,
            clear,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

/// `CreateReservedResource(desc, state, clear, iid, out)`: the resource gets address space of its own, 64 KiB pages
/// with nothing mapped, the size `GetResourceAllocationInfo` gives it; the queue's `UpdateTileMappings` maps heap pages
/// into it.
unsafe extern "system" fn create_reserved(
    p: This,
    desc: *const D3D12_RESOURCE_DESC,
    state: u32,
    clear: *const D3D12_CLEAR_VALUE,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the title's description, or null.
        let Some(desc) = (unsafe { desc.as_ref() }) else { return E_INVALIDARG };
        let bytes = allocation(p, desc).0;
        let Some(reservation) = xsemu_memory::pages::reserve(bytes, Owner::TitleGraphics) else {
            eprintln!("xsemu-core: d3d12_xs: no address space for a reserved resource of {bytes:#x} bytes");
            return E_OUTOFMEMORY;
        };
        // SAFETY: the title's clear value, or null.
        let clear = unsafe { clear.as_ref() };
        let _placing = super::resource::placing();
        hand_resource(Resource::reserved_at(me(p), reservation, *desc, state, clear), iid, out)
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateReservedResource", || {
        format!(
            "p = {:?}, desc = {:?}, state = {:?}, clear = {:?}, iid = {:?}, out = {:?}",
            p,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            state,
            clear,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

/// `CreateReservedResource1(desc, state, clear, protected session, iid, out)`: [`create_reserved`] without a
/// protected session, which the Core has none of.
unsafe extern "system" fn create_reserved1(
    p: This,
    desc: *const D3D12_RESOURCE_DESC,
    state: u32,
    clear: *const D3D12_CLEAR_VALUE,
    session: *mut c_void,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    if !session.is_null() {
        return super::failures::failed(E_INVALIDARG, "ID3D12Device::CreateReservedResource1", || {
            format!("protected session {session:?}: the Core makes none")
        });
    }
    // SAFETY: the same arguments without the session.
    unsafe { create_reserved(p, desc, state, clear, iid, out) }
}

unsafe extern "system" fn create_query_heap(
    p: This,
    desc: *const D3D12_QUERY_HEAP_DESC,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the title's description, or null.
        let Some(desc) = (unsafe { desc.as_ref() }) else { return E_INVALIDARG };
        match QueryHeap::new(me(p), *desc) {
            // SAFETY: the title's IID and out pointer.
            Ok(q) => unsafe { hand_out(q, iid, out) },
            Err(e) => {
                eprintln!("xsemu-core: d3d12_xs: a query heap of type {} and {} queries: {e}", desc.Type.0, desc.Count);
                e.code().0
            }
        }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateQueryHeap", || {
        format!(
            "p = {:?}, desc = {:?}, iid = {:?}, out = {:?}",
            p,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

unsafe extern "system" fn create_command_signature(
    p: This,
    desc: *const CommandSignatureDesc,
    root_signature: *mut c_void,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the title's description, or null.
        let Some(desc) = (unsafe { desc.as_ref() }) else { return E_INVALIDARG };
        // SAFETY: the title's argument array and root signature.
        match unsafe { CommandSignature::new(me(p), desc, root_signature) } {
            // SAFETY: the title's IID and out pointer.
            Some(s) => unsafe { hand_out(s, iid, out) },
            None => E_INVALIDARG,
        }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateCommandSignature", || {
        format!(
            "p = {:?}, desc = {:?}, root_signature = {:?}, iid = {:?}, out = {:?}",
            p,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            root_signature,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

unsafe extern "system" fn create_descriptor_heap(
    p: This,
    desc: *const D3D12_DESCRIPTOR_HEAP_DESC,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the title's description, or null.
        let Some(desc) = (unsafe { desc.as_ref() }) else { return E_INVALIDARG };
        match DescriptorHeap::new(me(p), *desc) {
            // SAFETY: the title's IID and out pointer.
            Ok(h) => unsafe { hand_out(h, iid, out) },
            Err(e) if e.kind() == std::io::ErrorKind::OutOfMemory => E_OUTOFMEMORY,
            Err(_) => E_INVALIDARG,
        }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateDescriptorHeap", || {
        format!(
            "p = {:?}, desc = {:?}, iid = {:?}, out = {:?}",
            p,
            (!desc.is_null()).then(|| unsafe { desc.read_unaligned() }),
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

/// `CreateRootSignature(node mask, blob, size, iid, out)`.
unsafe extern "system" fn create_root_signature(
    p: This,
    _node_mask: u32,
    blob: *const c_void,
    size: usize,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the title's blob of `size` bytes.
        match unsafe { RootSignature::new(me(p), blob, size) } {
            // SAFETY: the title's IID and out pointer.
            Some(s) => unsafe { hand_out(s, iid, out) },
            None => E_INVALIDARG,
        }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::CreateRootSignature", || {
        format!(
            "p = {:?}, node_mask = {:?}, blob = {:?}, size = {:?}, iid = {:?}, out = {:?}",
            p,
            _node_mask,
            blob,
            size,
            (!iid.is_null()).then(|| unsafe { iid.read_unaligned() }),
            out
        )
    })
}

unsafe extern "system" fn create_rtv(_: This, resource: *mut c_void, desc: *const c_void, handle: u64) {
    // SAFETY: the title's arguments, in the method's shape.
    unsafe { write_view(RTV, resource, desc, handle) }
}

unsafe extern "system" fn create_dsv(_: This, resource: *mut c_void, desc: *const c_void, handle: u64) {
    // SAFETY: as above.
    unsafe { write_view(DSV, resource, desc, handle) }
}

/// The resource a view names, if it is ours.
///
/// # Safety
/// `resource` is null or a live object.
unsafe fn viewed(resource: *mut c_void, what: &str) -> Option<Viewed> {
    // SAFETY: the caller's contract.
    let r = unsafe { super::com::downcast::<Resource>(resource) };
    if r.is_none() && !resource.is_null() {
        eprintln!("xsemu-core: d3d12_xs: a {what} of no resource of ours; the descriptor is a null view");
    }
    r.map(|r| r.inner.viewed())
}

/// The title's description at `desc`, or none.
///
/// # Safety
/// `desc` is null or points to a `T`.
unsafe fn read_desc<T: Copy>(desc: *const T) -> Option<T> {
    // SAFETY: the caller's contract; titles needn't align what they pass.
    (!desc.is_null()).then(|| unsafe { desc.read_unaligned() })
}

/// Writes a console descriptor at the title's handle, a plain pointer into the heap's memory.
///
/// # Safety
/// `handle` is 0 or points to a writable descriptor at least `T`'s size.
unsafe fn put<T: Copy>(handle: u64, d: T) {
    if handle != 0 {
        // SAFETY: the caller's contract.
        unsafe { std::ptr::write_unaligned(handle as *mut T, d) };
    }
}

/// `CreateConstantBufferView`: the 16 bytes a retail title's inlined version writes.
unsafe extern "system" fn create_cbv(p: This, desc: *const CbvDesc, handle: u64) {
    // SAFETY: the title's arguments, in the method's shape.
    unsafe { put(handle, views::cbv(read_desc(desc).as_ref(), this(p).fields.null_constant_buffer)) }
}

unsafe extern "system" fn create_srv(_p: This, resource: *mut c_void, desc: *const SrvDesc, handle: u64) {
    // SAFETY: as above.
    unsafe { put(handle, views::srv(viewed(resource, "shader resource view").as_ref(), read_desc(desc).as_ref())) }
}

unsafe extern "system" fn create_uav(_p: This, resource: *mut c_void, _counter: *mut c_void, desc: *const UavDesc, handle: u64) {
    // SAFETY: as above.
    unsafe { put(handle, views::uav(viewed(resource, "unordered access view").as_ref(), read_desc(desc).as_ref())) }
}

unsafe extern "system" fn create_sampler(_p: This, desc: *const SamplerDesc, handle: u64) {
    // SAFETY: as above.
    if let Some(d) = unsafe { read_desc(desc) } {
        // SAFETY: as above.
        unsafe { put(handle, views::sampler(&d)) }
    }
}

unsafe extern "system" fn create_sampler_x(_p: This, desc: *const SamplerDescX, handle: u64) {
    // SAFETY: as above.
    if let Some(d) = unsafe { read_desc(desc) } {
        // SAFETY: as above.
        unsafe { put(handle, views::sampler_x(&d)) }
    }
}

unsafe extern "system" fn create_sampler2(_p: This, desc: *const SamplerDesc2, handle: u64) {
    // SAFETY: as above.
    if let Some(d) = unsafe { read_desc(desc) } {
        // SAFETY: as above.
        unsafe { put(handle, views::sampler2(&d)) }
    }
}

/// Descriptors are bytes: copying them is copying bytes at the console's size, which is what a
/// title built for retail does inline anyway.
unsafe extern "system" fn copy_descriptors_simple(_p: This, count: u32, dst: u64, src: u64, kind: u32) {
    let size = DESCRIPTOR_SIZES.get(kind as usize).copied().unwrap_or(0) as usize;
    // SAFETY: the title's descriptor ranges of `count` entries; they may overlap.
    unsafe { std::ptr::copy(src as *const u8, dst as *mut u8, size * count as usize) };
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn copy_descriptors(
    _p: This,
    dst_ranges: u32,
    dst_starts: *const u64,
    dst_sizes: *const u32,
    src_ranges: u32,
    src_starts: *const u64,
    src_sizes: *const u32,
    kind: u32,
) {
    let size = DESCRIPTOR_SIZES.get(kind as usize).copied().unwrap_or(0) as u64;
    let expand = |n: u32, starts: *const u64, sizes: *const u32| -> Vec<u64> {
        let mut v = Vec::new();
        for i in 0..n as usize {
            // SAFETY: the title's arrays of `n` entries; a null sizes array means ranges of one.
            let (start, len) = unsafe { (*starts.add(i), if sizes.is_null() { 1 } else { *sizes.add(i) }) };
            v.extend((0..u64::from(len)).map(|j| start + j * size));
        }
        v
    };
    let (dst, src) = (expand(dst_ranges, dst_starts, dst_sizes), expand(src_ranges, src_starts, src_sizes));
    for (d, s) in dst.iter().zip(&src) {
        // SAFETY: one descriptor each, in the title's heaps.
        unsafe { std::ptr::copy(*s as *const u8, *d as *mut u8, size as usize) };
    }
}

/// `SetFrameIntervalX(output, length_us, period, flags)`: S_FALSE, accepted for the next origin.
unsafe extern "system" fn set_frame_interval(p: This, _output: *mut c_void, length_us: u32, period: u32, flags: u32) -> Hresult {
    super::activity::add(super::activity::Count::FrameInterval, 1);
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult =
        (move || -> Hresult { if this(p).frames.set_interval(length_us, period, flags) { super::com::S_FALSE } else { E_INVALIDARG } })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::SetFrameIntervalX", || {
        format!("p = {:?}, output = {:?}, length_us = {:?}, period = {:?}, flags = {:?}", p, _output, length_us, period, flags)
    })
}

/// `D3D12XBOX_SCHEDULE_FRAME_OBJECT_LIST` and the wait's, which adds where to write the index.
#[repr(C)]
struct Objects {
    count: u32,
    handles: *const usize,
    signalled: *mut u32,
}

/// The title's handles (at most 7), or none.
///
/// # Safety
/// `list` is null or the title's object list.
unsafe fn handles(list: *const Objects) -> Option<Vec<usize>> {
    // SAFETY: the caller's contract.
    let Some(l) = (unsafe { list.as_ref() }) else { return Some(Vec::new()) };
    if l.count > 7 || (l.count > 0 && l.handles.is_null()) {
        return None;
    }
    // SAFETY: an array of `count` handles.
    Some(if l.count == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(l.handles, l.count as usize) }.to_vec() })
}

fn event(kind: u32) -> Option<usize> {
    (kind < EVENTS as u32).then_some(kind as usize)
}

/// `ScheduleFrameEventX(type, offset_us, objects, flags)`; flag 1 disables the event's signal.
unsafe extern "system" fn schedule_frame_event(p: This, kind: u32, offset_us: u32, objects: *const Objects, flags: u32) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        let Some(e) = event(kind) else { return E_INVALIDARG };
        // SAFETY: the title's list (its third field isn't there in this shape and isn't read).
        let Some(h) = (unsafe { handles(objects) }) else { return E_INVALIDARG };
        this(p).frames.schedule(e, offset_us, flags & 1 == 0, h);
        S_OK
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::ScheduleFrameEventX", || {
        format!("p = {:?}, kind = {:?}, offset_us = {:?}, objects = {:?}, flags = {:?}", p, kind, offset_us, objects, flags)
    })
}

const SIGNALLED_NONE: u32 = 0xffff_ffff;
const SIGNALLED_PRIMARY: u32 = 0xffff_fffe;

/// `WaitFrameEventX(type, timeout_ms, objects, flags, token)`: S_OK when the event (or one of the
/// objects) signalled, S_FALSE on a timeout. An origin writes the new frame pipeline token.
unsafe extern "system" fn wait_frame_event(
    p: This,
    kind: u32,
    timeout_ms: u32,
    objects: *const Objects,
    flags: u32,
    token: *mut u64,
) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        let Some(e) = event(kind) else { return E_INVALIDARG };
        // SAFETY: the title's list, or null.
        let Some(h) = (unsafe { handles(objects) }) else { return E_INVALIDARG };
        let (hr, value, index) = this(p).frames.wait(e, timeout_ms, &h, flags & 2 != 0);
        let waited = if hr == S_OK { super::activity::Count::FrameEvent } else { super::activity::Count::FrameTimeout };
        super::activity::add(waited, 1);
        // SAFETY: the title's out pointers, either may be null.
        unsafe {
            if let Some(o) = objects.as_ref().and_then(|o| o.signalled.as_mut()) {
                *o = match (hr, index) {
                    (S_OK, Some(i)) => i,
                    (S_OK, None) => SIGNALLED_PRIMARY,
                    _ => SIGNALLED_NONE,
                };
            }
            if let Some(t) = token.as_mut()
                && e == ORIGIN
                && index.is_none()
                && value != 0
            {
                *t = value;
            }
        }
        hr
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::WaitFrameEventX", || {
        format!(
            "p = {:?}, kind = {:?}, timeout_ms = {:?}, objects = {:?}, flags = {:?}, token = {:?}",
            p, kind, timeout_ms, objects, flags, token
        )
    })
}

/// `GetFrameStatisticsX(token, types, count, stats)`: the entries for that frame, 56 bytes each;
/// `count` is the room in, the entries written out. S_FALSE when there are none yet.
unsafe extern "system" fn frame_statistics(p: This, token: u64, types: u32, count: *mut u32, stats: *mut [u64; 7]) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the title's count, or null.
        let Some(room) = (unsafe { count.as_mut() }) else { return E_INVALIDARG };
        let entries = this(p).frames.pacer(|pacer| pacer.statistics(token, types));
        let n = if stats.is_null() { entries.len() } else { entries.len().min(*room as usize) };
        for (i, e) in entries.iter().take(n).enumerate() {
            if !stats.is_null() {
                // SAFETY: the title's array of `room` entries.
                unsafe { *stats.add(i) = *e };
            }
        }
        *room = n as u32;
        if n == 0 { super::com::S_FALSE } else { S_OK }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12Device::GetFrameStatisticsX", || {
        format!("p = {:?}, token = {:?}, types = {:?}, count = {:?}, stats = {:?}", p, token, types, count, stats)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xs::abi::DEVICE;
    use crate::xs::entry::tests::title_device;

    #[test]
    fn resources_are_laid_out_in_order_at_their_alignments() {
        let (each, all) = lay_out([(0x3000, 0x1_0000), (0x100, 0x100), (0x2_0000, 0x40_0000)].into_iter());
        let at: Vec<u64> = each.iter().map(|e| e.Offset).collect();
        assert_eq!(at, [0, 0x3000, 0x40_0000]);
        assert_eq!((all.SizeInBytes, all.Alignment), (0x80_0000, 0x40_0000));
        let (each, all) = lay_out([(0x1_0000, 0x1_0000), (0x40_0000, 0x40_0000), (0x1_0000, 0x1_0000)].into_iter());
        assert_eq!(each[2].Offset, 0x80_0000);
        assert_eq!((all.SizeInBytes, all.Alignment), (0xc0_0000, 0x40_0000));
        let (_, failed) = lay_out([(0x100, 0x100), (u64::MAX, 0x100)].into_iter());
        assert_eq!(failed.SizeInBytes, u64::MAX);
        let (each, failed) = lay_out([(u64::MAX, 0x100), (0x1_0000, 0x1_0000)].into_iter());
        assert_eq!((each[1].Offset, failed.SizeInBytes), (u64::MAX, u64::MAX), "a resource after one the host can't make");
    }

    /// The function in the device's table slot named `method`, as a title would find it.
    fn slot<F: Copy>(d: *mut c_void, method: &str) -> F {
        let i = DEVICE.slot(method).unwrap();
        // SAFETY: an object's first field is its table; `F` is the method's shape.
        unsafe { std::mem::transmute_copy(&*(*d.cast::<*const usize>()).add(i)) }
    }

    #[test]
    fn a_title_reads_the_device_through_its_table() {
        let Some(d) = title_device() else { return };
        let raw = d.as_raw();
        let nodes: unsafe extern "system" fn(*mut c_void) -> u32 = slot(raw, "GetNodeCount");
        let size: unsafe extern "system" fn(*mut c_void, u32) -> u32 = slot(raw, "GetDescriptorHandleIncrementSize");
        let luid: unsafe extern "system" fn(*mut c_void) -> u64 = slot(raw, "GetAdapterLuid");
        let feature: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> Hresult = slot(raw, "CheckFeatureSupport");
        // SAFETY: each call has the method's shape.
        unsafe {
            assert_eq!(nodes(raw), 1);
            assert_eq!([0, 1, 2, 3, 4].map(|t| size(raw, t)), DESCRIPTOR_SIZES);
            assert_ne!(luid(raw), 0);
            let mut options5 = [0xffu8; 12];
            assert_eq!(feature(raw, D3D12_FEATURE_D3D12_OPTIONS5.0 as u32, options5.as_mut_ptr().cast(), 12), S_OK);
            assert_eq!(&options5[8..12], &[0; 4], "ray tracing is off");
        }
        // SAFETY: the device object's fields at +0x10.
        let fields = unsafe { &*raw.cast::<u8>().add(0x10).cast::<DeviceFields>() };
        assert_eq!(fields.reserved[0] & 0xff, 1);
        // SAFETY: the null constant buffer is committed and readable.
        assert_eq!(unsafe { *(fields.null_constant_buffer as *const [u8; 16]) }, [0; 16]);
    }
}
